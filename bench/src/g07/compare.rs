//! Paired comparison of two builds from retained raw reports.
//!
//! Inputs are directories of `pair-NN-baseline.json` / `pair-NN-candidate.json`
//! written by `layer_baseline` (alternating order, see `g07_compare run`).
//! Every refusal is a typed error with a distinct exit code; nothing is
//! compared when a report is missing, corrupt, from another schema, carries a
//! failed checksum, or was produced under different settings.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::data::Rng;
use crate::hist::{Histogram, percentile_sorted};
use crate::report::*;

/// Minimum independent paired runs for a comparative claim (ROADMAP.md#performance).
pub const MIN_PAIRS: usize = 5;
/// Per-run request count below which a p99 is not a claim (it rests on fewer than 10 tail observations).
pub const MIN_P99_SAMPLES: u64 = 1_000;
pub const THROUGHPUT_THRESHOLD: f64 = 0.05;
pub const P99_THRESHOLD: f64 = 0.10;
pub const BOOTSTRAP_ROUNDS: usize = 10_000;

#[derive(Debug)]
pub enum CompareError {
    Missing(PathBuf),
    Corrupt(PathBuf, String),
    SchemaMismatch {
        path: PathBuf,
        found: u32,
        expected: u32,
    },
    ChecksumMismatch(String),
    Incomparable(String),
    InsufficientPairs {
        found: usize,
        required: usize,
    },
    Usage(String),
}

impl CompareError {
    pub fn exit_code(&self) -> i32 {
        match self {
            CompareError::InsufficientPairs { .. } => 3,
            CompareError::Usage(_) => 64,
            _ => 2,
        }
    }
}

impl fmt::Display for CompareError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CompareError::Missing(p) => write!(f, "missing result: {}", p.display()),
            CompareError::Corrupt(p, why) => write!(f, "corrupt result {}: {why}", p.display()),
            CompareError::SchemaMismatch {
                path,
                found,
                expected,
            } => {
                write!(
                    f,
                    "schema mismatch in {}: schema_version {found}, this tool reads {expected}",
                    path.display()
                )
            }
            CompareError::ChecksumMismatch(why) => write!(f, "checksum mismatch: {why}"),
            CompareError::Incomparable(why) => write!(f, "incomparable results: {why}"),
            CompareError::InsufficientPairs { found, required } => write!(
                f,
                "only {found} paired run(s); a comparative claim needs at least {required} alternating pairs (use --exploratory to print numbers with no claim)"
            ),
            CompareError::Usage(why) => write!(f, "usage: {why}"),
        }
    }
}

impl std::error::Error for CompareError {}

// ---------------------------------------------------------------------------
// Loading and validation
// ---------------------------------------------------------------------------

fn sample_key(s: &Sample) -> String {
    let params: Vec<String> = s.params.iter().map(|(k, v)| format!("{k}={v}")).collect();
    format!(
        "{:?}/{}/{:?}/{}",
        s.layer,
        s.workload,
        s.variant,
        params.join(",")
    )
}

/// Every histogram in a report must retain all observations and its summary
/// must agree with them; truncated or summary-only histograms are refused
/// instead of silently compared (G07.D).
fn validate_histogram(
    path: &Path,
    key: &str,
    which: &str,
    h: &Histogram,
) -> Result<(), CompareError> {
    if h.raw_truncated {
        return Err(CompareError::Corrupt(
            path.into(),
            format!("{key}: {which} histogram is truncated (raw observations were not retained)"),
        ));
    }
    if h.raw_ns.len() as u64 != h.count {
        return Err(CompareError::Corrupt(
            path.into(),
            format!(
                "{key}: {which} raw sample count {} != count {}",
                h.raw_ns.len(),
                h.count
            ),
        ));
    }
    let Some(re) = h.recomputed() else {
        return Err(CompareError::Corrupt(
            path.into(),
            format!("{key}: {which} histogram cannot be recomputed from retained raw samples"),
        ));
    };
    if re.p50_ns != h.p50_ns
        || re.p95_ns != h.p95_ns
        || re.p99_ns != h.p99_ns
        || re.min_ns != h.min_ns
        || re.max_ns != h.max_ns
        || re.buckets_log2 != h.buckets_log2
        || (re.mean_ns - h.mean_ns).abs() > re.mean_ns.abs().max(1.0) * 1e-9
    {
        return Err(CompareError::Corrupt(
            path.into(),
            format!("{key}: {which} summary disagrees with the retained raw samples"),
        ));
    }
    Ok(())
}

