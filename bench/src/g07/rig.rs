//! Measurement rig shared by every layer and grid workload.
//!
//! One run = N worker threads, each owning a [`Worker`]. Warmup operations
//! run first and are excluded; allocator scope, commit-metric deltas and
//! per-session counters start after all workers finished warmup. Timed
//! operations are bracketed by two clock reads each (the cost of that pair is
//! recorded in the manifest as `timer_overhead_ns`).

use std::collections::BTreeMap;
use std::sync::{Arc, Barrier, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use trixdb_core::Value;
use trixdb_sql::PlanStatsSnapshot;

use crate::alloc::{self, AllocReport, Role};
use crate::data::fold_row;
use crate::hist::Histogram;
use crate::report::*;

#[derive(Debug, Clone, Default)]
pub struct OpOut {
    pub rows: u64,
    /// Commutative contribution to the result checksum. A row fold is applied
    /// after the timed bracket, from [`Self::pending_fold`].
    pub sink: u64,
    pub ttfr_ns: Option<u64>,
    /// Owned row values whose checksum is folded after the operation's clock stops.
    pub pending_fold: Vec<Vec<Value>>,
}

impl OpOut {
    pub fn count(rows: u64, sink: u64) -> Self {
        Self {
            rows,
            sink,
            ttfr_ns: None,
            pending_fold: Vec::new(),
        }
    }
}

/// One role's timed operations inside a mixed run.
pub struct RoleAccum {
    pub role: String,
    pub primary: bool,
    pub ops: u64,
    pub rows: u64,
    pub sink: u64,
    pub latencies: Vec<u64>,
}

#[derive(Default)]
pub struct WorkerExtra {
    pub plan: Option<PlanDelta>,
    pub stmt: Option<StmtSections>,
    pub profile: Option<Vec<PhaseTotal>>,
}

pub trait Worker: Send {
    /// Series name for latency and checksum. Workers that share a name are pooled.
    fn series(&self) -> &'static str {
        "op"
    }
    /// True for workers that are protocol clients (TNS), so their allocations
    /// are attributed to `client:*` rather than `worker:*` (G07.B).
    fn is_client(&self) -> bool {
        false
    }
    fn op(&mut self, i: usize) -> Result<OpOut>;
    /// Runs before each operation, outside its timed bracket (barriers, pauses).
    fn before(&mut self, _i: usize) {}
    /// Called on the worker thread before warmup: create the resources the layer hoists out of the operation.
    fn setup(&mut self) {}
    /// Called on the worker thread after warmup, immediately before timing: reset counters.
    fn begin(&mut self) {}
    /// Called on the worker thread after the last timed operation.
    fn finish(&mut self) -> WorkerExtra {
        WorkerExtra::default()
    }
}

pub struct RunSpec {
    pub warmup: usize,
    pub ops: usize,
    /// Total paced offered rate across all workers; `None` = closed loop.
    pub pace_ops_per_s: Option<f64>,
    /// Operations that may fail without invalidating the run (contention).
    pub tolerate_errors: bool,
}

pub struct RunResult {
    pub latencies: Vec<u64>,
    pub ttfr: Vec<u64>,
    pub queue_wait: Vec<u64>,
    pub rows: u64,
    pub sink: u64,
    pub errors: u64,
    pub first_error: Option<String>,
    pub elapsed_ns: u64,
    pub extras: Vec<WorkerExtra>,
    pub alloc: Option<AllocReport>,
    pub commit: CommitDelta,
    /// `stage-profile` totals of the timed region; empty when the feature is off.
    pub stages: Vec<PhaseTotal>,
    pub events: BTreeMap<String, u64>,
    pub offered: Option<f64>,
    pub threads: usize,
    pub ops: u64,
    /// Filled only when the run mixes series names. The primary series is also `latencies`.
    pub roles: Vec<RoleAccum>,
}

pub fn commit_now() -> trixdb_storage::CommitMetrics {
    trixdb_storage::commit_metrics()
}

