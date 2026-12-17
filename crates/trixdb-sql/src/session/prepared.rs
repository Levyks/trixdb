//! Statement preparation and LRU text/plan cache.

use std::collections::HashMap;
use std::ops::ControlFlow;
use std::sync::Arc;

use sqlparser::ast::{Expr, Statement, visit_expressions, visit_relations, visit_statements};
use trixdb_core::{DbError, Value};
use trixdb_ir::{ObjectKind, ObjectVersion};

use crate::config::LanguageState;
use crate::frontend_compiler::direct::DirectPlan;
use crate::frontend_compiler::{
    QueryColumnUsage, QueryProgram, ReadContext, analyze_query_column_usage,
};
use crate::mutation_program::WriteProgramSlot;
use crate::parser::ParsedStatement;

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
pub(super) enum BackingKind {
    Parsed,
    Text,
    Usage,
    Plan,
    Program,
}

pub(super) struct BackingCharge {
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
                // ENUM, JSON and UUID accept text parameters.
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
pub(super) fn declared_types(params: &[crate::prepared::BoundParam]) -> Vec<Option<trixdb_core::DataType>> {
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
pub(super) fn domain_data_type(domain: &trixdb_core::Domain) -> trixdb_core::DataType {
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
pub(super) fn admit_bound_params(
    description: &crate::prepared::Description,
    params: &[crate::prepared::BoundParam],
) -> Result<Vec<Value>, DbError> {
    validate_bound_params(description, params)?;
    params.iter().map(declared_value).collect()
}

/// The cell for one bind under its declared type. Spelling is normalized as
/// for an assignment (ENUM, UUID); a value the declared width, scale or
/// temporal precision cannot hold exactly is refused, never rounded.
pub(super) fn declared_value(param: &crate::prepared::BoundParam) -> Result<Value, DbError> {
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

pub(super) fn value_matches_declared_type(value: &Value, data_type: &trixdb_core::DataType) -> bool {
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
            | (Value::Uuid(_), DataType::Uuid)
            | (Value::Bytes(_), DataType::Bytes | DataType::Blob | DataType::Uuid)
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
pub(super) fn compile_direct_plan(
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
    use crate::EngineExt as _;
    use crate::session::SessionExt as _;
    use crate::parser::parse_statement;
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
            session.frontend.text_cache.assert_accounted();
            session
                .execute(
                    &format!("CREATE TABLE other_{round} (id NUMBER PRIMARY KEY)"),
                    &[],
                )
                .unwrap();
            session.frontend.text_cache.assert_accounted();
        }
        session.reset().unwrap();
        session.frontend.text_cache.assert_accounted();
        assert_eq!(session.frontend.text_cache.entry_count, 0);
        assert_eq!(session.frontend.text_cache.total_bytes, 0);
    }
}
