//! Per-session planner/executor controls and execution counters used by the
//! differential correctness suite.
//!
//! Controls are diagnostics, not configuration: production sessions keep the
//! default (everything enabled) and each switch exists to force an alternative
//! execution path whose results must be identical. They are stored per
//! session, never in global state, so concurrent tests cannot interfere. The
//! public setters are gated behind the `test-support` feature; the plumbing
//! itself is always compiled so production and test behavior share one
//! evaluator.

use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

/// Execution-path switches. Every field defaults to `false` (stock engine).
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlanControls {
    /// Bypass the cached simple-SELECT fast path and always use the generic
    /// planner/executor pipeline.
    pub generic_only: bool,
    /// Decode every column of scanned rows instead of projection-aware
    /// partial decoding. Also disables covering-index row reconstruction,
    /// which is the extreme end of column elimination.
    pub full_decode: bool,
    /// Disable point and secondary-index access paths in scan candidate
    /// discovery, forcing base table scans. Never affects constraint
    /// enforcement, which is not an optimization.
    pub force_base_scan: bool,
    /// Disable the indexed nested-loop join lookup rewrite.
    pub disable_join_lookup: bool,
    /// Bypass the per-session parse, column-usage and simple-plan caches.
    pub disable_cache: bool,
    /// Disable interval-partition pruning so scans visit every partition.
    pub disable_pruning: bool,
    /// Force the ordered merge join whenever the shape is eligible (J3
    /// test control). A forced but ineligible join reports the rejection
    /// reason as an error instead of silently falling back, so tests pin
    /// exactly when the merge engages. Cost-based selection does not exist
    /// yet — production plans never choose merge without statistics.
    pub force_merge_join: bool,
    /// Decode omitted projection slots as an impossible sentinel payload
    /// instead of NULL placeholders. Any read of an omitted slot then leaks a
    /// distinctive value into comparisons or output rows, which the
    /// full/projected equivalence harnesses detect. Test-only instrumentation
    /// for the decode-omission contract (roadmap Q1 presence proof).
    pub poison_decode: bool,
}

/// Which access path a scan actually took. Counted per scan operation, so a
/// single statement may increment several counters (one per table scan).
#[derive(Default, Debug)]
pub struct PlanStats {
    pub simple_selects: AtomicU64,
    pub generic_selects: AtomicU64,
    pub point_scans: AtomicU64,
    pub index_scans: AtomicU64,
    pub covering_index_scans: AtomicU64,
    pub full_scans: AtomicU64,
    pub join_lookup_scans: AtomicU64,
    pub projected_row_decodes: AtomicU64,
    pub full_row_decodes: AtomicU64,
    pub parse_cache_hits: AtomicU64,
    pub simple_plan_cache_hits: AtomicU64,
    pub partitions_pruned: AtomicU64,
    /// Storage scan_visit invocations across all scan refills of this
    /// session's operators — the deterministic per-probe cost proof (E8).
    pub scan_visit_calls: AtomicU64,
    /// Base rows copied into the pull scan's read-ahead buffer.
    pub scan_buffered_rows: AtomicU64,
    /// Entries visited in storage ranges during an explicitly instrumented scan.
    pub scan_entries_examined: AtomicU64,
    /// Joins where gathered statistics preferred hashing over probing.
    pub cost_hash_joins: AtomicU64,
    /// Joins by probes that went on as hash joins once probing had cost as
    /// much as hashing would.
    pub adaptive_hash_joins: AtomicU64,
    /// Scans of whole tables that read the rows a semi-join asked for instead.
    pub narrowed_scans: AtomicU64,
    /// Compiled immutable programs executed for prepared/text direct reads.
    pub program_executions: AtomicU64,
    /// Prepared-handle validity checks rejected against the pinned cut.
    pub program_validation_failures: AtomicU64,
    /// Direct-access shapes that fell back to the generic planner because no
    /// compiled program was available.
    pub program_fallbacks: AtomicU64,
    /// Query programs compiled for reuse.
    pub program_compiles: AtomicU64,
    /// Compilations that found the statement cannot be reused.
    pub program_uncacheable: AtomicU64,
    /// Executions opened from a compiled query program.
    pub program_opens: AtomicU64,
    /// Captured subquery bodies compiled into a program.
    pub subquery_compiles: AtomicU64,
    /// Subquery opens that bind and plan from syntax instead of a program.
    pub subquery_fallback_plans: AtomicU64,
    /// Physical plans compiled: access, join and order decisions made.
    pub plan_lowerings: AtomicU64,
}