pub fn commit_delta(
    a: &trixdb_storage::CommitMetrics,
    b: &trixdb_storage::CommitMetrics,
) -> CommitDelta {
    CommitDelta {
        enqueued: b.enqueued - a.enqueued,
        dequeued: b.dequeued - a.dequeued,
        batches: b.batches - a.batches,
        batch_transactions: b.batch_transactions - a.batch_transactions,
        validations: b.validations - a.validations,
        validation_nanos: b.validation_nanos - a.validation_nanos,
        applies: b.applies - a.applies,
        apply_nanos: b.apply_nanos - a.apply_nanos,
        publications: b.publications - a.publications,
        publication_nanos: b.publication_nanos - a.publication_nanos,
        replies: b.replies - a.replies,
        payload_bytes_cloned: b.payload_bytes_cloned - a.payload_bytes_cloned,
        history_keys_retained: b.history_keys_retained - a.history_keys_retained,
    }
}

pub fn plan_delta(s: &PlanStatsSnapshot) -> PlanDelta {
    PlanDelta {
        simple_selects: s.simple_selects,
        generic_selects: s.generic_selects,
        point_scans: s.point_scans,
        index_scans: s.index_scans,
        covering_index_scans: s.covering_index_scans,
        full_scans: s.full_scans,
        join_lookup_scans: s.join_lookup_scans,
        projected_row_decodes: s.projected_row_decodes,
        full_row_decodes: s.full_row_decodes,
        parse_cache_hits: s.parse_cache_hits,
        simple_plan_cache_hits: s.simple_plan_cache_hits,
        partitions_pruned: s.partitions_pruned,
        scan_visit_calls: s.scan_visit_calls,
        cost_hash_joins: s.cost_hash_joins,
        program_executions: s.program_executions,
        program_validation_failures: s.program_validation_failures,
        program_fallbacks: s.program_fallbacks,
        program_compiles: s.program_compiles,
        program_uncacheable: s.program_uncacheable,
        program_opens: s.program_opens,
        subquery_compiles: s.subquery_compiles,
        plan_lowerings: s.plan_lowerings,
    }
}

fn add_plan(a: &mut PlanDelta, b: &PlanDelta) {
    a.simple_selects += b.simple_selects;
    a.generic_selects += b.generic_selects;
    a.point_scans += b.point_scans;
    a.index_scans += b.index_scans;
    a.covering_index_scans += b.covering_index_scans;
    a.full_scans += b.full_scans;
    a.join_lookup_scans += b.join_lookup_scans;
    a.projected_row_decodes += b.projected_row_decodes;
    a.full_row_decodes += b.full_row_decodes;
    a.parse_cache_hits += b.parse_cache_hits;
    a.simple_plan_cache_hits += b.simple_plan_cache_hits;
    a.partitions_pruned += b.partitions_pruned;
    a.scan_visit_calls += b.scan_visit_calls;
    a.cost_hash_joins += b.cost_hash_joins;
    a.program_executions += b.program_executions;
    a.program_validation_failures += b.program_validation_failures;
    a.program_fallbacks += b.program_fallbacks;
    a.program_compiles += b.program_compiles;
    a.program_uncacheable += b.program_uncacheable;
    a.program_opens += b.program_opens;
    a.subquery_compiles += b.subquery_compiles;
    a.plan_lowerings += b.plan_lowerings;
}

