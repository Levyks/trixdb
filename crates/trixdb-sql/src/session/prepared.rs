//! Statement preparation and LRU text/plan cache.

use std::collections::HashMap;
use std::sync::Arc;

use sqlparser::ast::Statement;
use trixdb_core::{DbError, Value};

use crate::config::SessionConfig;
use crate::parser::{ParsedStatement, parse_statement, split_statements};
use crate::planner::{
    CompiledQueryTemplate, QueryColumnUsage, ReadContext, analyze_query_column_usage,
    compile_logical_template, plan_query,
};
use crate::simple_plan::{SimpleSelectPlan, compile_simple_select};
use super::*;

pub(crate) struct TextCacheEntry {
    parsed: Arc<ParsedStatement>,
    /// The validated single-statement text of the cached form, shared
    /// allocation-free on hits so hot text execution never copies the SQL.
    text: Arc<str>,
    usage: Option<Arc<QueryColumnUsage>>,
    simple_plan: Option<(u64, Arc<SimpleSelectPlan>)>,
    logical_template: Option<(u64, Option<Arc<CompiledQueryTemplate>>)>,
    tick: u64,
    estimated_bytes: usize,
}

#[derive(Default)]
pub(crate) struct TextCache {
    entries: HashMap<String, TextCacheEntry>,
    total_bytes: usize,
    tick: u64,
    hits: u64,
    misses: u64,
    invalidations: u64,
    compilations: u64,
}

impl TextCache {
    const MAX_ENTRIES: usize = 128;
    const MAX_BYTES: usize = 2 * 1024 * 1024;

    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn estimate(sql: &str) -> usize {
        // Text plus a flat estimate for the parse tree and compiled
        // artifacts associated with it.
        sql.len() + 512
    }

    pub(super) fn touch(&mut self, key: &str) {
        self.tick += 1;
        let tick = self.tick;
        if let Some(entry) = self.entries.get_mut(key) {
            entry.tick = tick;
        }
    }

    pub(super) fn parsed(&mut self, sql: &str) -> Option<Arc<ParsedStatement>> {
        self.probe(sql).map(|(parsed, _)| parsed)
    }

    /// One hash lookup per probe: parse output and validated statement text
    /// ride the same entry, recency updates through the same mutable visit.
    pub(super) fn probe(&mut self, sql: &str) -> Option<(Arc<ParsedStatement>, Arc<str>)> {
        self.tick += 1;
        let tick = self.tick;
        if let Some(entry) = self.entries.get_mut(sql) {
            self.hits += 1;
            entry.tick = tick;
            return Some((Arc::clone(&entry.parsed), Arc::clone(&entry.text)));
        }
        self.misses += 1;
        None
    }

    pub(super) fn insert(&mut self, sql: &str, text: Arc<str>, parsed: &Arc<ParsedStatement>) {
        let estimated = Self::estimate(sql);
        if estimated > Self::MAX_BYTES {
            return; // oversized keys are never cached
        }
        self.compilations += 1;
        self.tick += 1;
        let tick = self.tick;
        if let Some(existing) = self.entries.get_mut(sql) {
            existing.parsed = Arc::clone(parsed);
            existing.text = text;
            existing.tick = tick;
            return;
        }
        self.total_bytes += estimated;
        self.entries.insert(
            sql.to_string(),
            TextCacheEntry {
                parsed: Arc::clone(parsed),
                text,
                usage: None,
                simple_plan: None,
                logical_template: None,
                tick,
                estimated_bytes: estimated,
            },
        );
        self.evict_within_limits();
    }