impl PlanStats {
    pub fn count(&self, counter: &AtomicU64, n: u64) {
        counter.fetch_add(n, Ordering::Relaxed);
    }

    /// Consistent-enough point-in-time copy for test assertions. Counters are
    /// per session and sessions are not shared across threads while executing,
    /// so relaxed atomics observe a stable state between statements.
    pub fn snapshot(&self) -> PlanStatsSnapshot {
        macro_rules! read {
            ($($field:ident),*) => {
                PlanStatsSnapshot { $($field: self.$field.load(Ordering::Relaxed)),* }
            };
        }
        read!(
            simple_selects,
            generic_selects,
            point_scans,
            index_scans,
            covering_index_scans,
            full_scans,
            join_lookup_scans,
            projected_row_decodes,
            full_row_decodes,
            parse_cache_hits,
            simple_plan_cache_hits,
            partitions_pruned,
            scan_visit_calls,
            scan_buffered_rows,
            scan_entries_examined,
            cost_hash_joins,
            adaptive_hash_joins,
            narrowed_scans,
            program_executions,
            program_validation_failures,
            program_fallbacks,
            program_compiles,
            program_uncacheable,
            program_opens,
            subquery_compiles,
            subquery_fallback_plans,
            plan_lowerings
        )
    }

    pub fn reset(&self) {
        for counter in [
            &self.simple_selects,
            &self.generic_selects,
            &self.point_scans,
            &self.index_scans,
            &self.covering_index_scans,
            &self.full_scans,
            &self.join_lookup_scans,
            &self.projected_row_decodes,
            &self.full_row_decodes,
            &self.parse_cache_hits,
            &self.simple_plan_cache_hits,
            &self.partitions_pruned,
            &self.scan_visit_calls,
            &self.scan_buffered_rows,
            &self.scan_entries_examined,
            &self.cost_hash_joins,
            &self.adaptive_hash_joins,
            &self.narrowed_scans,
            &self.program_executions,
            &self.program_validation_failures,
            &self.program_fallbacks,
            &self.program_compiles,
            &self.program_uncacheable,
            &self.program_opens,
            &self.subquery_compiles,
            &self.subquery_fallback_plans,
            &self.plan_lowerings,
        ] {
            counter.store(0, Ordering::Relaxed);
        }
    }
}

/// Plain data copy of [`PlanStats`] for assertions.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlanStatsSnapshot {
    pub simple_selects: u64,
    pub generic_selects: u64,
    pub point_scans: u64,
    pub index_scans: u64,
    pub covering_index_scans: u64,
    pub full_scans: u64,
    pub join_lookup_scans: u64,
    pub projected_row_decodes: u64,
    pub full_row_decodes: u64,
    pub parse_cache_hits: u64,
    pub simple_plan_cache_hits: u64,
    pub partitions_pruned: u64,
    pub scan_visit_calls: u64,
    pub scan_buffered_rows: u64,
    pub scan_entries_examined: u64,
    pub cost_hash_joins: u64,
    pub adaptive_hash_joins: u64,
    pub narrowed_scans: u64,
    pub program_executions: u64,
    pub program_validation_failures: u64,
    pub program_fallbacks: u64,
    pub program_compiles: u64,
    pub program_uncacheable: u64,
    pub program_opens: u64,
    pub subquery_compiles: u64,
    pub subquery_fallback_plans: u64,
    pub plan_lowerings: u64,
}

/// Session-owned instrumentation bundle threaded through planning and scan
/// execution. Internal: public sessions interact only through the feature-gated
/// accessors on `Session`.
#[doc(hidden)]
#[derive(Default)]
pub struct PlanInstrumentation {
    pub controls: PlanControls,
    pub stats: std::sync::Arc<PlanStats>,
    /// Enabled for EXPLAIN ANALYZE only. Range scans accumulate locally and
    /// publish once per storage visit.
    pub measure_scan_entries: bool,
}

impl PlanInstrumentation {
    pub fn new() -> Self {
        Self::default()
    }

    /// The same counters under other controls, for one statement.
    pub fn with_controls(&self, controls: PlanControls) -> Self {
        Self {
            controls,
            stats: std::sync::Arc::clone(&self.stats),
            measure_scan_entries: self.measure_scan_entries,
        }
    }

    pub fn examined(&self, entries: u64) {
        if self.measure_scan_entries {
            self.stats.count(&self.stats.scan_entries_examined, entries);
        }
    }
}