/// Run `workers` (one thread each) through warmup then the timed region.
pub fn run(spec: &RunSpec, workers: Vec<Box<dyn Worker>>) -> Result<RunResult> {
    let threads = workers.len();
    assert!(threads > 0);
    let warm = Arc::new(Barrier::new(threads + 1));
    let start = Arc::new(Barrier::new(threads + 1));
    if let Some(r) = spec.pace_ops_per_s
        && (!r.is_finite() || r <= 0.0)
    {
        anyhow::bail!("--pace must be a finite positive number of ops/s, got {r}");
    }
    let per_thread_rate = spec.pace_ops_per_s.map(|r| r / threads as f64);
    let (warmup, ops) = (spec.warmup, spec.ops);
    type Out = (
        usize,
        String,
        Vec<u64>,
        Vec<u64>,
        Vec<u64>,
        u64,
        u64,
        u64,
        Option<String>,
        Instant,
        Instant,
        WorkerExtra,
    );
    let outs: Mutex<Vec<Out>> = Mutex::new(Vec::new());
    let mut alloc_report = None;
    let mut commit = CommitDelta::default();
    let mut stages: Vec<PhaseTotal> = Vec::new();
    let mut events: BTreeMap<String, u64> = BTreeMap::new();
    std::thread::scope(|scope| {
        for (t, mut worker) in workers.into_iter().enumerate() {
            let (warm, start, outs) = (warm.clone(), start.clone(), &outs);
            scope.spawn(move || {
                let series = worker.series().to_string();
                if worker.is_client() {
                    alloc::set_role(Role::Client(t as u16));
                } else {
                    alloc::set_role(Role::Worker(t as u16));
                }
                let mut first_error: Option<String> = None;
                let guarded = |what: &str, f: &mut dyn FnMut()| {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).map_err(|p| {
                        let m = p
                            .downcast_ref::<String>()
                            .cloned()
                            .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
                            .unwrap_or_default();
                        format!("{what} panicked: {m}")
                    })
                };
                if let Err(e) = guarded("setup", &mut || worker.setup()) {
                    first_error.get_or_insert(e);
                }
                for i in 0..warmup {
                    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        worker.before(i);
                        worker.op(i)
                    }));
                    match r {
                        Ok(Ok(_)) => {}
                        Ok(Err(e)) => {
                            first_error.get_or_insert_with(|| format!("warmup: {e:#}"));
                        }
                        Err(_) => {
                            first_error.get_or_insert_with(|| "warmup: panic".to_string());
                        }
                    }
                }
                if let Err(e) = guarded("begin", &mut || worker.begin()) {
                    first_error.get_or_insert(e);
                }
                // Harness buffers are sized before the allocator scope opens so
                // their growth is not charged to the measured operations.
                let mut lat = Vec::with_capacity(ops);
                let mut ttfr = Vec::with_capacity(ops);
                let mut queue = Vec::with_capacity(if per_thread_rate.is_some() { ops } else { 0 });
                warm.wait();
                start.wait();
                let t0 = Instant::now();
                let (mut rows, mut sink, mut errors) = (0u64, 0u64, first_error.is_some() as u64);
                for k in 0..ops {
                    let before = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        worker.before(warmup + k)
                    }));
                    if before.is_err() {
                        errors += 1;
                        first_error.get_or_insert_with(|| "before() panicked".to_string());
                        lat.push(0);
                        continue;
                    }
                    let mut begun = Instant::now();
                    if let Some(rate) = per_thread_rate {
                        let intended = t0 + Duration::from_secs_f64(k as f64 / rate);
                        while Instant::now() < intended {
                            std::hint::spin_loop();
                        }
                        begun = Instant::now();
                        queue.push(begun.saturating_duration_since(intended).as_nanos() as u64);
                    }
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        worker.op(warmup + k)
                    }))
                    .unwrap_or_else(|_| Err(anyhow!("operation panicked")));
                    let took = begun.elapsed().as_nanos() as u64;
                    match result {
                        Ok(mut out) => {
                            // The row checksum is not part of the service latency.
                            for values in out.pending_fold.drain(..) {
                                out.sink = out.sink.wrapping_add(fold_row(&values));
                            }
                            rows += out.rows;
                            sink = sink.wrapping_add(out.sink);
                            if let Some(f) = out.ttfr_ns {
                                ttfr.push(f);
                            }
                        }
                        Err(e) => {
                            errors += 1;
                            first_error.get_or_insert_with(|| format!("{e:#}"));
                        }
                    }
                    lat.push(took);
                }
                let t1 = Instant::now();
                let extra =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| worker.finish()))
                        .unwrap_or_default();
                outs.lock().unwrap().push((
                    t,
                    series,
                    lat,
                    ttfr,
                    queue,
                    rows,
                    sink,
                    errors,
                    first_error,
                    t0,
                    t1,
                    extra,
                ));
            });
        }
        warm.wait();
        // The poll below allocates. Tag it before the scope so it is not a worker.
        alloc::set_role(Role::Harness);
        let c0 = commit_now();
        trixdb_core::stage::reset();
        alloc::begin_scope();
        start.wait();
        // Workers run; the scope joins them at the end of this closure, so
        // sample the allocator and commit counters once all outputs exist.
        loop {
            if outs.lock().unwrap().len() == threads {
                break;
            }
            std::thread::sleep(Duration::from_micros(200));
        }
        alloc_report = alloc::end_scope();
        commit = commit_delta(&c0, &commit_now());
        stages = trixdb_core::stage::stages()
            .into_iter()
            .filter(|(_, _, calls)| *calls > 0)
            .map(|(stage, nanos, calls)| PhaseTotal {
                phase: format!("{stage:?}"),
                nanos,
                calls,
            })
            .collect();
        events = trixdb_core::stage::counters()
            .into_iter()
            .map(|(counter, total)| (format!("{counter:?}"), total))
            .collect();
    });
    // Scope has joined every worker thread and end_scope has read the
    // counters: return worker/client slots to the free list for the next run.
    alloc::retire_worker_slots();
    let outs = outs.into_inner().unwrap();
    let t_min = outs.iter().map(|o| o.9).min().unwrap();
    let t_max = outs.iter().map(|o| o.10).max().unwrap();
    let primary_series = outs
        .iter()
        .find(|o| o.0 == 0)
        .map(|o| o.1.clone())
        .unwrap_or_default();
    let mixed = outs.iter().any(|o| o.1 != primary_series);
    let mut result = RunResult {
        latencies: Vec::new(),
        ttfr: Vec::new(),
        queue_wait: Vec::new(),
        rows: 0,
        sink: 0,
        errors: 0,
        first_error: None,
        elapsed_ns: t_max.duration_since(t_min).as_nanos() as u64,
        extras: Vec::new(),
        alloc: alloc_report,
        commit,
        stages,
        events,
        offered: spec.pace_ops_per_s,
        threads,
        ops: (ops * threads) as u64,
        roles: Vec::new(),
    };
    let mut role_map: BTreeMap<String, RoleAccum> = BTreeMap::new();
    for (_idx, series, lat, ttfr, queue, rows, sink, errors, first, _, _, extra) in outs {
        let primary = series == primary_series;
        if mixed {
            let g = role_map.entry(series.clone()).or_insert_with(|| RoleAccum {
                role: series.clone(),
                primary,
                ops: 0,
                rows: 0,
                sink: 0,
                latencies: Vec::new(),
            });
            g.primary = primary;
            g.ops += lat.len() as u64;
            g.rows += rows;
            g.sink = g.sink.wrapping_add(sink);
            g.latencies.extend_from_slice(&lat);
        }
        // A mixed run keeps the published histogram and checksum on the primary series.
        if !mixed || primary {
            result.latencies.extend(lat);
            result.ttfr.extend(ttfr);
            result.rows += rows;
            result.sink = result.sink.wrapping_add(sink);
        }
        result.queue_wait.extend(queue);
        result.errors += errors;
        if result.first_error.is_none() {
            result.first_error = first;
        }
        result.extras.push(extra);
    }
    result.roles = role_map.into_values().collect();
    if result.errors > 0 && !spec.tolerate_errors {
        return Err(anyhow!(
            "{} operation(s) failed, first: {}",
            result.errors,
            result.first_error.clone().unwrap_or_default()
        ));
    }
    Ok(result)
}