    pub(super) fn evict_within_limits(&mut self) {
        while self.entries.len() > Self::MAX_ENTRIES || self.total_bytes > Self::MAX_BYTES {
            // Evict the least recently used entry.
            let Some((victim, bytes)) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.tick)
                .map(|(key, entry)| (key.clone(), entry.estimated_bytes))
            else {
                break;
            };
            self.entries.remove(&victim);
            self.total_bytes = self.total_bytes.saturating_sub(bytes);
        }
    }

    pub(super) fn usage(
        &mut self,
        sql: &str,
        query: &sqlparser::ast::Query,
        config: &SessionConfig,
    ) -> Arc<QueryColumnUsage> {
        if let Some(entry) = self.entries.get(sql)
            && let Some(usage) = &entry.usage
        {
            let usage = Arc::clone(usage);
            self.touch(sql);
            return usage;
        }
        let usage = Arc::new(analyze_query_column_usage(query, config.dialect));
        self.compilations += 1;
        if let Some(entry) = self.entries.get_mut(sql) {
            entry.usage = Some(Arc::clone(&usage));
        }
        usage
    }

    pub(super) fn simple_plan(
        &mut self,
        sql: &str,
        query: &sqlparser::ast::Query,
        layout: &crate::params::BindLayout,
        config: &SessionConfig,
        generation: u64,
        catalog: &crate::catalog::Catalog,
    ) -> Option<Arc<SimpleSelectPlan>> {
        let cached = self
            .entries
            .get(sql)
            .and_then(|entry| entry.simple_plan.clone());
        if let Some((plan_generation, plan)) = cached {
            if plan_generation == generation {
                self.touch(sql);
                return Some(plan);
            }
            self.invalidations += 1;
            if let Some(entry) = self.entries.get_mut(sql) {
                entry.simple_plan = None;
            }
        }
        let plan = compile_simple_select(query, &catalog.pin(), config, layout).map(Arc::new)?;
        self.compilations += 1;
        if let Some(entry) = self.entries.get_mut(sql) {
            entry.simple_plan = Some((generation, Arc::clone(&plan)));
        }
        Some(plan)
    }

    pub(super) fn logical_template_get(
        &mut self,
        sql: &str,
        generation: u64,
    ) -> Option<Option<Arc<CompiledQueryTemplate>>> {
        let cached = self
            .entries
            .get(sql)
            .and_then(|entry| entry.logical_template.clone());
        if let Some((tpl_generation, tpl)) = cached {
            if tpl_generation == generation {
                self.touch(sql);
                return Some(tpl);
            }
            self.invalidations += 1;
            if let Some(entry) = self.entries.get_mut(sql) {
                entry.logical_template = None;
            }
        }
        None
    }

    pub(super) fn set_logical_template(
        &mut self,
        sql: &str,
        generation: u64,
        tpl: Option<Arc<CompiledQueryTemplate>>,
    ) {
        self.compilations += 1;
        if let Some(entry) = self.entries.get_mut(sql) {
            entry.logical_template = Some((generation, tpl));
        }
    }
}

impl Session {
    pub(super) fn parse_statement_cached(
        &mut self,
        key: &str,
        sql: &str,
    ) -> Result<Arc<ParsedStatement>, DbError> {
        if self.instrumentation.controls.disable_cache {
            return Ok(Arc::new(parse_statement(sql, self.config.dialect)?));
        }
        if let Some(parsed) = self.text_cache.parsed(key) {
            self.instrumentation
                .stats
                .count(&self.instrumentation.stats.parse_cache_hits, 1);
            return Ok(parsed);
        }
        let parsed = Arc::new(parse_statement(sql, self.config.dialect)?);
        // Account statements can carry a password; keep no copy of their text.
        if parsed.account.is_none() {
            self.text_cache.insert(key, Arc::from(sql), &parsed);
        }
        Ok(parsed)
    }

    pub(super) fn query_usage_cached(
        &mut self,
        sql: &str,
        query: &sqlparser::ast::Query,
    ) -> Arc<QueryColumnUsage> {
        if self.instrumentation.controls.disable_cache {
            return Arc::new(analyze_query_column_usage(query, self.config.dialect));
        }
        self.text_cache.usage(sql, query, &self.config)
    }

    pub(super) fn simple_plan_cached(
        &mut self,
        sql: &str,
        query: &sqlparser::ast::Query,
        layout: &crate::params::BindLayout,
    ) -> Option<Arc<SimpleSelectPlan>> {
        if self.instrumentation.controls.disable_cache || self.instrumentation.controls.generic_only
        {
            return None;
        }
        let generation = self.engine.inner.catalog.generation();
        let instr = &self.instrumentation;
        self.text_cache
            .simple_plan(
                sql,
                query,
                layout,
                &self.config,
                generation,
                &self.engine.inner.catalog,
            )
            .inspect(|_| {
                instr.stats.count(&instr.stats.simple_plan_cache_hits, 1);
            })
    }

