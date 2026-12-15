//! Typed equivalence matrix, reference profiles, and exact mismatch signatures (G06).

use std::collections::{BTreeMap, HashMap};

/// Canonical typed cell value that preserves NULL, empty text, embedded NUL,
/// exact decimal scale, signed float bits, and temporal parts without lossy
/// string collapsing.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Cell {
    Null,
    Text(String),
    Bytes(Vec<u8>),
    Exact {
        digits: String,
        scale: i32,
        negative: bool,
    },
    /// IEEE-754 bit representation preserving -0.0 vs +0.0 and NaN payloads.
    Float(u64),
    Date {
        year: i32,
        month: u8,
        day: u8,
    },
    Timestamp {
        year: i32,
        month: u8,
        day: u8,
        hour: u8,
        minute: u8,
        second: u8,
        nanos: u32,
        offset_secs: Option<i32>,
    },
    Interval {
        months: i64,
        nanos: i128,
    },
    Bool(bool),
}

/// Column metadata descriptor observed from a target.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Descriptor {
    pub name: String,
    pub type_name: String,
    pub nullable: Option<bool>,
    pub precision: Option<u32>,
    pub scale: Option<i32>,
}

/// Execution stage at which an observation or failure occurred.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Stage {
    Prepare,
    Describe,
    Execute,
    FirstFetch,
    SubsequentFetch,
    Commit,
    Rollback,
    Reuse,
}

/// Structured diagnostic captured on failure.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Diagnostic {
    pub vendor_code: Option<i32>,
    pub sqlstate: Option<String>,
    pub message: String,
}

/// Observable state delta after executing a statement or transaction.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StateDelta {
    pub affected_rows: Option<u64>,
    pub last_insert_id: Option<i64>,
    pub in_transaction: Option<bool>,
}

/// Complete typed observation for one target at one stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observed {
    pub columns: Vec<Descriptor>,
    pub rows: Vec<Vec<Cell>>,
    pub failure: Option<(Stage, Diagnostic)>,
    pub effects: StateDelta,
}

/// Ordering semantics for comparing two result sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderMode {
    /// Exact row sequence must match.
    Ordered,
    /// Multiplicity-preserving multiset equality.
    Unordered,
}

/// Compare two typed observations under `order_mode`.
pub fn compare_observed(
    reference: &Observed,
    candidate: &Observed,
    order_mode: OrderMode,
) -> Result<(), String> {
    match (&reference.failure, &candidate.failure) {
        (Some((ref_stage, ref_diag)), Some((cand_stage, cand_diag))) => {
            if ref_stage != cand_stage {
                return Err(format!(
                    "failure stage mismatch: reference={ref_stage:?}, candidate={cand_stage:?}"
                ));
            }
            if ref_diag.vendor_code != cand_diag.vendor_code
                && ref_diag.sqlstate != cand_diag.sqlstate
            {
                return Err(format!(
                    "diagnostic mismatch: reference={ref_diag:?}, candidate={cand_diag:?}"
                ));
            }
            return Ok(());
        }
        (Some((stage, diag)), None) => {
            return Err(format!(
                "reference failed at {stage:?} ({diag:?}) but candidate succeeded"
            ));
        }
        (None, Some((stage, diag))) => {
            return Err(format!(
                "candidate failed at {stage:?} ({diag:?}) but reference succeeded"
            ));
        }
        (None, None) => {}
    }

    if reference.columns.len() != candidate.columns.len() {
        return Err(format!(
            "column count mismatch: reference={}, candidate={}",
            reference.columns.len(),
            candidate.columns.len()
        ));
    }

    match order_mode {
        OrderMode::Ordered => {
            if reference.rows != candidate.rows {
                return Err(format!(
                    "ordered rows mismatch: reference_len={}, candidate_len={}",
                    reference.rows.len(),
                    candidate.rows.len()
                ));
            }
        }
        OrderMode::Unordered => {
            let mut ref_counts: BTreeMap<&[Cell], usize> = BTreeMap::new();
            for row in &reference.rows {
                *ref_counts.entry(row.as_slice()).or_insert(0) += 1;
            }
            let mut cand_counts: BTreeMap<&[Cell], usize> = BTreeMap::new();
            for row in &candidate.rows {
                *cand_counts.entry(row.as_slice()).or_insert(0) += 1;
            }
            if ref_counts != cand_counts {
                return Err(format!(
                    "unordered multiset mismatch: reference_len={}, candidate_len={}",
                    reference.rows.len(),
                    candidate.rows.len()
                ));
            }
        }
    }

    if reference.effects != candidate.effects {
        return Err(format!(
            "state delta mismatch: reference={:?}, candidate={:?}",
            reference.effects, candidate.effects
        ));
    }

    Ok(())
}

