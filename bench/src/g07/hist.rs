//! Latency histogram: exact order statistics from retained raw observations
//! plus a log2 bucket table, always with the observation count.

use serde::{Deserialize, Serialize};

/// Raw observations kept per histogram (the rest only feed the summary).
pub const RAW_CAP: usize = 200_000;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Histogram {
    /// Number of observations the summary was computed from.
    pub count: u64,
    pub min_ns: u64,
    pub p50_ns: u64,
    pub p95_ns: u64,
    pub p99_ns: u64,
    pub max_ns: u64,
    pub mean_ns: f64,
    /// `buckets_log2[i]` counts observations with `floor(log2(ns)) == i` (0 ns in bucket 0).
    pub buckets_log2: Vec<u64>,
    /// Raw per-request observations in arrival order, truncated at `RAW_CAP`.
    pub raw_ns: Vec<u64>,
    pub raw_truncated: bool,
}

/// Nearest-rank percentile of an ascending slice (`p` in 0..=1).
pub fn percentile_sorted(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = (p * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

impl Histogram {
    pub fn from_ns(raw: Vec<u64>) -> Histogram {
        let count = raw.len() as u64;
        let mut sorted = raw.clone();
        sorted.sort_unstable();
        let mut buckets: Vec<u64> = Vec::new();
        for &v in &raw {
            let b = if v == 0 {
                0
            } else {
                63 - v.leading_zeros() as usize
            };
            if buckets.len() <= b {
                buckets.resize(b + 1, 0);
            }
            buckets[b] += 1;
        }
        let truncated = raw.len() > RAW_CAP;
        let mean = if raw.is_empty() {
            0.0
        } else {
            raw.iter().map(|&v| v as f64).sum::<f64>() / raw.len() as f64
        };
        Histogram {
            count,
            min_ns: sorted.first().copied().unwrap_or(0),
            p50_ns: percentile_sorted(&sorted, 0.50),
            p95_ns: percentile_sorted(&sorted, 0.95),
            p99_ns: percentile_sorted(&sorted, 0.99),
            max_ns: sorted.last().copied().unwrap_or(0),
            mean_ns: mean,
            buckets_log2: buckets,
            raw_ns: raw.into_iter().take(RAW_CAP).collect(),
            raw_truncated: truncated,
        }
    }

    /// Recompute the summary from `raw_ns`; `None` when raw was truncated.
    pub fn recomputed(&self) -> Option<Histogram> {
        (!self.raw_truncated && self.raw_ns.len() as u64 == self.count)
            .then(|| Histogram::from_ns(self.raw_ns.clone()))
    }
}
