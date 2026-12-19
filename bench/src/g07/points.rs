//! Executable grid points: one function per axis value.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier};

use anyhow::{Result, anyhow, bail, ensure};
use sha2::{Digest, Sha256};
use trixdb_core::{Number, Value};
use trixdb_sql::{Engine, IsolationLevel, Outcome, Session};

use crate::data::*;
use crate::fixture::*;
use crate::layers::*;
use crate::report::*;
use crate::rig::*;
use crate::runner::*;

/// A deferred check run against the session after a point completes.
type Verify = Box<dyn FnOnce(&mut Session) -> Result<()>>;

pub const ALL_LAYERS: [Layer; 7] = Layer::ALL;
pub const SQL_LAYERS: [Layer; 4] = [
    Layer::RowStore,
    Layer::Physical,
    Layer::Session,
    Layer::Wire,
];

fn params(pairs: &[(&str, String)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect()
}

fn wire_for(
    ctx: &mut Ctx,
    dataset: &str,
    rows: u64,
    layers: &[Layer],
) -> Result<Option<Arc<WireHandle>>> {
    if !layers.contains(&Layer::Wire) {
        return Ok(None);
    }
    #[cfg(feature = "wire")]
    {
        Ok(Some(wire_fixture(ctx, dataset, rows)?))
    }
    #[cfg(not(feature = "wire"))]
    {
        let _ = (ctx, dataset, rows);
        Ok(None)
    }
}

fn push_all(ctx: &mut Ctx, samples: Vec<Sample>) {
    for s in samples {
        ctx.push(s);
    }
}

/// Scan operations return up to thousands of rows; keep their count modest.
fn with_ops<T>(ctx: &mut Ctx, ops: usize, f: impl FnOnce(&mut Ctx) -> T) -> T {
    let saved = (ctx.env.ops, ctx.env.warmup);
    ctx.env.ops = ctx.env.ops.min(ops).max(2);
    ctx.env.warmup = ctx.env.warmup.min(ops / 2 + 1);
    let r = f(ctx);
    (ctx.env.ops, ctx.env.warmup) = saved;
    r
}

pub fn pk_matrix(
    ctx: &mut Ctx,
    rows: u64,
    layers: &[Layer],
    variants: &[Variant],
    extra: &BTreeMap<String, String>,
) -> Result<()> {
    let fix = read_fixture(ctx, "pk", rows)?;
    let wire = wire_for(ctx, "pk", rows, layers)?;
    let table = fix.table("g07_pk")?;
    let plan = pk_plan(&ctx.env, &table, rows);
    let samples = read_layers(ctx, &fix, &plan, layers, variants, wire, extra);
    push_all(ctx, samples);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn scan_matrix(
    ctx: &mut Ctx,
    cols: usize,
    rows: u64,
    proj: &[usize],
    pct: i64,
    layers: &[Layer],
    variants: &[Variant],
    extra: &BTreeMap<String, String>,
) -> Result<()> {
    let dataset = format!("wide{cols}");
    let fix = read_fixture(ctx, &dataset, rows)?;
    let wire = wire_for(ctx, &dataset, rows, layers)?;
    let plan = scan_plan(&ctx.env, cols, rows, proj, pct);
    let mut extra = extra.clone();
    extra.insert("survivor_pct".into(), pct.to_string());
    extra.insert(
        "projected_columns".into(),
        format!("{}/{}", proj.len(), cols),
    );
    let samples = with_ops(ctx, 40, |ctx| {
        read_layers(ctx, &fix, &plan, layers, variants, wire, &extra)
    });
    push_all(ctx, samples);
    Ok(())
}

pub fn rows_default(ctx: &Ctx) -> u64 {
    if ctx.quick { 2_000 } else { 10_000 }
}

// ---------------- size ----------------

pub fn size_point(ctx: &mut Ctx, rows: u64) -> Result<()> {
    let extra = params(&[("axis_size", rows.to_string())]);
    pk_matrix(
        ctx,
        rows,
        &ALL_LAYERS,
        &[Variant::Close, Variant::EndToEnd],
        &extra,
    )?;
    let proj: Vec<usize> = vec![0, 2, 3];
    scan_matrix(
        ctx,
        12,
        rows,
        &proj,
        10,
        &SQL_LAYERS,
        &[Variant::Close],
        &extra,
    )
}

// ---------------- projection ----------------

pub fn projection_point(ctx: &mut Ctx, name: &str) -> Result<()> {
    let rows = rows_default(ctx);
    let extra = params(&[("axis_projection", name.to_string())]);
    let (cols, proj, pct): (usize, Vec<usize>, i64) = match name {
        "2of12" => (12, vec![0, 2], 10),
        "3of64" => (64, vec![0, 2, 40], 10),
        "all12" => (12, (0..12).collect(), 10),
        "all64" => (64, (0..64).collect(), 10),
        "surv0" => (12, vec![0, 2, 3], 0),
        "surv1" => (12, vec![0, 2, 3], 1),
        "surv10" => (12, vec![0, 2, 3], 10),
        "surv50" => (12, vec![0, 2, 3], 50),
        "surv100" => (12, vec![0, 2, 3], 100),
        other => bail!("unknown projection point {other}"),
    };
    scan_matrix(
        ctx,
        cols,
        rows,
        &proj,
        pct,
        &SQL_LAYERS,
        &[Variant::Close],
        &extra,
    )
}

// ---------------- numeric ----------------

fn num_load(ctx: &mut Ctx, engine: &Engine, rows: u64) -> Result<()> {
    let mut s = open_session(engine, IsolationLevel::ReadCommitted, true)?;
    s.execute(&num_ddl_oracle(), &[])?;
    let marks: Vec<String> = (1..=10).map(|i| format!(":{i}")).collect();
    insert_all(
        &mut s,
        &format!("INSERT INTO g07_num VALUES ({})", marks.join(", ")),
        (1..=rows as i64)
            .map(|id| num_row(ctx.env.seed, id))
            .collect(),
    )?;
    s.commit()?;
    ctx.dataset(num_rows_dataset(ctx.env.seed, rows));
    Ok(())
}

fn num_plan(
    env: &Env,
    rows: u64,
    cols: &[usize],
    names: &[&str],
    table: &str,
    expected_of: impl Fn(i64) -> Vec<Value>,
) -> ReadPlan {
    let mut sink = 0u64;
    let mut count = 0u64;
    for id in 1..=rows as i64 {
        let row = num_row(env.seed, id);
        if matches!(row[1], Value::Int64(sel) if sel < 50) {
            count += 1;
            sink = sink.wrapping_add(fold_row(&expected_of(id)));
        }
    }
    let _ = cols;
    ReadPlan {
        name: format!("scan_{table}_{}", names.join("+")),
        table: table.into(),
        sql: format!("SELECT {} FROM {table} WHERE sel < 50", names.join(", ")),
        params: Arc::new(vec![vec![]]),
        proj: cols.to_vec(),
        out_text: vec![false; cols.len()],
        preds: Arc::new(vec![Some(BoundCmp::lt(1, 50))]),
        ncols: 10,
        keys: None,
        residual_lt: Some((1, 50)),
        expected_sink: 0,
        one_sink: Some(sink),
        rows_per_op: count,
    }
}

struct BoundCmp;
impl BoundCmp {
    fn lt(col: usize, v: i64) -> trixdb_ir::expr::BoundExpr {
        use trixdb_ir::expr::BoundExpr;
        BoundExpr::binary(
            BoundExpr::column(col, trixdb_core::DataType::Int64, String::new()),
            trixdb_ir::BinaryOp::Lt,
            BoundExpr::literal(Value::Int64(v)),
        )
    }
}

pub fn numeric_point(ctx: &mut Ctx, name: &str) -> Result<()> {
    let rows = rows_default(ctx);
    let seed = ctx.env.seed;
    if name == "unsigned" {
        return unsigned_point(ctx, rows);
    }
    let (cols, names): (Vec<usize>, Vec<&str>) = match name {
        "signed" => (vec![2], vec!["c_signed"]),
        "dec_int" => (vec![3], vec!["c_dec_int"]),
        "dec_frac" => (vec![4], vec!["c_dec_frac"]),
        "text" => (vec![5], vec!["c_text"]),
        "time" => (vec![6], vec!["c_time"]),
        "mixed_widths" => (vec![7, 8, 2], vec!["c_w16", "c_w32", "c_signed"]),
        other => bail!("unknown numeric point {other}"),
    };
    let dir = ctx.scratch.unique_dir(&format!("num-{name}"))?;
    let engine = open_engine(ctx.env.file, &dir, "engine.redb")?;
    num_load(ctx, &engine, rows)?;
    let proj = cols.clone();
    let plan = num_plan(&ctx.env, rows, &cols, &names, "g07_num", |id| {
        let row = num_row(seed, id);
        proj.iter().map(|&c| row[c].clone()).collect()
    });
    let schema = open_session(&engine, IsolationLevel::ReadCommitted, true)?
        .config()
        .schema
        .clone();
    let fix = Arc::new(ReadFix {
        engine,
        schema,
        rows,
        raw: std::sync::OnceLock::new(),
        dir,
        file: ctx.env.file,
    });
    let extra = params(&[("axis_numeric", name.to_string())]);
    {
        let layer = Layer::Wire;
        ctx.skip(Some(layer), &plan.name, "wire sink converts only integer and text columns; decimal/time/float columns need an oracle-rs value decoder in the sink", Some("typed oracle-rs row decoder in bench"));
    }
    let samples = with_ops(ctx, 40, |ctx| {
        read_layers(
            ctx,
            &fix,
            &plan,
            &[Layer::RowStore, Layer::Physical, Layer::Session],
            &[Variant::Close],
            None,
            &extra,
        )
    });
    push_all(ctx, samples);
    Ok(())
}

fn unsigned_point(ctx: &mut Ctx, rows: u64) -> Result<()> {
    let seed = ctx.env.seed;
    let dir = ctx.scratch.unique_dir("num-unsigned")?;
    let engine = open_engine(ctx.env.file, &dir, "engine.redb")?;
    let mut s = engine.session(trixdb_sql::SessionConfig {
        autocommit: true,
        ..trixdb_sql::SessionConfig::mysql()
    });
    s.execute(NUM_DDL_UNSIGNED, &[])?;
    let all: Vec<Vec<Value>> = (1..=rows as i64)
        .map(|id| {
            let (i, sel, u) = numu_row(seed, id);
            vec![
                Value::Int64(i),
                Value::Int64(sel),
                Value::Decimal(Number::from_i128_with_scale(u as i128, 0)),
            ]
        })
        .collect();
    insert_all(&mut s, "INSERT INTO g07_numu VALUES (?, ?, ?)", all)?;
    s.commit()?;
    ctx.dataset(numu_dataset(seed, rows));
    let (mut count, mut one) = (0u64, 0u64);
    for id in 1..=rows as i64 {
        let (_, sel, u) = numu_row(seed, id);
        if sel < 50 {
            count += 1;
            one = one.wrapping_add(fold_row(&[Value::Decimal(Number::from_i128_with_scale(
                u as i128, 0,
            ))]));
        }
    }
    let plan = ReadPlan {
        name: "scan_g07_numu_c_unsigned".into(),
        table: "g07_numu".into(),
        sql: "SELECT c_unsigned FROM g07_numu WHERE sel < 50".into(),
        params: Arc::new(vec![vec![]]),
        proj: vec![2],
        out_text: vec![false],
        preds: Arc::new(vec![None]),
        ncols: 3,
        keys: None,
        residual_lt: Some((1, 50)),
        expected_sink: 0,
        one_sink: Some(one),
        rows_per_op: count,
    };
    let env = ctx.env.clone();
    let (w, c) = {
        let session = engine.session(trixdb_sql::SessionConfig {
            autocommit: true,
            ..trixdb_sql::SessionConfig::mysql()
        });
        // MySQL sessions start in REPEATABLE READ, read from one snapshot.
        ensure!(
            session.isolation_level() == IsolationLevel::RepeatableRead,
            "mysql session isolation read back {:?}",
            session.isolation_level()
        );
        session_read_worker_raw(&env, &plan, session)?
    };
    let sample = with_ops(ctx, 40, |ctx| {
        measure(
            ctx,
            Layer::Session,
            &plan.name,
            Variant::Close,
            params(&[
                ("axis_numeric", "unsigned".into()),
                ("dialect", "mysql".into()),
                ("rows", rows.to_string()),
            ]),
            vec![w],
            c,
            plan.one_sink.unwrap().wrapping_mul(ctx.env.ops as u64),
            vec!["BIGINT UNSIGNED column created and read through a MySQL-dialect session".into()],
            Some(NO_COMMIT_PATH),
            false,
        )
    })?;
    ctx.push(sample);
    Ok(())
}

// ---------------- writes ----------------

pub fn writes_rows_point(ctx: &mut Ctx, txn_rows: usize) -> Result<()> {
    let layers: Vec<Layer> = Layer::ALL
        .into_iter()
        .filter(|l| *l != Layer::Wire || txn_rows <= 100)
        .collect();
    if txn_rows > 100 {
        ctx.skip(Some(Layer::Wire), &format!("write_chain_rows{txn_rows}"), "oracle-rs issues one round trip per row; > 100 rows per transaction measures client round trips, not the wire layer", Some("batch execute in the client or a wire array-DML path"));
    }
    let cap = match txn_rows {
        0..=10 => usize::MAX,
        11..=100 => 200,
        101..=1000 => 40,
        _ => 8,
    };
    let extra = params(&[("axis_writes", format!("rows{txn_rows}"))]);
    with_ops(ctx, cap, |ctx| write_layers(ctx, &layers, txn_rows, &extra))
}

const WX_COLS: &str = "id INTEGER PRIMARY KEY, grp INTEGER, v INTEGER, s VARCHAR2(24), x1 INTEGER, x2 INTEGER, x3 INTEGER, x4 INTEGER, x5 INTEGER, x6 INTEGER, x7 INTEGER, x8 INTEGER";
const WX_INSERT: &str =
    "INSERT INTO g07_wx VALUES (:1, :2, :3, :4, :5, :6, :7, :8, :9, :10, :11, :12)";

fn wx_row(seed: u64, id: i64) -> Vec<Value> {
    let mut row = pk_row(seed, id).to_vec();
    for k in 1..=8u64 {
        row.push(Value::Int64(
            (hash64(seed ^ (0x300 + k), id as u64) % 1000) as i64,
        ));
    }
    row
}

fn wx_ddl(variant: &str) -> Result<Vec<String>> {
    let mut d = Vec::new();
    match variant {
        "fk" => {
            d.push("CREATE TABLE g07_wp (id INTEGER PRIMARY KEY)".to_string());
            d.push(format!("CREATE TABLE g07_wx ({WX_COLS}, CONSTRAINT g07_wx_fk FOREIGN KEY (grp) REFERENCES g07_wp (id))"));
        }
        _ => d.push(format!("CREATE TABLE g07_wx ({WX_COLS})")),
    }
    match variant {
        "idx0" | "fk" | "trigger_unrelated" | "trigger_active" => {}
        "idx2" => {
            (1..=2).for_each(|k| d.push(format!("CREATE INDEX g07_wx_x{k} ON g07_wx (x{k})")))
        }
        "idx8" => {
            (1..=8).for_each(|k| d.push(format!("CREATE INDEX g07_wx_x{k} ON g07_wx (x{k})")))
        }
        "unique" => d.push("CREATE UNIQUE INDEX g07_wx_s ON g07_wx (s)".into()),
        other => bail!("unknown write variant {other}"),
    }
    match variant {
        "trigger_unrelated" => {
            d.push("CREATE TABLE g07_wo (id INTEGER PRIMARY KEY)".into());
            d.push("CREATE OR REPLACE TRIGGER g07_wo_trg BEFORE INSERT ON g07_wo FOR EACH ROW BEGIN NULL; END;".into());
        }
        "trigger_active" => d.push("CREATE OR REPLACE TRIGGER g07_wx_trg BEFORE INSERT ON g07_wx FOR EACH ROW BEGIN NULL; END;".into()),
        _ => {}
    }
    Ok(d)
}

/// Session-level insert chain over a table shaped by `variant`.
pub fn write_variant_point(ctx: &mut Ctx, variant: &str) -> Result<()> {
    let txn_rows = 100usize;
    let total = ctx.env.warmup + ctx.env.ops;
    let seed = ctx.env.seed;
    let dir = ctx.scratch.unique_dir(&format!("wx-{variant}"))?;
    let engine = open_engine(ctx.env.file, &dir, "engine.redb")?;
    let mut setup = open_session(&engine, IsolationLevel::ReadCommitted, true)?;
    ddl(&mut setup, &wx_ddl(variant)?)?;
    if variant == "fk" {
        insert_all(
            &mut setup,
            "INSERT INTO g07_wp VALUES (:1)",
            (0..100).map(|g| vec![Value::Int64(g)]).collect(),
        )?;
    }
    let mut session = open_session(&engine, IsolationLevel::ReadCommitted, false)?;
    let prepared = session.prepare(WX_INSERT)?;
    let rows_per = txn_rows;
    let batches: Vec<Vec<Vec<Value>>> = (0..total)
        .map(|op| {
            (0..rows_per)
                .map(|r| wx_row(seed, WRITE_BASE_ID + (op * rows_per + r) as i64))
                .collect()
        })
        .collect();
    let expected_v: i64 = batches
        .iter()
        .flatten()
        .map(|r| value_i64(&r[2]).unwrap())
        .sum();
    let measured = ctx.env.ops * rows_per;
    let dataset_digest = hash_value_rows(batches.iter().flatten());
    ctx.dataset(DatasetEntry {
        name: format!("write_variant_{variant}"),
        rows: (total * rows_per) as u64,
        seed,
        schema_sql: wx_ddl(variant)?,
        sha256: dataset_digest,
    });
    let batches = Arc::new(batches);
    let b2 = batches.clone();
    let worker = SessionClosure {
        session,
        op: Box::new(move |s: &mut Session, i: usize| {
            s.execute_many(&prepared, &b2[i])
                .map_err(|e| anyhow!("{e}"))?;
            s.commit()?;
            Ok(OpOut::count(rows_per as u64, rows_per as u64))
        }),
    };
    let contract = contract(
        iso_label(IsolationLevel::ReadCommitted),
        Some(false),
        ctx.env.file,
        "prepared_execute_many",
        "none",
        rows_per as u64,
        "rows written (count); count and sum(v) verified through SQL after the run",
        &["isolation", "autocommit"],
    );
    let mut sample = measure(
        ctx,
        Layer::Session,
        "write_variant",
        Variant::Close,
        params(&[
            ("axis_writes", variant.to_string()),
            ("txn_rows", rows_per.to_string()),
            ("table", "g07_wx".into()),
        ]),
        vec![Box::new(worker)],
        contract,
        measured as u64,
        vec![],
        None,
        false,
    )?;
    let count = scalar_i64(&mut setup, "SELECT COUNT(*) FROM g07_wx")?;
    let sum = scalar_i64(&mut setup, "SELECT SUM(v) FROM g07_wx")?;
    if count != (total * rows_per) as i64 || sum != expected_v {
        sample.checksum.ok = false;
        sample.checksum.observed = "state_verification_failed".into();
        sample.notes.push(format!(
            "state: count {count} sum {sum}, expected count {} sum {expected_v}",
            total * rows_per
        ));
    } else {
        sample
            .notes
            .push("post-run SQL verification passed: count and sum(v) match the generator".into());
    }
    ctx.push(sample);
    for layer in [
        Layer::Redb,
        Layer::OrderedKv,
        Layer::Transaction,
        Layer::RowStore,
        Layer::Physical,
        Layer::Wire,
    ] {
        ctx.skip(Some(layer), &format!("write_variant:{variant}"), "constraint, foreign-key, secondary-index count and trigger variants are owned by the Session statement path; lower layers replay a fixed key set", Some("none: by design"));
    }
    Ok(())
}

// ---------------- partitions ----------------

const PT_INSERT: &str = "INSERT INTO g07_pt VALUES (:1, :2, :3)";
const DAY_MICROS: i64 = 86_400_000_000;
const PT_BASE: i64 = 1_700_000_000_000_000 - (1_700_000_000_000_000 % DAY_MICROS);

fn pt_row(seed: u64, id: i64, parts: u64) -> Vec<Value> {
    let day = (hash64(seed ^ 0x77, id as u64) % parts) as i64;
    vec![
        Value::Int64(id),
        Value::Timestamp(PT_BASE + day * DAY_MICROS + (id % 3_600) * 1_000_000),
        Value::Int64((hash64(seed ^ 0x78, id as u64) % 1_000_000) as i64),
    ]
}

fn pt_engine(
    ctx: &mut Ctx,
    name: &str,
    parts: u64,
    rows: u64,
    retention: Option<i64>,
) -> Result<(Engine, Session)> {
    let dir = ctx.scratch.unique_dir(&format!("pt-{name}"))?;
    let engine = open_engine(ctx.env.file, &dir, "engine.redb")?;
    let mut s = open_session(&engine, IsolationLevel::ReadCommitted, true)?;
    let retention_clause = retention
        .map(|d| format!(" RETENTION (NUMTODSINTERVAL({d}, 'DAY'))"))
        .unwrap_or_default();
    let ddl = format!(
        "CREATE TABLE g07_pt (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL, v INTEGER) PARTITION BY RANGE (ts) INTERVAL (NUMTODSINTERVAL(1, 'DAY')){retention_clause}"
    );
    s.execute(&ddl, &[])?;
    eprintln!("  pt: table created, loading {rows} rows over {parts} partitions");
    // Engine behavior (see README, "Partitioned insert cost"): inside ONE transaction every row that targets a
    // partition created earlier in that same transaction repeats the partition-creation path (counter commit,
    // new redb file, drop tombstone). Create each partition with its own committed first row, then bulk load
    // the rest against the refreshed catalog.
    let mut seen = std::collections::BTreeSet::new();
    let mut rest = Vec::new();
    for id in 1..=rows as i64 {
        let row = pt_row(ctx.env.seed, id, parts);
        let Value::Timestamp(ts) = row[1] else {
            unreachable!()
        };
        if seen.insert((ts - PT_BASE) / DAY_MICROS) {
            s.execute(PT_INSERT, &row)?;
            s.commit()?;
        } else {
            rest.push(row);
        }
    }
    insert_all(&mut s, PT_INSERT, rest)?;
    s.commit()?;
    let mut h = Sha256::new();
    for id in 1..=rows as i64 {
        for value in pt_row(ctx.env.seed, id, parts) {
            h.update(fold_value(&value).to_le_bytes());
        }
    }
    ctx.dataset(DatasetEntry {
        name: format!("partition_p{parts}_r{rows}"),
        rows,
        seed: ctx.env.seed,
        schema_sql: vec![ddl],
        sha256: h.finalize().iter().map(|b| format!("{b:02x}")).collect(),
    });
    eprintln!("  pt: loaded");
    Ok((engine, s))
}

/// Expected `(count, fold of v)` of rows with day in `[d0, d1)`.
fn pt_expected(seed: u64, parts: u64, rows: u64, d0: i64, d1: i64) -> (u64, u64) {
    let (mut n, mut sink) = (0u64, 0u64);
    for id in 1..=rows as i64 {
        let row = pt_row(seed, id, parts);
        let Value::Timestamp(ts) = row[1] else {
            unreachable!()
        };
        let day = (ts - PT_BASE) / DAY_MICROS;
        if day >= d0 && day < d1 {
            n += 1;
            sink = sink.wrapping_add(fold_row(&[row[2].clone()]));
        }
    }
    (n, sink)
}

pub fn partition_point(ctx: &mut Ctx, parts: u64, touch: &str) -> Result<()> {
    let rows = std::env::var("G07_PT_ROWS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or((parts * 10).clamp(100, 1_000));
    let (d0, d1) = match touch {
        "touch1" => (0, 1),
        "touch2" => {
            ensure!(parts >= 2, "touch2 needs at least 2 partitions");
            (0, 2)
        }
        _ => (0, parts as i64),
    };
    let name = format!("p{parts}-{touch}");
    let (engine, setup) = pt_engine(ctx, &name, parts, rows, None)?;
    let seed = ctx.env.seed;
    let (count, one) = pt_expected(seed, parts, rows, d0, d1);
    let lo = Value::Timestamp(PT_BASE + d0 * DAY_MICROS);
    let hi = Value::Timestamp(PT_BASE + d1 * DAY_MICROS);
    let sql = "SELECT v FROM g07_pt WHERE ts >= :1 AND ts < :2";
    let plan = ReadPlan {
        name: format!("partition_scan_p{parts}_{touch}"),
        table: "g07_pt".into(),
        sql: sql.into(),
        params: Arc::new(vec![vec![lo, hi]]),
        proj: vec![2],
        out_text: vec![false],
        preds: Arc::new(vec![None]),
        ncols: 3,
        keys: None,
        residual_lt: None,
        expected_sink: 0,
        one_sink: Some(one),
        rows_per_op: count,
    };
    let session = engine.session(trixdb_sql::SessionConfig {
        autocommit: true,
        ..trixdb_sql::SessionConfig::oracle()
    });
    let env = ctx.env.clone();
    let (w, c) = session_read_worker(
        &env,
        &plan,
        session,
        false,
        IsolationLevel::ReadCommitted,
        true,
    )?;
    drop(setup);
    let p = params(&[
        ("axis_partition", format!("p{parts}_{touch}")),
        ("partitions", parts.to_string()),
        ("touched_days", (d1 - d0).to_string()),
        ("rows", rows.to_string()),
    ]);
    let sample = with_ops(ctx, 40, |ctx| {
        measure(
            ctx,
            Layer::Session,
            &plan.name,
            Variant::Close,
            p,
            vec![w],
            c,
            plan.one_sink.unwrap().wrapping_mul(ctx.env.ops as u64),
            vec!["counters.plan.partitions_pruned shows the pruning the predicate achieved".into()],
            Some(NO_COMMIT_PATH),
            false,
        )
    })?;
    ctx.push(sample);
    Ok(())
}

/// A reader scans the newest partitions while another thread keeps running retention.
pub fn partition_retention_point(ctx: &mut Ctx) -> Result<()> {
    let parts = 20u64;
    let rows = std::env::var("G07_PT_ROWS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| rows_default(ctx));
    let (engine, setup) = pt_engine(ctx, "retention", parts, rows, Some(10))?;
    let seed = ctx.env.seed;
    // The newest 5 days stay inside the retention window for the whole run.
    let (d0, d1) = (parts as i64 - 5, parts as i64);
    let (count, one) = pt_expected(seed, parts, rows, d0, d1);
    let sql = "SELECT v FROM g07_pt WHERE ts >= :1 AND ts < :2";
    let plan = ReadPlan {
        name: "partition_scan_with_retention".into(),
        table: "g07_pt".into(),
        sql: sql.into(),
        params: Arc::new(vec![vec![
            Value::Timestamp(PT_BASE + d0 * DAY_MICROS),
            Value::Timestamp(PT_BASE + d1 * DAY_MICROS),
        ]]),
        proj: vec![2],
        out_text: vec![false],
        preds: Arc::new(vec![None]),
        ncols: 3,
        keys: None,
        residual_lt: None,
        expected_sink: 0,
        one_sink: Some(one),
        rows_per_op: count,
    };
    let session = engine.session(trixdb_sql::SessionConfig {
        autocommit: true,
        ..trixdb_sql::SessionConfig::oracle()
    });
    let env = ctx.env.clone();
    let (reader, c) = session_read_worker(
        &env,
        &plan,
        session,
        false,
        IsolationLevel::ReadCommitted,
        true,
    )?;
    struct Sweeper {
        engine: Engine,
        now: i64,
        dropped: Arc<AtomicU64>,
    }
    impl Worker for Sweeper {
        fn op(&mut self, _i: usize) -> Result<OpOut> {
            let n = self.engine.run_retention_at(self.now)?;
            self.dropped.fetch_add(n, Ordering::Relaxed);
            Ok(OpOut::count(0, 0))
        }
    }
    let dropped = Arc::new(AtomicU64::new(0));
    // Retention keeps 10 days: with now = day 20, days 0..10 are dropped on the first sweep.
    let sweeper = Sweeper {
        engine: engine.clone(),
        now: PT_BASE + parts as i64 * DAY_MICROS,
        dropped: dropped.clone(),
    };
    drop(setup);
    let p = params(&[
        ("axis_partition", "retention_concurrent".into()),
        ("partitions", parts.to_string()),
        ("rows", rows.to_string()),
    ]);
    let sample = with_ops(ctx, 40, |ctx| {
        measure(
            ctx,
            Layer::Session,
            &plan.name,
            Variant::Close,
            p,
            vec![
                Box::new(RoleWorker { role: "reader", inner: reader }),
                Box::new(RoleWorker { role: "sweeper", inner: Box::new(sweeper) }),
            ],
            c,
            plan.one_sink.unwrap().wrapping_mul(ctx.env.ops as u64),
            vec!["the sweeper runs Engine::run_retention_at every operation concurrently with the reader; the scanned newest partitions are never swept. Reader and sweeper latencies are separate series.".into()],
            Some("retention sweeps and reads run concurrently; the process-wide commit counter cannot be attributed to either role"),
            false,
        )
    });
    let mut sample = sample?;
    sample.notes.push(format!(
        "retention dropped {} partitions during the run",
        dropped.load(Ordering::Relaxed)
    ));
    ctx.push(sample);
    Ok(())
}

// ---------------- concurrency ----------------

fn fresh_pk(ctx: &mut Ctx, name: &str, rows: u64) -> Result<(Engine, Session)> {
    let dir = ctx.scratch.unique_dir(&format!("conc-{name}"))?;
    let engine = open_engine(ctx.env.file, &dir, "engine.redb")?;
    let mut s = open_session(&engine, IsolationLevel::ReadCommitted, true)?;
    load_pk(&mut s, ctx.env.seed, rows)?;
    let d = pk_dataset(ctx.env.seed, rows);
    ctx.dataset(d);
    Ok((engine, s))
}

fn new_v(seed: u64, key: u64) -> i64 {
    (hash64(seed ^ 0xC0, key) % 1_000_000) as i64
}

const UPD: &str = "UPDATE g07_pk SET v = :1 WHERE id = :2";

pub fn concurrency_point(ctx: &mut Ctx, pattern: &str, threads: usize) -> Result<()> {
    ensure!(threads >= 1, "at least one worker");
    let seed = ctx.env.seed;
    let (ops, warmup) = (ctx.env.ops, ctx.env.warmup);
    let per = ops + warmup;
    let rows = (per * threads * 2).max(rows_default(ctx) as usize) as u64;
    let (engine, mut check) = fresh_pk(ctx, &format!("{pattern}-{threads}"), rows)?;
    let retries = Arc::new(AtomicU64::new(0));
    let conflicts_seen = Arc::new(AtomicU64::new(0));
    let barrier = Arc::new(Barrier::new(threads));
    let mut workers: Vec<Box<dyn Worker>> = Vec::new();
    let mut expected = 0u64;
    let mut notes = Vec::new();
    let mut tolerate = false;
    let mut verify: Verify = Box::new(|_| Ok(()));
    let mk =
        |isolation: IsolationLevel| -> Result<Session> { open_session(&engine, isolation, false) };

    match pattern {
        "disjoint" => {
            for t in 0..threads {
                let s = mk(IsolationLevel::ReadCommitted)?;
                let mut upd = None;
                workers.push(Box::new(SessionClosure {
                    session: s,
                    op: Box::new(move |s: &mut Session, i: usize| {
                        let p = match &upd {
                            Some(p) => p,
                            None => upd.insert(s.prepare(UPD)?),
                        };
                        let id = 1 + (i * threads + t) as i64;
                        s.execute_prepared(
                            p,
                            &[Value::Int64(new_v(seed, id as u64)), Value::Int64(id)],
                        )?;
                        s.commit()?;
                        Ok(OpOut::count(1, 1))
                    }),
                }));
            }
            expected = (ops * threads) as u64;
            verify = Box::new(move |s: &mut Session| {
                for i in 0..per {
                    for t in 0..threads {
                        let id = 1 + (i * threads + t) as i64;
                        let got = scalar_i64(s, &format!("SELECT v FROM g07_pk WHERE id = {id}"))?;
                        ensure!(got == new_v(seed, id as u64), "id {id}: v {got}");
                    }
                }
                Ok(())
            });
        }
        "hot_key" | "skew" => {
            tolerate = false;
            for t in 0..threads {
                let s = mk(IsolationLevel::ReadCommitted)?;
                let (retries, conflicts) = (retries.clone(), conflicts_seen.clone());
                let skewed = pattern == "skew";
                let mut upd = None;
                workers.push(Box::new(SessionClosure {
                    session: s,
                    op: Box::new(move |s: &mut Session, i: usize| {
                        let p = match &upd {
                            Some(p) => p,
                            None => upd.insert(s.prepare(UPD)?),
                        };
                        let h = hash64(seed ^ 0xD0, (t * 1_000_003 + i) as u64);
                        let id: i64 = if !skewed {
                            1
                        } else if h % 100 < 80 {
                            1 + (h / 100 % (rows / 100).max(1)) as i64
                        } else {
                            1 + (h / 100 % rows) as i64
                        };
                        for attempt in 0..500 {
                            let r = s
                                .execute_prepared(
                                    p,
                                    &[Value::Int64((h % 1_000_000) as i64), Value::Int64(id)],
                                )
                                .and_then(|_| s.commit());
                            match r {
                                Ok(()) => {
                                    return Ok(OpOut::count(1, 1));
                                }
                                Err(e) if is_conflict(&e) => {
                                    conflicts.fetch_add(1, Ordering::Relaxed);
                                    retries.fetch_add(1, Ordering::Relaxed);
                                    let _ = s.rollback();
                                    std::thread::yield_now();
                                    if attempt == 499 {
                                        return Err(anyhow!("gave up after 500 conflicts: {e}"));
                                    }
                                }
                                Err(e) => return Err(anyhow!("{e}")),
                            }
                        }
                        unreachable!()
                    }),
                }));
            }
            expected = (ops * threads) as u64;
            verify = Box::new(move |s: &mut Session| {
                let n = scalar_i64(s, "SELECT COUNT(*) FROM g07_pk")?;
                ensure!(n == rows as i64, "row count changed: {n}");
                Ok(())
            });
        }
        "long_cursor" => {
            ensure!(
                threads >= 2,
                "long_cursor needs a reader and at least one writer"
            );
            // Worker 0 holds one cursor over the whole table while the others commit updates.
            let s = mk(IsolationLevel::ReadCommitted)?;
            let batch = 100usize;
            let mut cursor: Option<trixdb_sql::QueryCursor> = None;
            workers.push(Box::new(RoleWorker {
                role: "reader",
                inner: Box::new(SessionClosure {
                    session: s,
                    op: Box::new(move |s: &mut Session, _i: usize| {
                        if cursor.is_none() {
                            let ex = s.execute("SELECT id, v FROM g07_pk ORDER BY id", &[])?;
                            let Outcome::Rows(c) = ex.outcome else {
                                bail!("rows expected")
                            };
                            cursor = Some(c);
                        }
                        let got = cursor.as_mut().unwrap().fetch(batch, 1 << 20)?;
                        let mut out = OpOut::default();
                        for row in got {
                            out.rows += 1;
                            out.pending_fold.push(row.values);
                        }
                        Ok(out)
                    }),
                }),
            }));
            // Reader rows from the original data: pulled in measured ops only.
            let first = ctx.env.warmup * batch;
            let last = ((ctx.env.warmup + ops) * batch).min(rows as usize);
            for id in (first + 1)..=last {
                let r = pk_row(seed, id as i64);
                expected = expected.wrapping_add(fold_row(&[r[0].clone(), r[2].clone()]));
            }
            for t in 1..threads {
                let s = mk(IsolationLevel::ReadCommitted)?;
                let mut upd = None;
                workers.push(Box::new(RoleWorker {
                    role: "writer",
                    inner: Box::new(SessionClosure {
                        session: s,
                        op: Box::new(move |s: &mut Session, i: usize| {
                            let p = match &upd {
                                Some(p) => p,
                                None => upd.insert(s.prepare(UPD)?),
                            };
                            // Update rows the cursor has not reached yet: it must still see the old values.
                            let id = 1 + (rows / 2) as i64 + (i * threads + t) as i64;
                            s.execute_prepared(
                                p,
                                &[
                                    Value::Int64(new_v(seed ^ 0x99, id as u64) + 1_000_000),
                                    Value::Int64(id),
                                ],
                            )?;
                            s.commit()?;
                            Ok(OpOut::count(0, 1))
                        }),
                    }),
                }));
            }
            notes.push("reader checksum covers rows pulled from a cursor opened before the writers committed; any post-open value leaking in changes it. Writer completions are a separate series and are not added to the checksum.".into());
            // Writers use distinct ids in the upper half of the table, so no conflicts are expected.
        }
        "commit_bursts" => {
            for t in 0..threads {
                let s = mk(IsolationLevel::ReadCommitted)?;
                let b = barrier.clone();
                let burst = 50usize;
                // table for bursts
                let mut insert = None;
                workers.push(Box::new(BurstWorker {
                    inner: SessionClosure {
                        session: s,
                        op: Box::new(move |s: &mut Session, i: usize| {
                            let p = match &insert {
                                Some(p) => p,
                                None => insert.insert(s.prepare(INSERT_WR)?),
                            };
                            let base = WRITE_BASE_ID + ((i * 64 + t) * burst) as i64;
                            let rows: Vec<Vec<Value>> = (0..burst)
                                .map(|r| pk_row(seed, base + r as i64).to_vec())
                                .collect();
                            s.execute_many(p, &rows).map_err(|e| anyhow!("{e}"))?;
                            s.commit()?;
                            Ok(OpOut::count(burst as u64, burst as u64))
                        }),
                    },
                    barrier: b,
                }));
            }
            ensure!(threads <= 64, "burst id stride supports up to 64 workers");
            ddl(&mut check, &write_ddl_vec())?;
            expected = (ops * threads * 50) as u64;
            let mut h = Sha256::new();
            for i in 0..per {
                for t in 0..threads {
                    let base = WRITE_BASE_ID + ((i * 64 + t) * 50) as i64;
                    for r in 0..50 {
                        for value in pk_row(seed, base + r as i64) {
                            h.update(fold_value(&value).to_le_bytes());
                        }
                    }
                }
            }
            ctx.dataset(DatasetEntry {
                name: "commit_bursts".into(),
                rows: (per * threads * 50) as u64,
                seed,
                schema_sql: write_ddl_vec(),
                sha256: h.finalize().iter().map(|b| format!("{b:02x}")).collect(),
            });
            verify = Box::new(move |s: &mut Session| {
                let n = scalar_i64(s, "SELECT COUNT(*) FROM g07_wr")?;
                ensure!(n == (per * threads * 50) as i64, "burst rows stored {n}");
                Ok(())
            });
            notes.push("all workers release their commits together (barrier before each operation, outside the timed bracket)".into());
        }
        other => bail!("unknown concurrency pattern {other}"),
    }
    let mut contract = contract(
        iso_label(IsolationLevel::ReadCommitted),
        Some(false),
        ctx.env.file,
        "prepared",
        "none",
        1,
        "operations completed (count)",
        &["isolation", "autocommit"],
    );
    if pattern == "long_cursor" {
        contract.sink = "fold of rows from the cursor opened before the writers committed. Writer completions are a separate series.".into();
    }
    let mut sample = measure(
        ctx,
        Layer::Session,
        &format!("concurrency_{pattern}"),
        Variant::Close,
        params(&[
            ("axis_concurrency", pattern.to_string()),
            ("workers", threads.to_string()),
            ("rows", rows.to_string()),
        ]),
        workers,
        contract,
        expected,
        notes,
        None,
        tolerate,
    )?;
    let r = retries.load(Ordering::Relaxed);
    if pattern == "hot_key" || pattern == "skew" {
        sample.counters.conflicts = Some(conflicts_seen.load(Ordering::Relaxed));
        sample.counters.retries = Some(r);
        sample.unavailable.remove("counters.conflicts");
        sample.unavailable.remove("counters.retries");
        sample.notes.push(format!(
            "conflict_retries={r} (each retry rolls back and re-executes the statement)"
        ));
    }
    if pattern == "long_cursor" {
        let want = (ops * (threads - 1)) as u64;
        match sample.roles.iter().find(|role| role.role == "writer") {
            Some(role) if role.sink == want => sample
                .notes
                .push(format!("writer series completed {want} updates")),
            Some(role) => {
                sample.checksum.ok = false;
                sample.notes.push(format!(
                    "writer series sink {} expected {want} completed updates",
                    role.sink
                ));
            }
            None => {
                sample.checksum.ok = false;
                sample
                    .notes
                    .push("writer series missing from the long_cursor sample".into());
            }
        }
    }
    if let Err(e) = verify(&mut check) {
        sample.checksum.ok = false;
        sample.checksum.observed = "state_verification_failed".into();
        sample.notes.push(format!("state verification: {e:#}"));
    } else {
        sample
            .notes
            .push("post-run state verification passed".into());
    }
    ctx.push(sample);
    Ok(())
}

struct BurstWorker {
    inner: SessionClosure,
    barrier: Arc<Barrier>,
}
impl Worker for BurstWorker {
    fn before(&mut self, _i: usize) {
        self.barrier.wait();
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

// ---------------- environment ----------------

pub fn environment_point(ctx: &mut Ctx, name: &str) -> Result<()> {
    let rows = rows_default(ctx);
    let extra = params(&[
        ("axis_environment", name.to_string()),
        ("host_os", std::env::consts::OS.into()),
        ("allocator", crate::alloc::inner_name().into()),
    ]);
    match name {
        "warm" => pk_matrix(ctx, rows, &[Layer::Session], &[Variant::Close], &extra),
        "cold_start" => {
            // Reopen the file engine in this process and time the first operations with no warmup.
            ensure!(
                ctx.env.file,
                "cold start reopens a file; run with the file backend"
            );
            let fix = read_fixture(ctx, "pk", rows)?;
            let dir = fix.dir.clone();
            let schema = fix.schema.clone();
            ctx.read_fix.clear();
            drop(fix);
            let engine = open_engine(true, &dir, "engine.redb")?;
            let fix = Arc::new(ReadFix {
                engine,
                schema,
                rows,
                raw: std::sync::OnceLock::new(),
                dir,
                file: true,
            });
            let table = fix.table("g07_pk")?;
            let plan = pk_plan(
                &Env {
                    warmup: 0,
                    ..ctx.env.clone()
                },
                &table,
                rows,
            );
            let saved = ctx.env.warmup;
            ctx.env.warmup = 0;
            let mut extra = extra;
            extra.insert(
                "os_page_cache".into(),
                "warm (process-cold only: engine reopened, OS file cache not dropped)".into(),
            );
            let samples = with_ops(ctx, 200, |ctx| {
                read_layers(
                    ctx,
                    &fix,
                    &plan,
                    &[Layer::Session],
                    &[Variant::Close],
                    None,
                    &extra,
                )
            });
            ctx.env.warmup = saved;
            push_all(ctx, samples);
            Ok(())
        }
        _ => unreachable!("selection validates names"),
    }
}

// ---------------- client ----------------

pub fn client_point(ctx: &mut Ctx, name: &str) -> Result<()> {
    let rows = rows_default(ctx);
    let extra = params(&[("axis_client", name.to_string())]);
    match name {
        "embedded_owned" => {
            let saved = ctx.env.streamed;
            ctx.env.streamed = false;
            let r =
                pk_matrix(ctx, rows, &[Layer::Session], &[Variant::Close], &extra).and_then(|_| {
                    scan_matrix(
                        ctx,
                        12,
                        rows,
                        &[0, 2, 3],
                        10,
                        &[Layer::Session],
                        &[Variant::Close],
                        &extra,
                    )
                });
            ctx.env.streamed = saved;
            r
        }
        "embedded_borrowed" => {
            let saved = ctx.env.streamed;
            ctx.env.streamed = true;
            let r = scan_matrix(
                ctx,
                12,
                rows,
                &[0, 2, 3],
                10,
                &[Layer::Physical, Layer::Session],
                &[Variant::Close],
                &extra,
            );
            ctx.env.streamed = saved;
            ctx.skip(Some(Layer::Session), "embedded_borrowed", "Session cursors yield owned Row values; `streamed_rows` pulls one row at a time and retains none, but zero-copy borrowed slices are only reachable at Physical via Executor::next_into", Some("QueryCursor::next_into(&mut RowBuf) public borrowed pull"));
            r
        }
        "tns" => pk_matrix(
            ctx,
            rows,
            &[Layer::Wire],
            &[Variant::Close, Variant::EndToEnd],
            &extra,
        ),
        "slow_reader" => slow_reader(ctx, rows),
        "disconnected_reader" => disconnected_reader(ctx, rows),
        _ => unreachable!(),
    }
}

fn slow_reader(ctx: &mut Ctx, rows: u64) -> Result<()> {
    let dir = ctx.scratch.unique_dir("slow-reader")?;
    let engine = open_engine(ctx.env.file, &dir, "engine.redb")?;
    let mut setup = open_session(&engine, IsolationLevel::ReadCommitted, true)?;
    let seed = ctx.env.seed;
    load_wide(&mut setup, seed, 12, rows)?;
    ctx.dataset(wide_dataset(seed, 12, rows));
    ddl(&mut setup, &write_ddl_vec())?;
    let plan = scan_plan(&ctx.env, 12, rows, &[0, 2, 3], 10);
    let writer_total = (ctx.env.warmup + ctx.env.ops) * 10;
    let mut h = Sha256::new();
    for idx in 0..writer_total {
        let id = WRITE_BASE_ID + idx as i64;
        for value in pk_row(seed, id) {
            h.update(fold_value(&value).to_le_bytes());
        }
    }
    ctx.dataset(DatasetEntry {
        name: "slow_reader_writer".into(),
        rows: writer_total as u64,
        seed,
        schema_sql: write_ddl_vec(),
        sha256: h.finalize().iter().map(|b| format!("{b:02x}")).collect(),
    });
    let reader = open_session(&engine, IsolationLevel::ReadCommitted, true)?;
    let sql = plan.sql.clone();
    let r = SessionClosure {
        session: reader,
        op: Box::new(move |s: &mut Session, _i: usize| {
            let started = std::time::Instant::now();
            let ex = s.execute(&sql, &[])?;
            let Outcome::Rows(mut c) = ex.outcome else {
                bail!("rows expected")
            };
            let mut out = OpOut::default();
            loop {
                let batch = c.fetch(100, 1 << 20)?;
                if batch.is_empty() {
                    break;
                }
                if out.rows == 0 {
                    out.ttfr_ns = Some(started.elapsed().as_nanos() as u64);
                }
                for row in batch {
                    out.rows += 1;
                    out.pending_fold.push(row.values);
                }
                // A slow consumer: the server-side cursor stays open between fetches.
                std::thread::sleep(std::time::Duration::from_micros(300));
            }
            Ok(out)
        }),
    };
    let writer_session = open_session(&engine, IsolationLevel::ReadCommitted, false)?;
    let mut ins = None;
    let writer = SessionClosure {
        session: writer_session,
        op: Box::new(move |s: &mut Session, i: usize| {
            let p = match &ins {
                Some(p) => p,
                None => ins.insert(s.prepare(INSERT_WR)?),
            };
            let rows: Vec<Vec<Value>> = (0..10)
                .map(|k| pk_row(seed, WRITE_BASE_ID + (i * 10 + k) as i64).to_vec())
                .collect();
            s.execute_many(p, &rows).map_err(|e| anyhow!("{e}"))?;
            s.commit()?;
            Ok(OpOut::count(10, 10))
        }),
    };
    let mut c = contract(
        iso_label(IsolationLevel::ReadCommitted),
        Some(true),
        ctx.env.file,
        "unprepared_text_each_call",
        "streamed_rows",
        0,
        "fold of the reader's projected rows",
        &["isolation", "autocommit"],
    );
    c.prepared = "reader (autocommit on): unprepared text each call; writer (autocommit off): prepared statement, explicit commit".into();
    let measured_ops = ctx.env.ops.clamp(2, 30);
    let mut sample = with_ops(ctx, 30, |ctx| {
        let expected = plan.one_sink.unwrap().wrapping_mul(ctx.env.ops as u64);
        measure(
            ctx, Layer::Session, "slow_reader", Variant::Close,
            params(&[("axis_client", "slow_reader".into()), ("rows", rows.to_string()), ("reader_pause_us_per_100_rows", "300".into())]),
            vec![
                Box::new(RoleWorker { role: "reader", inner: Box::new(r) }),
                Box::new(RoleWorker { role: "writer", inner: Box::new(writer) }),
            ],
            c,
            expected,
            vec!["the scan cursor stays open and is read in 100-row fetches with a 300us pause while the other worker commits inserts. The checksum is the reader fold. Writer insert counts are the writer series. copied is the process-wide commit counter.".into()],
            None,
            false,
        )
    })?;
    let want_writes = (measured_ops * 10) as u64;
    match sample.roles.iter().find(|role| role.role == "writer") {
        Some(role) if role.sink == want_writes && role.rows == want_writes => {
            sample
                .notes
                .push(format!("writer series inserted {want_writes} rows"));
        }
        Some(role) => {
            sample.checksum.ok = false;
            sample.notes.push(format!(
                "writer series sink {} rows {} expected {want_writes} inserted rows",
                role.sink, role.rows
            ));
        }
        None => {
            sample.checksum.ok = false;
            sample
                .notes
                .push("writer series missing from the slow_reader sample".into());
        }
    }
    ctx.push(sample);
    Ok(())
}

#[cfg(feature = "wire")]
fn disconnected_reader(ctx: &mut Ctx, rows: u64) -> Result<()> {
    let fix = wire_fixture(ctx, "wide12", rows)?;
    let plan = scan_plan(&ctx.env, 12, rows, &[0, 2, 3], 10);
    let verify_sql = "SELECT COUNT(*) FROM g07_w12";
    let before_coord = trixdb_storage::live_commit_coordinators();
    struct Disc {
        fix: Arc<crate::fixture::wire::WireFixture>,
        sql: String,
        count_sql: String,
        rows: u64,
    }
    impl Worker for Disc {
        fn is_client(&self) -> bool {
            true
        }
        fn op(&mut self, _i: usize) -> Result<OpOut> {
            // Open a result larger than one batch, read the first batch, then vanish.
            {
                let conn = self.fix.connect()?;
                let r = self
                    .fix
                    .rt
                    .block_on(conn.query(&self.sql, &[]))
                    .map_err(|e| anyhow!("{e:?}"))?;
                ensure!(!r.rows.is_empty(), "scan returned no rows");
                // dropped without close: the socket closes under the open server cursor
            }
            // The listener must still serve a correct, independent query.
            let conn = self.fix.connect()?;
            let r = self
                .fix
                .rt
                .block_on(conn.query(&self.count_sql, &[]))
                .map_err(|e| anyhow!("{e:?}"))?;
            let n = crate::fixture::wire::row_i64(&r.rows[0], 0)
                .ok_or_else(|| anyhow!("count missing"))?;
            ensure!(n as u64 == self.rows, "count {n} after disconnect");
            self.fix.rt.block_on(conn.close()).ok();
            Ok(OpOut::count(1, 1))
        }
    }
    let w = Disc {
        fix: fix.clone(),
        sql: plan.sql.clone(),
        count_sql: verify_sql.into(),
        rows,
    };
    let c = contract(
        "server_default",
        None,
        ctx.env.file,
        "connection_per_operation",
        "none",
        0,
        "operations completed (count)",
        &[],
    );
    let ops = ctx.env.ops;
    let mut sample = with_ops(ctx, 30, |ctx| {
        let n = ctx.env.ops as u64;
        measure(
            ctx, Layer::Wire, "disconnected_reader", Variant::EndToEnd,
            params(&[("axis_client", "disconnected_reader".into()), ("rows", rows.to_string())]),
            vec![Box::new(w)], c, n, vec!["each operation: connect, open a multi-batch scan, drop the connection mid-stream, reconnect and verify the table through a fresh query".into()],
            Some(NO_COMMIT_PATH), false,
        )
    })?;
    let _ = ops;
    let after = trixdb_storage::live_commit_coordinators();
    sample.notes.push(format!("live commit coordinators before={before_coord} after={after}; the harness does not see listener worker threads (hook: TnsHandle::active_sessions())"));
    ctx.push(sample);
    Ok(())
}

#[cfg(not(feature = "wire"))]
fn disconnected_reader(ctx: &mut Ctx, _rows: u64) -> Result<()> {
    ctx.skip(
        Some(Layer::Wire),
        "disconnected_reader",
        "built without the `wire` feature",
        Some("build with --features wire"),
    );
    Ok(())
}

pub fn skip_reason_for_os(wanted: &str) -> Option<String> {
    (std::env::consts::OS != wanted).then(|| format!("this host is {}; the {wanted} run needs a {wanted} machine (same commands, same seeds)", std::env::consts::OS))
}