/// Run-local provenance for one reference server profile.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RunProfile {
    pub product: String,
    pub version: String,
    pub image_digest: Option<String>,
    pub driver: String,
    pub sql_modes: Vec<String>,
    pub charset: String,
    pub timezone: String,
    pub nls_settings: BTreeMap<String, String>,
}

/// Execution mode variants in the G06 matrix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ExecutionVariant {
    MemoryText,
    MemoryPrepared,
    CacheOff,
    GenericOnly,
    ForcedFullDecode,
    PoisonDecode,
    IndexPath,
    RedbReopen,
    WireText { fetch_size: usize },
    WirePrepared { fetch_size: usize },
}

/// Default G06 execution matrix variants including fetch sizes 1, 2, 17, and large.
pub fn standard_variants() -> Vec<ExecutionVariant> {
    vec![
        ExecutionVariant::MemoryText,
        ExecutionVariant::MemoryPrepared,
        ExecutionVariant::CacheOff,
        ExecutionVariant::GenericOnly,
        ExecutionVariant::ForcedFullDecode,
        ExecutionVariant::PoisonDecode,
        ExecutionVariant::IndexPath,
        ExecutionVariant::RedbReopen,
        ExecutionVariant::WireText { fetch_size: 1 },
        ExecutionVariant::WireText { fetch_size: 2 },
        ExecutionVariant::WireText { fetch_size: 17 },
        ExecutionVariant::WireText { fetch_size: 1024 },
        ExecutionVariant::WirePrepared { fetch_size: 1 },
        ExecutionVariant::WirePrepared { fetch_size: 17 },
    ]
}

/// Exact key identifying one cell in the equivalence matrix.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CaseKey {
    pub profile: String,
    pub case_id: String,
    pub target_id: String,
    pub stage: Stage,
}

/// Exact suppression entry: requires a matching signature and forbids silently
/// hiding newly failing targets or stale entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownMismatch {
    pub key: CaseKey,
    pub expected_signature: String,
    pub owner: String,
}

/// Tracks executed observations against known mismatches.
#[derive(Debug, Default)]
pub struct MatrixReport {
    pub executed: usize,
    pub matched: usize,
    pub known_mismatches_hit: usize,
    pub unexpected_failures: Vec<(CaseKey, String)>,
    pub skipped: Vec<(CaseKey, String)>,
    known: HashMap<CaseKey, KnownMismatch>,
}

impl MatrixReport {
    pub fn with_known(known: impl IntoIterator<Item = KnownMismatch>) -> Self {
        let mut map = HashMap::new();
        for entry in known {
            map.insert(entry.key.clone(), entry);
        }
        Self {
            known: map,
            ..Self::default()
        }
    }

    pub fn record_outcome(&mut self, key: CaseKey, outcome: Result<(), String>) {
        self.executed += 1;
        match outcome {
            Ok(()) => self.matched += 1,
            Err(sig) => {
                if let Some(known) = self.known.get(&key)
                    && sig.contains(&known.expected_signature)
                {
                    self.known_mismatches_hit += 1;
                } else {
                    self.unexpected_failures.push((key, sig));
                }
            }
        }
    }

    pub fn record_skip(&mut self, key: CaseKey, reason: impl Into<String>) {
        self.skipped.push((key, reason.into()));
    }
}
