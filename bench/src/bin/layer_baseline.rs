//! G07 layer harness and workload grid. Produces one sealed, versioned JSON
//! report (see `g07::report`) with a run manifest, per-layer samples and a
//! record for every grid point (ran, skipped with a reason, or failed).
//!
//! ```text
//! python -B review/roadmap/check.py bench 1800 run --locked --release --bin layer_baseline -- \
//!     --out <unused-absolute-json-path> [--quick] [--seed N] [--rows N] [--ops N] [--warmup N]
//!     [--backend file|memory] [--layers redb,orderedkv,transaction,rowstore,physical,session,wire]
//!     [--txn-rows N] [--workers N] [--pace OPS_PER_S] [--streamed]
//!     [--axis size,projection,...] [--point axis=value,...] [--grid-all] [--no-matrix]
//!     [--list-grid]
//! ```
//!
//! Without grid flags the default is the layer matrix: a PK point read and
//! the write chain through every layer, each with a `close` and a distinct
//! `end_to_end` variant. `--quick` shrinks sizes and adds the small grid
//! sample. Existing output files are never overwritten.

use std::collections::BTreeMap;
use std::process::ExitCode;

use g07::grid::{self, Selection};
use g07::layers::Env;
use g07::manifest::build_manifest;
use g07::points::{ALL_LAYERS, pk_matrix, rows_default};
use g07::report::*;
use g07::runner::Ctx;

#[global_allocator]
static ALLOC: g07::alloc::CountingAlloc = g07::alloc::CountingAlloc;

fn fail(message: &str) -> ExitCode {
    eprintln!("error: {message}");
    ExitCode::from(64)
}

struct Args {
    out: Option<String>,
    quick: bool,
    seed: u64,
    rows: Option<u64>,
    ops: Option<usize>,
    warmup: Option<usize>,
    file: bool,
    layers: Vec<Layer>,
    txn_rows: usize,
    workers: usize,
    pace: Option<f64>,
    streamed: bool,
    selection: Selection,
    no_matrix: bool,
    list_grid: bool,
    pair: Option<(u32, String, u8)>,
}

