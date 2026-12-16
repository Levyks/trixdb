//! Statement preparation and LRU text/plan cache.

use crate::dialect::BindConfigExt as _;
use std::collections::HashMap;
use std::ops::ControlFlow;
use std::sync::Arc;

use sqlparser::ast::{Expr, Statement, visit_expressions, visit_relations, visit_statements};
use trixdb_core::{DbError, Value};
use trixdb_ir::{ObjectKind, ObjectVersion, Validity};

use super::*;
use crate::config::LanguageState;
use crate::frontend_compiler::direct::DirectPlan;
use crate::frontend_compiler::{
    QueryColumnUsage, QueryProgram, ReadContext, analyze_query_column_usage, plan_query,
};
use crate::mutation_program::WriteProgramSlot;
use crate::parser::{ParsedStatement, parse_statement};
use trixdb_frontend_support::script::ProceduralEntry;

pub(crate) type ExactProbeHit = (
    Arc<ParsedStatement>,
    Arc<str>,
    Option<Arc<[Value]>>,
    Arc<WriteProgramSlot>,
);

/// What, besides its text, decides how a statement parses and normalizes. A
/// session runs stored units in their definition language, so one text can
/// have two parses.
pub(crate) type ParseLanguage = (trixdb_core::Dialect, bool);

pub(crate) fn parse_language(config: &LanguageState) -> ParseLanguage {
    (config.dialect, config.empty_string_as_null)
}

pub(crate) struct TextCacheEntry {
    language: ParseLanguage,
    parsed: Arc<ParsedStatement>,
    /// The validated single-statement text of the cached form, shared
    /// allocation-free on hits so hot text execution never copies the SQL.
    text: Arc<str>,
    /// Bound literals extracted when an exact text entry aliases a normalized statement.
    norm_binds: Option<Arc<[Value]>>,
    write_program: Arc<WriteProgramSlot>,
    usage: Option<Arc<QueryColumnUsage>>,
    /// Plans are valid for one catalog generation and one unified
    /// [`trixdb_ir::BindKey`] (schema, search path, dialect, modes, NLS
    /// formats, time zone, package context, language epoch and collation).
    /// `None` inside records that the statement has no direct path.
    simple_plan: Option<(u64, trixdb_ir::BindKey, Option<Arc<DirectPlan>>)>,
    query_program: Option<(u64, trixdb_ir::BindKey, Option<Arc<QueryProgram>>)>,
    tick: u64,
    /// Entry-owned bytes: cache key, entry header and normalized bind values.
    /// Shared parse trees, text, usage and plans are accounted separately by
    /// unique backing pointer.
    base_bytes: usize,
}

