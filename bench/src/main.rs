mod engines;

#[cfg(feature = "jemalloc")]
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

#[cfg(all(feature = "mimalloc", not(feature = "jemalloc")))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use engines::{
    AccountRow, AuditRow, BenchEngine, BenchRow, BenchValue, available_engines, create_engine,
};
use serde::Serialize;

/// Report schema version. Version 2 is the verified harness: typed full-value
/// comparison, exact affected-row verification, independent-model state
/// export checks and hard failure reporting. Results produced by schema 1
/// harnesses are NOT comparable — checksums used weaker hashing, row identity
/// was off-by-one, and mismatches were warnings instead of failures.
const REPORT_SCHEMA_VERSION: u32 = 2;

#[derive(Clone, Debug)]
struct Config {
    rows: usize,
    batch_size: usize,
    point_ops: usize,
    scan_ops: usize,
    aggregate_ops: usize,
    write_ops: usize,
    join_ops: usize,
    engines: Vec<String>,
    out: Option<PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            rows: 5_000,
            batch_size: 100,
            point_ops: 2_000,
            scan_ops: 100,
            aggregate_ops: 20,
            write_ops: 500,
            join_ops: 30,
            engines: available_engines()
                .iter()
                .map(|v| (*v).to_string())
                .collect(),
            out: None,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
struct BenchConfigJson {
    rows: usize,
    batch_size: usize,
    point_ops: usize,
    scan_ops: usize,
    aggregate_ops: usize,
    write_ops: usize,
    join_ops: usize,
}

#[derive(Clone, Debug, Serialize)]
struct BenchResult {
    engine: String,
    workload: String,
    operation_unit: String,
    operations: u64,
    rows_returned: u64,
    total_ms: f64,
    checksum_overhead_ms: f64,
    ops_per_sec: f64,
    rows_per_sec: f64,
    mean_us_per_operation: f64,
    p50_us_per_operation: f64,
    p95_us_per_operation: f64,
    p99_us_per_operation: f64,
    checksum: u64,
    notes: String,
}

#[derive(Clone, Debug, Serialize)]
struct EngineFailure {
    engine: String,
    error: String,
}

#[derive(Clone, Debug, Serialize)]
struct BenchReport {
    schema_version: u32,
    unix_time_seconds: u64,
    config: BenchConfigJson,
    results: Vec<BenchResult>,
    failures: Vec<EngineFailure>,
    /// Workloads whose checksums disagree across engines. Non-empty means the
    /// run is invalid and the process exits nonzero.
    checksum_mismatches: Vec<String>,
}

impl BenchReport {
    fn is_valid(&self) -> bool {
        self.failures.is_empty() && self.checksum_mismatches.is_empty() && !self.results.is_empty()
    }
}

fn main() -> Result<()> {
    let config = parse_args()?;
    let report = run_report(&config);
    print_markdown(&report);
    if let Some(path) = &config.out {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        // The machine-readable report is written even when the run failed;
        // consumers must be able to diagnose failures without parsing stderr.
        fs::write(path, serde_json::to_string_pretty(&report)? + "\n")?;
        eprintln!("wrote {}", path.display());
    }
    if !report.failures.is_empty() {
        return Err(anyhow!(
            "benchmark engines failed: {}",
            report
                .failures
                .iter()
                .map(|failure| failure.engine.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if !report.checksum_mismatches.is_empty() {
        return Err(anyhow!(
            "checksum mismatches across engines: {}",
            report.checksum_mismatches.join(", ")
        ));
    }
    if !report.is_valid() {
        return Err(anyhow!("benchmark run is invalid"));
    }
    Ok(())
}

fn parse_args() -> Result<Config> {
    let mut config = Config::default();
    let mut args = std::env::args().skip(1).peekable();
    while let Some(arg) = args.next() {
        let (key, inline_value) = match arg.split_once('=') {
            Some((key, value)) => (key.to_string(), Some(value.to_string())),
            None => (arg, None),
        };
        let mut value = |name: &str| -> Result<String> {
            if let Some(value) = inline_value.clone() {
                return Ok(value);
            }
            args.next()
                .ok_or_else(|| anyhow!("missing value for {name}"))
        };
        match key.as_str() {
            "--help" | "-h" => {
                print_help();
                std::process::exit(0);
            }
            "--quick" => {
                config.rows = 1_000;
                config.batch_size = 100;
                config.point_ops = 500;
                config.scan_ops = 25;
                config.aggregate_ops = 5;
                config.write_ops = 100;
                config.join_ops = 10;
            }
            "--rows" => config.rows = value("--rows")?.parse()?,
            "--batch-size" => config.batch_size = value("--batch-size")?.parse()?,
            "--point-ops" => config.point_ops = value("--point-ops")?.parse()?,
            "--scan-ops" => config.scan_ops = value("--scan-ops")?.parse()?,
            "--aggregate-ops" => config.aggregate_ops = value("--aggregate-ops")?.parse()?,
            "--write-ops" => config.write_ops = value("--write-ops")?.parse()?,
            "--join-ops" => config.join_ops = value("--join-ops")?.parse()?,
            "--engines" => {
                config.engines = value("--engines")?
                    .split(',')
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(ToOwned::to_owned)
                    .collect();
            }
            "--out" => config.out = Some(PathBuf::from(value("--out")?)),
            other => return Err(anyhow!("unknown argument `{other}`; use --help")),
        }
    }
    validate_config(&config)?;
    Ok(config)
}

fn validate_config(config: &Config) -> Result<()> {
    if config.rows == 0 {
        return Err(anyhow!("rows must be non-zero"));
    }
    if config.batch_size == 0 {
        return Err(anyhow!("batch-size must be non-zero"));
    }
    if config.write_ops > 0 && config.rows < 2 {
        return Err(anyhow!(
            "transfers move amounts between two distinct accounts and require rows >= 2"
        ));
    }
    // Account ids are 1-based and range windows compute `start + width`; the
    // half-open end must fit i64 with headroom.
    let max_end = config
        .rows
        .checked_add(100)
        .ok_or_else(|| anyhow!("rows overflows usize arithmetic"))?;
    if max_end >= i64::MAX as usize {
        return Err(anyhow!("rows value overflows i64 account id space"));
    }
    for (name, ops) in [
        ("point-ops", config.point_ops),
        ("scan-ops", config.scan_ops),
        ("aggregate-ops", config.aggregate_ops),
        ("write-ops", config.write_ops),
        ("join-ops", config.join_ops),
    ] {
        if ops >= i64::MAX as usize {
            return Err(anyhow!("{name} overflows i64 operation id space"));
        }
    }
    if config.engines.is_empty() {
        return Err(anyhow!("at least one engine must be selected"));
    }
    Ok(())
}

fn print_help() {
    println!(
        "trixdb-bench\n\
         \n\
         Usage: trixdb-bench [--quick] [--rows N] [--engines a,b] [--out PATH]\n\
         \n\
         Engines: {}\n\
         \n\
         Workload knobs: --rows, --batch-size, --point-ops, --scan-ops,\n\
         --aggregate-ops, --write-ops, --join-ops\n\
         \n\
         Report schema v{}. Schema v1 results are incomparable: row identity\n\
         was off by one, checksums were weak and mismatches were warnings.\n",
        available_engines().join(","),
        REPORT_SCHEMA_VERSION,
    );
}

fn run_report(config: &Config) -> BenchReport {
    let mut results = Vec::new();
    let mut failures = Vec::new();
    for kind in &config.engines {
        eprintln!("running {kind}");
        match run_engine(kind, config) {
            Ok(mut engine_results) => results.append(&mut engine_results),
            Err(error) => {
                eprintln!("{kind}: failed: {error:#}");
                failures.push(EngineFailure {
                    engine: kind.clone(),
                    error: format!("{error:#}"),
                });
            }
        }
    }
    let unix_time_seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let mut report = BenchReport {
        schema_version: REPORT_SCHEMA_VERSION,
        unix_time_seconds,
        config: BenchConfigJson {
            rows: config.rows,
            batch_size: config.batch_size,
            point_ops: config.point_ops,
            scan_ops: config.scan_ops,
            aggregate_ops: config.aggregate_ops,
            write_ops: config.write_ops,
            join_ops: config.join_ops,
        },
        results,
        failures,
        checksum_mismatches: Vec::new(),
    };
    report.checksum_mismatches = checksum_mismatches(&report.results);
    report
}

/// Group checksums by workload; a workload present in more than one checksum
/// group means engines disagree about the data they returned, which is a hard
/// failure, never a warning.
fn checksum_mismatches(results: &[BenchResult]) -> Vec<String> {
    let mut checksums: BTreeMap<(&str, u64), Vec<&str>> = BTreeMap::new();
    for result in results {
        checksums
            .entry((result.workload.as_str(), result.checksum))
            .or_default()
            .push(result.engine.as_str());
    }
    let mut groups_per_workload: BTreeMap<&str, usize> = BTreeMap::new();
    for (workload, _) in checksums.keys() {
        *groups_per_workload.entry(workload).or_insert(0) += 1;
    }
    groups_per_workload
        .into_iter()
        .filter_map(|(workload, groups)| (groups > 1).then_some(workload.to_string()))
        .collect()
}

// ---------------------------------------------------------------------------
// Deterministic operation trace
// ---------------------------------------------------------------------------

/// Zero-based deterministic mixing of an operation number into `[0, n)`.
/// SplitMix64-style finalizer over operation+salt; `n` must be non-zero.
fn pick_index(operation: usize, n: usize, salt: u64) -> usize {
    debug_assert!(n > 0);
    let mut x = (operation as u64)
        .wrapping_add(salt)
        .wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^= x >> 31;
    (x as usize) % n
}

/// One-based account id for an operation, in `[1, n]`. Account rows are
/// generated with ids `1..=rows`, so every picked id exists exactly once.
fn account_id(operation: usize, n: usize, salt: u64) -> i64 {
    debug_assert!(n > 0);
    (1 + pick_index(operation, n, salt)) as i64
}

struct TransferOp {
    first: i64,
    second: i64,
    amount: i64,
    audit_id: i64,
}

fn transfer_op(operation: usize, rows: usize) -> TransferOp {
    let first = account_id(operation, rows, 0x33);
    let mut second = account_id(operation, rows, 0x44);
    if first == second {
        second = first % rows as i64 + 1;
    }
    TransferOp {
        first,
        second,
        amount: (operation % 997 + 1) as i64,
        audit_id: operation as i64 + 1,
    }
}

fn range_window(operation: usize, rows: usize) -> (i64, i64) {
    let width = 100.min(rows);
    let start = account_id(operation, rows - width + 1, 0x22);
    (start, start + width as i64)
}

// ---------------------------------------------------------------------------
// Independent model
// ---------------------------------------------------------------------------

/// The harness-owned model of what the database must contain. Updated in
/// lockstep with the operations issued to the engine and verified against
/// full ordered exports; completely independent of any engine internals.
#[derive(Clone, Debug)]
struct Model {
    accounts: Vec<AccountRow>,
    audit: Vec<AuditRow>,
}

impl Model {
    fn from_rows(rows: Vec<AccountRow>) -> Self {
        Self {
            accounts: rows,
            audit: Vec::new(),
        }
    }

    fn account(&self, id: i64) -> Option<&AccountRow> {
        self.accounts.iter().find(|row| row.id == id)
    }

    fn apply_transfer(&mut self, op: &TransferOp) {
        let first = self
            .accounts
            .iter_mut()
            .find(|row| row.id == op.first)
            .expect("model transfer source exists");
        first.balance_cents += op.amount;
        let second = self
            .accounts
            .iter_mut()
            .find(|row| row.id == op.second)
            .expect("model transfer target exists");
        second.balance_cents -= op.amount;
        self.audit.push(AuditRow {
            id: op.audit_id,
            account_id: op.first,
            amount_cents: op.amount,
        });
    }

    fn join_count(&self, branch: i64) -> i64 {
        self.audit
            .iter()
            .filter(|entry| {
                self.account(entry.account_id)
                    .is_some_and(|account| account.branch == branch)
            })
            .count() as i64
    }
}

fn generate_rows(count: usize) -> Vec<AccountRow> {
    (1..=count as i64)
        .map(|id| AccountRow {
            id,
            branch: id % 100,
            balance_cents: 10_000 + (id * 37).rem_euclid(50_000),
            name: format!("account-{id:08}-benchmark-key"),
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Full-value verification helpers (pure, directly testable)
// ---------------------------------------------------------------------------

fn verify_accounts(model: &[AccountRow], actual: &[AccountRow]) -> Result<()> {
    if model.len() != actual.len() {
        return Err(anyhow!(
            "account export length differs: model {} vs actual {}",
            model.len(),
            actual.len()
        ));
    }
    for (expected, got) in model.iter().zip(actual) {
        if expected != got {
            return Err(anyhow!(
                "account row differs: expected {expected:?}, got {got:?}"
            ));
        }
    }
    Ok(())
}

fn verify_audit(model: &[AuditRow], actual: &[AuditRow]) -> Result<()> {
    if model != actual {
        return Err(anyhow!(
            "audit export differs: model {} rows vs actual {} rows",
            model.len(),
            actual.len()
        ));
    }
    Ok(())
}

/// Multiset comparison for unordered query output: canonical encodings are
/// sorted before comparison, so any permutation of the correct rows passes
/// while a dropped, duplicated or altered row fails.
fn sorted_canonical(rows: &[BenchRow]) -> Vec<String> {
    let mut encoded: Vec<String> = rows.iter().map(canonical_row).collect();
    encoded.sort();
    encoded
}

fn canonical_row(row: &BenchRow) -> String {
    row.iter()
        .map(|value| match value {
            BenchValue::Null => "N;".to_string(),
            BenchValue::Int(v) => format!("I{v};"),
            BenchValue::Text(v) => format!("T{}:{v};", v.len()),
        })
        .collect::<Vec<_>>()
        .join("|")
}

fn account_row_to_bench(row: &AccountRow) -> BenchRow {
    vec![
        BenchValue::Int(row.id),
        BenchValue::Int(row.branch),
        BenchValue::Int(row.balance_cents),
        BenchValue::Text(row.name.clone()),
    ]
}

fn verify_multiset(expected: &[BenchRow], actual: &[BenchRow], context: &str) -> Result<()> {
    let expected = sorted_canonical(expected);
    let actual = sorted_canonical(actual);
    if expected != actual {
        return Err(anyhow!(
            "{context}: multiset differs (expected {} rows, got {})",
            expected.len(),
            actual.len()
        ));
    }
    Ok(())
}

fn verify_sequence(expected: &[BenchRow], actual: &[BenchRow], context: &str) -> Result<()> {
    if expected.len() != actual.len() {
        return Err(anyhow!(
            "{context}: expected {} rows, got {}",
            expected.len(),
            actual.len()
        ));
    }
    for (index, (e, a)) in expected.iter().zip(actual).enumerate() {
        if canonical_row(e) != canonical_row(a) {
            return Err(anyhow!(
                "{context}: row {index} differs: expected {}, got {}",
                canonical_row(e),
                canonical_row(a)
            ));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Uniform result sink: type tag + length + complete bytes per value
// ---------------------------------------------------------------------------

fn checksum_value(value: &BenchValue, hash: &mut u64) {
    let mut absorb = |tag: u8, bytes: &[u8]| {
        // FNV-1a over a type tag, an 8-byte length prefix and the complete
        // content, so no two distinct values collide trivially and content is
        // never reduced to its length.
        *hash ^= u64::from(tag);
        *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        *hash ^= bytes.len() as u64;
        *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        for byte in bytes {
            *hash ^= u64::from(*byte);
            *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    match value {
        BenchValue::Null => absorb(0x4e, &[]),
        BenchValue::Int(v) => absorb(0x49, &v.to_le_bytes()),
        BenchValue::Text(v) => absorb(0x54, v.as_bytes()),
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Sink {
    rows: u64,
    checksum: u64,
}

impl Sink {
    /// Ordered absorption: rows contribute in arrival sequence.
    fn absorb_ordered(&mut self, rows: &[BenchRow]) {
        for row in rows {
            self.rows += 1;
            let mut hash = 0xcbf2_9ce4_8422_2325u64;
            for value in row {
                checksum_value(value, &mut hash);
            }
            self.checksum = self
                .checksum
                .wrapping_mul(1_099_511_628_211)
                .wrapping_add(hash)
                .rotate_left(7);
        }
    }

    /// Unordered absorption: canonical rows are sorted first, so any row
    /// permutation produces the same checksum while content changes do not.
    fn absorb_unordered(&mut self, rows: &[BenchRow]) {
        let sorted = sorted_canonical(rows);
        self.rows += rows.len() as u64;
        for encoded in sorted {
            let mut hash = 0xcbf2_9ce4_8422_2325u64;
            checksum_value(&BenchValue::Text(encoded), &mut hash);
            self.checksum = self
                .checksum
                .wrapping_mul(1_099_511_628_211)
                .wrapping_add(hash)
                .rotate_left(7);
        }
    }
}

// ---------------------------------------------------------------------------
// Engine run
// ---------------------------------------------------------------------------

fn run_engine(kind: &str, config: &Config) -> Result<Vec<BenchResult>> {
    let tempdir = tempfile::tempdir().context("create benchmark temporary directory")?;
    let root = tempdir.path().join(kind);
    let mut engine = create_engine(kind, &root)?;
    engine.setup()?;
    let rows = generate_rows(config.rows);
    let mut model = Model::from_rows(rows.clone());

    let mut out = Vec::new();
    out.push(bench_bulk_insert(engine.as_mut(), &rows, config)?);

    // Post-bulk state verification: every row, id, branch, exact balance and
    // full name content, ordered by id.
    let exported = engine.export_accounts()?;
    verify_accounts(&model.accounts, &exported).context("post-bulk account export verification")?;

    // Read workloads: untimed full-value validation first, then the timed
    // loop at the identical database state.
    validate_point_reads(engine.as_mut(), &model, config)?;
    out.push(bench_point_select(engine.as_mut(), config)?);

    validate_range_reads(engine.as_mut(), &model, config)?;
    out.push(bench_range_scan(engine.as_mut(), config)?);

    validate_branch_reads(engine.as_mut(), &model, config)?;
    out.push(bench_branch_scan(engine.as_mut(), config)?);

    validate_aggregate(engine.as_mut(), &model)?;
    out.push(bench_aggregate(engine.as_mut(), config)?);

    out.push(bench_transfer_txns(engine.as_mut(), &mut model, config)?);

    // Post-transfer verification of both tables: exact balances after every
    // transfer and the complete audit trail in order.
    let exported = engine.export_accounts()?;
    verify_accounts(&model.accounts, &exported)
        .context("post-transfer account export verification")?;
    let exported_audit = engine.export_audit()?;
    verify_audit(&model.audit, &exported_audit)
        .context("post-transfer audit export verification")?;

    validate_join(engine.as_mut(), &model, config)?;
    out.push(bench_join_audit(engine.as_mut(), config)?);

    engine.checkpoint()?;
    drop(engine);
    Ok(out)
}

// ---- untimed validation passes ----

fn validate_point_reads(
    engine: &mut dyn BenchEngine,
    model: &Model,
    config: &Config,
) -> Result<()> {
    // Fixed probe set: first, last, middle and two mixed ids.
    let probes = [
        1i64,
        config.rows as i64,
        (config.rows as i64 + 1) / 2,
        account_id(0, config.rows, 0x11),
        account_id(7, config.rows, 0x11),
    ];
    for id in probes {
        let rows = engine.point_select(id)?;
        let expected = model
            .account(id)
            .map(|row| vec![account_row_to_bench(row)])
            .unwrap_or_default();
        verify_sequence(&expected, &rows, &format!("point select id={id}"))
            .context("point validation")?;
    }
    Ok(())
}

fn validate_range_reads(
    engine: &mut dyn BenchEngine,
    model: &Model,
    config: &Config,
) -> Result<()> {
    let width = 100.min(config.rows) as i64;
    for operation in [0usize, 1, 7] {
        let (start, end) = range_window(operation, config.rows);
        let rows = engine.range_scan(start, end)?;
        let expected: Vec<BenchRow> = model
            .accounts
            .iter()
            .filter(|row| row.id >= start && row.id < end)
            .map(account_row_to_bench)
            .collect();
        verify_sequence(&expected, &rows, &format!("range scan [{start},{end})"))
            .context("range validation")?;
        debug_assert_eq!(expected.len() as i64, width);
    }
    Ok(())
}

fn validate_branch_reads(
    engine: &mut dyn BenchEngine,
    model: &Model,
    _config: &Config,
) -> Result<()> {
    for branch in [0i64, 1, 99] {
        let rows = engine.branch_scan(branch)?;
        let expected: Vec<BenchRow> = model
            .accounts
            .iter()
            .filter(|row| row.branch == branch)
            .map(account_row_to_bench)
            .collect();
        // Branch scans carry no ORDER BY: validate as a sorted multiset.
        verify_multiset(&expected, &rows, &format!("branch scan branch={branch}"))
            .context("branch validation")?;
    }
    Ok(())
}

fn validate_aggregate(engine: &mut dyn BenchEngine, model: &Model) -> Result<()> {
    let rows = engine.aggregate_accounts()?;
    let mut expected: BTreeMap<i64, (i64, i64)> = BTreeMap::new();
    for account in &model.accounts {
        let entry = expected.entry(account.branch).or_insert((0, 0));
        entry.0 += 1;
        entry.1 += account.balance_cents;
    }
    let expected: Vec<BenchRow> = expected
        .into_iter()
        .map(|(branch, (count, sum))| {
            vec![
                BenchValue::Int(branch),
                BenchValue::Int(count),
                BenchValue::Int(sum),
            ]
        })
        .collect();
    verify_sequence(&expected, &rows, "aggregate group by").context("aggregate validation")?;
    Ok(())
}

fn validate_join(engine: &mut dyn BenchEngine, model: &Model, config: &Config) -> Result<()> {
    for branch in [0i64, 1, 99] {
        let rows = engine.join_audit_count(branch)?;
        let expected_count = model.join_count(branch);
        let expected = vec![vec![BenchValue::Int(expected_count)]];
        verify_sequence(&expected, &rows, &format!("join count branch={branch}"))
            .context("join validation")?;
    }
    let _ = config;
    Ok(())
}

// ---- timed workloads ----

fn bench_bulk_insert(
    engine: &mut dyn BenchEngine,
    rows: &[AccountRow],
    config: &Config,
) -> Result<BenchResult> {
    let mut latencies = Vec::new();
    let wall = Instant::now();
    for batch in rows.chunks(config.batch_size) {
        let started = Instant::now();
        engine.begin()?;
        for row in batch {
            let affected = engine.insert_account(row)?;
            if affected != 1 {
                let _ = engine.rollback();
                return Err(anyhow!(
                    "insert account id {} affected {affected} rows instead of exactly 1",
                    row.id
                ));
            }
        }
        engine.commit()?;
        latencies.push(started.elapsed());
    }
    engine.checkpoint()?;
    let elapsed = wall.elapsed();
    Ok(finish_result(
        engine,
        "bulk_insert",
        "row",
        rows.len() as u64,
        rows.len() as u64,
        latencies,
        elapsed,
        Duration::ZERO,
        rows.len() as u64,
    ))
}

fn bench_point_select(engine: &mut dyn BenchEngine, config: &Config) -> Result<BenchResult> {
    let mut latencies = Vec::with_capacity(config.point_ops);
    let mut sink = Sink::default();
    let mut sink_time = Duration::ZERO;
    let wall = Instant::now();
    for operation in 0..config.point_ops {
        let id = account_id(operation, config.rows, 0x11);
        let started = Instant::now();
        let rows = engine.point_select(id)?;
        latencies.push(started.elapsed());
        let sink_started = Instant::now();
        sink.absorb_ordered(&rows);
        sink_time += sink_started.elapsed();
        if rows.len() != 1 {
            return Err(anyhow!(
                "point select for id {id} returned {} rows instead of 1",
                rows.len()
            ));
        }
    }
    let elapsed = wall.elapsed();
    Ok(finish_result(
        engine,
        "point_select",
        "select",
        config.point_ops as u64,
        sink.rows,
        latencies,
        elapsed,
        sink_time,
        sink.checksum,
    ))
}

fn bench_range_scan(engine: &mut dyn BenchEngine, config: &Config) -> Result<BenchResult> {
    let mut latencies = Vec::with_capacity(config.scan_ops);
    let mut sink = Sink::default();
    let mut sink_time = Duration::ZERO;
    let wall = Instant::now();
    for operation in 0..config.scan_ops {
        let (start, end) = range_window(operation, config.rows);
        let started = Instant::now();
        let rows = engine.range_scan(start, end)?;
        latencies.push(started.elapsed());
        let sink_started = Instant::now();
        sink.absorb_ordered(&rows);
        sink_time += sink_started.elapsed();
    }
    let elapsed = wall.elapsed();
    Ok(finish_result(
        engine,
        "range_scan_100_rows",
        "query",
        config.scan_ops as u64,
        sink.rows,
        latencies,
        elapsed,
        sink_time,
        sink.checksum,
    ))
}

fn bench_branch_scan(engine: &mut dyn BenchEngine, config: &Config) -> Result<BenchResult> {
    let mut latencies = Vec::with_capacity(config.scan_ops);
    let mut sink = Sink::default();
    let mut sink_time = Duration::ZERO;
    let wall = Instant::now();
    for operation in 0..config.scan_ops {
        let branch = (operation % 100) as i64;
        let started = Instant::now();
        let rows = engine.branch_scan(branch)?;
        latencies.push(started.elapsed());
        let sink_started = Instant::now();
        // No ORDER BY: unordered multiset sink.
        sink.absorb_unordered(&rows);
        sink_time += sink_started.elapsed();
    }
    let elapsed = wall.elapsed();
    Ok(finish_result(
        engine,
        "index_branch_scan",
        "query",
        config.scan_ops as u64,
        sink.rows,
        latencies,
        elapsed,
        sink_time,
        sink.checksum,
    ))
}

fn bench_aggregate(engine: &mut dyn BenchEngine, config: &Config) -> Result<BenchResult> {
    let mut latencies = Vec::with_capacity(config.aggregate_ops);
    let mut sink = Sink::default();
    let mut sink_time = Duration::ZERO;
    let wall = Instant::now();
    for _ in 0..config.aggregate_ops {
        let started = Instant::now();
        let rows = engine.aggregate_accounts()?;
        latencies.push(started.elapsed());
        let sink_started = Instant::now();
        sink.absorb_ordered(&rows);
        sink_time += sink_started.elapsed();
    }
    let elapsed = wall.elapsed();
    Ok(finish_result(
        engine,
        "aggregate_group_by",
        "query",
        config.aggregate_ops as u64,
        sink.rows,
        latencies,
        elapsed,
        sink_time,
        sink.checksum,
    ))
}

fn bench_transfer_txns(
    engine: &mut dyn BenchEngine,
    model: &mut Model,
    config: &Config,
) -> Result<BenchResult> {
    let mut latencies = Vec::with_capacity(config.write_ops);
    let mut affected = 0u64;
    let wall = Instant::now();
    for operation in 0..config.write_ops {
        let op = transfer_op(operation, config.rows);
        let started = Instant::now();
        engine.begin()?;
        let transfer_result = (|| -> Result<()> {
            for (id, delta) in [(op.first, op.amount), (op.second, -op.amount)] {
                let rows = engine.update_balance(id, delta)?;
                if rows != 1 {
                    return Err(anyhow!(
                        "transfer update for account {id} affected {rows} rows instead of exactly 1"
                    ));
                }
                affected += rows;
            }
            let rows = engine.insert_audit(op.audit_id, op.first, op.amount)?;
            if rows != 1 {
                return Err(anyhow!(
                    "transfer audit insert affected {rows} rows instead of exactly 1"
                ));
            }
            affected += rows;
            Ok(())
        })();
        match transfer_result {
            Ok(()) => {
                engine.commit()?;
                // Only the successful committed transfer enters the model.
                model.apply_transfer(&op);
            }
            Err(error) => {
                engine.rollback()?;
                return Err(error);
            }
        }
        latencies.push(started.elapsed());
    }
    engine.checkpoint()?;
    let elapsed = wall.elapsed();
    Ok(finish_result(
        engine,
        "transfer_txn_2_updates_1_insert",
        "transaction",
        config.write_ops as u64,
        affected,
        latencies,
        elapsed,
        Duration::ZERO,
        affected,
    ))
}

fn bench_join_audit(engine: &mut dyn BenchEngine, config: &Config) -> Result<BenchResult> {
    let mut latencies = Vec::with_capacity(config.join_ops);
    let mut sink = Sink::default();
    let mut sink_time = Duration::ZERO;
    let wall = Instant::now();
    for operation in 0..config.join_ops {
        let branch = (operation % 100) as i64;
        let started = Instant::now();
        let rows = engine.join_audit_count(branch)?;
        latencies.push(started.elapsed());
        let sink_started = Instant::now();
        sink.absorb_ordered(&rows);
        sink_time += sink_started.elapsed();
    }
    let elapsed = wall.elapsed();
    Ok(finish_result(
        engine,
        "join_audit_count",
        "query",
        config.join_ops as u64,
        sink.rows,
        latencies,
        elapsed,
        sink_time,
        sink.checksum,
    ))
}

#[allow(clippy::too_many_arguments)]
fn finish_result(
    engine: &dyn BenchEngine,
    workload: &str,
    operation_unit: &str,
    operations: u64,
    rows_returned: u64,
    latencies: Vec<Duration>,
    elapsed: Duration,
    checksum_overhead: Duration,
    checksum: u64,
) -> BenchResult {
    let seconds = elapsed.as_secs_f64().max(f64::EPSILON);
    let mut micros = latencies
        .iter()
        .map(|latency| latency.as_secs_f64() * 1_000_000.0)
        .collect::<Vec<_>>();
    micros.sort_by(f64::total_cmp);
    let mean = if micros.is_empty() {
        0.0
    } else {
        micros.iter().sum::<f64>() / micros.len() as f64
    };
    BenchResult {
        engine: engine.name().to_string(),
        workload: workload.to_string(),
        operation_unit: operation_unit.to_string(),
        operations,
        rows_returned,
        total_ms: elapsed.as_secs_f64() * 1_000.0,
        checksum_overhead_ms: checksum_overhead.as_secs_f64() * 1_000.0,
        ops_per_sec: operations as f64 / seconds,
        rows_per_sec: rows_returned as f64 / seconds,
        mean_us_per_operation: mean,
        p50_us_per_operation: percentile(&micros, 0.50),
        p95_us_per_operation: percentile(&micros, 0.95),
        p99_us_per_operation: percentile(&micros, 0.99),
        checksum,
        notes: engine.notes().to_string(),
    }
}

fn percentile(sorted: &[f64], quantile: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let index = ((sorted.len() - 1) as f64 * quantile).round() as usize;
    sorted[index]
}

fn print_markdown(report: &BenchReport) {
    println!(
        "\n| workload | engine | ops/s | rows/s | mean µs/op | p50 µs/op | p95 µs/op | p99 µs/op | total ms |"
    );
    println!("|---|---:|---:|---:|---:|---:|---:|---:|---:|");
    for result in &report.results {
        println!(
            "| {} | {} | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} |",
            result.workload,
            result.engine,
            result.ops_per_sec,
            result.rows_per_sec,
            result.mean_us_per_operation,
            result.p50_us_per_operation,
            result.p95_us_per_operation,
            result.p99_us_per_operation,
            result.total_ms,
        );
    }
    if !report.failures.is_empty() {
        println!("\nFailures:");
        for failure in &report.failures {
            println!("- `{}`: {}", failure.engine, failure.error);
        }
    }
    if !report.checksum_mismatches.is_empty() {
        eprintln!(
            "checksum mismatch across engines for workloads: {}",
            report.checksum_mismatches.join(", ")
        );
    }
}

// ---------------------------------------------------------------------------
// Harness self-tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: i64) -> AccountRow {
        AccountRow {
            id,
            branch: id % 100,
            balance_cents: 10_000 + id,
            name: format!("account-{id:08}-benchmark-key"),
        }
    }

    #[test]
    fn account_id_stays_in_one_based_range() {
        for n in [1usize, 2, 99, 100, 101, 5000] {
            let mut seen = std::collections::BTreeSet::new();
            for operation in 0..(n * 20 + 200) {
                let id = account_id(operation, n, 0x11);
                assert!(
                    (1..=n as i64).contains(&id),
                    "id {id} out of range for n={n}"
                );
                seen.insert(id);
            }
            assert!(
                seen.contains(&1),
                "samples never hit first account for n={n}"
            );
            assert!(
                seen.contains(&(n as i64)),
                "samples never hit last account for n={n}"
            );
        }
    }

    #[test]
    fn range_windows_cover_first_and_last_legal_window() {
        for n in [1usize, 2, 99, 100, 101, 5000] {
            let width = 100.min(n) as i64;
            let mut first_window = false;
            let mut last_window = false;
            for operation in 0..(n * 20 + 200) {
                let (start, end) = range_window(operation, n);
                assert!(start >= 1, "start {start} below 1 for n={n}");
                assert!(end <= n as i64 + 1, "end {end} beyond n+1 for n={n}");
                assert_eq!(end - start, width, "window width for n={n}");
                first_window |= start == 1;
                last_window |= end == n as i64 + 1;
            }
            assert!(first_window, "first legal window never picked for n={n}");
            if n > 1 {
                assert!(last_window, "last legal window never picked for n={n}");
            }
        }
    }

    #[test]
    fn point_operations_never_miss_with_50k_operations() {
        // The known schema-v1 failure: zero-based picking produced id 0 and
        // never produced id N, so point selects missed. With 1-based ids a
        // model lookup must succeed for every operation.
        let rows = 5_000usize;
        let model = Model::from_rows(generate_rows(rows));
        for operation in 0..50_000usize {
            let id = account_id(operation, rows, 0x11);
            assert!(model.account(id).is_some(), "id {id} missing from model");
        }
    }

    #[test]
    fn transfer_pairs_are_always_distinct_and_in_range() {
        for rows in [2usize, 3, 100, 5000] {
            for operation in 0..2_000usize {
                let op = transfer_op(operation, rows);
                assert_ne!(op.first, op.second, "transfer onto itself");
                assert!((1..=rows as i64).contains(&op.first));
                assert!((1..=rows as i64).contains(&op.second));
            }
        }
    }

    fn bench_rows(accounts: &[AccountRow]) -> Vec<BenchRow> {
        accounts.iter().map(account_row_to_bench).collect()
    }

    #[test]
    fn verification_injects_fail_on_any_mutation() {
        let model_rows: Vec<AccountRow> = (1..=20).map(row).collect();
        let expected = bench_rows(&model_rows);

        // Baseline passes.
        verify_sequence(&expected, &expected.clone(), "baseline").unwrap();

        // Bad balance fails.
        let mut bad = model_rows.clone();
        bad[3].balance_cents += 1;
        assert!(verify_sequence(&expected, &bench_rows(&bad), "bad balance").is_err());

        // Equal-length changed name fails.
        let mut bad = model_rows.clone();
        bad[2].name = bad[2].name.replacen('x', "y", 1);
        if bad[2].name == model_rows[2].name {
            bad[2].name = model_rows[2].name.replacen('a', "b", 1);
        }
        assert_eq!(bad[2].name.len(), model_rows[2].name.len());
        assert!(verify_sequence(&expected, &bench_rows(&bad), "changed name").is_err());

        // Dropped tuple fails.
        let dropped = bench_rows(&model_rows[1..]);
        assert!(verify_sequence(&expected, &dropped, "dropped").is_err());
        assert!(verify_multiset(&expected, &dropped, "dropped").is_err());

        // Duplicate fails.
        let mut dup = bench_rows(&model_rows);
        dup.push(dup[0].clone());
        assert!(verify_multiset(&expected, &dup, "duplicate").is_err());
    }

    #[test]
    fn unordered_permutation_passes_multiset_but_not_sequence() {
        let model_rows: Vec<AccountRow> = (1..=10).map(row).collect();
        let expected = bench_rows(&model_rows);
        let mut permuted = expected.clone();
        permuted.swap(0, 5);
        permuted.swap(2, 8);
        verify_multiset(&expected, &permuted, "permutation")
            .expect("permutation of correct rows must pass multiset verification");
        assert!(
            verify_sequence(&expected, &permuted, "permutation").is_err(),
            "ordered verification must reject permutations"
        );
    }

    #[test]
    fn unordered_sink_is_permutation_invariant_but_content_sensitive() {
        let model_rows: Vec<AccountRow> = (1..=10).map(row).collect();
        let rows = bench_rows(&model_rows);
        let mut a = Sink::default();
        a.absorb_unordered(&rows);
        let mut permuted = rows.clone();
        permuted.reverse();
        let mut b = Sink::default();
        b.absorb_unordered(&permuted);
        assert_eq!(
            a.checksum, b.checksum,
            "permutation changed multiset checksum"
        );

        let mut mutated = rows.clone();
        mutated[0][2] = BenchValue::Int(mutated[0][2].as_int().unwrap() + 1);
        let mut c = Sink::default();
        c.absorb_unordered(&mutated);
        assert_ne!(a.checksum, c.checksum, "mutation did not change checksum");
    }

    #[test]
    fn checksum_distinguishes_types_and_content() {
        // Equal-length strings with different content must differ; ints and
        // equal-rendered text must differ; null is distinct from everything.
        let mut h_int = Sink::default();
        h_int.absorb_ordered(&[vec![BenchValue::Int(1)]]);
        let mut h_text = Sink::default();
        h_text.absorb_ordered(&[vec![BenchValue::Text("1".into())]]);
        assert_ne!(h_int.checksum, h_text.checksum);
        let mut h_null = Sink::default();
        h_null.absorb_ordered(&[vec![BenchValue::Null]]);
        assert_ne!(h_int.checksum, h_null.checksum);
        let mut h_a = Sink::default();
        h_a.absorb_ordered(&[vec![BenchValue::Text("abcd".into())]]);
        let mut h_b = Sink::default();
        h_b.absorb_ordered(&[vec![BenchValue::Text("abce".into())]]);
        assert_ne!(
            h_a.checksum, h_b.checksum,
            "equal-length mutation undetected"
        );
    }

    #[test]
    fn config_validation_rejects_invalid_input() {
        let valid = Config::default();
        validate_config(&valid).unwrap();
        let mut bad = valid.clone();
        bad.rows = 0;
        assert!(validate_config(&bad).is_err());
        let mut bad = valid.clone();
        bad.batch_size = 0;
        assert!(validate_config(&bad).is_err());
        let mut bad = valid.clone();
        bad.rows = 1;
        bad.write_ops = 1;
        assert!(validate_config(&bad).is_err());
        let mut ok_one_row = valid.clone();
        ok_one_row.rows = 1;
        ok_one_row.write_ops = 0;
        validate_config(&ok_one_row).unwrap();
    }

    /// An adapter that errors mid-run must make the harness fail; errors are
    /// never downgraded to warnings or empty successes.
    struct FailingAdapter;

    impl BenchEngine for FailingAdapter {
        fn name(&self) -> &'static str {
            "failing-adapter"
        }
        fn setup(&mut self) -> Result<()> {
            Ok(())
        }
        fn begin(&mut self) -> Result<()> {
            Ok(())
        }
        fn commit(&mut self) -> Result<()> {
            Ok(())
        }
        fn rollback(&mut self) -> Result<()> {
            Ok(())
        }
        fn insert_account(&mut self, _row: &AccountRow) -> Result<u64> {
            Ok(1)
        }
        fn insert_audit(&mut self, _id: i64, _account_id: i64, _amount: i64) -> Result<u64> {
            Ok(1)
        }
        fn update_balance(&mut self, _id: i64, _delta: i64) -> Result<u64> {
            Ok(1)
        }
        fn point_select(&mut self, _id: i64) -> Result<Vec<BenchRow>> {
            Err(anyhow!("injected adapter failure"))
        }
        fn range_scan(&mut self, _start: i64, _end: i64) -> Result<Vec<BenchRow>> {
            Err(anyhow!("injected adapter failure"))
        }
        fn branch_scan(&mut self, _branch: i64) -> Result<Vec<BenchRow>> {
            Err(anyhow!("injected adapter failure"))
        }
        fn aggregate_accounts(&mut self) -> Result<Vec<BenchRow>> {
            Err(anyhow!("injected adapter failure"))
        }
        fn join_audit_count(&mut self, _branch: i64) -> Result<Vec<BenchRow>> {
            Err(anyhow!("injected adapter failure"))
        }
        fn export_accounts(&mut self) -> Result<Vec<AccountRow>> {
            Err(anyhow!("injected adapter failure"))
        }
        fn export_audit(&mut self) -> Result<Vec<AuditRow>> {
            Err(anyhow!("injected adapter failure"))
        }
    }

    #[test]
    fn failed_adapter_propagates_as_hard_error() {
        let mut adapter = FailingAdapter;
        let model = Model::from_rows(generate_rows(4));
        let config = Config {
            rows: 4,
            ..Config::default()
        };
        let result = validate_point_reads(&mut adapter, &model, &config);
        assert!(result.is_err(), "adapter failure must propagate");
        let result = validate_branch_reads(&mut adapter, &model, &config);
        assert!(result.is_err(), "adapter failure must propagate");
        let result = validate_aggregate(&mut adapter, &model);
        assert!(result.is_err(), "adapter failure must propagate");
    }

    #[test]
    fn report_validity_requires_no_failures_no_mismatches_and_results() {
        let report = BenchReport {
            schema_version: REPORT_SCHEMA_VERSION,
            unix_time_seconds: 0,
            config: BenchConfigJson {
                rows: 1,
                batch_size: 1,
                point_ops: 1,
                scan_ops: 1,
                aggregate_ops: 1,
                write_ops: 0,
                join_ops: 1,
            },
            results: Vec::new(),
            failures: Vec::new(),
            checksum_mismatches: Vec::new(),
        };
        assert!(!report.is_valid(), "empty results are invalid");
        let mut with_failure = report.clone();
        with_failure.failures.push(EngineFailure {
            engine: "x".into(),
            error: "y".into(),
        });
        assert!(!with_failure.is_valid());
    }

    #[test]
    fn unknown_engine_is_a_hard_error_not_a_skip() {
        let tempdir = tempfile::tempdir().unwrap();
        let result = create_engine("no-such-engine", tempdir.path());
        assert!(result.is_err(), "unknown engine must be an error");
    }

    #[test]
    fn checksum_mismatch_detection_is_hard_failure_data() {
        let make = |workload: &str, checksum: u64, engine: &str| BenchResult {
            engine: engine.into(),
            workload: workload.into(),
            operation_unit: "query".into(),
            operations: 1,
            rows_returned: 1,
            total_ms: 1.0,
            checksum_overhead_ms: 0.0,
            ops_per_sec: 1.0,
            rows_per_sec: 1.0,
            mean_us_per_operation: 1.0,
            p50_us_per_operation: 1.0,
            p95_us_per_operation: 1.0,
            p99_us_per_operation: 1.0,
            checksum,
            notes: String::new(),
        };
        let consistent = vec![make("point_select", 42, "a"), make("point_select", 42, "b")];
        assert!(checksum_mismatches(&consistent).is_empty());
        let divergent = vec![make("point_select", 42, "a"), make("point_select", 43, "b")];
        assert_eq!(checksum_mismatches(&divergent), vec!["point_select"]);
    }
}