/// Names a worker's series so a mixed run does not pool its latency or checksum.
pub struct RoleWorker {
    pub role: &'static str,
    pub inner: Box<dyn Worker>,
}

impl Worker for RoleWorker {
    fn series(&self) -> &'static str {
        self.role
    }
    fn is_client(&self) -> bool {
        self.inner.is_client()
    }
    fn before(&mut self, i: usize) {
        self.inner.before(i);
    }
    fn setup(&mut self) {
        self.inner.setup();
    }
    fn begin(&mut self) {
        self.inner.begin();
    }
    fn op(&mut self, i: usize) -> Result<OpOut> {
        self.inner.op(i)
    }
    fn finish(&mut self) -> WorkerExtra {
        self.inner.finish()
    }
}

/// Static description of one measured workload.
pub struct Descriptor {
    pub layer: Layer,
    pub workload: String,
    pub variant: Variant,
    pub params: BTreeMap<String, String>,
    pub seed: u64,
    pub contract: ExecContract,
    pub expected_sink: u64,
    pub notes: Vec<String>,
    /// `copied` is only knowable for some layers; the reason otherwise.
    pub copied_unavailable: Option<String>,
    pub extra_unavailable: BTreeMap<String, String>,
}

pub fn hex(v: u64) -> String {
    format!("{v:016x}")
}