    pub fn prepare(&mut self, sql: &str) -> Result<crate::prepared::Prepared, DbError> {
        use crate::prepared::{
            ContextFingerprint, ParameterMeta, Prepared, ResultColumn, StatementKind,
        };

        if self.config.dialect == crate::Dialect::Oracle && crate::plsql::is_plsql_block(sql) {
            return Err(DbError::Unsupported(
                "PL/SQL blocks are direct-only and cannot be prepared; execute them as text".into(),
            ));
        }
        let statements = split_statements(sql)?;
        if statements.len() != 1 {
            return Err(DbError::Syntax(format!(
                "expected one SQL statement, got {}",
                statements.len()
            )));
        }
        let parsed = self.parse_statement_cached(&statements[0], &statements[0])?;
        let parameters = (0..parsed.bind_layout.arity)
            .map(|position| ParameterMeta {
                position,
                data_type: None,
            })
            .collect();
        let pin = self.engine.inner.catalog.pin();
        let generation = pin.generation();
        let mut prepared_usage: Option<Arc<QueryColumnUsage>> = None;
        let mut prepared_simple: Option<Arc<SimpleSelectPlan>> = None;
        let mut prepared_template: Option<Arc<CompiledQueryTemplate>> = None;
        let (kind, columns) = match &parsed.statement {
            _ if matches!(
                parsed.extension.as_deref(),
                Some(crate::parser::StatementExtension::InsertAll)
            ) =>
            {
                (StatementKind::Mutation, Vec::new())
            }
            _ if parsed.extension.is_some() => {
                return Err(DbError::Unsupported(
                    "this statement is direct-only and cannot be prepared; execute it as text"
                        .into(),
                ));
            }
            Statement::Query(query) => {
                // Bind the physical plan once against a throwaway snapshot
                // purely for result metadata. The executor is dropped without
                // pulling a row, so no user data is read, nothing is written
                // and no partition is created.
                let mut probe = self.engine.inner.storage.begin()?;
                let nulls: Vec<Value> = vec![Value::Null; parsed.bind_layout.arity];
                let probe_frozen =
                    std::sync::Arc::new(trixdb_storage::FrozenReadView::capture(&probe));
                let ctx = ReadContext {
                    txn: &mut probe,
                    frozen: &probe_frozen,
                    catalog: &pin,
                    config: &self.config,
                    binds: &nulls,
                    layout: &parsed.bind_layout,
                    partition_trace: None,
                    explain_only: false,
                    view_path: &[],
                    instr: None,
                    // Describe probes never pull a row; cancellation is
                    // irrelevant and the token is inert.
                    cancel: crate::cancel::Cancel::never(),
                    subquery_outer: None,
                    outer_used_out: None,
                    storage: Some(self.engine.inner.storage.clone()),
                    catalog_pin: Some(Arc::clone(&pin)),
                    pending_stat_churn: None,
                    for_update: None,
                    cte_rows: &[],
                };
                let planned = plan_query(query, &ctx)?;
                let schema = match &planned.deferred {
                    Some(deferred) => deferred.schema.clone(),
                    None => planned.exec.schema().to_vec(),
                };
                drop(planned);
                let usage = Arc::new(analyze_query_column_usage(query, self.config.dialect));
                let simple = compile_simple_select(query, &pin, &self.config, &parsed.bind_layout)
                    .map(Arc::new);
                let logical_tpl = if !simple.as_ref().is_some_and(|p| p.uniquely_bounded) {
                    compile_logical_template(query, &ctx, &usage)?
                        .map(Arc::new)
                } else {
                    None
                };
                prepared_usage = Some(usage);
                prepared_simple = simple;
                prepared_template = logical_tpl;
                drop(probe);
                (
                    StatementKind::Query,
                    schema
                        .into_iter()
                        .map(|meta| ResultColumn { meta })
                        .collect::<Vec<_>>(),
                )
            }
            Statement::Insert(insert) => {
                let kind = if insert.returning.is_some() {
                    StatementKind::MutationReturning
                } else {
                    StatementKind::Mutation
                };
                (kind, Vec::new())
            }
            Statement::Update(update) => {
                let kind = if update.returning.is_some() {
                    StatementKind::MutationReturning
                } else {
                    StatementKind::Mutation
                };
                (kind, Vec::new())
            }
            Statement::Merge(_) => (StatementKind::Mutation, Vec::new()),
            Statement::Delete(delete) => {
                let kind = if delete.returning.is_some() {
                    StatementKind::MutationReturning
                } else {
                    StatementKind::Mutation
                };
                (kind, Vec::new())
            }
            other => {
                return Err(DbError::Unsupported(format!(
                    "{} statements are direct-only and cannot be prepared; execute them as text",
                    statement_kind_name(other)
                )));
            }
        };
        // Describing a statement reveals columns, so it needs the privileges
        // running it does.
        self.authorize(&pin, &parsed)?;
        let fingerprint = ContextFingerprint {
            dialect: self.config.dialect,
            schema: self.config.schema.clone(),
            empty_string_as_null: self.config.empty_string_as_null,
        };
        let (simple_plan, column_usage, logical_template) =
            (prepared_simple, prepared_usage, prepared_template);
        Ok(Prepared::new(crate::prepared::CompiledParts {
            sql: statements[0].clone(),
            parsed,
            simple_plan,
            column_usage,
            logical_template,
            engine: Arc::clone(&self.engine.inner),
            generation,
            fingerprint,
            description: crate::prepared::Description {
                parameters,
                columns,
                kind,
            },
        }))
    }

}
