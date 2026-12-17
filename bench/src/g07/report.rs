//! The versioned machine-readable report (`schema_version`) and its integrity
//! digest. Every number a tool did not measure is `null` and has an entry in
//! the owning record's `unavailable` map; nothing is defaulted to zero.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::alloc::ThreadAlloc;
use crate::hist::Histogram;

pub const SCHEMA_VERSION: u32 = 1;
pub const REPORT_KIND: &str = "trixdb.g07.layer-report";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Layer {
    Redb,
    OrderedKv,
    Transaction,
    RowStore,
    Physical,
    Session,
    Wire,
}

impl Layer {
    pub const ALL: [Layer; 7] = [
        Layer::Redb,
        Layer::OrderedKv,
        Layer::Transaction,
        Layer::RowStore,
        Layer::Physical,
        Layer::Session,
        Layer::Wire,
    ];
    pub fn parse(name: &str) -> Option<Layer> {
        Layer::ALL
            .into_iter()
            .find(|l| format!("{l:?}").eq_ignore_ascii_case(name))
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Variant {
    /// The layer's closest equivalent of the shared operation, with setup hoisted.
    Close,
    /// Everything the layer's caller pays per operation, including setup it repeats.
    EndToEnd,
}

/// What the operation promised, set explicitly and read back before timing.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExecContract {
    pub isolation: String,
    pub autocommit: Option<bool>,
    pub durability: String,
    /// `prepared`, `unprepared` (text each call, parse cache may apply) or `not_applicable`.
    pub prepared: String,
    /// Who owns result memory: `owned_rows`, `streamed_rows`, `borrowed_slices`, `none`.
    pub result_ownership: String,
    pub txn_size_rows: u64,
    pub sink: String,
    /// Settings the harness set and then read back from the engine, asserting equality.
    pub read_back: Vec<String>,
    /// Settings that could not be read back, with the missing accessor.
    pub not_read_back: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Checksum {
    pub expected: String,
    pub observed: String,
    pub ok: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct CommitDelta {
    pub enqueued: u64,
    pub dequeued: u64,
    pub batches: u64,
    pub batch_transactions: u64,
    pub validations: u64,
    pub validation_nanos: u64,
    pub applies: u64,
    pub apply_nanos: u64,
    pub publications: u64,
    pub publication_nanos: u64,
    pub replies: u64,
    pub payload_bytes_cloned: u64,
    pub history_keys_retained: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct PlanDelta {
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
    pub cost_hash_joins: u64,
    pub program_executions: u64,
    pub program_validation_failures: u64,
    pub program_fallbacks: u64,
    pub program_compiles: u64,
    pub program_uncacheable: u64,
    pub program_opens: u64,
    pub subquery_compiles: u64,
    pub plan_lowerings: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PhaseTotal {
    pub phase: String,
    pub nanos: u64,
    pub calls: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StmtSections {
    pub entry_nanos: u64,
    pub plan_nanos: u64,
    pub exec_nanos: u64,
    pub close_nanos: u64,
    pub statements: u64,
}

/// Engine counters over the timed region. Each is independently optional.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Counters {
    /// `trixdb_storage::commit_metrics()` delta (process wide atomics).
    pub commit: Option<CommitDelta>,
    /// Sum of per-session `PlanStats` over the sessions used.
    pub plan: Option<PlanDelta>,
    /// `trixdb_storage::profile::take()` (join-profile feature) per measuring thread.
    pub storage_profile: Option<Vec<PhaseTotal>>,
    /// Statement section timers of samples taken before `stages` replaced them.
    pub stmt_sections: Option<StmtSections>,
    /// Process-wide stage spans of the timed region (`stage-profile`). Stages nest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stages: Option<Vec<PhaseTotal>>,
    /// Process-wide stage event counts of the timed region (`stage-profile`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<BTreeMap<String, u64>>,
    /// Rows/cells visited by storage scans. Null with a reason when no producing
    /// counter exists or the layer does not expose one.
    pub visited_cells: Option<u64>,
    /// Columns actually decoded (stage-profile `DecodedColumns`). Null when
    /// the stage counter did not increment on a path whose PlanStats still
    /// recorded row decodes (the counter is not wired on every direct path).
    pub decoded_columns: Option<u64>,
    /// Rows actually decoded from storage (PlanStats projected + full row decodes).
    pub decoded_rows: Option<u64>,
    /// Rows rejected by predicate evaluation (stage-profile `RawPredicateFailed`).
    pub rejected_rows: Option<u64>,
    /// Execution-path variant counts (planner/executor path choices), keyed by name.
    pub variants: Option<BTreeMap<String, u64>>,
    /// Direct-access shapes that fell back to the generic planner.
    pub fallbacks: Option<u64>,
    /// Compiled programs (query + subquery) over the timed region.
    pub compile_count: Option<u64>,
    /// Conflict responses / retries observed by the workload (when it records them).
    pub conflicts: Option<u64>,
    pub retries: Option<u64>,
    /// Wait-stage invocation counts keyed by stage name (`QueueWait`, `ReadGateWait`, ...).
    pub waits: Option<BTreeMap<String, u64>>,
    /// Sync/flush calls (`Stage::Sync` when stage-profile is enabled).
    pub flushes: Option<u64>,
    /// Bytes physically applied to the KV backend.
    pub applied_bytes: Option<u64>,
    /// Time spent holding/acquiring the publication lock in nanoseconds.
    pub publication_lock_duration_ns: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Sample {
    pub layer: Layer,
    pub workload: String,
    pub variant: Variant,
    pub params: BTreeMap<String, String>,
    pub seed: u64,
    pub threads: u16,
    pub ops: u64,
    pub rows: u64,
    pub elapsed_ns: u64,
    pub allocs: Option<u64>,
    pub bytes: Option<u64>,
    pub copied: Option<u64>,
    pub high_water: Option<u64>,
    /// Net bytes allocated minus freed inside the timed scope at scope end.
    /// Signed because buffers allocated before the scope can be freed inside it.
    pub retained: Option<i64>,
    pub alloc_threads: Option<Vec<ThreadAlloc>>,
    /// Per-request service latency. When [`Self::roles`] is non-empty this is the primary role only.
    pub latency: Histogram,
    /// One histogram per series when a run mixes roles. Empty when every worker shares one series.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<RoleSeries>,
    /// Time to first row per request, for multi-row results only.
    pub ttfr: Option<Histogram>,
    /// Wait between the intended and actual start under a paced workload.
    pub queue_wait: Option<Histogram>,
    pub offered_ops_per_s: Option<f64>,
    pub achieved_ops_per_s: f64,
    pub errors: u64,
    pub counters: Counters,
    pub contract: ExecContract,
    pub checksum: Checksum,
    pub notes: Vec<String>,
    /// field name -> why it is null.
    pub unavailable: BTreeMap<String, String>,
}

/// Latency, row count and checksum of one series inside a mixed run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoleSeries {
    pub role: String,
    pub primary: bool,
    pub ops: u64,
    pub rows: u64,
    pub sink: u64,
    pub latency: Histogram,
}

/// A combination that was not run, with the reason and (if any) the hook needed.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UnavailableRecord {
    pub layer: Option<Layer>,
    pub workload: String,
    pub reason: String,
    pub hook_needed: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GridRecord {
    pub axis: String,
    pub value: String,
    /// `ran`, `selected_not_run`, `skipped`, `failed`
    pub status: String,
    pub reason: Option<String>,
    pub workloads: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DatasetEntry {
    pub name: String,
    pub rows: u64,
    pub seed: u64,
    pub schema_sql: Vec<String>,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Opt<T> {
    pub value: Option<T>,
    pub unavailable: Option<String>,
}

impl<T> Opt<T> {
    pub fn some(value: T) -> Self {
        Opt {
            value: Some(value),
            unavailable: None,
        }
    }
    pub fn none(reason: impl Into<String>) -> Self {
        Opt {
            value: None,
            unavailable: Some(reason.into()),
        }
    }
}

impl<T> Default for Opt<T> {
    fn default() -> Self {
        Opt::none("not recorded by this report producer")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HostInfo {
    pub os: String,
    pub arch: String,
    pub family: String,
    pub cpu_model: Opt<String>,
    pub logical_cpus: Opt<u64>,
    pub ram_bytes: Opt<u64>,
    #[serde(default)]
    pub os_version: Opt<String>,
    #[serde(default)]
    pub os_build: Opt<String>,
    #[serde(default)]
    pub machine_model: Opt<String>,
    #[serde(default)]
    pub filesystem: Opt<String>,
    #[serde(default)]
    pub device: Opt<String>,
    #[serde(default)]
    pub power_policy: Opt<String>,
    #[serde(default)]
    pub available_ram_bytes: Opt<u64>,
    /// Free-form runtime interference facts (process count, CPU load, timing window marker).
    #[serde(default)]
    pub background: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourceInfo {
    pub revision: String,
    /// `true`/`false`/`unknown`: working tree of crates/ differs from `revision`.
    pub dirty: String,
    /// SHA-256 of `git diff HEAD --binary -- crates Cargo.toml Cargo.lock`.
    pub dirty_diff_sha256: String,
    /// Contents of `bench/overlay.json` when the tools were overlaid on another tree.
    pub overlay: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WireSourceInfo {
    pub present: bool,
    pub revision: String,
    pub dirty: String,
    /// SHA-256 of `git diff HEAD --binary` in the sibling (the patch it carries).
    pub patch_sha256: String,
}

/// Identity of the benchmark harness/workload generator itself (`bench/`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct HarnessSourceInfo {
    pub revision: String,
    pub dirty: String,
    pub diff_sha256: String,
}

/// Everything two runs must share to be comparable, besides the code revision.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Manifest {
    pub tool: String,
    pub source: SourceInfo,
    pub tnswire: WireSourceInfo,
    /// Harness/workload-generator directory state, recorded separately from engine `source`.
    #[serde(default)]
    pub harness: HarnessSourceInfo,
    pub rustc: String,
    pub profile: String,
    pub opt_level: String,
    pub debug: String,
    pub target: String,
    pub features: String,
    pub allocator: String,
    pub host: HostInfo,
    pub seed: u64,
    pub datasets: Vec<DatasetEntry>,
    pub argv: Vec<String>,
    pub quick: bool,
    pub timer_overhead_ns: u64,
    /// Settings that must be equal for a paired comparison to be valid.
    pub comparable: BTreeMap<String, String>,
    pub pair: Option<PairInfo>,
    /// Build identity recorded for reproduction but not required equal across revisions:
    /// bench Cargo.lock hash, resolved redb version, RUSTFLAGS, profile/LTO settings.
    #[serde(default)]
    pub build: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PairInfo {
    pub pair_index: u32,
    /// `baseline` or `candidate`
    pub role: String,
    /// Position of this run inside its pair (0 first, 1 second).
    pub order: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Integrity {
    pub algorithm: String,
    pub digest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    pub schema_version: u32,
    pub kind: String,
    pub manifest: Manifest,
    pub grid: Vec<GridRecord>,
    pub unavailable: Vec<UnavailableRecord>,
    pub samples: Vec<Sample>,
    /// Absent while the digest is computed.
    pub integrity: Option<Integrity>,
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

impl Report {
    pub fn digest(&self) -> String {
        let mut copy = self.clone();
        copy.integrity = None;
        sha256_hex(&serde_json::to_vec(&copy).expect("report serializes"))
    }

    pub fn seal(&mut self) {
        self.integrity = Some(Integrity {
            algorithm: "sha256".into(),
            digest: self.digest(),
        });
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("report serializes")
    }
}