/// Read one report and validate everything checkable without a second report.
pub fn load_report(path: &Path) -> Result<Report, CompareError> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(CompareError::Missing(path.into()));
        }
        Err(e) => {
            return Err(CompareError::Corrupt(
                path.into(),
                format!("unreadable: {e}"),
            ));
        }
    };
    let value: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| CompareError::Corrupt(path.into(), format!("not JSON: {e}")))?;
    let found = value
        .get("schema_version")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| CompareError::Corrupt(path.into(), "no schema_version".into()))?;
    if found as u32 != SCHEMA_VERSION {
        return Err(CompareError::SchemaMismatch {
            path: path.into(),
            found: found as u32,
            expected: SCHEMA_VERSION,
        });
    }
    let report: Report = serde_json::from_value(value).map_err(|e| {
        CompareError::Corrupt(
            path.into(),
            format!("does not match the report schema: {e}"),
        )
    })?;
    if report.kind != REPORT_KIND {
        return Err(CompareError::Corrupt(
            path.into(),
            format!("kind '{}' is not a layer report", report.kind),
        ));
    }
    match &report.integrity {
        None => {
            return Err(CompareError::Corrupt(
                path.into(),
                "no integrity digest (unsealed report)".into(),
            ));
        }
        Some(i) if i.algorithm != "sha256" => {
            return Err(CompareError::Corrupt(
                path.into(),
                format!("unknown digest algorithm {}", i.algorithm),
            ));
        }
        Some(i) if i.digest != report.digest() => {
            return Err(CompareError::Corrupt(
                path.into(),
                "integrity digest does not match the contents (file was modified or truncated)"
                    .into(),
            ));
        }
        _ => {}
    }
    for s in &report.samples {
        if !s.checksum.ok || s.checksum.expected != s.checksum.observed {
            return Err(CompareError::ChecksumMismatch(format!(
                "{} in {}: expected {} observed {}",
                sample_key(s),
                path.display(),
                s.checksum.expected,
                s.checksum.observed
            )));
        }
        if s.errors > 0 && !s.notes.iter().any(|n| n.contains("conflict_retries")) {
            return Err(CompareError::Corrupt(
                path.into(),
                format!("{} recorded {} errors", sample_key(s), s.errors),
            ));
        }
        if s.roles.is_empty() {
            if s.latency.count != s.ops {
                return Err(CompareError::Corrupt(
                    path.into(),
                    format!(
                        "{}: latency count {} != ops {}",
                        sample_key(s),
                        s.latency.count,
                        s.ops
                    ),
                ));
            }
        } else {
            let primary = s.roles.iter().find(|r| r.primary).ok_or_else(|| {
                CompareError::Corrupt(
                    path.into(),
                    format!("{}: mixed-role sample has no primary series", sample_key(s)),
                )
            })?;
            if s.latency.count != primary.ops || primary.latency.count != primary.ops {
                return Err(CompareError::Corrupt(
                    path.into(),
                    format!(
                        "{}: primary latency count {} != primary ops {}",
                        sample_key(s),
                        s.latency.count,
                        primary.ops
                    ),
                ));
            }
            let summed: u64 = s.roles.iter().map(|r| r.ops).sum();
            if summed != s.ops {
                return Err(CompareError::Corrupt(
                    path.into(),
                    format!(
                        "{}: role ops {summed} != sample ops {}",
                        sample_key(s),
                        s.ops
                    ),
                ));
            }
            for role in &s.roles {
                if role.latency.count != role.ops {
                    return Err(CompareError::Corrupt(
                        path.into(),
                        format!(
                            "{}: role {} latency count {} != ops {}",
                            sample_key(s),
                            role.role,
                            role.latency.count,
                            role.ops
                        ),
                    ));
                }
            }
        }
        validate_histogram(path, &sample_key(s), "latency", &s.latency)?;
        for role in &s.roles {
            validate_histogram(
                path,
                &sample_key(s),
                &format!("role {}", role.role),
                &role.latency,
            )?;
        }
        if let Some(ttfr) = &s.ttfr {
            validate_histogram(path, &sample_key(s), "ttfr", ttfr)?;
        }
        if let Some(queue_wait) = &s.queue_wait {
            validate_histogram(path, &sample_key(s), "queue_wait", queue_wait)?;
        }
        if let Some(offered) = s.offered_ops_per_s
            && (!offered.is_finite() || offered <= 0.0)
        {
            return Err(CompareError::Corrupt(
                path.into(),
                format!("{}: invalid offered rate {offered}", sample_key(s)),
            ));
        }
        if s.queue_wait.is_some() && s.offered_ops_per_s.is_none() {
            return Err(CompareError::Corrupt(
                path.into(),
                format!(
                    "{}: queue_wait present without offered_ops_per_s",
                    sample_key(s)
                ),
            ));
        }
        if s.elapsed_ns == 0 {
            return Err(CompareError::Corrupt(
                path.into(),
                format!("{}: zero elapsed time", sample_key(s)),
            ));
        }
        // Throughput is derived data: recompute it from ops and elapsed time instead of trusting the stored field.
        let recomputed = s.ops as f64 / (s.elapsed_ns as f64 / 1e9);
        if !s.achieved_ops_per_s.is_finite()
            || (recomputed - s.achieved_ops_per_s).abs() > recomputed.abs() * 1e-6
        {
            return Err(CompareError::Corrupt(
                path.into(),
                format!(
                    "{}: stored achieved_ops_per_s {} disagrees with ops/elapsed {}",
                    sample_key(s),
                    s.achieved_ops_per_s,
                    recomputed
                ),
            ));
        }
    }
    Ok(report)
}

pub struct Pair {
    pub index: u32,
    pub baseline: Report,
    pub candidate: Report,
}

/// A histogram to compare: label, accessor and unit.
type HistogramColumn = (
    &'static str,
    fn(&Sample) -> Option<&Histogram>,
    &'static str,
);

/// Run files by seed: the baseline and candidate halves of each pair.
type PairedFiles = BTreeMap<u32, (Option<PathBuf>, Option<PathBuf>)>;

fn pair_files(dir: &Path) -> Result<PairedFiles, CompareError> {
    let entries = std::fs::read_dir(dir).map_err(|_| CompareError::Missing(dir.into()))?;
    let mut map: BTreeMap<u32, (Option<PathBuf>, Option<PathBuf>)> = BTreeMap::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let Some(rest) = name
            .strip_prefix("pair-")
            .and_then(|r| r.strip_suffix(".json"))
        else {
            continue;
        };
        let Some((n, role)) = rest.split_once('-') else {
            continue;
        };
        let Ok(n) = n.parse::<u32>() else { continue };
        let slot = map.entry(n).or_default();
        match role {
            "baseline" => slot.0 = Some(entry.path()),
            "candidate" => slot.1 = Some(entry.path()),
            _ => {}
        }
    }
    Ok(map)
}

pub fn load_pairs(dir: &Path) -> Result<Vec<Pair>, CompareError> {
    let files = pair_files(dir)?;
    if files.is_empty() {
        return Err(CompareError::Missing(dir.join("pair-NN-baseline.json")));
    }
    let mut pairs = Vec::new();
    for (n, (b, c)) in files {
        let b =
            b.ok_or_else(|| CompareError::Missing(dir.join(format!("pair-{n:02}-baseline.json"))))?;
        let c = c.ok_or_else(|| {
            CompareError::Missing(dir.join(format!("pair-{n:02}-candidate.json")))
        })?;
        let baseline = load_report(&b)?;
        let candidate = load_report(&c)?;
        for (report, path, role) in [(&baseline, &b, "baseline"), (&candidate, &c, "candidate")] {
            match &report.manifest.pair {
                Some(p) if p.role == role && p.pair_index == n => {}
                Some(p) => {
                    return Err(CompareError::Corrupt(
                        path.clone(),
                        format!(
                            "manifest says pair {} role {}, file name says pair {n} role {role}",
                            p.pair_index, p.role
                        ),
                    ));
                }
                None => {
                    return Err(CompareError::Corrupt(
                        path.clone(),
                        "manifest has no pair info (not produced by `g07_compare run`)".into(),
                    ));
                }
            }
        }
        pairs.push(Pair {
            index: n,
            baseline,
            candidate,
        });
    }
    Ok(pairs)
}