fn parse() -> Result<Args, String> {
    let mut a = Args {
        out: None,
        quick: false,
        seed: 0x5452_4958_4442_2026,
        rows: None,
        ops: None,
        warmup: None,
        file: true,
        layers: ALL_LAYERS.to_vec(),
        txn_rows: 1,
        workers: 4,
        pace: None,
        streamed: false,
        selection: Selection::default(),
        no_matrix: false,
        list_grid: false,
        pair: None,
    };
    let (mut pair_index, mut role, mut order) = (None, None, None);
    let mut it = std::env::args().skip(1);
    let need = |it: &mut std::iter::Skip<std::env::Args>, flag: &str| {
        it.next().ok_or(format!("{flag} needs a value"))
    };
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--out" => a.out = Some(need(&mut it, &arg)?),
            "--quick" => a.quick = true,
            "--seed" => a.seed = need(&mut it, &arg)?.parse().map_err(|_| "bad --seed")?,
            "--rows" => a.rows = Some(need(&mut it, &arg)?.parse().map_err(|_| "bad --rows")?),
            "--ops" => a.ops = Some(need(&mut it, &arg)?.parse().map_err(|_| "bad --ops")?),
            "--warmup" => {
                a.warmup = Some(need(&mut it, &arg)?.parse().map_err(|_| "bad --warmup")?)
            }
            "--backend" => {
                a.file = match need(&mut it, &arg)?.as_str() {
                    "file" => true,
                    "memory" => false,
                    other => return Err(format!("unknown backend {other}")),
                }
            }
            "--layers" => {
                a.layers = need(&mut it, &arg)?
                    .split(',')
                    .map(|n| Layer::parse(n).ok_or(format!("unknown layer {n}")))
                    .collect::<Result<_, _>>()?
            }
            "--txn-rows" => {
                a.txn_rows = need(&mut it, &arg)?.parse().map_err(|_| "bad --txn-rows")?
            }
            "--workers" => a.workers = need(&mut it, &arg)?.parse().map_err(|_| "bad --workers")?,
            "--pace" => {
                let v: f64 = need(&mut it, &arg)?.parse().map_err(|_| "bad --pace")?;
                if !(v.is_finite() && v > 0.0) {
                    return Err(
                        "--pace must be a finite rate greater than 0 (operations per second)"
                            .into(),
                    );
                }
                a.pace = Some(v)
            }
            "--streamed" => a.streamed = true,
            "--axis" => a
                .selection
                .axes
                .extend(need(&mut it, &arg)?.split(',').map(str::to_string)),
            "--point" => a
                .selection
                .points
                .extend(need(&mut it, &arg)?.split(',').map(str::to_string)),
            "--grid-all" => a.selection.all = true,
            "--no-matrix" => a.no_matrix = true,
            "--list-grid" => a.list_grid = true,
            "--pair-index" => {
                pair_index = Some(
                    need(&mut it, &arg)?
                        .parse::<u32>()
                        .map_err(|_| "bad --pair-index")?,
                )
            }
            "--role" => role = Some(need(&mut it, &arg)?),
            "--order" => {
                order = Some(
                    need(&mut it, &arg)?
                        .parse::<u8>()
                        .map_err(|_| "bad --order")?,
                )
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if let (Some(i), Some(r), Some(o)) = (pair_index, role, order) {
        if r != "baseline" && r != "candidate" {
            return Err("--role must be baseline or candidate".into());
        }
        a.pair = Some((i, r, o));
    }
    a.selection.quick = a.quick;
    Ok(a)
}

fn main() -> ExitCode {
    let args = match parse() {
        Ok(a) => a,
        Err(e) => return fail(&e),
    };
    let points = grid::grid();
    let known: Vec<String> = points.iter().map(|p| p.id()).collect();
    let axes: Vec<&str> = points.iter().map(|p| p.axis).collect();
    for p in &args.selection.points {
        if !known.contains(p) {
            return fail(&format!("unknown grid point '{p}' (see --list-grid)"));
        }
    }
    for a in &args.selection.axes {
        if !axes.contains(&a.as_str()) {
            return fail(&format!("unknown axis '{a}' (see --list-grid)"));
        }
    }
    if args.list_grid {
        print!("{}", grid::list(&points));
        return ExitCode::SUCCESS;
    }
    let Some(out) = args.out.clone() else {
        return fail("--out PATH is required");
    };
    let out = std::path::PathBuf::from(out);
    if out.exists() {
        return fail(&format!(
            "{} exists; refusing to overwrite results",
            out.display()
        ));
    }
    g07::alloc::set_role(g07::alloc::Role::Harness);

    let quick = args.quick;
    let env = Env {
        seed: args.seed,
        file: args.file,
        warmup: args.warmup.unwrap_or(if quick { 10 } else { 100 }),
        ops: args.ops.unwrap_or(if quick { 40 } else { 500 }),
        pace: args.pace,
        streamed: args.streamed,
    };
    let mut ctx = match Ctx::new(env, quick) {
        Ok(c) => c,
        Err(e) => return fail(&format!("{e:#}")),
    };
    ctx.txn_rows = args.txn_rows;
    ctx.workers = args.workers;
    let rows = args.rows.unwrap_or_else(|| rows_default(&ctx));

    // ---- layer matrix
    let explicit_grid =
        args.selection.all || !args.selection.axes.is_empty() || !args.selection.points.is_empty();
    if !args.no_matrix && (!explicit_grid || quick) {
        eprintln!("layer matrix: PK read over {} rows", rows);
        let extra = BTreeMap::new();
        if let Err(e) = pk_matrix(
            &mut ctx,
            rows,
            &args.layers,
            &[Variant::Close, Variant::EndToEnd],
            &extra,
        ) {
            ctx.fail("layer matrix: pk_read", &e);
        }
        eprintln!(
            "layer matrix: write chain, {} row(s) per transaction",
            args.txn_rows
        );
        if let Err(e) = g07::runner::write_layers(&mut ctx, &args.layers, args.txn_rows, &extra) {
            ctx.fail("layer matrix: write_chain", &e);
        }
    }

    // ---- grid
    grid::execute(&mut ctx, &points, &args.selection);

    // ---- report
    let datasets: Vec<DatasetEntry> = ctx.datasets.values().cloned().collect();
    let mut comparable = BTreeMap::new();
    comparable.insert(
        "backend".to_string(),
        if args.file { "file" } else { "memory" }.to_string(),
    );
    comparable.insert("ops".into(), ctx.env.ops.to_string());
    comparable.insert("warmup".into(), ctx.env.warmup.to_string());
    comparable.insert("rows".into(), rows.to_string());
    comparable.insert("txn_rows".into(), args.txn_rows.to_string());
    comparable.insert("workers".into(), args.workers.to_string());
    comparable.insert(
        "pace".into(),
        args.pace
            .map(|p| p.to_string())
            .unwrap_or_else(|| "closed_loop".into()),
    );
    comparable.insert("streamed".into(), args.streamed.to_string());
    comparable.insert(
        "layers".into(),
        args.layers
            .iter()
            .map(|l| format!("{l:?}"))
            .collect::<Vec<_>>()
            .join(","),
    );
    comparable.insert(
        "grid_selection".into(),
        format!(
            "axes={:?};points={:?};all={};quick={};matrix={}",
            args.selection.axes, args.selection.points, args.selection.all, quick, !args.no_matrix
        ),
    );
    let mut manifest = build_manifest("layer_baseline", args.seed, datasets, quick, comparable);
    if let Some((i, role, order)) = args.pair.clone() {
        manifest.pair = Some(PairInfo {
            pair_index: i,
            role,
            order,
        });
    }
    let mut report = Report {
        schema_version: SCHEMA_VERSION,
        kind: REPORT_KIND.into(),
        manifest,
        grid: std::mem::take(&mut ctx.grid),
        unavailable: std::mem::take(&mut ctx.unavailable),
        samples: std::mem::take(&mut ctx.samples),
        integrity: None,
    };
    report.seal();
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    if let Err(e) = std::fs::write(&out, report.to_json()) {
        return fail(&format!("cannot write {}: {e}", out.display()));
    }
    println!(
        "{:<12} {:<34} {:<10} {:>7} {:>10} {:>10} {:>10} {:>12}",
        "layer", "workload", "variant", "ops", "p50_ns", "p99_ns", "ops/s", "checksum"
    );
    for s in &report.samples {
        println!(
            "{:<12} {:<34} {:<10} {:>7} {:>10} {:>10} {:>10.0} {:>12}",
            format!("{:?}", s.layer),
            s.workload,
            format!("{:?}", s.variant),
            s.ops,
            s.latency.p50_ns,
            s.latency.p99_ns,
            s.achieved_ops_per_s,
            if s.checksum.ok { "ok" } else { "MISMATCH" }
        );
    }
    // The tool must be able to read what it wrote.
    match g07::compare::load_report(&out) {
        Ok(r) => eprintln!(
            "wrote and re-validated {} ({} samples, {} unavailable records)",
            out.display(),
            r.samples.len(),
            r.unavailable.len()
        ),
        Err(e) => {
            eprintln!("error: written report fails validation: {e}");
            return ExitCode::from(2);
        }
    }
    if !ctx.failures.is_empty() {
        eprintln!("{} failure(s):", ctx.failures.len());
        for f in &ctx.failures {
            eprintln!("  {f}");
        }
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}