pub fn to_sample(d: Descriptor, r: RunResult) -> Sample {
    let mut unavailable = d.extra_unavailable;
    let (allocs, bytes, high_water, retained, alloc_threads) = match &r.alloc {
        Some(a) => (
            Some(a.allocs),
            Some(a.bytes),
            Some(a.high_water),
            Some(a.retained),
            Some(a.threads.clone()),
        ),
        None => {
            for f in ["allocs", "bytes", "high_water", "retained", "alloc_threads"] {
                unavailable.insert(
                    f.into(),
                    "counting allocator not installed in this binary".into(),
                );
            }
            (None, None, None, None, None)
        }
    };
    let copied = if d.copied_unavailable.is_none() {
        Some(r.commit.payload_bytes_cloned)
    } else {
        None
    };
    if let Some(reason) = d.copied_unavailable {
        unavailable.insert("copied".into(), reason);
    }
    let mut plan: Option<PlanDelta> = None;
    for e in &r.extras {
        if let Some(p) = &e.plan {
            add_plan(plan.get_or_insert_with(PlanDelta::default), p);
        }
    }
    if plan.is_none() {
        unavailable.insert(
            "counters.plan".into(),
            "layer does not run through a Session (PlanStats are per session)".into(),
        );
    }
    let stage_enabled = trixdb_core::stage::ENABLED;
    let file_backend = d.params.get("backend").map(|v| v == "file").unwrap_or(true);
    let survivor_filter = d
        .params
        .get("survivor_pct")
        .and_then(|v| v.parse::<i64>().ok())
        .is_some_and(|pct| pct < 100);
    let decoded_rows = plan
        .as_ref()
        .map(|p| p.projected_row_decodes + p.full_row_decodes);
    let stage_decoded_columns =
        stage_enabled.then(|| r.events.get("DecodedColumns").copied().unwrap_or(0));
    let decoded_columns = match (stage_decoded_columns, decoded_rows) {
        (Some(0), Some(rows)) if rows > 0 => None,
        (Some(0), None) if r.rows > 0 => None,
        (value, _) => value,
    };
    let rejected_rows_gap = stage_enabled
        && r.events.get("RawPredicateFailed").copied().unwrap_or(0) == 0
        && r.rows > 0
        && (decoded_rows.is_some_and(|rows| rows > r.rows) || survivor_filter);
    let rejected_rows = if stage_enabled && !rejected_rows_gap {
        Some(r.events.get("RawPredicateFailed").copied().unwrap_or(0))
    } else {
        None
    };
    let sync_calls = r
        .stages
        .iter()
        .find(|p| p.phase == "Sync")
        .map(|p| p.calls)
        .unwrap_or(0);
    let flushes_gap = stage_enabled && file_backend && r.commit.publications > 0 && sync_calls == 0;
    let flushes = if stage_enabled && !flushes_gap {
        Some(sync_calls)
    } else {
        None
    };
    // Stage::Publication is entered after acquiring the publication write
    // lock and dropped while that lock is still held, so its span is the
    // lock-held duration (not the lock acquisition wait).
    let publication_lock_duration_ns = stage_enabled.then(|| {
        r.stages
            .iter()
            .find(|p| p.phase == "Publication")
            .map(|p| p.nanos)
            .unwrap_or(0)
    });
    let waits = stage_enabled.then(|| {
        let mut map = BTreeMap::new();
        for stage in ["QueueWait", "ReadGateWait"] {
            let calls = r
                .stages
                .iter()
                .find(|p| p.phase == stage)
                .map(|p| p.calls)
                .unwrap_or(0);
            map.insert(stage.to_string(), calls);
        }
        map
    });
    let compile_count = plan
        .as_ref()
        .map(|p| p.program_compiles + p.subquery_compiles);
    let fallbacks = plan.as_ref().map(|p| p.program_fallbacks);
    let variants = plan.as_ref().map(|p| {
        let mut map = BTreeMap::new();
        for (name, value) in [
            ("simple_selects", p.simple_selects),
            ("generic_selects", p.generic_selects),
            ("point_scans", p.point_scans),
            ("index_scans", p.index_scans),
            ("covering_index_scans", p.covering_index_scans),
            ("full_scans", p.full_scans),
            ("join_lookup_scans", p.join_lookup_scans),
            ("program_executions", p.program_executions),
            ("program_validation_failures", p.program_validation_failures),
            ("program_opens", p.program_opens),
            ("plan_lowerings", p.plan_lowerings),
        ] {
            map.insert(name.to_string(), value);
        }
        map
    });
    let visited_cells: Option<u64> = None;
    let applied_bytes: Option<u64> = None;
    if visited_cells.is_none() {
        unavailable.insert(
            "counters.visited_cells".into(),
            "no production counter for visited rows/cells in storage scans (counters.plan.scan_visit_calls counts scan_visit invocations); hook request: count visited rows/cells in the storage scan visitor".into(),
        );
    }
    if decoded_columns.is_none() {
        let reason = if stage_enabled {
            "stage-profile DecodedColumns recorded 0 while result rows or PlanStats row decodes show decoding happened; the counter is not wired on this decode path (hook request: count decoded columns in the direct decode path)".to_string()
        } else {
            "stage-profile feature is off (build bench with --features instrument to enable trixdb-core/stage-profile)".to_string()
        };
        unavailable.insert("counters.decoded_columns".into(), reason);
    }
    if decoded_rows.is_none() {
        unavailable.insert(
            "counters.decoded_rows".into(),
            "layer does not run through a Session (PlanStats projected/full row decodes are per session)".into(),
        );
    }
    if rejected_rows.is_none() {
        let reason = if stage_enabled {
            "stage-profile RawPredicateFailed recorded 0 although decoded rows exceed returned rows or a selective predicate ran; the rejection counter is not wired on this scan path (hook request: count rejected rows in every predicate evaluation path)".to_string()
        } else {
            "stage-profile feature is off (build bench with --features instrument) or layer has no predicate evaluation counter".to_string()
        };
        unavailable.insert("counters.rejected_rows".into(), reason);
    }
    if variants.is_none() {
        unavailable.insert(
            "counters.variants/fallbacks/compile_count".into(),
            "layer does not run through a Session (PlanStats are per session); compiled-program counters are only in Session samples with --features instrument".into(),
        );
    }
    if flushes.is_none() {
        let reason = if stage_enabled {
            "stage-profile Sync recorded 0 calls on a file-backend commit path with publications; Stage::Sync is not wired on that path (hook request: count flushes/commits in trixdb-storage commit metrics)".to_string()
        } else {
            "stage-profile feature is off (Stage::Sync calls require --features instrument)"
                .to_string()
        };
        unavailable.insert("counters.flushes".into(), reason);
    }
    if waits.is_none() {
        unavailable.insert(
            "counters.waits".into(),
            "stage-profile feature is off (wait-stage call counts require --features instrument)"
                .into(),
        );
    }
    unavailable.insert(
        "counters.conflicts".into(),
        "workload does not record conflict responses (only contention hot_key/skew points record them)".into(),
    );
    unavailable.insert(
        "counters.retries".into(),
        "workload does not record retries (only contention hot_key/skew points record them)".into(),
    );
    unavailable.insert(
        "counters.applied_bytes".into(),
        "trixdb-storage CommitMetrics does not expose bytes applied to the KV backend (only keys-cloned bytes); hook request: count applied key+value bytes in the commit coordinator".into(),
    );
    if publication_lock_duration_ns.is_none() {
        unavailable.insert(
            "counters.publication_lock_duration_ns".into(),
            "stage-profile feature is off (Stage::Publication records publication-lock-held duration when enabled); lock acquisition wait is not timed (hook request: record publication.write() acquisition in the commit coordinator)".into(),
        );
    }
    let stmt =
        r.extras
            .iter()
            .filter_map(|e| e.stmt.as_ref())
            .fold(None::<StmtSections>, |acc, s| {
                let mut a = acc.unwrap_or(StmtSections {
                    entry_nanos: 0,
                    plan_nanos: 0,
                    exec_nanos: 0,
                    close_nanos: 0,
                    statements: 0,
                });
                a.entry_nanos += s.entry_nanos;
                a.plan_nanos += s.plan_nanos;
                a.exec_nanos += s.exec_nanos;
                a.close_nanos += s.close_nanos;
                a.statements += s.statements;
                Some(a)
            });
    if stmt.is_none() {
        unavailable.insert(
            "counters.stmt_sections".into(),
            "superseded by counters.stages (stage-profile)".into(),
        );
    }
    let profile = {
        let mut totals: BTreeMap<String, (u64, u64)> = BTreeMap::new();
        let mut any = false;
        for e in &r.extras {
            for p in e.profile.iter().flatten() {
                any = true;
                let t = totals.entry(p.phase.clone()).or_default();
                t.0 += p.nanos;
                t.1 += p.calls;
            }
        }
        any.then(|| {
            totals
                .into_iter()
                .map(|(phase, (nanos, calls))| PhaseTotal {
                    phase,
                    nanos,
                    calls,
                })
                .collect::<Vec<_>>()
        })
    };
    if profile.is_none() {
        unavailable.insert(
            "counters.storage_profile".into(),
            "trixdb-storage `join-profile` feature is off (build bench with --features trixdb-engine/join-profile) or layer has no storage phases".into(),
        );
    }
    let roles: Vec<RoleSeries> = r
        .roles
        .into_iter()
        .map(|a| RoleSeries {
            role: a.role,
            primary: a.primary,
            ops: a.ops,
            rows: a.rows,
            sink: a.sink,
            latency: Histogram::from_ns(a.latencies),
        })
        .collect();
    let latency = Histogram::from_ns(r.latencies);
    let ttfr = (!r.ttfr.is_empty()).then(|| Histogram::from_ns(r.ttfr));
    if ttfr.is_none() {
        unavailable.insert("ttfr".into(), "time to first row is not observable here: single-row result, or rows are collected by the layer before the harness sees any".into());
    }
    let queue_wait = (!r.queue_wait.is_empty()).then(|| Histogram::from_ns(r.queue_wait));
    if queue_wait.is_none() {
        unavailable.insert(
            "queue_wait".into(),
            "closed-loop run (no --pace); offered rate and queue wait are undefined".into(),
        );
        unavailable.insert("offered_ops_per_s".into(), "closed-loop run".into());
    }
    let achieved = r.ops as f64 / (r.elapsed_ns.max(1) as f64 / 1e9);
    let ok = r.sink == d.expected_sink && r.errors == 0;
    let mut notes = d.notes;
    if !roles.is_empty() {
        notes.push("service latency and the checksum are the primary role only; other roles are in `roles` and are not pooled".into());
    }
    if let Some(e) = &r.first_error {
        notes.push(format!("first error: {e}"));
    }
    let stages = if stage_enabled {
        Some(r.stages)
    } else {
        unavailable.insert(
            "counters.stages".into(),
            "stage-profile feature is off (build bench with --features instrument)".into(),
        );
        None
    };
    let events = if stage_enabled {
        Some(r.events)
    } else {
        unavailable.insert(
            "counters.events".into(),
            "stage-profile feature is off (build bench with --features instrument)".into(),
        );
        None
    };
    Sample {
        layer: d.layer,
        workload: d.workload,
        variant: d.variant,
        params: d.params,
        seed: d.seed,
        threads: r.threads as u16,
        ops: r.ops,
        rows: r.rows,
        elapsed_ns: r.elapsed_ns,
        allocs,
        bytes,
        copied,
        high_water,
        retained,
        alloc_threads,
        latency,
        roles,
        ttfr,
        queue_wait,
        offered_ops_per_s: r.offered,
        achieved_ops_per_s: achieved,
        errors: r.errors,
        counters: Counters {
            commit: Some(r.commit),
            plan,
            storage_profile: profile,
            stmt_sections: stmt,
            stages,
            events,
            visited_cells,
            decoded_columns,
            decoded_rows,
            rejected_rows,
            variants,
            fallbacks,
            compile_count,
            conflicts: None,
            retries: None,
            waits,
            flushes,
            applied_bytes,
            publication_lock_duration_ns,
        },
        contract: d.contract,
        checksum: Checksum {
            expected: hex(d.expected_sink),
            observed: hex(r.sink),
            ok,
        },
        notes,
        unavailable,
    }
}