impl TextCacheEntry {
    /// Artifacts compiled from another language's parse do not survive it.
    fn switch_language(&mut self, language: ParseLanguage) {
        if self.language != language {
            self.language = language;
            self.write_program = Arc::new(WriteProgramSlot::default());
            self.usage = None;
            self.simple_plan = None;
            self.query_program = None;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum BackingKind {
    Parsed,
    Text,
    Usage,
    Plan,
    Program,
}

struct BackingCharge {
    refs: usize,
    bytes: usize,
}

/// Bounded LRU cache of parsed statements, normalized aliases and compiled
/// plans. One byte and entry budget covers both maps. Shared `Arc` backing is
/// charged once per unique allocation and released when its last cache entry
/// leaves, so normalized aliases do not double-count their shared parse tree.
#[derive(Default)]
pub(crate) struct TextCache {
    entries: HashMap<String, TextCacheEntry>,
    norm_entries: HashMap<String, TextCacheEntry>,
    backing: HashMap<(BackingKind, usize), BackingCharge>,
    total_bytes: usize,
    entry_count: usize,
    tick: u64,
    hits: u64,
    misses: u64,
    invalidations: u64,
    compilations: u64,
}

impl TextCache {
    const MAX_ENTRIES: usize = 128;
    const MAX_BYTES: usize = 2 * 1024 * 1024;
    const SIMPLE_PLAN_BYTES: usize = 1024;
    const PROGRAM_BYTES: usize = 2048;
    const ENTRY_OVERHEAD: usize = 96;
    const PARSED_BASE: usize = 512;
    const USAGE_BASE: usize = 192;

    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn estimate(sql: &str) -> usize {
        sql.len() + 512
    }

    fn arc_ptr<T>(arc: &Arc<T>) -> usize {
        Arc::as_ptr(arc) as usize
    }

    fn text_ptr(text: &Arc<str>) -> usize {
        Arc::as_ptr(text) as *const u8 as usize
    }

    fn parsed_cost(parsed: &ParsedStatement) -> usize {
        Self::PARSED_BASE + parsed.original_sql.len().saturating_mul(2)
    }

    fn usage_cost(usage: &QueryColumnUsage) -> usize {
        Self::USAGE_BASE
            + (usage.unqualified.len() + usage.output_unqualified.len()).saturating_mul(16)
            + (usage.qualified.len() + usage.output_qualified.len()).saturating_mul(48)
    }

    fn base_bytes(key: &str, norm_binds: Option<&Arc<[Value]>>) -> usize {
        let bind_bytes = norm_binds.map_or(0, |binds| {
            32usize
                .saturating_add(binds.len().saturating_mul(std::mem::size_of::<Value>() + 8))
                .saturating_add(
                    binds
                        .iter()
                        .map(crate::prepared::value_cost)
                        .fold(0usize, usize::saturating_add),
                )
        });
        Self::ENTRY_OVERHEAD
            .saturating_add(key.len())
            .saturating_add(bind_bytes)
    }

    fn entry_backings(entry: &TextCacheEntry) -> Vec<(BackingKind, usize, usize)> {
        let mut out = Vec::with_capacity(5);
        out.push((
            BackingKind::Parsed,
            Self::arc_ptr(&entry.parsed),
            Self::parsed_cost(&entry.parsed),
        ));
        out.push((
            BackingKind::Text,
            Self::text_ptr(&entry.text),
            entry.text.len(),
        ));
        if let Some(usage) = &entry.usage {
            out.push((
                BackingKind::Usage,
                Self::arc_ptr(usage),
                Self::usage_cost(usage),
            ));
        }
        if let Some((_, _, Some(plan))) = &entry.simple_plan {
            out.push((
                BackingKind::Plan,
                Self::arc_ptr(plan),
                Self::SIMPLE_PLAN_BYTES,
            ));
        }
        if let Some((_, _, Some(program))) = &entry.query_program {
            out.push((
                BackingKind::Program,
                Self::arc_ptr(program),
                Self::PROGRAM_BYTES,
            ));
        }
        out
    }

    fn entry_growth_bytes(&self, entry: &TextCacheEntry) -> usize {
        let mut extra = entry.base_bytes;
        for (kind, ptr, bytes) in Self::entry_backings(entry) {
            if !self.backing.contains_key(&(kind, ptr)) {
                extra = extra.saturating_add(bytes);
            }
        }
        extra
    }

    fn charge_backing(&mut self, kind: BackingKind, ptr: usize, bytes: usize) {
        let charge = self
            .backing
            .entry((kind, ptr))
            .or_insert(BackingCharge { refs: 0, bytes });
        charge.refs += 1;
        if charge.refs == 1 {
            charge.bytes = bytes;
            self.total_bytes = self.total_bytes.saturating_add(bytes);
        }
    }

    fn release_backing(&mut self, kind: BackingKind, ptr: usize) {
        let key = (kind, ptr);
        let remove = match self.backing.get_mut(&key) {
            Some(charge) => {
                charge.refs = charge.refs.saturating_sub(1);
                if charge.refs == 0 {
                    self.total_bytes = self.total_bytes.saturating_sub(charge.bytes);
                    true
                } else {
                    false
                }
            }
            None => false,
        };
        if remove {
            self.backing.remove(&key);
        }
    }

    fn release_entry(&mut self, entry: &TextCacheEntry) {
        self.total_bytes = self.total_bytes.saturating_sub(entry.base_bytes);
        self.entry_count = self.entry_count.saturating_sub(1);
        for (kind, ptr, _) in Self::entry_backings(entry) {
            self.release_backing(kind, ptr);
        }
    }

    fn reserve(&mut self, extra_entries: usize, extra_bytes: usize) -> bool {
        if extra_bytes > Self::MAX_BYTES {
            return false;
        }
        while self.entry_count.saturating_add(extra_entries) > Self::MAX_ENTRIES
            || self.total_bytes.saturating_add(extra_bytes) > Self::MAX_BYTES
        {
            if !self.evict_one() {
                break;
            }
        }
        self.entry_count.saturating_add(extra_entries) <= Self::MAX_ENTRIES
            && self.total_bytes.saturating_add(extra_bytes) <= Self::MAX_BYTES
    }

    fn evict_one(&mut self) -> bool {
        let mut victim = self
            .entries
            .iter()
            .map(|(key, entry)| (entry.tick, true, key.clone()))
            .chain(
                self.norm_entries
                    .iter()
                    .map(|(key, entry)| (entry.tick, false, key.clone())),
            )
            .min_by_key(|(tick, _, _)| *tick);
        let Some((_, exact, key)) = victim.take() else {
            return false;
        };
        let removed = if exact {
            self.entries.remove(&key)
        } else {
            self.norm_entries.remove(&key)
        };
        if let Some(entry) = removed {
            self.release_entry(&entry);
            true
        } else {
            false
        }
    }

    fn store_entry(&mut self, norm: bool, key: &str, entry: TextCacheEntry) -> bool {
        let extra = self.entry_growth_bytes(&entry);
        if !self.reserve(1, extra) {
            return false;
        }
        for (kind, ptr, bytes) in Self::entry_backings(&entry) {
            self.charge_backing(kind, ptr, bytes);
        }
        self.total_bytes = self.total_bytes.saturating_add(entry.base_bytes);
        self.entry_count += 1;
        if norm {
            self.norm_entries.insert(key.to_string(), entry);
        } else {
            self.entries.insert(key.to_string(), entry);
        }
        true
    }

    fn take_entry(&mut self, norm: bool, key: &str) -> Option<TextCacheEntry> {
        let entry = if norm {
            self.norm_entries.remove(key)
        } else {
            self.entries.remove(key)
        }?;
        self.release_entry(&entry);
        Some(entry)
    }

    fn is_norm(&self, key: &str) -> bool {
        !self.entries.contains_key(key) && self.norm_entries.contains_key(key)
    }

    pub(super) fn touch(&mut self, key: &str) {
        self.tick += 1;
        let tick = self.tick;
        if let Some(entry) = self.entries.get_mut(key) {
            entry.tick = tick;
        } else if let Some(entry) = self.norm_entries.get_mut(key) {
            entry.tick = tick;
        }
    }

    #[cfg(test)]
    fn assert_accounted(&self) {
        let mut expected_entries = 0usize;
        let mut expected_bytes = 0usize;
        let mut refs: HashMap<(BackingKind, usize), (usize, usize)> = HashMap::new();
        for (key, entry) in self.entries.iter().chain(self.norm_entries.iter()) {
            assert_eq!(
                entry.base_bytes,
                Self::base_bytes(key, entry.norm_binds.as_ref())
            );
            expected_entries += 1;
            expected_bytes += entry.base_bytes;
            for (kind, ptr, bytes) in Self::entry_backings(entry) {
                let charge = refs.entry((kind, ptr)).or_insert((0, bytes));
                charge.0 += 1;
                assert_eq!(charge.1, bytes);
            }
        }
        assert_eq!(self.entry_count, expected_entries);
        for charge in refs.values() {
            expected_bytes += charge.1;
        }
        assert_eq!(self.total_bytes, expected_bytes);
        assert_eq!(self.backing.len(), refs.len());
        for (key, (refs, bytes)) in &refs {
            let tracked = self.backing.get(key).expect("backing tracked");
            assert_eq!(tracked.refs, *refs);
            assert_eq!(tracked.bytes, *bytes);
        }
        assert!(self.entry_count <= Self::MAX_ENTRIES);
        assert!(self.total_bytes <= Self::MAX_BYTES);
    }

    pub(super) fn parsed_with_slot(
        &mut self,
        sql: &str,
        language: ParseLanguage,
    ) -> Option<(Arc<ParsedStatement>, Arc<WriteProgramSlot>)> {
        self.probe(sql, language)
            .map(|(parsed, _, write_program)| (parsed, write_program))
    }

    /// One hash lookup per probe: parse output and validated statement text
    /// ride the same entry, recency updates through the same mutable visit.
    pub(super) fn probe(
        &mut self,
        sql: &str,
        language: ParseLanguage,
    ) -> Option<(Arc<ParsedStatement>, Arc<str>, Arc<WriteProgramSlot>)> {
        self.probe_with_binds(sql, language)
            .map(|(p, t, _, write_program)| (p, t, write_program))
    }

    pub(super) fn probe_with_binds(
        &mut self,
        sql: &str,
        language: ParseLanguage,
    ) -> Option<ExactProbeHit> {
        self.tick += 1;
        let tick = self.tick;
        if let Some(entry) = self
            .entries
            .get_mut(sql)
            .filter(|entry| entry.language == language)
        {
            self.hits += 1;
            entry.tick = tick;
            return Some((
                Arc::clone(&entry.parsed),
                Arc::clone(&entry.text),
                entry.norm_binds.clone(),
                Arc::clone(&entry.write_program),
            ));
        }
        self.misses += 1;
        None
    }

    pub(super) fn probe_norm(
        &mut self,
        norm_sql: &str,
        language: ParseLanguage,
    ) -> Option<(Arc<ParsedStatement>, Arc<str>, Arc<WriteProgramSlot>)> {
        self.tick += 1;
        let tick = self.tick;
        if let Some(entry) = self
            .norm_entries
            .get_mut(norm_sql)
            .filter(|entry| entry.language == language)
        {
            entry.tick = tick;
            return Some((
                Arc::clone(&entry.parsed),
                Arc::clone(&entry.text),
                Arc::clone(&entry.write_program),
            ));
        }
        None
    }

    pub(super) fn insert_norm(
        &mut self,
        norm_sql: &str,
        language: ParseLanguage,
        parsed: &Arc<ParsedStatement>,
    ) -> (Arc<str>, Arc<WriteProgramSlot>) {
        let text: Arc<str> = Arc::from(norm_sql);
        let estimated = Self::estimate(norm_sql);
        if estimated > Self::MAX_BYTES {
            return (text, Arc::new(WriteProgramSlot::default()));
        }
        self.compilations += 1;
        self.tick += 1;
        let tick = self.tick;
        if let Some(mut existing) = self.take_entry(true, norm_sql) {
            existing.switch_language(language);
            existing.parsed = Arc::clone(parsed);
            existing.text = Arc::clone(&text);
            existing.write_program = Arc::new(WriteProgramSlot::default());
            existing.tick = tick;
            existing.base_bytes = Self::base_bytes(norm_sql, existing.norm_binds.as_ref());
            let slot = Arc::clone(&existing.write_program);
            self.store_entry(true, norm_sql, existing);
            return (text, slot);
        }
        let write_program = Arc::new(WriteProgramSlot::default());
        let entry = TextCacheEntry {
            language,
            parsed: Arc::clone(parsed),
            text: Arc::clone(&text),
            norm_binds: None,
            write_program: Arc::clone(&write_program),
            usage: None,
            simple_plan: None,
            query_program: None,
            tick,
            base_bytes: Self::base_bytes(norm_sql, None),
        };
        self.store_entry(true, norm_sql, entry);
        (text, write_program)
    }

    pub(super) fn insert_normalized_exact(
        &mut self,
        exact_sql: &str,
        language: ParseLanguage,
        norm_text: Arc<str>,
        parsed: &Arc<ParsedStatement>,
        norm_binds: Arc<[Value]>,
        write_program: Arc<WriteProgramSlot>,
    ) {
        let estimated = Self::estimate(exact_sql);
        if estimated > Self::MAX_BYTES {
            return;
        }
        self.tick += 1;
        let tick = self.tick;
        if let Some(mut existing) = self.take_entry(false, exact_sql) {
            existing.switch_language(language);
            existing.parsed = Arc::clone(parsed);
            existing.text = norm_text;
            existing.norm_binds = Some(norm_binds);
            existing.write_program = write_program;
            existing.tick = tick;
            existing.base_bytes = Self::base_bytes(exact_sql, existing.norm_binds.as_ref());
            self.store_entry(false, exact_sql, existing);
            return;
        }
        let base_bytes = Self::base_bytes(exact_sql, Some(&norm_binds));
        let entry = TextCacheEntry {
            language,
            parsed: Arc::clone(parsed),
            text: norm_text,
            norm_binds: Some(norm_binds),
            write_program,
            usage: None,
            simple_plan: None,
            query_program: None,
            tick,
            base_bytes,
        };
        self.store_entry(false, exact_sql, entry);
    }

    pub(super) fn insert(
        &mut self,
        sql: &str,
        language: ParseLanguage,
        text: Arc<str>,
        parsed: &Arc<ParsedStatement>,
        write_program: Arc<WriteProgramSlot>,
    ) {
        let estimated = Self::estimate(sql);
        if estimated > Self::MAX_BYTES {
            return; // oversized keys are never cached
        }
        self.compilations += 1;
        self.tick += 1;
        let tick = self.tick;
        if let Some(mut existing) = self.take_entry(false, sql) {
            existing.switch_language(language);
            existing.parsed = Arc::clone(parsed);
            existing.text = text;
            existing.norm_binds = None;
            existing.write_program = write_program;
            existing.tick = tick;
            existing.base_bytes = Self::base_bytes(sql, None);
            self.store_entry(false, sql, existing);
            return;
        }
        let entry = TextCacheEntry {
            language,
            parsed: Arc::clone(parsed),
            text,
            norm_binds: None,
            write_program,
            usage: None,
            simple_plan: None,
            query_program: None,
            tick,
            base_bytes: Self::base_bytes(sql, None),
        };
        self.store_entry(false, sql, entry);
    }

    pub(super) fn usage(
        &mut self,
        sql: &str,
        query: &sqlparser::ast::Query,
        config: &LanguageState,
    ) -> Arc<QueryColumnUsage> {
        let language = parse_language(config);
        if let Some(entry) = self.entries.get(sql).or_else(|| self.norm_entries.get(sql))
            && entry.language == language
            && let Some(usage) = &entry.usage
        {
            let usage = Arc::clone(usage);
            self.touch(sql);
            return usage;
        }
        let usage = Arc::new(analyze_query_column_usage(query, config.dialect));
        self.compilations += 1;
        if self.entries.contains_key(sql) || self.norm_entries.contains_key(sql) {
            let norm = self.is_norm(sql);
            if let Some(mut entry) = self.take_entry(norm, sql) {
                entry.usage = Some(Arc::clone(&usage));
                self.store_entry(norm, sql, entry);
            }
        }
        usage
    }

    pub(super) fn simple_plan(
        &mut self,
        sql: &str,
        config: &LanguageState,
        pinned: &crate::catalog::CatalogState,
        compile: impl FnOnce() -> Option<DirectPlan>,
    ) -> Option<Arc<DirectPlan>> {
        let generation = pinned.generation();
        let bind = crate::prepared::ContextFingerprint::from_config(config).to_bind_key();
        let cached = self
            .entries
            .get(sql)
            .or_else(|| self.norm_entries.get(sql))
            .and_then(|entry| entry.simple_plan.clone());
        if let Some((plan_generation, plan_bind, plan)) = cached {
            if plan_generation == generation && plan_bind.same_context(&bind) {
                self.touch(sql);
                return plan;
            }
            self.invalidations += 1;
            if self.entries.contains_key(sql) || self.norm_entries.contains_key(sql) {
                let norm = self.is_norm(sql);
                if let Some(mut entry) = self.take_entry(norm, sql) {
                    entry.simple_plan = None;
                    self.store_entry(norm, sql, entry);
                }
            }
        }
        // Compile strictly against the caller's pinned catalog cut so the
        // cached generation label always matches the compiled definitions (G05.B).
        let plan = compile().map(Arc::new);
        if plan.is_some() {
            self.compilations += 1;
        }
        if self.entries.contains_key(sql) || self.norm_entries.contains_key(sql) {
            let norm = self.is_norm(sql);
            if let Some(mut entry) = self.take_entry(norm, sql) {
                entry.simple_plan = Some((generation, bind, plan.clone()));
                self.store_entry(norm, sql, entry);
            }
        }
        plan
    }

    pub(super) fn query_program_get(
        &mut self,
        sql: &str,
        generation: u64,
        bind: &trixdb_ir::BindKey,
    ) -> Option<Option<Arc<QueryProgram>>> {
        let cached = self
            .entries
            .get(sql)
            .or_else(|| self.norm_entries.get(sql))
            .and_then(|entry| entry.query_program.clone());
        if let Some((tpl_generation, tpl_bind, tpl)) = cached {
            if tpl_generation == generation && tpl_bind.same_context(bind) {
                self.touch(sql);
                return Some(tpl);
            }
            self.invalidations += 1;
            if self.entries.contains_key(sql) || self.norm_entries.contains_key(sql) {
                let norm = self.is_norm(sql);
                if let Some(mut entry) = self.take_entry(norm, sql) {
                    entry.query_program = None;
                    self.store_entry(norm, sql, entry);
                }
            }
        }
        None
    }

    pub(super) fn set_query_program(
        &mut self,
        sql: &str,
        generation: u64,
        bind: trixdb_ir::BindKey,
        tpl: Option<Arc<QueryProgram>>,
    ) {
        self.compilations += 1;
        if self.entries.contains_key(sql) || self.norm_entries.contains_key(sql) {
            let norm = self.is_norm(sql);
            if let Some(mut entry) = self.take_entry(norm, sql) {
                entry.query_program = Some((generation, bind, tpl));
                self.store_entry(norm, sql, entry);
            }
        }
    }
}

impl Session {
    pub(super) fn parse_statement_cached(
        &mut self,
        key: &str,
        sql: &str,
    ) -> Result<(Arc<ParsedStatement>, Arc<WriteProgramSlot>), DbError> {
        if self.core.instrumentation.controls.disable_cache {
            return Ok((
                Arc::new(parse_statement(sql, self.core.language.dialect)?),
                Arc::new(WriteProgramSlot::default()),
            ));
        }
        let language = parse_language(&self.core.language);
        if let Some((parsed, slot)) = self.text_cache.parsed_with_slot(key, language) {
            self.core.instrumentation
                .stats
                .count(&self.core.instrumentation.stats.parse_cache_hits, 1);
            return Ok((parsed, slot));
        }
        let parsed = Arc::new(parse_statement(sql, self.core.language.dialect)?);
        let write_program = Arc::new(WriteProgramSlot::default());
        // Account statements can carry a password; keep no copy of their text.
        if parsed.account.is_none() {
            self.text_cache.insert(
                key,
                language,
                Arc::from(sql),
                &parsed,
                Arc::clone(&write_program),
            );
        }
        Ok((parsed, write_program))
    }

    pub(super) fn query_usage_cached(
        &mut self,
        sql: &str,
        query: &sqlparser::ast::Query,
    ) -> Arc<QueryColumnUsage> {
        if self.core.instrumentation.controls.disable_cache {
            return Arc::new(analyze_query_column_usage(query, self.core.language.dialect));
        }
        self.text_cache.usage(sql, query, &self.core.language)
    }

    pub(super) fn simple_plan_cached(
        &mut self,
        sql: &str,
        query: &sqlparser::ast::Query,
        layout: &trixdb_frontend_support::bind::BindLayout,
        pinned: &crate::catalog::CatalogState,
    ) -> Option<Arc<DirectPlan>> {
        if self.core.instrumentation.controls.disable_cache
            || self.core.instrumentation.controls.generic_only
            // A direct plan reads bind values without their declared types.
            || !layout.declared.is_empty()
        {
            return None;
        }
        let instr = &self.core.instrumentation;
        // Compiled for the schema the statement is authorized on: the frame's.
        let rights = (!self.definer_frames.is_empty()).then(|| self.effective_rights());
        let config = match &rights {
            Some(rights) => rights.scoped_config(&self.core.language),
            None => std::borrow::Cow::Borrowed(&self.core.language),
        };
        let cut_rights = self.rights_context(pinned);
        let storage = &self.engine.inner.storage;
        self.text_cache
            .simple_plan(sql, &config, pinned, || {
                // Binding reads no rows; the transaction only completes the
                // binder's context.
                let probe = storage.begin().ok()?;
                let frozen = std::sync::Arc::new(trixdb_storage::FrozenReadView::capture(&probe));
                let nulls: Vec<Value> = vec![Value::Null; layout.arity];
                let ctx = ReadContext {
                    txn: &probe,
                    frozen: &frozen,
                    catalog: pinned,
                    config: config.as_ref(),
                    binds: &nulls,
                    layout,
                    partition_trace: None,
                    explain_only: false,
                    view_path: &[],
                    instr: None,
                    cancel: trixdb_core::cancel::Cancel::never(),
                    subquery_outer: None,
                    outer_used_out: None,
                    storage: None,
                    catalog_pin: None,
                    pending_stat_churn: None,
                    for_update: None,
                    cte_rows: &[],
                    rights: cut_rights,
                    slots: None,
                    virtual_relation: crate::sysrel::open_relation,
                    subquery_runner: crate::subquery_runner::build_subquery_runner,
                };
                compile_direct_plan(query, &ctx)
            })
            .inspect(|_| {
                instr.stats.count(&instr.stats.simple_plan_cache_hits, 1);
            })
    }

    pub fn prepare(&mut self, sql: &str) -> Result<crate::prepared::Prepared, DbError> {
        self.prepare_declared(sql, Vec::new())
    }

    /// Prepare with the bind types the caller will declare, given as sample
    /// parameters (their values are not read). The description then types
    /// every column computed from a bind, including a bind projected as it is,
    /// which has no type of its own.
    pub fn prepare_typed(
        &mut self,
        sql: &str,
        params: &[crate::prepared::BoundParam],
    ) -> Result<crate::prepared::Prepared, DbError> {
        self.prepare_declared(sql, declared_types(params))
    }

    fn compile_resolution_context(&self) -> trixdb_compiler_port::ResolutionContext {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.core.language.user.hash(&mut hasher);
        self.core.language.user_id.hash(&mut hasher);
        self.core.language.schema.hash(&mut hasher);
        self.core.language.dialect.hash(&mut hasher);
        self.core.read_only.hash(&mut hasher);
        self.txn_manager.txn_read_only.hash(&mut hasher);
        self.identity_is_live().hash(&mut hasher);
        trixdb_compiler_port::ResolutionContext {
            engine_id: self.engine.inner.engine_id,
            dialect: self.core.language.dialect,
            schema: self.core.language.schema.clone(),
            empty_string_as_null: self.core.language.empty_string_as_null,
            date_format: self.core.language.date_format.clone(),
            timestamp_format: self.core.language.timestamp_format.clone(),
            time_zone_minutes: self.core.language.time_zone_minutes,
            time_zone_region: self.core.language.time_zone_region.clone(),
            routine_package: self.core.language.routine_package.clone(),
            semantics_version: crate::dialect::SEMANTICS_VERSION,
            collation_version: 0,
            modes: 0,
            user: self.core.language.user.clone(),
            user_id: self.core.language.user_id,
            operator_budget_bytes: self.core.language.operator_budget_bytes,
            rights_fingerprint: hasher.finish(),
            last_insert_id: self.core.language.last_insert_id,
            row_count: self.core.language.row_count,
            autocommit: self.core.language.autocommit,
            user_variables: self.core.language.user_variables.clone(),
            system_variables: self.core.language.system_variables.clone(),
            display_params: self.core.language.display_params.clone(),
        }
    }

    /// Compile one query through the injected compiler port. Returns `None`
    /// when the compiler does not model the statement shape yet, allowing the
    /// caller to use the transitional path for non-query statements.
    fn try_prepare_with_compiler(
        &mut self,
        sql: &str,
    ) -> Result<Option<crate::prepared::Prepared>, DbError> {
        use crate::prepared::{
            BindKind, ParameterMeta, Prepared, ResultColumn, StatementKind,
        };
        let pin = self.engine.inner.catalog.pin();
        let context = self.compile_resolution_context();
        let source = trixdb_compiler_port::Source {
            text: sql,
            dialect: self.core.language.dialect,
        };
        let compiler = Arc::clone(&self.engine.inner.compiler);
        if self.restricted() {
            let input = trixdb_compiler_port::CompileInput {
                source: &source,
                catalog: &pin,
                context: &context,
                parameters: &[],
                storage: Some(&self.engine.inner.storage),
                rights: crate::rights::as_plan_rights(self.rights_context(&pin)),
            };
            match compiler.access_plan(input) {
                Ok(plan) => self.check_program_access_plan(&pin, &plan)?,
                Err(fault) => {
                    return match fault.condition {
                        DbError::Unsupported(_) => Ok(None),
                        error => Err(error),
                    };
                }
            }
        }
        let rights = crate::rights::as_plan_rights(self.rights_context(&pin));
        let input = trixdb_compiler_port::CompileInput {
            source: &source,
            catalog: &pin,
            context: &context,
            parameters: &[],
            storage: Some(&self.engine.inner.storage),
            rights,
        };
        let program = match compiler.compile(input) {
            Ok(program) => program,
            Err(fault) => {
                return match fault.condition {
                    DbError::Unsupported(_) => Ok(None),
                    error => Err(error),
                };
            }
        };
        self.core.instrumentation
            .stats
            .count(&self.core.instrumentation.stats.program_compiles, 1);
        let mut parameters: Vec<ParameterMeta> = (0..program.layout.arity)
            .map(|position| ParameterMeta {
                position,
                data_type: program
                    .parameter_types
                    .get(position)
                    .and_then(Clone::clone)
                    .or_else(|| program.layout.declared_type(position).cloned()),
                kind: BindKind::Positional,
                occurrences: 0,
            })
            .collect();
        for occurrence in &program.layout.occurrences {
            let Some(meta) = parameters.get_mut(occurrence.slot as usize) else {
                continue;
            };
            meta.occurrences += 1;
            if meta.occurrences == 1 {
                meta.kind = match &occurrence.label {
                    trixdb_frontend_support::bind::BindLabel::Numbered(position) => {
                        BindKind::Numbered {
                            position: *position,
                        }
                    }
                    trixdb_frontend_support::bind::BindLabel::Named { spelling, quoted } => {
                        BindKind::Named {
                            name: spelling.clone(),
                            quoted: *quoted,
                        }
                    }
                    trixdb_frontend_support::bind::BindLabel::Anonymous => BindKind::Positional,
                };
            }
        }
        let columns = program
            .output
            .iter()
            .cloned()
            .map(|meta| ResultColumn { meta })
            .collect::<Vec<_>>();
        let validity = program.validity.clone();
        let layout = program.layout.clone();
        Ok(Some(Prepared::new(crate::prepared::CompiledParts {
            sql: sql.to_string(),
            parsed: None,
            program: Some(program),
            layout,
            simple_plan: None,
            column_usage: None,
            query_program: None,
            engine: Arc::clone(&self.engine.inner),
            validity,
            description: crate::prepared::Description {
                parameters,
                columns,
                kind: StatementKind::Query,
            },
        })))
    }

    pub(super) fn prepare_declared(
        &mut self,
        sql: &str,
        declared: Vec<Option<trixdb_core::DataType>>,
    ) -> Result<crate::prepared::Prepared, DbError> {
        self.begin_call();
        use crate::prepared::{
            ContextFingerprint, ParameterMeta, Prepared, ResultColumn, StatementKind,
        };

        if matches!(
            self.core.language.frontend().procedural_entry(sql),
            Some(ProceduralEntry::Block { callee: None, .. })
        ) {
            return Err(DbError::Unsupported(
                "PL/SQL blocks are direct-only and cannot be prepared; execute them as text".into(),
            ));
        }
        let statements = self.core.language.frontend().split_statements(sql)?;
        if statements.len() != 1 {
            return Err(DbError::Syntax(format!(
                "expected one SQL statement, got {}",
                statements.len()
            )));
        }
        if !declared.iter().any(Option::is_some)
            && let Some(prepared) = self.try_prepare_with_compiler(&statements[0])?
        {
            return Ok(prepared);
        }
        let (mut parsed, _) = self.parse_statement_cached(&statements[0], &statements[0])?;
        let typed = declared.iter().any(Option::is_some);
        if typed {
            if declared.len() != parsed.bind_layout.arity {
                return Err(DbError::TypeMismatch(format!(
                    "statement has {} parameters, but {} types were declared",
                    parsed.bind_layout.arity,
                    declared.len()
                )));
            }
            let mut declaring = parsed.as_ref().clone();
            declaring.bind_layout.declared = declared;
            parsed = Arc::new(declaring);
        }
        let mut parameters: Vec<ParameterMeta> = (0..parsed.bind_layout.arity)
            .map(|position| ParameterMeta {
                position,
                data_type: None,
                kind: crate::prepared::BindKind::Positional,
                occurrences: 0,
            })
            .collect();
        for occurrence in &parsed.bind_layout.occurrences {
            let Some(meta) = parameters.get_mut(occurrence.slot as usize) else {
                continue;
            };
            meta.occurrences += 1;
            if meta.occurrences == 1 {
                meta.kind = match &occurrence.label {
                    trixdb_frontend_support::bind::BindLabel::Numbered(position) => {
                        crate::prepared::BindKind::Numbered {
                            position: *position,
                        }
                    }
                    trixdb_frontend_support::bind::BindLabel::Named { spelling, quoted } => {
                        crate::prepared::BindKind::Named {
                            name: spelling.clone(),
                            quoted: *quoted,
                        }
                    }
                    trixdb_frontend_support::bind::BindLabel::Anonymous => {
                        crate::prepared::BindKind::Positional
                    }
                };
            }
        }
        let pin = self.engine.inner.catalog.pin();
        // Describing a statement reveals objects and columns, so it needs the
        // privileges running it does, and is checked before anything is
        // planned: a refusal must not depend on what the objects look like.
        // Statements that cannot be prepared are refused as such below.
        let describable = match parsed.extension.as_deref() {
            Some(extension) => matches!(extension, crate::parser::StatementExtension::InsertAll),
            None => matches!(
                parsed.statement,
                Statement::Query(_)
                    | Statement::Insert(_)
                    | Statement::Update(_)
                    | Statement::Delete(_)
                    | Statement::Merge(_)
            ),
        };
        if describable {
            self.check_privileges(&pin, &parsed)?;
        }
        let mut prepared_usage: Option<Arc<QueryColumnUsage>> = None;
        let mut prepared_simple: Option<Arc<DirectPlan>> = None;
        let mut prepared_program: Option<Arc<QueryProgram>> = None;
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
                // Result metadata comes from the compiled program's typed
                // output, against a throwaway snapshot: nothing is written
                // and no partition is created. Only a query with no program
                // is described from operators, which are never pulled.
                let mut probe = self.engine.inner.storage.begin()?;
                let nulls: Vec<Value> = vec![Value::Null; parsed.bind_layout.arity];
                let probe_frozen =
                    std::sync::Arc::new(trixdb_storage::FrozenReadView::capture(&probe));
                let ctx = ReadContext {
                    txn: &mut probe,
                    frozen: &probe_frozen,
                    catalog: &pin,
                    config: &self.core.language,
                    binds: &nulls,
                    layout: &parsed.bind_layout,
                    partition_trace: None,
                    explain_only: false,
                    view_path: &[],
                    instr: None,
                    // Describe probes never pull a row; cancellation is
                    // irrelevant and the token is inert.
                    cancel: trixdb_core::cancel::Cancel::never(),
                    subquery_outer: None,
                    outer_used_out: None,
                    storage: Some(self.engine.inner.storage.clone()),
                    catalog_pin: Some(Arc::clone(&pin)),
                    pending_stat_churn: None,
                    for_update: None,
                    cte_rows: &[],
                    // The probe plans with what running the statement would.
                    rights: self.rights_context(&pin),
                    slots: None,
                    virtual_relation: crate::sysrel::open_relation,
                    subquery_runner: crate::subquery_runner::build_subquery_runner,
                };
                let usage = Arc::new(analyze_query_column_usage(query, self.core.language.dialect));
                // Also kept beside a direct path, for the values it declines.
                let program = {
                    let _span = trixdb_core::stage::enter(trixdb_core::stage::Stage::Lowering);
                    QueryProgram::compile_body(query, &ctx, &usage)?.map(Arc::new)
                };
                // The probe context carries no instrumentation.
                let stats = &self.core.instrumentation.stats;
                let counter = if program.is_some() {
                    &stats.program_compiles
                } else {
                    &stats.program_uncacheable
                };
                stats.count(counter, 1);
                // Lowering here keeps the physical plan the first execution
                // opens.
                let schema = match &program {
                    Some(program) => program.describe(&ctx)?,
                    None => {
                        let planned = plan_query(query, &ctx)?;
                        match &planned.deferred {
                            Some(deferred) => deferred.schema.clone(),
                            None => planned.exec.schema().to_vec(),
                        }
                    }
                };
                prepared_usage = Some(usage);
                prepared_simple = program
                    .as_ref()
                    .and_then(|program| program.direct_select())
                    // A direct plan reads bind values without their declared types.
                    .filter(|_| !typed)
                    .map(Arc::new);
                prepared_program = program;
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
            Statement::Merge(merge) => {
                let kind = if merge.output.is_some() {
                    StatementKind::MutationReturning
                } else {
                    StatementKind::Mutation
                };
                (kind, Vec::new())
            }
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
        if let Some(plan) = &prepared_simple {
            let inferred_types = plan.bind_data_types(parameters.len());
            for (meta, data_type) in parameters.iter_mut().zip(inferred_types) {
                if meta.data_type.is_none() {
                    meta.data_type = data_type;
                }
            }
        }
        super::bind_types::infer(&parsed, &self.core.language, &pin, &mut parameters);
        for meta in &mut parameters {
            if meta.data_type.is_none() {
                meta.data_type = parsed.bind_layout.declared_type(meta.position).cloned();
            }
        }
        let fingerprint = ContextFingerprint::from_config(&self.core.language);
        let bind_types = parameters
            .iter()
            .map(|parameter| parameter.data_type.clone())
            .collect::<Vec<_>>();
        let objects = collect_object_versions(&parsed.statement, &self.core.language, &pin);
        let validity = Validity {
            engine_id: self.engine.inner.engine_id,
            bind: fingerprint.to_bind_key_with_types(bind_types),
            catalog_generation: pin.generation(),
            objects: Arc::from(objects),
        };
        let (simple_plan, column_usage, query_program) =
            (prepared_simple, prepared_usage, prepared_program);
        Ok(Prepared::new(crate::prepared::CompiledParts {
            sql: statements[0].clone(),
            layout: parsed.bind_layout.clone(),
            parsed: Some(parsed),
            program: None,
            simple_plan,
            column_usage,
            query_program,
            engine: Arc::clone(&self.engine.inner),
            validity,
            description: crate::prepared::Description {
                parameters,
                columns,
                kind,
            },
        }))
    }

    /// Execute a prepared handle with explicit bind metadata. Typed NULL
    /// domains and declared bind types are validated against the compiler's
    /// parameter description, and each value must be exactly representable in
    /// its declared type, before the ordinary prepared path runs.
    pub fn execute_prepared_bound(
        &mut self,
        stmt: &crate::prepared::Prepared,
        params: &[crate::prepared::BoundParam],
    ) -> Result<crate::prepared::Execution, DbError> {
        let values = admit_bound_params(stmt.describe(), params)?;
        let projects = matches!(
            stmt.describe().kind,
            crate::prepared::StatementKind::Query
                | crate::prepared::StatementKind::MutationReturning
        );
        let declared = declared_types(params);
        // The compiled form must have been bound under exactly the caller's
        // declared bind types: an open projected bind otherwise reports its
        // placeholder type instead of the declared result type.
        let compiled_declared = &stmt.inner.layout.declared;
        let declaration_changed = declared.iter().any(Option::is_some)
            && (declared.len() != compiled_declared.len()
                || declared
                    .iter()
                    .zip(compiled_declared)
                    .any(|(declared, compiled)| declared != compiled));
        if projects && declaration_changed {
            self.execute_prepared_as(stmt, &values, declared)
        } else {
            self.execute_prepared(stmt, &values)
        }
    }

    /// Execute a prepared row query after row-only preflight, returning its
    /// cursor directly. A mutation or command handle is refused before any
    /// execution side effect.
    pub fn query_prepared_bound(
        &mut self,
        stmt: &crate::prepared::Prepared,
        params: &[crate::prepared::BoundParam],
    ) -> Result<crate::prepared::QueryCursor, DbError> {
        if !matches!(stmt.describe().kind, crate::prepared::StatementKind::Query) {
            return Err(DbError::Unsupported(format!(
                "query() requires a row-producing query; {:?} statements must use execute()",
                stmt.describe().kind
            )));
        }
        let execution = self.execute_prepared_bound(stmt, params)?;
        match execution.outcome {
            crate::prepared::Outcome::Rows(cursor) => Ok(cursor),
            _ => Err(DbError::Internal(
                "query preflight expected a row-producing outcome".into(),
            )),
        }
    }

    /// Execute a [`crate::prepared::StatementRef`] with explicit bind metadata.
    /// Prepared handles retain full typed validation; raw SQL with typed
    /// metadata is validated through a prepared descriptor when the statement
    /// is preparable.
    pub fn execute_statement_ref(
        &mut self,
        statement: crate::prepared::StatementRef<'_>,
        params: &[crate::prepared::BoundParam],
    ) -> Result<crate::prepared::Execution, DbError> {
        match statement {
            crate::prepared::StatementRef::Prepared(stmt) => {
                self.execute_prepared_bound(stmt, params)
            }
            crate::prepared::StatementRef::Sql(sql) => {
                if params
                    .iter()
                    .any(|param| param.null_domain.is_some() || param.data_type.is_some())
                {
                    match self.prepare(sql) {
                        Ok(prepared) => return self.execute_prepared_bound(&prepared, params),
                        // Direct-only statements have no descriptor; their
                        // declared types still apply to the values.
                        Err(DbError::Unsupported(_)) => {}
                        Err(error) => return Err(error),
                    }
                }
                let values = params
                    .iter()
                    .map(declared_value)
                    .collect::<Result<Vec<_>, _>>()?;
                self.execute(sql, &values)
            }
        }
    }

    /// Execute a [`crate::prepared::StatementRef`] as a row-only query with
    /// preflight classification and explicit bind metadata validation.
    pub fn query_statement_ref(
        &mut self,
        statement: crate::prepared::StatementRef<'_>,
        params: &[crate::prepared::BoundParam],
    ) -> Result<crate::prepared::QueryCursor, DbError> {
        match statement {
            crate::prepared::StatementRef::Prepared(stmt) => {
                self.query_prepared_bound(stmt, params)
            }
            crate::prepared::StatementRef::Sql(sql) => {
                if params
                    .iter()
                    .any(|param| param.null_domain.is_some() || param.data_type.is_some())
                {
                    let prepared = self.prepare(sql)?;
                    return self.query_prepared_bound(&prepared, params);
                }
                let values: Vec<Value> = params.iter().map(|param| param.value.clone()).collect();
                self.query(sql, &values)
            }
        }
    }

    /// Execute one mutation shape over a streaming input iterator (G19.D).
    ///
    /// [`crate::prepared::BatchMode::Atomic`] buffers the entire input, up to
    /// its byte ceiling, and runs one atomic statement scope - it never
    /// silently splits into chunks.
    /// [`crate::prepared::BatchMode::ChunkCommit`] executes and commits each
    /// chunk of at most `max_rows` rows, requires no pre-existing active
    /// transaction, stops at the first failing row (earlier chunks remain
    /// committed), and reports the global row index and the committed row
    /// count in [`crate::prepared::BatchFailure`].
    pub fn execute_many_stream<I>(
        &mut self,
        stmt: &crate::prepared::Prepared,
        rows: I,
        mode: crate::prepared::BatchMode,
    ) -> Result<crate::prepared::MutationResult, crate::prepared::BatchFailure>
    where
        I: IntoIterator<Item = Result<Vec<Value>, DbError>>,
    {
        use crate::prepared::{BatchFailure, BatchMode, MutationResult, StatementKind};
        match mode {
            BatchMode::Atomic { max_bytes } => {
                let mut all = Vec::new();
                let mut buffered = 0usize;
                for (index, item) in rows.into_iter().enumerate() {
                    let row = item.map_err(|error| BatchFailure::new(index, error))?;
                    let cost = row
                        .iter()
                        .map(crate::prepared::value_cost)
                        .fold(std::mem::size_of::<Vec<Value>>(), usize::saturating_add);
                    buffered = buffered.saturating_add(cost);
                    if buffered > max_bytes {
                        return Err(BatchFailure::new(
                            index,
                            DbError::ResourceExceeded(format!(
                                "atomic batch input exceeds its {max_bytes} byte ceiling"
                            )),
                        ));
                    }
                    all.push(row);
                }
                self.execute_many(stmt, &all)
            }
            BatchMode::ChunkCommit { max_rows } => {
                let mut iter = rows.into_iter().peekable();
                if iter.peek().is_none() {
                    return self.execute_many(stmt, &[]);
                }
                if self.in_transaction() || !self.txn_manager.txn_scope.is_idle() {
                    return Err(BatchFailure::new(
                        0,
                        DbError::Unsupported(
                            "chunk-commit batch requires no active transaction; commit or roll back first".into(),
                        ),
                    ));
                }
                if !matches!(stmt.describe().kind, StatementKind::Mutation) {
                    return self.execute_many(stmt, &[]);
                }
                let mut next_index = 0usize;
                let mut affected_total = 0u64;
                let mut counts_total: Option<(u64, u64)> = None;
                let mut first_generated: Option<u64> = None;
                loop {
                    // Every row before this chunk is committed.
                    let chunk_start = next_index;
                    let failed = |row, error| BatchFailure {
                        row,
                        error,
                        committed_rows: chunk_start,
                    };
                    // Grows with the input: `max_rows` may be far larger.
                    let mut chunk: Vec<Vec<Value>> = Vec::new();
                    while chunk.len() < max_rows.get() {
                        match iter.next() {
                            Some(Ok(row)) => {
                                chunk.push(row);
                                next_index += 1;
                            }
                            Some(Err(error)) => return Err(failed(next_index, error)),
                            None => break,
                        }
                    }
                    if chunk.is_empty() {
                        break;
                    }
                    let result = match self.execute_many(stmt, &chunk) {
                        Ok(result) => result,
                        Err(failure) => {
                            // No transaction preceded this batch, so the
                            // scope left open by the failed chunk is ours.
                            // A rollback failure must not hide the row error.
                            let _ = self.rollback();
                            return Err(failed(failure.row + chunk_start, failure.error));
                        }
                    };
                    if (self.in_transaction() || !self.txn_manager.txn_scope.is_idle())
                        && let Err(error) = self.commit()
                    {
                        return Err(failed(next_index.saturating_sub(1), error));
                    }
                    affected_total = affected_total.saturating_add(result.affected);
                    if let Some((matched, changed)) = result.matched.zip(result.changed) {
                        let total = counts_total.get_or_insert((0, 0));
                        total.0 = total.0.saturating_add(matched);
                        total.1 = total.1.saturating_add(changed);
                    }
                    if first_generated.is_none() {
                        first_generated = result.generated_id;
                    }
                }
                Ok(MutationResult {
                    affected: affected_total,
                    matched: counts_total.map(|counts| counts.0),
                    changed: counts_total.map(|counts| counts.1),
                    generated_id: first_generated,
                    outputs: Vec::new(),
                })
            }
        }
    }
}

impl Session {
    /// Streaming typed batch input (G19.A/D): each row carries explicit bind
    /// metadata, is validated against the prepared description before any row
    /// is executed, and then follows the explicit atomic or chunk-commit mode
    /// of [`Self::execute_many_stream`]. A validation failure reports that
    /// row's global index in [`crate::prepared::BatchFailure`].
    pub fn execute_many_bound_stream<I>(
        &mut self,
        stmt: &crate::prepared::Prepared,
        rows: I,
        mode: crate::prepared::BatchMode,
    ) -> Result<crate::prepared::MutationResult, crate::prepared::BatchFailure>
    where
        I: IntoIterator<Item = Result<Vec<crate::prepared::BoundParam>, DbError>>,
    {
        let description = stmt.describe().clone();
        let mapped = rows.into_iter().map(move |item| match item {
            Err(error) => Err(error),
            Ok(row) => admit_bound_params(&description, &row),
        });
        self.execute_many_stream(stmt, mapped, mode)
    }
}

/// Validate explicit bind metadata against the compiler's parameter layout
/// and inferred column domains (G19.A). Shared by prepared and statement-ref
/// execution; positional, numbered and named slots all use one description.
pub fn validate_bound_params(
    description: &crate::prepared::Description,
    params: &[crate::prepared::BoundParam],
) -> Result<(), DbError> {
    description.validate_arity(params.len())?;
    for (index, (meta, param)) in description.parameters.iter().zip(params).enumerate() {
        if let Some(domain) = &param.null_domain {
            if !param.value.is_null() {
                return Err(DbError::TypeMismatch(format!(
                    "bind slot {index} carries a NULL domain but the value is not NULL"
                )));
            }
            if let Some(expected) = &meta.data_type
                && !trixdb_core::Domain::from_data_type(expected)?.accepts_null_from(domain)
            {
                return Err(DbError::TypeMismatch(format!(
                    "typed NULL {domain:?} is not valid for parameter {index} ({expected:?})"
                )));
            }
        }
        if matches!(param.value, Value::Float64(value) if !value.is_finite()) {
            return Err(DbError::TypeMismatch(
                "non-finite FLOAT bind values are not supported".into(),
            ));
        }
        if let Some(given_type) = &param.data_type {
            if !value_matches_declared_type(&param.value, given_type) {
                return Err(DbError::TypeMismatch(format!(
                    "bind slot {index} value {:?} does not match declared bind type {given_type:?}",
                    param.value
                )));
            }
            if let Some(expected) = &meta.data_type {
                let expected_domain = trixdb_core::Domain::from_data_type(expected)?;
                let given_domain = trixdb_core::Domain::from_data_type(given_type)?;
                // ENUM, JSON and UUID cells are written as text.
                let textual = matches!(given_type, trixdb_core::DataType::Varchar { .. })
                    && matches!(
                        expected,
                        trixdb_core::DataType::Enum { .. }
                            | trixdb_core::DataType::Json
                            | trixdb_core::DataType::Uuid
                    );
                if !textual && !expected_domain.accepts_null_from(&given_domain) {
                    return Err(DbError::TypeMismatch(format!(
                        "bind type {given_type:?} is not valid for parameter {index} ({expected:?})"
                    )));
                }
            }
        }
    }
    Ok(())
}

/// The type each parameter declares, by slot.
fn declared_types(params: &[crate::prepared::BoundParam]) -> Vec<Option<trixdb_core::DataType>> {
    params
        .iter()
        .map(|param| {
            param
                .data_type
                .clone()
                .or_else(|| param.null_domain.as_ref().map(domain_data_type))
        })
        .collect()
}

/// The wire type that carries a typed NULL of `domain`.
fn domain_data_type(domain: &trixdb_core::Domain) -> trixdb_core::DataType {
    use trixdb_core::DataType;
    use trixdb_core::domain::{Domain, IntervalSpec, ZonePolicy};
    match domain {
        Domain::Signed { .. } | Domain::Year { .. } => DataType::Int64,
        Domain::Unsigned { bits } => DataType::Unsigned { bits: *bits },
        Domain::Decimal { precision, scale } => DataType::Decimal {
            precision: *precision,
            scale: scale.and_then(|scale| scale.try_into().ok()),
        },
        Domain::BinaryFloat { .. } => DataType::Float64,
        Domain::Text { limit, .. } => DataType::Varchar { max_len: *limit },
        Domain::Binary { .. } => DataType::Bytes,
        Domain::CalendarDate => DataType::DateOnly,
        Domain::DateTime { precision, zone } => match zone {
            ZonePolicy::StoredOffset => DataType::TimestampTz {
                precision: *precision,
            },
            ZonePolicy::Instant => DataType::TimestampLtz {
                precision: *precision,
            },
            _ => DataType::Timestamp {
                precision: *precision,
            },
        },
        Domain::Time { precision } => DataType::Time {
            precision: *precision,
        },
        Domain::Enum(members) => DataType::Enum {
            members: members.clone(),
        },
        Domain::Json => DataType::Json,
        Domain::Uuid => DataType::Uuid,
        Domain::Bool => DataType::Bool,
        Domain::Interval(IntervalSpec::YearToMonth { year_precision }) => DataType::IntervalYm {
            precision: *year_precision,
        },
        Domain::Interval(IntervalSpec::DayToSecond {
            day_precision,
            frac_precision,
        }) => DataType::IntervalDs {
            day_precision: *day_precision,
            fraction_precision: *frac_precision,
        },
    }
}

/// Validate explicit binds and produce the cells execution receives.
fn admit_bound_params(
    description: &crate::prepared::Description,
    params: &[crate::prepared::BoundParam],
) -> Result<Vec<Value>, DbError> {
    validate_bound_params(description, params)?;
    params.iter().map(declared_value).collect()
}

/// The cell for one bind under its declared type. Spelling is normalized as
/// for an assignment (ENUM, UUID); a value the declared width, scale or
/// temporal precision cannot hold exactly is refused, never rounded.
fn declared_value(param: &crate::prepared::BoundParam) -> Result<Value, DbError> {
    use trixdb_core::DataType;
    let Some(data_type) = &param.data_type else {
        return Ok(param.value.clone());
    };
    if !value_matches_declared_type(&param.value, data_type) {
        return Err(DbError::TypeMismatch(format!(
            "bind value {:?} does not match declared bind type {data_type:?}",
            param.value
        )));
    }
    let value = trixdb_core::Domain::from_data_type(data_type)?
        .normalize_input("bind", param.value.clone())?;
    // Microseconds per representable step.
    let step = |precision: u8| 10_i64.pow(6 - u32::from(precision.min(6)));
    let exact = match (data_type, &value) {
        (DataType::Date, Value::Timestamp(micros)) => micros % step(0) == 0,
        (DataType::DateOnly, Value::Timestamp(micros)) => micros % 86_400_000_000 == 0,
        (
            DataType::Timestamp { precision } | DataType::TimestampLtz { precision },
            Value::Timestamp(micros),
        )
        | (
            DataType::TimestampTz { precision },
            Value::TimestampTz {
                utc_micros: micros, ..
            },
        )
        | (DataType::Time { precision }, Value::Time(micros)) => micros % step(*precision) == 0,
        (
            DataType::IntervalDs {
                fraction_precision, ..
            },
            Value::IntervalDs(micros),
        ) => micros % step(*fraction_precision) == 0,
        _ => true,
    };
    if !exact {
        return Err(DbError::TypeMismatch(format!(
            "bind value {value:?} has more precision than its declared type {data_type:?}"
        )));
    }
    Ok(value)
}

fn value_matches_declared_type(value: &Value, data_type: &trixdb_core::DataType) -> bool {
    use trixdb_core::DataType;
    matches!(
        (value, data_type),
        (Value::Null, _)
            | (Value::Bool(_), DataType::Bool)
            | (
                Value::Int64(_),
                DataType::Int64 | DataType::Unsigned { .. } | DataType::Decimal { .. }
            )
            | (
                Value::Decimal(_),
                DataType::Decimal { .. } | DataType::Unsigned { .. }
            )
            | (Value::Float64(_), DataType::Float64)
            | (
                Value::Varchar(_),
                DataType::Varchar { .. } | DataType::Json | DataType::Uuid | DataType::Enum { .. }
            )
            | (Value::Bytes(_), DataType::Bytes | DataType::Blob)
            | (
                Value::Timestamp(_),
                DataType::Date
                    | DataType::DateOnly
                    | DataType::Timestamp { .. }
                    | DataType::TimestampLtz { .. }
            )
            | (Value::TimestampTz { .. }, DataType::TimestampTz { .. })
            | (Value::Time(_), DataType::Time { .. })
            | (Value::IntervalYm(_), DataType::IntervalYm { .. })
            | (Value::IntervalDs(_), DataType::IntervalDs { .. })
    )
}

/// Record the catalog objects a prepared statement resolved (and the names it
/// failed to resolve) at compile time (G05.B). The catalog generation is kept
/// as a conservative guard; this list makes the dependencies explicit so a
/// pinned cut can be checked object-by-object, including negative resolution
/// and synonyms.
pub(super) fn collect_object_versions(
    statement: &Statement,
    config: &LanguageState,
    catalog: &crate::catalog::CatalogState,
) -> Vec<ObjectVersion> {
    let mut local_ctes = std::collections::BTreeSet::new();
    let _ = visit_statements(statement, |inner| {
        if let Statement::Query(query) = inner
            && let Some(with) = &query.with
        {
            for cte in &with.cte_tables {
                local_ctes.insert(crate::parser::normalize_ident(
                    &cte.alias.name,
                    config.dialect,
                ));
            }
        }
        ControlFlow::<()>::Continue(())
    });
    let mut relations = Vec::new();
    let _ = visit_relations(statement, |name| {
        let mut parts = Vec::new();
        for part in &name.0 {
            if let Some(ident) = part.as_ident() {
                parts.push(crate::parser::normalize_ident(ident, config.dialect));
            }
        }
        let (schema, object) = crate::dialect::resolve_schema_name(&parts, config);
        if !(name.0.len() == 1 && local_ctes.contains(&object)) {
            relations.push((schema, object));
        }
        ControlFlow::<()>::Continue(())
    });
    let mut sequences = Vec::new();
    let _ = visit_expressions(statement, |expr| {
        if let Expr::CompoundIdentifier(parts) = expr
            && let [prefix @ .., last] = parts.as_slice()
            && (last.value.eq_ignore_ascii_case("nextval")
                || last.value.eq_ignore_ascii_case("currval"))
        {
            let mut names = Vec::new();
            for part in prefix {
                names.push(crate::parser::normalize_ident(part, config.dialect));
            }
            match names.as_slice() {
                [name] => sequences.push((config.schema.clone(), name.clone())),
                [schema, name] => sequences.push((schema.clone(), name.clone())),
                _ => {}
            }
        }
        ControlFlow::<()>::Continue(())
    });
    let mut versions: Vec<ObjectVersion> = Vec::new();
    let mut record = |kind: ObjectKind,
                      schema: String,
                      name: String,
                      object_id: Option<u32>,
                      definition_version: u64| {
        if !versions.iter().any(|existing| {
            existing.kind == kind && existing.schema == schema && existing.name == name
        }) {
            versions.push(ObjectVersion {
                kind,
                schema,
                name,
                object_id,
                definition_version,
            });
        }
    };
    let generation = catalog.generation();
    for (schema, object) in relations {
        if catalog.resolve_synonym(&schema, &object).is_some() {
            // A synonym is a present definition without a numeric object id;
            // Some(0) keeps it distinct from a negative-resolution entry.
            record(
                ObjectKind::Synonym,
                schema.clone(),
                object.clone(),
                Some(0),
                generation,
            );
        }
        let (resolved_schema, resolved_name) = catalog.resolve_object_name(&schema, &object);
        if let Some(table) = catalog.table(&resolved_schema, &resolved_name) {
            record(
                ObjectKind::Table,
                resolved_schema,
                resolved_name,
                Some(table.id),
                generation,
            );
        } else if let Some(view) = catalog.view(&resolved_schema, &resolved_name) {
            record(
                ObjectKind::View,
                resolved_schema,
                resolved_name,
                Some(view.id),
                generation,
            );
        } else if let Some(sequence) = catalog.sequence(&resolved_schema, &resolved_name) {
            record(
                ObjectKind::Sequence,
                resolved_schema,
                resolved_name,
                Some(sequence.id),
                generation,
            );
        } else {
            // Negative resolution guards against a later CREATE under the name.
            record(ObjectKind::Table, schema, object, None, 0);
        }
    }
    for (schema, name) in sequences {
        let (resolved_schema, resolved_name) = catalog.resolve_object_name(&schema, &name);
        let object_id = catalog
            .sequence(&resolved_schema, &resolved_name)
            .map(|sequence| sequence.id);
        record(
            ObjectKind::Sequence,
            resolved_schema,
            resolved_name,
            object_id,
            if object_id.is_some() { generation } else { 0 },
        );
    }
    versions
}

/// Whether one recorded dependency still matches the execution's pinned cut.
pub(super) fn object_version_matches(
    object: &ObjectVersion,
    catalog: &crate::catalog::CatalogState,
) -> bool {
    match object.object_id {
        Some(id) => {
            let present = match object.kind {
                ObjectKind::Table => catalog
                    .table(&object.schema, &object.name)
                    .is_some_and(|table| table.id == id),
                ObjectKind::View => catalog
                    .view(&object.schema, &object.name)
                    .is_some_and(|view| view.id == id),
                ObjectKind::Sequence => catalog
                    .sequence(&object.schema, &object.name)
                    .is_some_and(|sequence| sequence.id == id),
                ObjectKind::Synonym => catalog.synonym(&object.schema, &object.name).is_some(),
                ObjectKind::ProgramUnit => catalog
                    .program_units()
                    .any(|unit| unit.schema == object.schema && unit.name == object.name),
            };
            present
                && (object.definition_version == 0
                    || object.definition_version == catalog.generation())
        }
        None => match object.kind {
            ObjectKind::Table => {
                // An unresolved relation name must still resolve to nothing:
                // a later table, view or sequence with that name shadows it.
                catalog.table(&object.schema, &object.name).is_none()
                    && catalog.view(&object.schema, &object.name).is_none()
                    && catalog.sequence(&object.schema, &object.name).is_none()
            }
            ObjectKind::View => catalog.view(&object.schema, &object.name).is_none(),
            ObjectKind::Sequence => catalog.sequence(&object.schema, &object.name).is_none(),
            ObjectKind::Synonym => catalog.synonym(&object.schema, &object.name).is_none(),
            ObjectKind::ProgramUnit => !catalog
                .program_units()
                .any(|unit| unit.schema == object.schema && unit.name == object.name),
        },
    }
}

/// Conservatively parameterizes literal-only single `SELECT ... WHERE` equality/range
/// predicates into positional binds (`:1` / `?`) so varying literal predicates
/// share one parsed statement, column-usage analysis, `DirectPlan`, and
/// `QueryProgram`. Returns `None` for any construct whose semantics could
/// depend on literal form (e.g. `ORDER BY 1`, arithmetic, typed literals, subqueries).
pub(super) fn try_normalize_literals(
    sql: &str,
    dialect: trixdb_core::Dialect,
    empty_string_as_null: bool,
) -> Option<(String, Vec<Value>)> {
    if sql.len() > 8192 {
        return None;
    }
    // A comment or `q'...'` literal shapes the column heading, which the
    // normalized text would lose.
    if sql.contains("/*") || sql.contains("--") || sql.to_ascii_lowercase().contains("q'") {
        return None;
    }
    let bytes = sql.as_bytes();
    let n = bytes.len();
    let mut i = 0usize;
    while i < n && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if n - i < 7
        || !bytes[i..i + 6].eq_ignore_ascii_case(b"SELECT")
        || !bytes[i + 6].is_ascii_whitespace()
    {
        return None;
    }

    let mut out = String::with_capacity(sql.len() + 8);
    let mut binds: Vec<Value> = Vec::new();
    let mut select_count: u8 = 0;
    let mut in_where = false;
    let mut expect_rhs_literal = false;
    out.push_str(&sql[..i]);

    let is_word_cont = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'#');
    let next_is_conj_or_end = |pos: usize| -> bool {
        let mut p = pos;
        while p < n && bytes[p].is_ascii_whitespace() {
            p += 1;
        }
        if p == n || bytes[p] == b')' {
            return true;
        }
        if !bytes[p].is_ascii_alphabetic() {
            return false;
        }
        let start = p;
        while p < n && is_word_cont(bytes[p]) {
            p += 1;
        }
        let word = &bytes[start..p];
        word.eq_ignore_ascii_case(b"AND") || word.eq_ignore_ascii_case(b"OR")
    };

    while i < n {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            let start = i;
            while i < n && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            out.push_str(&sql[start..i]);
            continue;
        }
        if b >= 0x80 || matches!(b, b';' | b':' | b'?' | b'$') {
            return None;
        }
        if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            return None;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            return None;
        }
        if b == b'\'' {
            let start = i;
            i += 1;
            let mut has_backslash = false;
            let mut has_escaped_quote = false;
            while i < n {
                if bytes[i] == b'\\' {
                    has_backslash = true;
                }
                if bytes[i] == b'\'' {
                    if bytes.get(i + 1) == Some(&b'\'') {
                        has_escaped_quote = true;
                        i += 2;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
            if i >= n {
                return None;
            }
            let content_end = i;
            i += 1; // consume closing '\''
            if expect_rhs_literal
                && in_where
                && !(crate::dialect::semantics_for(dialect).backslash_escapes && has_backslash)
                && next_is_conj_or_end(i)
            {
                let raw = &sql[start + 1..content_end];
                let unescaped = if has_escaped_quote {
                    raw.replace("''", "'")
                } else {
                    raw.to_string()
                };
                let val = if empty_string_as_null && unescaped.is_empty() {
                    Value::Null
                } else {
                    Value::Varchar(unescaped)
                };
                binds.push(val);
                if binds.len() > 32 {
                    return None;
                }
                if crate::dialect::semantics_for(dialect).numbered_binds {
                    use std::fmt::Write;
                    let _ = write!(&mut out, ":{}", binds.len());
                } else {
                    out.push('?');
                }
            } else {
                out.push_str(&sql[start..i]);
            }
            expect_rhs_literal = false;
            continue;
        }
        if b == b'"' || b == b'`' {
            let quote = b;
            let start = i;
            i += 1;
            while i < n && bytes[i] != quote {
                i += 1;
            }
            if i >= n {
                return None;
            }
            i += 1;
            out.push_str(&sql[start..i]);
            expect_rhs_literal = false;
            continue;
        }
        if matches!(b, b'=' | b'<' | b'>') || (b == b'!' && bytes.get(i + 1) == Some(&b'=')) {
            if b == b'=' && bytes.get(i + 1) == Some(&b'>') {
                return None;
            }
            let start = i;
            i += 1;
            if i < n && matches!(bytes[i], b'=' | b'>') && !(b == b'=' && bytes[i] == b'=') {
                i += 1;
            }
            out.push_str(&sql[start..i]);
            expect_rhs_literal = in_where;
            continue;
        }
        if b.is_ascii_digit() {
            let start = i;
            while i < n && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let integer_only =
                i == n || (!matches!(bytes[i], b'.' | b'e' | b'E') && !is_word_cont(bytes[i]));
            if expect_rhs_literal
                && in_where
                && integer_only
                && next_is_conj_or_end(i)
                && let Ok(num) = sql[start..i].parse::<i64>()
            {
                binds.push(Value::Int64(num));
                if binds.len() > 32 {
                    return None;
                }
                if crate::dialect::semantics_for(dialect).numbered_binds {
                    use std::fmt::Write;
                    let _ = write!(&mut out, ":{}", binds.len());
                } else {
                    out.push('?');
                }
            } else {
                out.push_str(&sql[start..i]);
            }
            expect_rhs_literal = false;
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < n && is_word_cont(bytes[i]) {
                i += 1;
            }
            let word = &sql[start..i];
            let upper = word.to_ascii_uppercase();
            match upper.as_str() {
                "SELECT" => {
                    select_count += 1;
                    if select_count > 1 {
                        return None;
                    }
                }
                "WHERE" => in_where = true,
                "ORDER" | "GROUP" | "LIMIT" | "OFFSET" | "FETCH" | "HAVING" | "WITH" | "UNION"
                | "INTERSECT" | "EXCEPT" | "MINUS" | "CONNECT" | "START" | "PIVOT" | "UNPIVOT"
                | "FOR" | "INTO" | "CASE" | "CAST" | "INTERVAL" | "DATE" | "TIMESTAMP" | "TIME"
                | "ROWNUM" | "ROWID" | "LEVEL" | "NEXTVAL" | "CURRVAL" | "SYSDATE"
                | "SYSTIMESTAMP" | "NOW" | "CURRENT_TIMESTAMP" | "LOCALTIMESTAMP" | "OVER"
                | "LIKE" | "ILIKE" | "ESCAPE" | "IN" | "BETWEEN" | "NOT" | "EXISTS" => return None,
                _ => {}
            }
            out.push_str(word);
            expect_rhs_literal = false;
            continue;
        }
        out.push(b as char);
        i += 1;
        expect_rhs_literal = false;
    }
    if binds.is_empty() {
        return None;
    }
    Some((out, binds))
}

/// The direct plan of a query that has no compiled program yet. `None` covers
/// both a shape without a direct path and a query that does not bind; the
/// caller's program reports the error. This parser-aware entry point stays in
/// the session engine layer, keeping direct execution itself parser-free.
fn compile_direct_plan(
    query: &sqlparser::ast::Query,
    ctx: &ReadContext<'_, '_>,
) -> Option<DirectPlan> {
    use sqlparser::ast::{SetExpr, TableFactor};
    // Only a single-table block can produce one, so other statements are not
    // bound here.
    let single_table = query.with.is_none()
        && query.locks.is_empty()
        && matches!(query.body.as_ref(), SetExpr::Select(select)
            if select.from.len() == 1
                && select.from[0].joins.is_empty()
                && matches!(select.from[0].relation, TableFactor::Table { .. }));
    if !single_table {
        return None;
    }
    let usage = analyze_query_column_usage(query, ctx.config.dialect());
    let logical = crate::frontend_compiler::bind::bind_query_template(query, ctx, &usage)
        .ok()
        .flatten()?;
    DirectPlan::select(
        &trixdb_planner::simplify::optimize_logical(logical),
        ctx.catalog.generation(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use trixdb_core::Dialect;

    #[test]
    fn text_cache_accounting_bounds_shared_backing_and_large_entries() {
        let mut cache = TextCache::new();
        let language = (Dialect::Oracle, false);
        let parsed =
            Arc::new(parse_statement("SELECT id FROM t WHERE id = :1", Dialect::Oracle).unwrap());
        let norm = "SELECT id FROM t WHERE id = :1";
        let (text, write_program) = cache.insert_norm(norm, language, &parsed);
        cache.assert_accounted();
        let binds: Arc<[Value]> = Arc::from(vec![Value::Int64(1)]);
        cache.insert_normalized_exact(
            "SELECT id FROM t WHERE id = 1",
            language,
            Arc::clone(&text),
            &parsed,
            binds,
            Arc::clone(&write_program),
        );
        cache.assert_accounted();
        let parsed_key = (BackingKind::Parsed, TextCache::arc_ptr(&parsed));
        let text_key = (BackingKind::Text, TextCache::text_ptr(&text));
        assert_eq!(cache.backing.get(&parsed_key).unwrap().refs, 2);
        assert_eq!(cache.backing.get(&text_key).unwrap().refs, 2);

        for index in 0..300 {
            let sql = format!(
                "SELECT id FROM t WHERE id = {index} /* {} */",
                "x".repeat(1024)
            );
            let binds: Arc<[Value]> = Arc::from(vec![Value::Varchar(format!(
                "value-{index}-{}",
                "y".repeat(1024)
            ))]);
            cache.insert_normalized_exact(
                &sql,
                language,
                Arc::clone(&text),
                &parsed,
                binds,
                Arc::clone(&write_program),
            );
            cache.assert_accounted();
            assert!(cache.entry_count <= TextCache::MAX_ENTRIES);
            assert!(cache.total_bytes <= TextCache::MAX_BYTES);
        }
        // Evicting cache entries never invalidates a live parsed handle.
        assert!(parsed.original_sql.starts_with("SELECT id FROM t"));

        let mut fresh = TextCache::new();
        let oversized: Arc<[Value]> =
            Arc::from(vec![Value::Varchar("z".repeat(TextCache::MAX_BYTES))]);
        fresh.insert_normalized_exact(
            "SELECT id FROM t WHERE id = 1",
            language,
            Arc::from("SELECT id FROM t WHERE id = :1"),
            &parsed,
            oversized,
            Arc::new(WriteProgramSlot::default()),
        );
        fresh.assert_accounted();
        assert_eq!(
            fresh.entry_count, 0,
            "an entry larger than the byte cap is not retained"
        );
    }

    #[test]
    fn session_cache_accounting_survives_invalidation_eviction_and_reset() {
        let engine = crate::Engine::in_memory().unwrap();
        let mut session = engine.session(crate::SessionConfig::oracle());
        session
            .execute("CREATE TABLE items (id NUMBER PRIMARY KEY, v NUMBER)", &[])
            .unwrap();
        session
            .execute("INSERT INTO items VALUES (1, 10)", &[])
            .unwrap();
        let sql = "SELECT v FROM items WHERE id = 1";
        for round in 0..12 {
            session.execute(sql, &[]).unwrap();
            session.text_cache.assert_accounted();
            session
                .execute(
                    &format!("CREATE TABLE other_{round} (id NUMBER PRIMARY KEY)"),
                    &[],
                )
                .unwrap();
            session.text_cache.assert_accounted();
        }
        session.reset().unwrap();
        session.text_cache.assert_accounted();
        assert_eq!(session.text_cache.entry_count, 0);
        assert_eq!(session.text_cache.total_bytes, 0);
    }
}
