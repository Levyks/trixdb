mod engines;

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use engines::{AccountRow, BenchEngine, QueryOutcome, available_engines, create_engine};
use serde::Serialize;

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
}

fn main() -> Result<()> {
    let config = parse_args()?;
    let report = run_report(&config);
    print_markdown(&report);
    if let Some(path) = &config.out {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, serde_json::to_string_pretty(&report)? + "\n")?;
        eprintln!("wrote {}", path.display());
    }
    if report.results.is_empty() {
        return Err(anyhow!("no benchmark engine completed successfully"));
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
    if config.rows == 0 || config.batch_size == 0 {
        return Err(anyhow!("rows and batch-size must be non-zero"));
    }
    Ok(config)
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
         --aggregate-ops, --write-ops, --join-ops\n",
        available_engines().join(",")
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
    BenchReport {
        schema_version: 1,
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
    }
}

fn run_engine(kind: &str, config: &Config) -> Result<Vec<BenchResult>> {
    let tempdir = tempfile::tempdir().context("create benchmark temporary directory")?;
    let root = tempdir.path().join(kind);
    let mut engine = create_engine(kind, &root)?;
    engine.setup()?;
    let rows = generate_rows(config.rows);
    let out = vec![
        bench_bulk_insert(engine.as_mut(), &rows, config)?,
        bench_point_select(engine.as_mut(), config)?,
        bench_range_scan(engine.as_mut(), config)?,
        bench_branch_scan(engine.as_mut(), config)?,
        bench_aggregate(engine.as_mut(), config)?,
        bench_transfer_txns(engine.as_mut(), config)?,
        bench_join_audit(engine.as_mut(), config)?,
    ];
    engine.checkpoint()?;
    drop(engine);
    Ok(out)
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
            engine.insert_account(row)?;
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
        rows.len() as u64,
    ))
}

fn bench_point_select(engine: &mut dyn BenchEngine, config: &Config) -> Result<BenchResult> {
    let mut latencies = Vec::with_capacity(config.point_ops);
    let mut outcome = QueryOutcome::default();
    let wall = Instant::now();
    for operation in 0..config.point_ops {
        let id = pick_id(operation, config.rows, 0x11) as i64;
        let started = Instant::now();
        let one = engine.point_select(id)?;
        latencies.push(started.elapsed());
        if one.rows != 1 {
            return Err(anyhow!(
                "point select for id {id} returned {} rows instead of 1",
                one.rows
            ));
        }
        outcome.absorb(one);
    }
    let elapsed = wall.elapsed();
    Ok(finish_result(
        engine,
        "point_select",
        "select",
        config.point_ops as u64,
        outcome.rows,
        latencies,
        elapsed,
        outcome.checksum,
    ))
}

fn bench_range_scan(engine: &mut dyn BenchEngine, config: &Config) -> Result<BenchResult> {
    let width = 100.min(config.rows) as i64;
    let max_start = (config.rows as i64 - width).max(0);
    let mut latencies = Vec::with_capacity(config.scan_ops);
    let mut outcome = QueryOutcome::default();
    let wall = Instant::now();
    for operation in 0..config.scan_ops {
        let start = (pick_id(operation, max_start.max(1) as usize, 0x22) as i64).min(max_start) + 1;
        let end = start + width;
        let started = Instant::now();
        let scan = engine.range_scan(start, end)?;
        latencies.push(started.elapsed());
        outcome.absorb(scan);
    }
    let elapsed = wall.elapsed();
    Ok(finish_result(
        engine,
        "range_scan_100_rows",
        "query",
        config.scan_ops as u64,
        outcome.rows,
        latencies,
        elapsed,
        outcome.checksum,
    ))
}

