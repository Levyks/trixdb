//! Layered benchmark instrumentation, workload grid, and regression policy (G07).

use serde::{Deserialize, Serialize};

/// Architectural layer being measured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Layer {
    Redb,
    OrderedKv,
    Transaction,
    RowStore,
    Physical,
    Session,
    Wire,
}

/// Fine-grained phase counters captured when benchmark instrumentation is enabled.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Counters {
    pub parse_ns: u64,
    pub bind_ns: u64,
    pub optimize_ns: u64,
    pub lower_ns: u64,
    pub instantiate_ns: u64,
    pub catalog_pin_ns: u64,
    pub read_gate_wait_ns: u64,
    pub partition_snapshot_ns: u64,
    pub overlay_ns: u64,
    pub key_bytes: u64,
    pub guard_checks: u64,
    pub comparisons: u64,
    pub decoded_columns: u64,
    pub raw_predicate_hits: u64,
    pub raw_predicate_fallbacks: u64,
    pub queue_wait_ns: u64,
    pub validation_ns: u64,
    pub physical_apply_ns: u64,
    pub individual_syncs: u64,
    pub publication_cs_ns: u64,
    pub client_encode_ns: u64,
    pub sink_ns: u64,
}

/// Latency distribution summary with explicit sample count.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Histogram {
    pub count: u64,
    pub p50_ns: u64,
    pub p95_ns: u64,
    pub p99_ns: u64,
    pub max_ns: u64,
}

impl Histogram {
    pub fn from_sorted_samples(sorted_ns: &[u64]) -> Self {
        let count = sorted_ns.len() as u64;
        if sorted_ns.is_empty() {
            return Self::default();
        }
        let pct = |p: f64| -> u64 {
            let idx = ((sorted_ns.len() as f64 - 1.0) * p).round() as usize;
            sorted_ns[idx.min(sorted_ns.len() - 1)]
        };
        Self {
            count,
            p50_ns: pct(0.50),
            p95_ns: pct(0.95),
            p99_ns: pct(0.99),
            max_ns: *sorted_ns.last().unwrap_or(&0),
        }
    }
}

/// One measured benchmark sample at a specific layer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Sample {
    pub layer: Layer,
    pub workload: String,
    pub seed: u64,
    pub threads: u16,
    pub isolation: String,
    pub autocommit: bool,
    pub prepared: bool,
    pub durability: String,
    pub ops: u64,
    pub rows: u64,
    pub elapsed_ns: u128,
    pub allocs: u64,
    pub bytes: u64,
    pub copied: u64,
    pub high_water: u64,
    pub latency: Histogram,
    pub counters: Counters,
}

impl Sample {
    pub fn throughput_ops_per_sec(&self) -> f64 {
        if self.elapsed_ns == 0 {
            return 0.0;
        }
        (self.ops as f64) / (self.elapsed_ns as f64 / 1_000_000_000.0)
    }
}

/// Regression policy thresholds from G07.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct RegressionPolicy {
    /// Investigate throughput drops exceeding this fraction (default 0.05 = 5%).
    pub max_throughput_drop: f64,
    /// Investigate p99 latency increases exceeding this fraction (default 0.10 = 10%).
    pub max_p99_increase: f64,
}

impl Default for RegressionPolicy {
    fn default() -> Self {
        Self {
            max_throughput_drop: 0.05,
            max_p99_increase: 0.10,
        }
    }
}

/// Compare baseline and candidate paired medians against `policy`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComparisonVerdict {
    pub workload: String,
    pub baseline_ops_s: f64,
    pub candidate_ops_s: f64,
    pub throughput_delta_pct: f64,
    pub baseline_p99_ns: u64,
    pub candidate_p99_ns: u64,
    pub p99_delta_pct: f64,
    pub regressed: bool,
}

pub fn evaluate_pair(
    workload: impl Into<String>,
    baseline: &Sample,
    candidate: &Sample,
    policy: RegressionPolicy,
) -> ComparisonVerdict {
    let base_ops = baseline.throughput_ops_per_sec();
    let cand_ops = candidate.throughput_ops_per_sec();
    let throughput_delta = if base_ops > 0.0 {
        (cand_ops - base_ops) / base_ops
    } else {
        0.0
    };
    let p99_delta = if baseline.latency.p99_ns > 0 {
        (candidate.latency.p99_ns as f64 - baseline.latency.p99_ns as f64)
            / baseline.latency.p99_ns as f64
    } else {
        0.0
    };
    let regressed =
        throughput_delta < -policy.max_throughput_drop || p99_delta > policy.max_p99_increase;
    ComparisonVerdict {
        workload: workload.into(),
        baseline_ops_s: base_ops,
        candidate_ops_s: cand_ops,
        throughput_delta_pct: throughput_delta * 100.0,
        baseline_p99_ns: baseline.latency.p99_ns,
        candidate_p99_ns: candidate.latency.p99_ns,
        p99_delta_pct: p99_delta * 100.0,
        regressed,
    }
}

/// Versioned machine-readable report containing provenance and samples.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BaselineReport {
    pub schema_version: u32,
    pub git_revision: String,
    pub samples: Vec<Sample>,
    pub skipped: Vec<(String, String)>,
}