/// Settings and sample sets must match before any number is compared.
pub fn check_comparable(a: &Report, b: &Report, what: &str) -> Result<(), CompareError> {
    if a.manifest.comparable != b.manifest.comparable {
        let diff: Vec<String> = a
            .manifest
            .comparable
            .iter()
            .filter(|(k, v)| b.manifest.comparable.get(*k) != Some(v))
            .map(|(k, v)| {
                format!(
                    "{k}: '{v}' vs '{}'",
                    b.manifest
                        .comparable
                        .get(k)
                        .cloned()
                        .unwrap_or_else(|| "<absent>".into())
                )
            })
            .chain(
                b.manifest
                    .comparable
                    .keys()
                    .filter(|k| !a.manifest.comparable.contains_key(*k))
                    .map(|k| format!("{k}: <absent> vs present")),
            )
            .collect();
        return Err(CompareError::Incomparable(format!(
            "{what}: settings differ ({})",
            diff.join("; ")
        )));
    }
    let ka: BTreeMap<String, &Sample> = a.samples.iter().map(|s| (sample_key(s), s)).collect();
    let kb: BTreeMap<String, &Sample> = b.samples.iter().map(|s| (sample_key(s), s)).collect();
    if ka.keys().ne(kb.keys()) {
        let only_a: Vec<_> = ka
            .keys()
            .filter(|k| !kb.contains_key(*k))
            .take(3)
            .cloned()
            .collect();
        let only_b: Vec<_> = kb
            .keys()
            .filter(|k| !ka.contains_key(*k))
            .take(3)
            .cloned()
            .collect();
        return Err(CompareError::Incomparable(format!(
            "{what}: different workload sets (first only-left {only_a:?}, only-right {only_b:?})"
        )));
    }
    for (k, sa) in &ka {
        let sb = kb[k];
        if sa.ops != sb.ops
            || sa.threads != sb.threads
            || sa.contract != sb.contract
            || sa.seed != sb.seed
        {
            return Err(CompareError::Incomparable(format!(
                "{what}: {k} ran with different ops/threads/seed/contract"
            )));
        }
        if sa.checksum.observed != sb.checksum.observed {
            return Err(CompareError::ChecksumMismatch(format!(
                "{what}: {k} produced different results ({} vs {})",
                sa.checksum.observed, sb.checksum.observed
            )));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Statistics
// ---------------------------------------------------------------------------

pub fn median(values: &mut [f64]) -> f64 {
    values.sort_by(f64::total_cmp);
    let n = values.len();
    if n == 0 {
        return f64::NAN;
    }
    if n % 2 == 1 {
        values[n / 2]
    } else {
        (values[n / 2 - 1] + values[n / 2]) / 2.0
    }
}

/// 95% percentile bootstrap interval of the median of `ratios`, resampling pairs.
pub fn bootstrap_median_ci(ratios: &[f64], rounds: usize, seed: u64) -> (f64, f64) {
    let n = ratios.len();
    let mut rng = Rng(seed);
    let mut medians = Vec::with_capacity(rounds);
    let mut scratch = vec![0.0; n];
    for _ in 0..rounds {
        for slot in scratch.iter_mut() {
            *slot = ratios[(rng.next_u64() % n as u64) as usize];
        }
        medians.push(median(&mut scratch));
    }
    medians.sort_by(f64::total_cmp);
    let lo = medians[((rounds as f64) * 0.025) as usize];
    let hi = medians[(((rounds as f64) * 0.975) as usize).min(rounds - 1)];
    (lo, hi)
}

#[derive(Debug, Clone, Serialize)]
pub struct MetricResult {
    pub metric: String,
    /// Per-pair candidate/baseline ratios of the per-run statistic.
    pub ratios: Vec<f64>,
    pub median_ratio: Option<f64>,
    pub ci95: Option<(f64, f64)>,
    pub baseline_median: Option<f64>,
    pub candidate_median: Option<f64>,
    /// `no_change`, `improvement`, `regression`, `review` (beyond threshold, CI spans 1), `refused`, `info`
    pub verdict: String,
    pub note: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkloadResult {
    pub key: String,
    pub pairs: usize,
    pub requests_per_run: u64,
    pub metrics: Vec<MetricResult>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Comparison {
    pub pairs: usize,
    pub claim_allowed: bool,
    /// `revision_comparison` (baseline and candidate revisions differ) or `self_comparison` (identical
    /// builds: a pipeline check; no regression claim is possible).
    pub kind: String,
    pub baseline_identity: String,
    pub candidate_identity: String,
    pub workloads: Vec<WorkloadResult>,
    pub credible_regressions: Vec<String>,
}

fn hist_stat(h: &Histogram, which: &str) -> f64 {
    let v = match h.recomputed() {
        Some(re) => re,
        None => h.clone(),
    };
    (match which {
        "p50" => v.p50_ns,
        "p95" => v.p95_ns,
        "p99" => v.p99_ns,
        _ => v.max_ns,
    }) as f64
}

pub fn percentile_of_raw(h: &Histogram, p: f64) -> Option<u64> {
    h.recomputed().map(|_| {
        let mut s = h.raw_ns.clone();
        s.sort_unstable();
        percentile_sorted(&s, p)
    })
}

#[allow(clippy::too_many_arguments)]
fn metric(
    name: &str,
    base: Vec<f64>,
    cand: Vec<f64>,
    higher_is_better: bool,
    threshold: f64,
    allowed: bool,
    refusal: Option<String>,
    seed: u64,
) -> MetricResult {
    if let Some(why) = refusal {
        return MetricResult {
            metric: name.into(),
            ratios: vec![],
            median_ratio: None,
            ci95: None,
            baseline_median: None,
            candidate_median: None,
            verdict: "refused".into(),
            note: why,
        };
    }
    let ratios: Vec<f64> = base.iter().zip(&cand).map(|(b, c)| c / b).collect();
    let mut r = ratios.clone();
    let med = median(&mut r);
    let ci = bootstrap_median_ci(&ratios, BOOTSTRAP_ROUNDS, seed);
    let (mut b, mut c) = (base.clone(), cand.clone());
    let (bm, cm) = (median(&mut b), median(&mut c));
    // Orient so that `worse` > 1: higher latency, or lower throughput.
    let (worse_med, worse_lo, worse_hi) = if higher_is_better {
        (1.0 / med, 1.0 / ci.1, 1.0 / ci.0)
    } else {
        (med, ci.0, ci.1)
    };
    let verdict = if worse_med > 1.0 + threshold {
        if worse_lo > 1.0 {
            "regression"
        } else {
            "review"
        }
    } else if worse_med < 1.0 - threshold && worse_hi < 1.0 {
        "improvement"
    } else {
        "no_change"
    };
    let note = match (verdict, allowed) {
        (_, false) => {
            "no claim: fewer than the required pairs, a self-comparison, or a non-release/quick run"
                .to_string()
        }
        ("regression", _) => format!(
            "worse by {:.1}% (CI excludes no-change); beyond the {:.0}% review threshold",
            (worse_med - 1.0) * 100.0,
            threshold * 100.0
        ),
        ("review", _) => format!(
            "median worse by {:.1}% but the CI spans no-change; investigate, do not claim",
            (worse_med - 1.0) * 100.0
        ),
        ("improvement", _) => format!(
            "better by {:.1}% with CI excluding no-change",
            (1.0 - worse_med) * 100.0
        ),
        _ => "within the review threshold".to_string(),
    };
    MetricResult {
        metric: name.into(),
        ratios,
        median_ratio: Some(med),
        ci95: Some(ci),
        baseline_median: Some(bm),
        candidate_median: Some(cm),
        verdict: verdict.into(),
        note,
    }
}

/// Both sides' medians without a ratio or verdict: rates, error totals and
/// values that are zero or absent on one side.
fn context_metric(name: &str, base: Vec<f64>, cand: Vec<f64>, note: String) -> MetricResult {
    let (mut b, mut c) = (base, cand);
    let present = !b.is_empty() && !c.is_empty();
    MetricResult {
        metric: name.into(),
        ratios: Vec::new(),
        median_ratio: None,
        ci95: None,
        baseline_median: present.then(|| median(&mut b)),
        candidate_median: present.then(|| median(&mut c)),
        verdict: "info".into(),
        note,
    }
}

/// Time to first row, queue wait, offered and achieved rate and errors
/// (G07.D). A figure a run could not observe is reported as refused, never
/// as zero.
fn request_metrics(b: &[&Sample], c: &[&Sample], allowed: bool, seed: u64) -> Vec<MetricResult> {
    let mut out = Vec::new();
    let histograms: [HistogramColumn; 2] = [
        (
            "ttfr",
            |s| s.ttfr.as_ref(),
            "a run has no observable first row",
        ),
        (
            "queue_wait",
            |s| s.queue_wait.as_ref(),
            "a run is closed-loop (no --pace)",
        ),
    ];
    for (label, pick, absent) in histograms {
        let base: Vec<Option<&Histogram>> = b.iter().map(|s| pick(s)).collect();
        let cand: Vec<Option<&Histogram>> = c.iter().map(|s| pick(s)).collect();
        for which in ["p50", "p99"] {
            let name = format!("{label}_{which}_ns");
            let (Some(base), Some(cand)) = (
                base.iter().copied().collect::<Option<Vec<_>>>(),
                cand.iter().copied().collect::<Option<Vec<_>>>(),
            ) else {
                out.push(metric(
                    &name,
                    vec![],
                    vec![],
                    false,
                    0.0,
                    allowed,
                    Some(absent.to_string()),
                    seed,
                ));
                continue;
            };
            let fewest = base
                .iter()
                .chain(cand.iter())
                .map(|h| h.count)
                .min()
                .unwrap_or(0);
            let values = |side: &[&Histogram]| -> Vec<f64> {
                side.iter().map(|h| hist_stat(h, which)).collect()
            };
            let (base, cand) = (values(&base), values(&cand));
            if which == "p99" && fewest < MIN_P99_SAMPLES {
                let why = format!(
                    "p99 refused: only {fewest} observations per run (< {MIN_P99_SAMPLES})"
                );
                out.push(metric(
                    &name,
                    vec![],
                    vec![],
                    false,
                    0.0,
                    allowed,
                    Some(why),
                    seed,
                ));
            } else if base.contains(&0.0) {
                out.push(context_metric(
                    &name,
                    base,
                    cand,
                    format!("{fewest} observations per run; zero baseline, no ratio"),
                ));
            } else {
                let mut m = metric(&name, base, cand, false, P99_THRESHOLD, allowed, None, seed);
                if m.verdict == "regression" || m.verdict == "review" {
                    m.verdict = "info".into();
                }
                m.note = format!("context only, {fewest} observations per run ({})", m.note);
                out.push(m);
            }
        }
    }
    let rate = |side: &[&Sample]| -> Option<Vec<f64>> {
        side.iter().map(|s| s.offered_ops_per_s).collect()
    };
    match (rate(b), rate(c)) {
        (Some(base), Some(cand)) => out.push(context_metric(
            "offered_ops_per_s",
            base,
            cand,
            "paced target rate".into(),
        )),
        _ => out.push(context_metric(
            "offered_ops_per_s",
            vec![],
            vec![],
            "refused: a run is closed-loop (no --pace)".into(),
        )),
    }
    out.push(context_metric(
        "achieved_ops_per_s",
        b.iter().map(|s| s.achieved_ops_per_s).collect(),
        c.iter().map(|s| s.achieved_ops_per_s).collect(),
        "completed operations over elapsed time".into(),
    ));
    let total = |side: &[&Sample]| side.iter().map(|s| s.errors).sum::<u64>();
    out.push(context_metric(
        "errors",
        b.iter().map(|s| s.errors as f64).collect(),
        c.iter().map(|s| s.errors as f64).collect(),
        format!(
            "total errors across pairs: baseline {}, candidate {}",
            total(b),
            total(c)
        ),
    ));
    out
}

/// What a report was built from: revision, dirty-diff hash and overlay identity.
fn identity(r: &Report) -> String {
    let o = r
        .manifest
        .source
        .overlay
        .as_ref()
        .map(|v| v.to_string())
        .unwrap_or_default();
    format!(
        "{}+{}+{}",
        r.manifest.source.revision, r.manifest.source.dirty_diff_sha256, o
    )
}

/// Pairing rules a comparative claim rests on (ROADMAP.md#performance). Returns `(baseline, candidate)` identities.
fn check_pairing(
    pairs: &[Pair],
    exploratory: bool,
) -> Result<(String, String, Vec<String>), CompareError> {
    let mut soft = Vec::new();
    for p in pairs {
        let (Some(b), Some(c)) = (&p.baseline.manifest.pair, &p.candidate.manifest.pair) else {
            return Err(CompareError::Incomparable(format!(
                "pair {}: missing pair info",
                p.index
            )));
        };
        if b.order > 1 || c.order > 1 || b.order == c.order {
            return Err(CompareError::Incomparable(format!(
                "pair {}: orders must be 0 and 1, got baseline {} candidate {}",
                p.index, b.order, c.order
            )));
        }
    }
    for w in pairs.windows(2) {
        let (a, b) = (
            w[0].baseline.manifest.pair.as_ref().unwrap(),
            w[1].baseline.manifest.pair.as_ref().unwrap(),
        );
        if a.order == b.order {
            return Err(CompareError::Incomparable(format!(
                "pairs {} and {} ran baseline in the same position: order must alternate across pairs",
                w[0].index, w[1].index
            )));
        }
    }
    let bid = identity(&pairs[0].baseline);
    let cid = identity(&pairs[0].candidate);
    for p in pairs {
        if identity(&p.baseline) != bid {
            return Err(CompareError::Incomparable(format!(
                "pair {} baseline was built from a different revision than pair {}",
                p.index, pairs[0].index
            )));
        }
        if identity(&p.candidate) != cid {
            return Err(CompareError::Incomparable(format!(
                "pair {} candidate was built from a different revision than pair {}",
                p.index, pairs[0].index
            )));
        }
        for r in [&p.baseline, &p.candidate] {
            if r.manifest.profile != "release" {
                soft.push(format!(
                    "pair {} profile is '{}', not release",
                    p.index, r.manifest.profile
                ));
            }
            if r.manifest.quick {
                soft.push(format!("pair {} was a --quick run", p.index));
            }
        }
    }
    if !exploratory && !soft.is_empty() {
        return Err(CompareError::Incomparable(format!(
            "a claim needs release, non-quick runs: {}",
            soft.join("; ")
        )));
    }
    Ok((bid, cid, soft))
}

pub fn compare(pairs: &[Pair], exploratory: bool) -> Result<Comparison, CompareError> {
    if pairs.len() < MIN_PAIRS && !exploratory {
        return Err(CompareError::InsufficientPairs {
            found: pairs.len(),
            required: MIN_PAIRS,
        });
    }
    let (bid, cid, soft) = check_pairing(pairs, exploratory)?;
    let self_comparison = bid == cid;
    let claim_allowed = pairs.len() >= MIN_PAIRS && soft.is_empty() && !self_comparison;
    // Every report must be comparable to the first baseline, and each pair's two sides to each other.
    let anchor = &pairs[0].baseline;
    for p in pairs {
        check_comparable(
            anchor,
            &p.baseline,
            &format!(
                "pair {} baseline vs pair {} baseline",
                pairs[0].index, p.index
            ),
        )?;
        check_comparable(
            &p.baseline,
            &p.candidate,
            &format!("pair {} baseline vs candidate", p.index),
        )?;
    }
    let mut workloads = Vec::new();
    let mut credible = Vec::new();
    for (n, s0) in anchor.samples.iter().enumerate() {
        let key = sample_key(s0);
        fn find<'a>(r: &'a Report, key: &str) -> &'a Sample {
            r.samples
                .iter()
                .find(|s| sample_key(s) == key)
                .expect("checked comparable")
        }
        let b: Vec<&Sample> = pairs.iter().map(|p| find(&p.baseline, &key)).collect();
        let c: Vec<&Sample> = pairs.iter().map(|p| find(&p.candidate, &key)).collect();
        let min_n = b
            .iter()
            .chain(c.iter())
            .map(|s| s.latency.count)
            .min()
            .unwrap_or(0);
        let seed = 0x6A07 + n as u64;
        let mut metrics = vec![metric(
            "throughput_ops_per_s",
            b.iter()
                .map(|s| s.ops as f64 / (s.elapsed_ns as f64 / 1e9))
                .collect(),
            c.iter()
                .map(|s| s.ops as f64 / (s.elapsed_ns as f64 / 1e9))
                .collect(),
            true,
            THROUGHPUT_THRESHOLD,
            claim_allowed,
            None,
            seed,
        )];
        for (which, threshold, is_claim) in [
            ("p50", 0.10, false),
            ("p95", 0.10, false),
            ("p99", P99_THRESHOLD, true),
            ("max", P99_THRESHOLD, false),
        ] {
            let refusal = (which == "p99" && min_n < MIN_P99_SAMPLES).then(|| format!("p99 refused: only {min_n} requests per run (< {MIN_P99_SAMPLES}); the tail rests on fewer than 10 observations"));
            let mut m = metric(
                &format!("latency_{which}_ns"),
                b.iter().map(|s| hist_stat(&s.latency, which)).collect(),
                c.iter().map(|s| hist_stat(&s.latency, which)).collect(),
                false,
                threshold,
                claim_allowed,
                refusal,
                seed + 1,
            );
            if !is_claim && which != "p99" && m.verdict != "refused" {
                // Reported for context; only throughput and p99 carry review thresholds in ROADMAP.md.
                m.note = format!("context only ({})", m.note);
                if m.verdict == "regression" || m.verdict == "review" {
                    m.verdict = "info".into();
                }
            }
            metrics.push(m);
        }
        metrics.extend(request_metrics(&b, &c, claim_allowed, seed + 2));
        for m in &metrics {
            if m.verdict == "regression"
                && claim_allowed
                && (m.metric == "throughput_ops_per_s" || m.metric == "latency_p99_ns")
            {
                credible.push(format!("{key}: {} {}", m.metric, m.note));
            }
        }
        workloads.push(WorkloadResult {
            key,
            pairs: pairs.len(),
            requests_per_run: min_n,
            metrics,
        });
    }
    Ok(Comparison {
        pairs: pairs.len(),
        claim_allowed,
        kind: if self_comparison {
            "self_comparison"
        } else {
            "revision_comparison"
        }
        .into(),
        baseline_identity: bid,
        candidate_identity: cid,
        workloads,
        credible_regressions: credible,
    })
}

pub fn render(c: &Comparison) -> String {
    let mut out = format!(
        "paired runs: {} ({})\nthresholds: throughput {:.0}%, p99 {:.0}%; bootstrap {} rounds over pairs; p99 refused below {} requests per run\n\n",
        c.pairs,
        if c.kind == "self_comparison" {
            "SELF-COMPARISON of identical builds: pipeline check, no regression claim"
        } else if c.claim_allowed {
            "claim allowed"
        } else {
            "EXPLORATORY: no claim"
        },
        THROUGHPUT_THRESHOLD * 100.0,
        P99_THRESHOLD * 100.0,
        BOOTSTRAP_ROUNDS,
        MIN_P99_SAMPLES
    );
    for w in &c.workloads {
        out.push_str(&format!(
            "{}  (requests per run: {})\n",
            w.key, w.requests_per_run
        ));
        for m in &w.metrics {
            match (m.median_ratio, m.ci95) {
                (Some(r), Some((lo, hi))) => out.push_str(&format!(
                    "  {:<22} paired median ratio {:.4} (cand/base) CI95 [{:.4}, {:.4}] base {:.1} cand {:.1}  {}: {}\n",
                    m.metric, r, lo, hi, m.baseline_median.unwrap_or(f64::NAN), m.candidate_median.unwrap_or(f64::NAN), m.verdict, m.note
                )),
                _ => match (m.baseline_median, m.candidate_median) {
                    (Some(base), Some(cand)) => out.push_str(&format!(
                        "  {:<22} base {:.1} cand {:.1}  {}: {}\n",
                        m.metric, base, cand, m.verdict, m.note
                    )),
                    _ => out.push_str(&format!("  {:<22} {}: {}\n", m.metric, m.verdict, m.note)),
                },
            }
        }
    }
    if !c.credible_regressions.is_empty() {
        out.push_str("\nCREDIBLE REGRESSIONS (investigate):\n");
        for r in &c.credible_regressions {
            out.push_str(&format!("  {r}\n"));
        }
    }
    out
}

/// Helpers that build synthetic sealed reports; used by this crate's tests and the CLI test.
pub mod testing {
    use super::*;
    use crate::alloc::ThreadAlloc;

    pub fn sample(workload: &str, base_ns: u64, ops: u64, jitter: u64) -> Sample {
        let raw: Vec<u64> = (0..ops)
            .map(|i| base_ns + (i * 7919 + jitter) % (base_ns / 4 + 1))
            .collect();
        let elapsed: u64 = raw.iter().sum();
        Sample {
            layer: Layer::Session,
            workload: workload.into(),
            variant: Variant::Close,
            params: BTreeMap::new(),
            seed: 1,
            threads: 1,
            ops,
            rows: ops,
            elapsed_ns: elapsed,
            allocs: Some(1),
            bytes: Some(1),
            copied: None,
            high_water: Some(1),
            retained: Some(0),
            alloc_threads: Some(vec![ThreadAlloc {
                slot: 0,
                role: "harness".into(),
                allocs: 1,
                bytes: 1,
                frees: 0,
            }]),
            latency: Histogram::from_ns(raw),
            roles: Vec::new(),
            ttfr: None,
            queue_wait: None,
            offered_ops_per_s: None,
            achieved_ops_per_s: ops as f64 / (elapsed as f64 / 1e9),
            errors: 0,
            counters: Counters::default(),
            contract: ExecContract {
                isolation: "read_committed".into(),
                autocommit: Some(true),
                durability: "memory:not_applicable".into(),
                prepared: "prepared".into(),
                result_ownership: "owned_rows".into(),
                txn_size_rows: 0,
                sink: "fold".into(),
                read_back: vec!["isolation".into()],
                not_read_back: BTreeMap::new(),
            },
            checksum: Checksum {
                expected: "00ff".into(),
                observed: "00ff".into(),
                ok: true,
            },
            notes: vec![],
            unavailable: BTreeMap::new(),
        }
    }

    pub fn report(role: &str, pair: u32, order: u8, samples: Vec<Sample>) -> Report {
        let mut comparable = BTreeMap::new();
        comparable.insert("profile".to_string(), "release".to_string());
        comparable.insert("allocator".to_string(), "system".to_string());
        let mut r = Report {
            schema_version: SCHEMA_VERSION,
            kind: REPORT_KIND.into(),
            manifest: Manifest {
                tool: "test".into(),
                source: SourceInfo {
                    revision: role.into(),
                    dirty: "false".into(),
                    dirty_diff_sha256: String::new(),
                    overlay: None,
                },
                tnswire: WireSourceInfo {
                    present: false,
                    revision: String::new(),
                    dirty: "unknown".into(),
                    patch_sha256: String::new(),
                },
                harness: HarnessSourceInfo {
                    revision: "test".into(),
                    dirty: "false".into(),
                    diff_sha256: String::new(),
                },
                rustc: "rustc test".into(),
                profile: "release".into(),
                opt_level: "3".into(),
                debug: "false".into(),
                target: "test".into(),
                features: String::new(),
                allocator: "system".into(),
                host: HostInfo {
                    os: "test".into(),
                    arch: "test".into(),
                    family: "test".into(),
                    cpu_model: Opt::none("test"),
                    logical_cpus: Opt::none("test"),
                    ram_bytes: Opt::none("test"),
                    os_version: Opt::none("test"),
                    os_build: Opt::none("test"),
                    machine_model: Opt::none("test"),
                    filesystem: Opt::none("test"),
                    device: Opt::none("test"),
                    power_policy: Opt::none("test"),
                    available_ram_bytes: Opt::none("test"),
                    background: BTreeMap::new(),
                },
                seed: 1,
                datasets: vec![],
                argv: vec![],
                quick: false,
                timer_overhead_ns: 30,
                comparable,
                pair: Some(PairInfo {
                    pair_index: pair,
                    role: role.into(),
                    order,
                }),
                build: BTreeMap::new(),
            },
            grid: vec![],
            unavailable: vec![],
            samples,
            integrity: None,
        };
        r.seal();
        r
    }

    pub fn write(dir: &Path, r: &Report) {
        let p = r.manifest.pair.as_ref().unwrap();
        std::fs::write(
            dir.join(format!("pair-{:02}-{}.json", p.pair_index, p.role)),
            r.to_json(),
        )
        .unwrap();
    }

    /// `pairs` alternating pairs where the candidate's request time is `slowdown` times the baseline's.
    pub fn write_pairs(dir: &Path, pairs: u32, slowdown: f64, ops: u64) {
        for i in 0..pairs {
            let jitter = i as u64 * 13;
            write(
                dir,
                &report(
                    "baseline",
                    i,
                    (i % 2) as u8,
                    vec![sample("pk_read", 10_000, ops, jitter)],
                ),
            );
            write(
                dir,
                &report(
                    "candidate",
                    i,
                    ((i + 1) % 2) as u8,
                    vec![sample("pk_read", (10_000.0 * slowdown) as u64, ops, jitter)],
                ),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    fn tmp() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn detects_credible_throughput_and_p99_regression() {
        let d = tmp();
        write_pairs(d.path(), 6, 1.2, 2_000);
        let c = compare(&load_pairs(d.path()).unwrap(), false).unwrap();
        assert!(c.claim_allowed);
        assert!(
            c.credible_regressions
                .iter()
                .any(|r| r.contains("throughput")),
            "{:?}",
            c.credible_regressions
        );
        assert!(
            c.credible_regressions.iter().any(|r| r.contains("p99")),
            "{:?}",
            c.credible_regressions
        );
    }

    #[test]
    fn identical_revisions_are_a_labelled_self_comparison_without_claim() {
        let d = tmp();
        for i in 0..5u32 {
            for (role, order) in [
                ("baseline", (i % 2) as u8),
                ("candidate", ((i + 1) % 2) as u8),
            ] {
                let mut r = report(
                    role,
                    i,
                    order,
                    vec![sample("pk_read", 10_000, 2_000, i as u64 * 13)],
                );
                r.manifest.source.revision = "same".into();
                r.seal();
                write(d.path(), &r);
            }
        }
        let c = compare(&load_pairs(d.path()).unwrap(), false).unwrap();
        assert_eq!(c.kind, "self_comparison");
        assert!(!c.claim_allowed && c.credible_regressions.is_empty());
        assert!(render(&c).contains("SELF-COMPARISON"));
    }

    #[test]
    fn reports_first_row_queue_wait_rates_and_errors() {
        let d = tmp();
        for i in 0..5u32 {
            for (role, order) in [
                ("baseline", (i % 2) as u8),
                ("candidate", ((i + 1) % 2) as u8),
            ] {
                let mut s = sample("pk_read", 10_000, 2_000, u64::from(i) * 13);
                s.ttfr = Some(Histogram::from_ns(vec![500; 2_000]));
                s.queue_wait = Some(Histogram::from_ns(vec![0; 2_000]));
                s.offered_ops_per_s = Some(1_000.0);
                write(d.path(), &report(role, i, order, vec![s]));
            }
        }
        let c = compare(&load_pairs(d.path()).unwrap(), false).unwrap();
        let text = render(&c);
        for name in [
            "ttfr_p50_ns",
            "queue_wait_p99_ns",
            "offered_ops_per_s",
            "achieved_ops_per_s",
            "errors",
        ] {
            assert!(text.contains(name), "{name}: {text}");
        }
    }

    #[test]
    fn refuses_pairs_that_do_not_alternate_order() {
        let d = tmp();
        for i in 0..5u32 {
            write(
                d.path(),
                &report("baseline", i, 0, vec![sample("pk_read", 10_000, 2_000, 0)]),
            );
            write(
                d.path(),
                &report("candidate", i, 1, vec![sample("pk_read", 10_000, 2_000, 0)]),
            );
        }
        let err = compare(&load_pairs(d.path()).unwrap(), false)
            .err()
            .unwrap();
        assert!(
            matches!(err, CompareError::Incomparable(ref w) if w.contains("alternate")),
            "{err}"
        );
    }

    #[test]
    fn identical_builds_show_no_change() {
        let d = tmp();
        write_pairs(d.path(), 5, 1.0, 2_000);
        let c = compare(&load_pairs(d.path()).unwrap(), false).unwrap();
        assert!(c.credible_regressions.is_empty());
        let bad: Vec<_> = c.workloads[0]
            .metrics
            .iter()
            .filter(|m| !matches!(m.verdict.as_str(), "no_change" | "info" | "refused"))
            .collect();
        assert!(bad.is_empty(), "{}", render(&c));
        for name in ["throughput_ops_per_s", "latency_p50_ns", "latency_p99_ns"] {
            let m = c.workloads[0]
                .metrics
                .iter()
                .find(|m| m.metric == name)
                .unwrap();
            assert_eq!(m.verdict, "no_change", "{name}: {}", render(&c));
        }
        for name in ["ttfr_p50_ns", "queue_wait_p50_ns"] {
            let m = c.workloads[0]
                .metrics
                .iter()
                .find(|m| m.metric == name)
                .unwrap();
            assert_eq!(m.verdict, "refused", "{name}: {}", render(&c));
        }
    }

    #[test]
    fn refuses_p99_claim_on_few_samples() {
        let d = tmp();
        write_pairs(d.path(), 5, 1.5, 100);
        let c = compare(&load_pairs(d.path()).unwrap(), false).unwrap();
        let p99 = c.workloads[0]
            .metrics
            .iter()
            .find(|m| m.metric == "latency_p99_ns")
            .unwrap();
        assert_eq!(p99.verdict, "refused");
        assert!(p99.note.contains("only 100 requests"));
    }

    #[test]
    fn refuses_claim_with_fewer_than_five_pairs() {
        let d = tmp();
        write_pairs(d.path(), 4, 1.5, 2_000);
        let err = compare(&load_pairs(d.path()).unwrap(), false).unwrap_err();
        assert!(
            matches!(
                err,
                CompareError::InsufficientPairs {
                    found: 4,
                    required: 5
                }
            ),
            "{err}"
        );
        assert_eq!(err.exit_code(), 3);
        let c = compare(&load_pairs(d.path()).unwrap(), true).unwrap();
        assert!(!c.claim_allowed);
        assert!(c.credible_regressions.is_empty());
    }

    #[test]
    fn missing_counterpart_is_an_error() {
        let d = tmp();
        write_pairs(d.path(), 5, 1.0, 2_000);
        std::fs::remove_file(d.path().join("pair-03-candidate.json")).unwrap();
        let err = load_pairs(d.path()).err().unwrap();
        assert!(
            matches!(err, CompareError::Missing(ref p) if p.ends_with("pair-03-candidate.json")),
            "{err}"
        );
        assert_eq!(err.exit_code(), 2);
    }

    #[test]
    fn empty_directory_is_missing() {
        let d = tmp();
        assert!(matches!(
            load_pairs(d.path()).err().unwrap(),
            CompareError::Missing(_)
        ));
        assert!(matches!(
            load_pairs(&d.path().join("nope")).err().unwrap(),
            CompareError::Missing(_)
        ));
    }

    #[test]
    fn corrupt_json_and_tampered_digest_are_errors() {
        let d = tmp();
        write_pairs(d.path(), 5, 1.0, 2_000);
        let victim = d.path().join("pair-01-baseline.json");
        let original = std::fs::read_to_string(&victim).unwrap();
        // Truncated file
        std::fs::write(&victim, &original[..original.len() / 2]).unwrap();
        assert!(matches!(
            load_pairs(d.path()).err().unwrap(),
            CompareError::Corrupt(..)
        ));
        // Edited number: JSON stays valid, digest no longer matches
        let tampered = original.replacen("\"ops\": 2000", "\"ops\": 2001", 1);
        assert_ne!(tampered, original);
        std::fs::write(&victim, tampered).unwrap();
        let err = load_pairs(d.path()).err().unwrap();
        assert!(
            matches!(err, CompareError::Corrupt(_, ref why) if why.contains("digest")),
            "{err}"
        );
    }

    #[test]
    fn schema_mismatch_is_an_error() {
        let d = tmp();
        write_pairs(d.path(), 5, 1.0, 2_000);
        let victim = d.path().join("pair-00-candidate.json");
        let text = std::fs::read_to_string(&victim).unwrap().replacen(
            "\"schema_version\": 1",
            "\"schema_version\": 99",
            1,
        );
        std::fs::write(&victim, text).unwrap();
        let err = load_pairs(d.path()).err().unwrap();
        assert!(
            matches!(
                err,
                CompareError::SchemaMismatch {
                    found: 99,
                    expected: 1,
                    ..
                }
            ),
            "{err}"
        );
    }

    #[test]
    fn failed_checksum_is_an_error() {
        let d = tmp();
        write_pairs(d.path(), 5, 1.0, 2_000);
        let mut bad = report(
            "candidate",
            2,
            1,
            vec![sample("pk_read", 10_000, 2_000, 26)],
        );
        bad.samples[0].checksum.observed = "dead".into();
        bad.samples[0].checksum.ok = false;
        bad.seal();
        write(d.path(), &bad);
        let err = load_pairs(d.path()).err().unwrap();
        assert!(matches!(err, CompareError::ChecksumMismatch(_)), "{err}");
    }

    #[test]
    fn different_results_between_builds_are_a_checksum_mismatch() {
        let d = tmp();
        write_pairs(d.path(), 5, 1.0, 2_000);
        let mut other = report(
            "candidate",
            2,
            1,
            vec![sample("pk_read", 10_000, 2_000, 26)],
        );
        other.samples[0].checksum.observed = "beef".into();
        other.samples[0].checksum.expected = "beef".into();
        other.seal();
        write(d.path(), &other);
        let err = compare(&load_pairs(d.path()).unwrap(), false)
            .err()
            .unwrap();
        assert!(
            matches!(err, CompareError::ChecksumMismatch(ref w) if w.contains("different results")),
            "{err}"
        );
    }

    #[test]
    fn incomparable_settings_are_an_error() {
        let d = tmp();
        write_pairs(d.path(), 5, 1.0, 2_000);
        let mut other = report(
            "candidate",
            2,
            1,
            vec![sample("pk_read", 10_000, 2_000, 26)],
        );
        other
            .manifest
            .comparable
            .insert("allocator".into(), "jemalloc".into());
        other.seal();
        write(d.path(), &other);
        let err = compare(&load_pairs(d.path()).unwrap(), false)
            .err()
            .unwrap();
        assert!(
            matches!(err, CompareError::Incomparable(ref w) if w.contains("allocator")),
            "{err}"
        );
    }

    #[test]
    fn different_workload_sets_are_incomparable() {
        let d = tmp();
        write_pairs(d.path(), 5, 1.0, 2_000);
        let other = report(
            "candidate",
            2,
            1,
            vec![sample("other_workload", 10_000, 2_000, 26)],
        );
        write(d.path(), &other);
        let err = compare(&load_pairs(d.path()).unwrap(), false)
            .err()
            .unwrap();
        assert!(
            matches!(err, CompareError::Incomparable(ref w) if w.contains("workload sets")),
            "{err}"
        );
    }

    #[test]
    fn truncated_or_tampered_role_histograms_are_refused() {
        let d = tmp();
        write_pairs(d.path(), 5, 1.0, 2_000);
        let mut truncated = report(
            "candidate",
            2,
            1,
            vec![sample("pk_read", 10_000, 2_000, 26)],
        );
        truncated.samples[0].latency.raw_truncated = true;
        truncated.seal();
        write(d.path(), &truncated);
        let err = load_pairs(d.path()).err().unwrap();
        assert!(
            matches!(err, CompareError::Corrupt(_, ref why) if why.contains("truncated")),
            "{err}"
        );
        write(
            d.path(),
            &report(
                "candidate",
                2,
                1,
                vec![sample("pk_read", 10_000, 2_000, 26)],
            ),
        );

        let base = sample("pk_read", 10_000, 2_000, 26);
        let primary_latency = base.latency.clone();
        let mut sample_with_role = base;
        sample_with_role.roles = vec![
            RoleSeries {
                role: "op".into(),
                primary: true,
                ops: 2_000,
                rows: 2_000,
                sink: 0,
                latency: primary_latency,
            },
            RoleSeries {
                role: "reader".into(),
                primary: false,
                ops: 0,
                rows: 0,
                sink: 0,
                latency: Histogram {
                    raw_truncated: true,
                    ..Histogram::default()
                },
            },
        ];
        let mut bad_role = report("candidate", 2, 1, vec![sample_with_role]);
        bad_role.seal();
        write(d.path(), &bad_role);
        let err = load_pairs(d.path()).err().unwrap();
        assert!(
            matches!(err, CompareError::Corrupt(_, ref why) if why.contains("role reader") && why.contains("truncated")),
            "{err}"
        );
    }

    #[test]
    fn bootstrap_interval_contains_the_median_and_is_deterministic() {
        let ratios = [0.98, 1.01, 1.0, 1.02, 0.99, 1.03];
        let a = bootstrap_median_ci(&ratios, 2_000, 5);
        let b = bootstrap_median_ci(&ratios, 2_000, 5);
        assert_eq!(a, b);
        let mut r = ratios.to_vec();
        let m = median(&mut r);
        assert!(a.0 <= m && m <= a.1);
    }
}