fn bench_branch_scan(engine: &mut dyn BenchEngine, config: &Config) -> Result<BenchResult> {
    let mut latencies = Vec::with_capacity(config.scan_ops);
    let mut outcome = QueryOutcome::default();
    let wall = Instant::now();
    for operation in 0..config.scan_ops {
        let branch = (operation % 100) as i64;
        let started = Instant::now();
        let scan = engine.branch_scan(branch)?;
        latencies.push(started.elapsed());
        outcome.absorb(scan);
    }
    let elapsed = wall.elapsed();
    Ok(finish_result(
        engine,
        "index_branch_scan",
        "query",
        config.scan_ops as u64,
        outcome.rows,
        latencies,
        elapsed,
        outcome.checksum,
    ))
}

fn bench_aggregate(engine: &mut dyn BenchEngine, config: &Config) -> Result<BenchResult> {
    let mut latencies = Vec::with_capacity(config.aggregate_ops);
    let mut outcome = QueryOutcome::default();
    let wall = Instant::now();
    for _ in 0..config.aggregate_ops {
        let started = Instant::now();
        let scan = engine.aggregate_accounts()?;
        latencies.push(started.elapsed());
        outcome.absorb(scan);
    }
    let elapsed = wall.elapsed();
    Ok(finish_result(
        engine,
        "aggregate_group_by",
        "query",
        config.aggregate_ops as u64,
        outcome.rows,
        latencies,
        elapsed,
        outcome.checksum,
    ))
}

fn bench_transfer_txns(engine: &mut dyn BenchEngine, config: &Config) -> Result<BenchResult> {
    let mut latencies = Vec::with_capacity(config.write_ops);
    let mut affected = 0u64;
    let wall = Instant::now();
    for operation in 0..config.write_ops {
        let first = pick_id(operation, config.rows, 0x33) as i64;
        let mut second = pick_id(operation, config.rows, 0x44) as i64;
        if second == first {
            second = second % config.rows as i64 + 1;
        }
        let amount = (operation % 997 + 1) as i64;
        let audit_id = operation as i64 + 1;
        let started = Instant::now();
        engine.begin()?;
        affected += engine.update_balance(first, amount)?;
        affected += engine.update_balance(second, -amount)?;
        affected += engine.insert_audit(audit_id, first, amount)?;
        engine.commit()?;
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
        affected,
    ))
}

fn bench_join_audit(engine: &mut dyn BenchEngine, config: &Config) -> Result<BenchResult> {
    let mut latencies = Vec::with_capacity(config.join_ops);
    let mut outcome = QueryOutcome::default();
    let wall = Instant::now();
    for operation in 0..config.join_ops {
        let branch = (operation % 100) as i64;
        let started = Instant::now();
        let scan = engine.join_audit_count(branch)?;
        latencies.push(started.elapsed());
        outcome.absorb(scan);
    }
    let elapsed = wall.elapsed();
    Ok(finish_result(
        engine,
        "join_audit_count",
        "query",
        config.join_ops as u64,
        outcome.rows,
        latencies,
        elapsed,
        outcome.checksum,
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

fn pick_id(operation: usize, rows: usize, salt: u64) -> usize {
    if rows <= 1 {
        return 0;
    }
    let mut x = (operation as u64)
        .wrapping_add(salt)
        .wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^= x >> 31;
    (x as usize) % rows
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

    let mut checksums: BTreeMap<(&str, u64), Vec<&str>> = BTreeMap::new();
    for result in &report.results {
        checksums
            .entry((result.workload.as_str(), result.checksum))
            .or_default()
            .push(result.engine.as_str());
    }
    let mut inconsistent = BTreeMap::new();
    for ((workload, _), engines) in checksums {
        inconsistent
            .entry(workload)
            .or_insert_with(Vec::new)
            .push(engines.len());
    }
    let mismatches = inconsistent
        .iter()
        .filter_map(|(workload, groups)| {
            let total_groups = groups.len();
            (total_groups > 1).then_some(*workload)
        })
        .collect::<Vec<_>>();
    if !mismatches.is_empty() {
        eprintln!(
            "warning: checksum groups differ for workloads: {}",
            mismatches.join(", ")
        );
    }
}
