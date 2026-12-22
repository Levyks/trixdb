//! Layer workers. Each layer performs the same logical operation (a PK read
//! or a filtered scan; a write chain) with the same inputs, projection and
//! sink; what differs is only the work that layer itself owns.
//!
//! PK read chain (per operation, `close` variant; hoisted setup in brackets):
//!   Redb         [read txn, open table] get(key) + projected decode + fold
//!   OrderedKv    [snapshot] get_with(key, decode) + fold
//!   Transaction  [begin] get_with on the transaction (overlay merge) + fold
//!   RowStore     [txn, frozen view, partitions, predicate] scan_table_rows_projected(point) + fold
//!   Physical     [txn, frozen view, parse] plan_query + executor drain + fold
//!   Session      [prepare] execute_prepared + into_rows + fold
//!   Wire         [connect] client query over loopback TNS + fold
//! `end_to_end` repeats the hoisted work per operation (and, for Physical,
//! Session and Wire, the layer's parse/prepare/connect work).

use redb::{ReadableDatabase as _, ReadableTable as _};
use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail, ensure};
use trixdb_core::Dialect;
use trixdb_core::PartitionMeta;
use trixdb_core::Value;
use trixdb_executor::operators::RowBuf;
use trixdb_executor::{RowRead, partitions_for_scan, scan_table_rows};
use trixdb_ir::BinaryOp;
use trixdb_ir::expr::BoundExpr;
use trixdb_planner::access::{choose_access, partition_bounds};
use trixdb_sql::catalog::{CatalogState, TableDef};
use trixdb_sql::config::SessionConfig;
use trixdb_sql::planner::{ParsedText, ReadContext};
use trixdb_sql::rowstore::{decode_projected_into, write_row_and_indexes};
use trixdb_sql::{Engine, IsolationLevel, LanguageState, Outcome, Session};
use trixdb_storage::{
    FrozenReadView, KvSnapshot, OrderedKv, PartitionWrites, RedbDurability, RedbKv, Storage,
    Transaction, WriteOp,
};

use crate::data::*;
use crate::fixture::*;
use crate::report::*;
use crate::rig::*;

pub const RAW_TABLE: redb::TableDefinition<&[u8], &[u8]> = redb::TableDefinition::new("kv");

/// What to run: sizes, backend and ownership choices shared by all layers.
#[derive(Clone)]
pub struct Env {
    pub seed: u64,
    pub file: bool,
    pub warmup: usize,
    pub ops: usize,
    pub pace: Option<f64>,
    /// `false` collects rows into a Vec; `true` pulls them one by one and keeps none.
    pub streamed: bool,
}

#[allow(clippy::too_many_arguments)]
pub fn contract(
    isolation: &str,
    autocommit: Option<bool>,
    file: bool,
    prepared: &str,
    ownership: &str,
    txn_rows: u64,
    sink: &str,
    read_back: &[&str],
) -> ExecContract {
    let mut not_read_back = BTreeMap::new();
    not_read_back.insert(
        "durability".to_string(),
        "set at open (RedbDurability::Immediate); neither Engine nor RedbKv exposes a durability getter (hook: RedbKv::durability())".to_string(),
    );
    if autocommit.is_none() {
        not_read_back.insert("autocommit".into(), "not a session-level layer".into());
    }
    ExecContract {
        isolation: isolation.into(),
        autocommit,
        durability: durability_label(file),
        prepared: prepared.into(),
        result_ownership: ownership.into(),
        txn_size_rows: txn_rows,
        sink: sink.into(),
        read_back: read_back.iter().map(|s| s.to_string()).collect(),
        not_read_back,
    }
}

// ---------------------------------------------------------------------------
// Read plans
// ---------------------------------------------------------------------------

/// The logical read every layer implements.
#[derive(Clone)]
pub struct ReadPlan {
    pub name: String,
    pub table: String,
    /// Full SQL text (`:1` binds iff `params` rows are non-empty).
    pub sql: String,
    /// Per-operation binds; a single entry is reused for every operation.
    pub params: Arc<Vec<Vec<Value>>>,
    /// Output columns by table column index, in output order.
    pub proj: Vec<usize>,
    /// For each output column, whether it is text (types wire results).
    pub out_text: Vec<bool>,
    /// RowStore predicate per operation (or one reused).
    pub preds: Arc<Vec<Option<BoundExpr>>>,
    pub ncols: usize,
    /// PK point-read keys for the raw layers; absent for scans.
    pub keys: Option<Arc<Vec<Vec<u8>>>>,
    /// `(column, bound)`: the scan predicate `column < bound`. RowStore only uses a
    /// predicate for candidate discovery, so its worker applies this residual itself.
    pub residual_lt: Option<(usize, i64)>,
    /// Fold of every measured operation's rows, computed from the generator
    /// (PK reads: over the precomputed id sequence).
    pub expected_sink: u64,
    /// For repeated identical reads: the fold of one operation; the expected
    /// total is `one_sink * ops` computed when the run's op count is known.
    pub one_sink: Option<u64>,
    pub rows_per_op: u64,
}

fn at<T>(v: &[T], i: usize) -> &T {
    &v[i % v.len()]
}

impl ReadPlan {
    pub fn params_at(&self, i: usize) -> &[Value] {
        at(&self.params, i)
    }
}

fn cmp_pred(col: usize, op: BinaryOp, v: i64) -> BoundExpr {
    BoundExpr::binary(
        BoundExpr::column(col, trixdb_core::DataType::Int64, String::new()),
        op,
        BoundExpr::literal(Value::Int64(v)),
    )
}

/// `SELECT grp, v FROM g07_pk WHERE id = :1` over seeded random ids.
pub fn pk_plan(env: &Env, table: &TableDef, rows: u64) -> ReadPlan {
    let total = env.warmup + env.ops;
    let ids = pk_query_ids(env.seed, rows, total);
    let expected = ids[env.warmup..].iter().fold(0u64, |a, &id| {
        a.wrapping_add(pk_projection_fold(env.seed, id))
    });
    ReadPlan {
        name: "pk_read".into(),
        table: "g07_pk".into(),
        sql: "SELECT grp, v FROM g07_pk WHERE id = :1".into(),
        params: Arc::new(ids.iter().map(|&id| vec![Value::Int64(id)]).collect()),
        proj: PK_PROJECTION.to_vec(),
        out_text: vec![false, false],
        preds: Arc::new(
            ids.iter()
                .map(|&id| Some(cmp_pred(0, BinaryOp::Eq, id)))
                .collect(),
        ),
        ncols: 4,
        residual_lt: None,
        keys: Some(Arc::new(
            ids.iter()
                .map(|&id| {
                    trixdb_sql::rowstore::row_and_index_keys(table, &pk_row(env.seed, id))
                        .expect("row key")
                        .0
                })
                .collect(),
        )),
        expected_sink: expected,
        one_sink: None,
        rows_per_op: 1,
    }
}

/// `SELECT <proj> FROM g07_w<cols> WHERE c1 < pct`.
pub fn scan_plan(env: &Env, cols: usize, rows: u64, proj: &[usize], pct: i64) -> ReadPlan {
    let (count, one) = wide_expected(env.seed, cols, rows, proj, pct);
    let list: Vec<String> = proj.iter().map(|c| format!("c{c}")).collect();
    ReadPlan {
        name: format!("scan_w{cols}_p{}_s{pct}", proj.len()),
        table: format!("g07_w{cols}"),
        sql: format!(
            "SELECT {} FROM g07_w{cols} WHERE c1 < {pct}",
            list.join(", ")
        ),
        params: Arc::new(vec![vec![]]),
        proj: proj.to_vec(),
        out_text: proj.iter().map(|&c| c >= 2 && c % 3 == 0).collect(),
        preds: Arc::new(vec![Some(cmp_pred(1, BinaryOp::Lt, pct))]),
        ncols: cols,
        keys: None,
        residual_lt: Some((1, pct)),
        expected_sink: 0,
        one_sink: Some(one),
        rows_per_op: count,
    }
}

fn read_contract(
    env: &Env,
    prepared: &str,
    ownership: &str,
    rb: &[&str],
    iso: &str,
    ac: Option<bool>,
) -> ExecContract {
    contract(
        iso,
        ac,
        env.file,
        prepared,
        ownership,
        0,
        "commutative fold of projected output rows",
        rb,
    )
}

fn sink_values(out: &mut OpOut, values: &[Value]) {
    out.rows += 1;
    // The harness folds this after the timed bracket.
    out.pending_fold.push(values.to_vec());
}

// ---------------------------------------------------------------------------
// Redb
// ---------------------------------------------------------------------------

type RawTable = redb::ReadOnlyTable<&'static [u8], &'static [u8]>;

struct RedbRead {
    db: Arc<redb::Database>,
    plan: ReadPlan,
    e2e: bool,
    held: Option<(redb::ReadTransaction, RawTable)>,
    buf: RowBuf,
}

impl RedbRead {
    fn open(&self) -> Result<(redb::ReadTransaction, RawTable)> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(RAW_TABLE)?;
        Ok((txn, table))
    }
}

impl Worker for RedbRead {
    fn setup(&mut self) {
        if !self.e2e {
            self.held = Some(self.open().expect("open redb read txn"));
        }
    }
    fn op(&mut self, i: usize) -> Result<OpOut> {
        let key = at(self.plan.keys.as_ref().unwrap(), i);
        let fresh;
        let table = if self.e2e {
            fresh = self.open()?;
            &fresh.1
        } else {
            &self.held.as_ref().unwrap().1
        };
        let guard = table
            .get(key.as_slice())?
            .ok_or_else(|| anyhow!("redb key missing"))?;
        decode_projected_into(guard.value(), &self.plan.proj, self.buf.values_mut())?;
        let mut out = OpOut::default();
        sink_values(&mut out, self.buf.values());
        Ok(out)
    }
}

/// Copy every pair of partition 0 of a loaded engine into a raw redb database.
/// `file == false` keeps the database entirely in memory so `--backend memory`
/// never touches a redb file (G07.A).
pub fn export_raw_redb(
    kv: &Arc<dyn OrderedKv>,
    path: &std::path::Path,
    file: bool,
) -> Result<Arc<redb::Database>> {
    let db = if file {
        redb::Database::create(path)?
    } else {
        redb::Builder::new().create_with_backend(redb::backends::InMemoryBackend::new())?
    };
    let snap = kv.snapshot()?;
    let end = vec![0xFFu8; 32];
    let write = db.begin_write()?;
    {
        let mut table = write.open_table(RAW_TABLE)?;
        for pair in snap.scan(0, &[], &end)? {
            let (k, v) = pair?;
            table.insert(k.as_slice(), v.as_slice())?;
        }
    }
    write.commit()?;
    Ok(Arc::new(db))
}

pub fn redb_read(
    env: &Env,
    plan: &ReadPlan,
    db: Arc<redb::Database>,
    e2e: bool,
) -> (Vec<Box<dyn Worker>>, ExecContract) {
    let w: Box<dyn Worker> = Box::new(RedbRead {
        db,
        plan: plan.clone(),
        e2e,
        held: None,
        buf: RowBuf::with_capacity(2),
    });
    (
        vec![w],
        read_contract(
            env,
            "not_applicable",
            "borrowed_slices",
            &[],
            "redb_read_txn_single_version",
            None,
        ),
    )
}

// ---------------------------------------------------------------------------
// OrderedKv
// ---------------------------------------------------------------------------

struct KvRead {
    kv: Arc<dyn OrderedKv>,
    snap: Option<Arc<dyn KvSnapshot>>,
    plan: ReadPlan,
    e2e: bool,
    buf: RowBuf,
}

impl Worker for KvRead {
    fn setup(&mut self) {
        if !self.e2e {
            self.snap = Some(self.kv.snapshot().expect("snapshot"));
        }
    }
    fn op(&mut self, i: usize) -> Result<OpOut> {
        let key = at(self.plan.keys.as_ref().unwrap(), i);
        let fresh;
        let snap: &Arc<dyn KvSnapshot> = if self.e2e {
            fresh = self.kv.snapshot()?;
            &fresh
        } else {
            self.snap.as_ref().unwrap()
        };
        let (buf, proj) = (&mut self.buf, &self.plan.proj);
        let found = snap.get_with(0, key, &mut |bytes| {
            decode_projected_into(bytes, proj, buf.values_mut())
        })?;
        ensure!(found, "ordered-kv key missing");
        let mut out = OpOut::default();
        sink_values(&mut out, self.buf.values());
        Ok(out)
    }
}

pub fn kv_read(
    env: &Env,
    plan: &ReadPlan,
    kv: Arc<dyn OrderedKv>,
    e2e: bool,
) -> (Vec<Box<dyn Worker>>, ExecContract) {
    let w: Box<dyn Worker> = Box::new(KvRead {
        kv,
        snap: None,
        plan: plan.clone(),
        e2e,
        buf: RowBuf::with_capacity(2),
    });
    (
        vec![w],
        read_contract(
            env,
            "not_applicable",
            "borrowed_slices",
            &[],
            "kv_snapshot_single_version",
            None,
        ),
    )
}

// ---------------------------------------------------------------------------
// Transaction
// ---------------------------------------------------------------------------

struct TxnRead {
    storage: Storage,
    txn: Option<Transaction>,
    plan: ReadPlan,
    e2e: bool,
    buf: RowBuf,
}

impl Worker for TxnRead {
    fn setup(&mut self) {
        if !self.e2e {
            self.txn = Some(self.storage.begin().expect("begin"));
        }
    }
    fn op(&mut self, i: usize) -> Result<OpOut> {
        let key = at(self.plan.keys.as_ref().unwrap(), i);
        let fresh;
        let txn = if self.e2e {
            fresh = self.storage.begin()?;
            &fresh
        } else {
            self.txn.as_ref().unwrap()
        };
        let (buf, proj) = (&mut self.buf, &self.plan.proj);
        let found = txn.get_with(0, key, &mut |bytes| {
            decode_projected_into(bytes, proj, buf.values_mut())
        })?;
        ensure!(found, "transaction key missing");
        let mut out = OpOut::default();
        sink_values(&mut out, self.buf.values());
        Ok(out)
    }
}

pub fn txn_read(
    env: &Env,
    plan: &ReadPlan,
    storage: Storage,
    e2e: bool,
) -> (Vec<Box<dyn Worker>>, ExecContract) {
    let w: Box<dyn Worker> = Box::new(TxnRead {
        storage,
        txn: None,
        plan: plan.clone(),
        e2e,
        buf: RowBuf::with_capacity(2),
    });
    (
        vec![w],
        read_contract(
            env,
            "not_applicable",
            "borrowed_slices",
            &[],
            "snapshot_at_begin_with_write_overlay",
            None,
        ),
    )
}

// ---------------------------------------------------------------------------
// RowStore
// ---------------------------------------------------------------------------

struct RowStoreRead {
    storage: Storage,
    table: Arc<TableDef>,
    parts: Vec<PartitionMeta>,
    catalog: Arc<CatalogState>,
    plan: ReadPlan,
    needed: Vec<bool>,
    held: Option<(Transaction, FrozenReadView)>,
    e2e: bool,
    cancel: trixdb_core::cancel::Cancel,
}

impl Worker for RowStoreRead {
    fn setup(&mut self) {
        if !self.e2e {
            let txn = self.storage.begin().expect("begin");
            let view = FrozenReadView::capture(&txn);
            self.held = Some((txn, view));
        }
    }
    fn op(&mut self, i: usize) -> Result<OpOut> {
        let pred = at(&self.plan.preds, i).as_ref();
        let fresh;
        let parts_fresh;
        let (view, parts): (&FrozenReadView, &[PartitionMeta]) = if self.e2e {
            let txn = self.storage.begin()?;
            let view = FrozenReadView::capture(&txn);
            parts_fresh = partitions_for_scan(
                &txn,
                &self.catalog,
                &self.table,
                &partition_bounds(&self.table, pred),
                None,
            )?;
            fresh = (txn, view);
            (&fresh.1, &parts_fresh)
        } else {
            (&self.held.as_ref().unwrap().1, &self.parts)
        };
        let located = scan_table_rows(
            view,
            &self.table,
            parts,
            &choose_access(&self.table, pred, false),
            RowRead::all(&self.cancel).columns(&self.needed),
        )?;
        let mut out = OpOut::default();
        let mut projected: Vec<Value> = Vec::with_capacity(self.plan.proj.len());
        for row in &located {
            if let Some((c, bound)) = self.plan.residual_lt
                && !matches!(row.values[c], Value::Int64(x) if x < bound)
            {
                continue;
            }
            projected.clear();
            projected.extend(self.plan.proj.iter().map(|&c| row.values[c].clone()));
            sink_values(&mut out, &projected);
        }
        Ok(out)
    }
}

pub fn rowstore_read(
    env: &Env,
    plan: &ReadPlan,
    engine: &Engine,
    schema: &str,
    e2e: bool,
) -> Result<(Vec<Box<dyn Worker>>, ExecContract)> {
    let catalog = engine.catalog().pin();
    let table = catalog
        .table(schema, &plan.table.to_uppercase())
        .ok_or_else(|| anyhow!("table {} not in catalog", plan.table))?;
    let storage = engine.storage().clone();
    let probe = storage.begin()?;
    let parts = partitions_for_scan(&probe, &catalog, &table, &[], None)?;
    drop(probe);
    let mut needed = vec![false; plan.ncols];
    for &c in &plan.proj {
        needed[c] = true;
    }
    if plan.keys.is_none() {
        needed[1] = true; // predicate column
    }
    let w: Box<dyn Worker> = Box::new(RowStoreRead {
        storage,
        table,
        parts,
        catalog,
        plan: plan.clone(),
        needed,
        held: None,
        e2e,
        cancel: trixdb_core::cancel::Cancel::never(),
    });
    Ok((
        vec![w],
        read_contract(
            env,
            "not_applicable",
            "owned_rows",
            &[],
            "snapshot_at_begin_with_write_overlay",
            None,
        ),
    ))
}

// ---------------------------------------------------------------------------
// Physical: plan_query + executor drain from a pre-parsed AST
// ---------------------------------------------------------------------------

struct PhysicalRead {
    storage: Storage,
    catalog: Arc<CatalogState>,
    config: LanguageState,
    plan: ReadPlan,
    e2e: bool,
    held: Option<(Transaction, Arc<FrozenReadView>)>,
    parsed: Option<ParsedText>,
    buf: RowBuf,
}

#[allow(clippy::too_many_arguments)]
fn physical_run(
    catalog: &Arc<CatalogState>,
    config: &LanguageState,
    buf: &mut RowBuf,
    txn: &Transaction,
    frozen: &Arc<FrozenReadView>,
    parsed: &ParsedText,
    binds: &[Value],
) -> Result<OpOut> {
    let ctx = ReadContext::new(
        txn,
        frozen,
        catalog,
        config,
        (binds, parsed.layout()),
        trixdb_sql::rights::RightsContext::trusted(Arc::clone(catalog)),
        trixdb_core::cancel::Cancel::never(),
    );
    let mut planned = parsed.plan(&ctx)?;
    ensure!(planned.deferred.is_none(), "unexpected deferred projection");
    let mut out = OpOut::default();
    while planned.exec.next_into(buf)? {
        sink_values(&mut out, buf.values());
    }
    Ok(out)
}

impl Worker for PhysicalRead {
    fn setup(&mut self) {
        if !self.e2e {
            let txn = self.storage.begin().expect("begin");
            let frozen = Arc::new(FrozenReadView::capture(&txn));
            self.held = Some((txn, frozen));
            self.parsed = Some(ParsedText::parse(&self.plan.sql, Dialect::Oracle).expect("parse"));
        }
    }
    fn op(&mut self, i: usize) -> Result<OpOut> {
        let binds = self.plan.params_at(i);
        if self.e2e {
            let txn = self.storage.begin()?;
            let frozen = Arc::new(FrozenReadView::capture(&txn));
            let parsed = ParsedText::parse(&self.plan.sql, Dialect::Oracle)?;
            physical_run(
                &self.catalog,
                &self.config,
                &mut self.buf,
                &txn,
                &frozen,
                &parsed,
                binds,
            )
        } else {
            let (txn, frozen) = self.held.as_ref().unwrap();
            physical_run(
                &self.catalog,
                &self.config,
                &mut self.buf,
                txn,
                frozen,
                self.parsed.as_ref().unwrap(),
                binds,
            )
        }
    }
}

pub fn physical_read(
    env: &Env,
    plan: &ReadPlan,
    engine: &Engine,
    config: SessionConfig,
    e2e: bool,
) -> (Vec<Box<dyn Worker>>, ExecContract) {
    let w: Box<dyn Worker> = Box::new(PhysicalRead {
        storage: engine.storage().clone(),
        catalog: engine.catalog().pin(),
        config: LanguageState::from_config(&config),
        plan: plan.clone(),
        e2e,
        held: None,
        parsed: None,
        buf: RowBuf::with_capacity(plan.proj.len()),
    });
    (
        vec![w],
        read_contract(
            env,
            if e2e {
                "parse_each_call"
            } else {
                "pre_parsed_ast"
            },
            "borrowed_slices",
            &[],
            "snapshot_at_begin_with_write_overlay",
            None,
        ),
    )
}

// ---------------------------------------------------------------------------
// Session
// ---------------------------------------------------------------------------

#[cfg(feature = "instrument")]
pub fn session_extra(session: &Session) -> WorkerExtra {
    let profile = trixdb_storage::profile::take();
    WorkerExtra {
        plan: Some(plan_delta(&session.plan_stats())),
        stmt: None,
        profile: (!profile.is_empty()).then(|| {
            profile
                .into_iter()
                .map(|(p, nanos, calls)| PhaseTotal {
                    phase: format!("{p:?}"),
                    nanos,
                    calls,
                })
                .collect()
        }),
    }
}

/// Without `--features instrument` the session exposes neither plan counters nor section clocks
/// (both are `test-support` APIs); the sample records them as unavailable.
#[cfg(not(feature = "instrument"))]
pub fn session_extra(_session: &Session) -> WorkerExtra {
    let profile = trixdb_storage::profile::take();
    WorkerExtra {
        plan: None,
        stmt: None,
        profile: (!profile.is_empty()).then(|| {
            profile
                .into_iter()
                .map(|(p, nanos, calls)| PhaseTotal {
                    phase: format!("{p:?}"),
                    nanos,
                    calls,
                })
                .collect()
        }),
    }
}

pub fn session_reset(session: &mut Session) {
    #[cfg(feature = "instrument")]
    {
        session.reset_plan_stats();
    }
    #[cfg(not(feature = "instrument"))]
    let _ = session;
    let _ = trixdb_storage::profile::take();
}

struct SessionRead {
    session: Session,
    prepared: Option<trixdb_sql::Prepared>,
    plan: ReadPlan,
    streamed: bool,
}

impl Worker for SessionRead {
    fn begin(&mut self) {
        session_reset(&mut self.session);
    }
    fn op(&mut self, i: usize) -> Result<OpOut> {
        let binds = self.plan.params_at(i);
        let started = std::time::Instant::now();
        let exec = match self
            .prepared
            .as_ref()
            .map(|p| self.session.execute_prepared(p, binds))
        {
            // A concurrent DDL (a retention sweep, say) outdated the statement:
            // re-prepare and re-describe, as the error asks a client to.
            Some(Err(trixdb_core::DbError::StaleStatement(_))) => {
                let fresh = self.session.prepare(&self.plan.sql)?;
                let exec = self.session.execute_prepared(&fresh, binds)?;
                self.prepared = Some(fresh);
                exec
            }
            Some(result) => result?,
            None => self.session.execute(&self.plan.sql, binds)?,
        };
        let Outcome::Rows(mut cursor) = exec.outcome else {
            bail!("expected rows")
        };
        let mut out = OpOut::default();
        if self.streamed {
            while let Some(row) = cursor.next_row()? {
                if out.rows == 0 {
                    out.ttfr_ns = Some(started.elapsed().as_nanos() as u64);
                }
                sink_values(&mut out, &row.values);
            }
        } else {
            let rows = cursor.into_rows()?;
            if !rows.is_empty() {
                out.ttfr_ns = None;
            }
            for row in &rows {
                sink_values(&mut out, &row.values);
            }
        }
        Ok(out)
    }
    fn finish(&mut self) -> WorkerExtra {
        session_extra(&self.session)
    }
}

pub fn session_read_worker(
    env: &Env,
    plan: &ReadPlan,
    mut session: Session,
    e2e: bool,
    isolation: IsolationLevel,
    autocommit: bool,
) -> Result<(Box<dyn Worker>, ExecContract)> {
    configure(&mut session, isolation, autocommit)?;
    let prepared = if e2e {
        None
    } else {
        Some(session.prepare(&plan.sql)?)
    };
    let w: Box<dyn Worker> = Box::new(SessionRead {
        session,
        prepared,
        plan: plan.clone(),
        streamed: env.streamed,
    });
    let c = read_contract(
        env,
        if e2e {
            "unprepared_text_each_call"
        } else {
            "prepared"
        },
        if env.streamed {
            "streamed_rows"
        } else {
            "owned_rows"
        },
        &["isolation", "autocommit"],
        iso_label(isolation),
        Some(autocommit),
    );
    Ok((w, c))
}

// ---------------------------------------------------------------------------
// Wire (oracle-rs over a self-owned loopback listener)
// ---------------------------------------------------------------------------

#[cfg(feature = "wire")]
pub mod wire_layer {
    use super::*;
    use crate::fixture::wire::*;
    use oracle_rs::Value as OV;

    pub struct WireRead {
        pub fix: Arc<WireFixture>,
        pub conn: Option<oracle_rs::Connection>,
        pub plan: ReadPlan,
        pub e2e: bool,
    }

    pub fn to_ov(v: &Value) -> OV {
        match v {
            Value::Int64(i) => OV::Integer(*i),
            Value::Varchar(s) => OV::String(s.clone()),
            other => panic!("wire layer binds only Int64/Varchar, got {other:?}"),
        }
    }

    impl Worker for WireRead {
        fn is_client(&self) -> bool {
            true
        }
        fn setup(&mut self) {
            if !self.e2e {
                self.conn = Some(self.fix.connect().expect("connect"));
            }
        }
        fn op(&mut self, i: usize) -> Result<OpOut> {
            let binds: Vec<OV> = self.plan.params_at(i).iter().map(to_ov).collect();
            let fresh = if self.e2e {
                Some(self.fix.connect()?)
            } else {
                None
            };
            let conn = fresh.as_ref().or(self.conn.as_ref()).unwrap();
            let started = std::time::Instant::now();
            let mut result = self
                .fix
                .rt
                .block_on(conn.query(&self.plan.sql, &binds))
                .map_err(|e| anyhow!("{e:?}"))?;
            let cursor_id = result.cursor_id;
            let columns = result.columns.clone();
            let mut out = OpOut::default();
            let mut values: Vec<Value> = Vec::with_capacity(self.plan.proj.len());
            let mut first = true;
            loop {
                let batch = std::mem::take(&mut result.rows);
                for row in &batch {
                    if first {
                        out.ttfr_ns = Some(started.elapsed().as_nanos() as u64);
                        first = false;
                    }
                    values.clear();
                    for (c, is_text) in self.plan.out_text.iter().enumerate() {
                        values.push(if *is_text {
                            Value::Varchar(
                                row.get_string(c)
                                    .ok_or_else(|| anyhow!("text column {c} missing"))?
                                    .to_string(),
                            )
                        } else {
                            Value::Int64(
                                row_i64(row, c).ok_or_else(|| anyhow!("int column {c} missing"))?,
                            )
                        });
                    }
                    sink_values(&mut out, &values);
                }
                // A point read returns its single row in the execute response.
                if self.plan.rows_per_op <= 1 {
                    break;
                }
                result = self
                    .fix
                    .rt
                    .block_on(conn.fetch_more(cursor_id, &columns, 100))
                    .map_err(|e| anyhow!("{e:?}"))?;
                if result.rows.is_empty() {
                    break;
                }
            }
            if let Some(c) = fresh {
                self.fix.rt.block_on(c.close()).ok();
            }
            Ok(out)
        }
    }

    pub fn wire_read(
        env: &Env,
        plan: &ReadPlan,
        fix: Arc<WireFixture>,
        e2e: bool,
    ) -> (Vec<Box<dyn Worker>>, ExecContract) {
        let w: Box<dyn Worker> = Box::new(WireRead {
            fix,
            conn: None,
            plan: plan.clone(),
            e2e,
        });
        let mut c = read_contract(
            env,
            if e2e {
                "connection_per_operation"
            } else {
                "client_statement_per_call"
            },
            "owned_rows",
            &[],
            "server_session_default",
            None,
        );
        c.not_read_back.insert("isolation".into(), "wire session isolation is server-side default (Oracle: read committed); no client-visible getter (hook: V$SESSION or session parameter view)".into());
        c.not_read_back.insert(
            "autocommit".into(),
            "TTI autocommit flag is the client default (off); not exposed by oracle-rs".into(),
        );
        (vec![w], c)
    }

    pub struct WireWrite {
        pub fix: Arc<WireFixture>,
        pub conn: Option<oracle_rs::Connection>,
        pub e2e: bool,
        pub sets: Arc<Vec<WriteSet>>,
    }

    impl Worker for WireWrite {
        fn is_client(&self) -> bool {
            true
        }
        fn op(&mut self, i: usize) -> Result<OpOut> {
            let set = &self.sets[i];
            let fresh = if self.e2e {
                Some(self.fix.connect()?)
            } else {
                None
            };
            let conn = fresh.as_ref().or(self.conn.as_ref()).unwrap();
            for row in &set.rows {
                let binds: Vec<OV> = row.iter().map(to_ov).collect();
                self.fix
                    .rt
                    .block_on(conn.execute(super::INSERT_WR, &binds))
                    .map_err(|e| anyhow!("{e:?}"))?;
            }
            self.fix
                .rt
                .block_on(conn.commit())
                .map_err(|e| anyhow!("{e:?}"))?;
            if let Some(c) = fresh {
                self.fix.rt.block_on(c.close()).ok();
            }
            Ok(written(set))
        }
    }
}

// ---------------------------------------------------------------------------
// Write chain: identical row/index/guard keys through one immediate commit
// ---------------------------------------------------------------------------

pub const WRITE_BASE_ID: i64 = 10_000_000;
pub const INSERT_WR: &str = "INSERT INTO g07_wr (id, grp, v, s) VALUES (:1, :2, :3, :4)";

#[derive(Clone)]
pub struct WriteSet {
    /// Row values for the SQL layers.
    pub rows: Vec<Vec<Value>>,
    /// Exact `(partition, key, value)` puts the RowStore path produces for those rows.
    pub puts: Vec<(u64, Vec<u8>, Vec<u8>)>,
    /// The same puts shaped for `OrderedKv::apply_batch`.
    pub batch: Vec<PartitionWrites>,
}

/// Compute every operation's write set by running the real RowStore write path
/// on a scratch engine whose catalog matches the targets' (same DDL, same
/// creation order, hence the same table and index ids), then discarding the writes.
pub fn precompute_writes(
    seed: u64,
    txn_rows: usize,
    total_ops: usize,
    scratch: &Engine,
    schema: &str,
) -> Result<Vec<WriteSet>> {
    let catalog = scratch.catalog().pin();
    let table = catalog
        .table(schema, "G07_WR")
        .ok_or_else(|| anyhow!("g07_wr missing in scratch catalog"))?;
    let mut sets = Vec::with_capacity(total_ops);
    for op in 0..total_ops {
        let mut txn = scratch.storage().begin()?;
        let rows: Vec<Vec<Value>> = (0..txn_rows)
            .map(|r| pk_row(seed, WRITE_BASE_ID + (op * txn_rows + r) as i64).to_vec())
            .collect();
        for row in &rows {
            write_row_and_indexes(&mut txn, &table, 0, row)?;
        }
        let mut puts = Vec::new();
        for (partition, entries) in txn.context().write_buf.iter() {
            for (k, w) in entries {
                match w {
                    WriteOp::Put(v) => puts.push((*partition, k.clone(), v.clone())),
                    WriteOp::Delete => bail!("unexpected delete in insert write set"),
                }
            }
        }
        txn.rollback();
        let mut by_part: BTreeMap<u64, Vec<(Vec<u8>, WriteOp)>> = BTreeMap::new();
        for (p, k, v) in &puts {
            by_part
                .entry(*p)
                .or_default()
                .push((k.clone(), WriteOp::Put(v.clone())));
        }
        sets.push(WriteSet {
            rows,
            puts,
            batch: by_part.into_iter().collect(),
        });
    }
    Ok(sets)
}

pub fn write_expected(sets: &[WriteSet], warmup: usize) -> u64 {
    sets[warmup..].iter().map(|s| s.rows.len() as u64).sum()
}

fn write_contract(
    env: &Env,
    iso: &str,
    ac: Option<bool>,
    prepared: &str,
    rows: usize,
    rb: &[&str],
) -> ExecContract {
    contract(
        iso,
        ac,
        env.file,
        prepared,
        "none",
        rows as u64,
        "rows written (count); stored state verified against the precomputed key set after the run",
        rb,
    )
}

pub fn written(set: &WriteSet) -> OpOut {
    OpOut::count(set.rows.len() as u64, set.rows.len() as u64)
}

struct RedbWrite {
    db: Arc<redb::Database>,
    sets: Arc<Vec<WriteSet>>,
}
impl Worker for RedbWrite {
    fn op(&mut self, i: usize) -> Result<OpOut> {
        let set = &self.sets[i];
        let mut w = self.db.begin_write()?;
        w.set_durability(redb::Durability::Immediate)?;
        {
            let mut t = w.open_table(RAW_TABLE)?;
            for (_, k, v) in &set.puts {
                t.insert(k.as_slice(), v.as_slice())?;
            }
        }
        w.commit()?;
        Ok(written(set))
    }
}

struct KvWrite {
    kv: Arc<dyn OrderedKv>,
    sets: Arc<Vec<WriteSet>>,
}
impl Worker for KvWrite {
    fn op(&mut self, i: usize) -> Result<OpOut> {
        let set = &self.sets[i];
        self.kv.apply_batch(&set.batch)?;
        Ok(written(set))
    }
}

struct TxnWrite {
    storage: Storage,
    sets: Arc<Vec<WriteSet>>,
}
impl Worker for TxnWrite {
    fn op(&mut self, i: usize) -> Result<OpOut> {
        let set = &self.sets[i];
        let mut txn = self.storage.begin()?;
        for (p, k, v) in &set.puts {
            txn.put(*p, k.clone(), v.clone());
        }
        txn.commit()?;
        Ok(written(set))
    }
}

struct RowStoreWrite {
    storage: Storage,
    table: Arc<TableDef>,
    sets: Arc<Vec<WriteSet>>,
}
impl Worker for RowStoreWrite {
    fn op(&mut self, i: usize) -> Result<OpOut> {
        let set = &self.sets[i];
        let mut txn = self.storage.begin()?;
        for row in &set.rows {
            write_row_and_indexes(&mut txn, &self.table, 0, row)?;
        }
        txn.commit()?;
        Ok(written(set))
    }
}

struct SessionWrite {
    session: Session,
    insert: Option<trixdb_sql::Prepared>,
    sets: Arc<Vec<WriteSet>>,
}
impl Worker for SessionWrite {
    fn begin(&mut self) {
        session_reset(&mut self.session);
    }
    fn op(&mut self, i: usize) -> Result<OpOut> {
        let set = &self.sets[i];
        match &self.insert {
            Some(p) => {
                self.session
                    .execute_many(p, &set.rows)
                    .map_err(|e| anyhow!("{e}"))?;
            }
            None => {
                for row in &set.rows {
                    self.session.execute(INSERT_WR, row)?;
                }
            }
        }
        self.session.commit()?;
        Ok(written(set))
    }
    fn finish(&mut self) -> WorkerExtra {
        session_extra(&self.session)
    }
}

/// Everything needed to run a write layer and verify its state afterwards.
pub struct WriteRun {
    pub workers: Vec<Box<dyn Worker>>,
    pub contract: ExecContract,
    pub verify: Box<dyn FnOnce() -> Result<()>>,
    pub keepalive: Vec<Box<dyn std::any::Any>>,
}

fn verify_kv(snapshot: Arc<dyn KvSnapshot>, sets: Arc<Vec<WriteSet>>) -> Result<()> {
    for (n, set) in sets.iter().enumerate() {
        for (p, k, v) in &set.puts {
            let got = snapshot
                .get(*p, k)?
                .with_context(|| format!("op {n}: precomputed key missing after run"))?;
            ensure!(
                &got == v,
                "op {n}: stored value differs from the precomputed value"
            );
        }
    }
    Ok(())
}

pub fn write_ddl_vec() -> Vec<String> {
    WRITE_DDL.iter().map(|s| s.to_string()).collect()
}

/// Build a fresh target for `layer`'s write chain (not Physical; not Wire).
pub fn write_run(
    env: &Env,
    layer: Layer,
    e2e: bool,
    txn_rows: usize,
    sets: Arc<Vec<WriteSet>>,
    scratch: &Scratch,
) -> Result<WriteRun> {
    let dir = scratch.unique_dir(&format!("{layer:?}-{e2e}-{txn_rows}"))?;
    match layer {
        Layer::Redb => {
            ensure!(
                sets.iter().all(|s| s.puts.iter().all(|p| p.0 == 0)),
                "write set spans partitions; raw redb layer has one table"
            );
            let db = Arc::new(if env.file {
                redb::Database::create(dir.join("raw.redb"))?
            } else {
                redb::Builder::new().create_with_backend(redb::backends::InMemoryBackend::new())?
            });
            let (db2, sets2) = (db.clone(), sets.clone());
            let verify = Box::new(move || {
                let r = db2.begin_read()?;
                let t = r.open_table(RAW_TABLE)?;
                for (n, set) in sets2.iter().enumerate() {
                    for (_, k, v) in &set.puts {
                        let g = t
                            .get(k.as_slice())?
                            .with_context(|| format!("op {n}: key missing"))?;
                        ensure!(g.value() == v.as_slice(), "op {n}: value differs");
                    }
                }
                Ok(())
            });
            Ok(WriteRun {
                workers: vec![Box::new(RedbWrite { db, sets })],
                contract: write_contract(
                    env,
                    "none_single_writer_redb",
                    None,
                    "not_applicable",
                    txn_rows,
                    &[],
                ),
                verify,
                keepalive: vec![],
            })
        }
        Layer::OrderedKv => {
            let kv: Arc<dyn OrderedKv> = if env.file {
                Arc::new(RedbKv::open_with_options(
                    dir.join("kv"),
                    RedbDurability::Immediate.into(),
                )?)
            } else {
                Arc::new(trixdb_storage::InMemoryKv::new())
            };
            let (kv2, sets2) = (kv.clone(), sets.clone());
            let verify = Box::new(move || verify_kv(kv2.snapshot()?, sets2));
            Ok(WriteRun {
                workers: vec![Box::new(KvWrite { kv, sets })],
                contract: write_contract(
                    env,
                    "none_raw_apply_batch",
                    None,
                    "not_applicable",
                    txn_rows,
                    &[],
                ),
                verify,
                keepalive: vec![],
            })
        }
        Layer::Transaction => {
            let storage = if env.file {
                Storage::redb_with_options(dir.join("txn"), RedbDurability::Immediate.into())?
            } else {
                Storage::in_memory()?
            };
            let (st2, sets2) = (storage.clone(), sets.clone());
            let verify = Box::new(move || verify_kv(st2.kv().snapshot()?, sets2));
            Ok(WriteRun {
                workers: vec![Box::new(TxnWrite { storage, sets })],
                contract: write_contract(
                    env,
                    "snapshot_at_begin_occ_commit",
                    None,
                    "not_applicable",
                    txn_rows,
                    &[],
                ),
                verify,
                keepalive: vec![],
            })
        }
        Layer::RowStore | Layer::Session => {
            let engine = open_engine(env.file, &dir, "engine.redb")?;
            let mut setup = open_session(&engine, IsolationLevel::ReadCommitted, true)?;
            ddl(&mut setup, &write_ddl_vec())?;
            let schema = setup.config().schema.clone();
            let storage = engine.storage().clone();
            let (st2, sets2) = (storage.clone(), sets.clone());
            let verify: Box<dyn FnOnce() -> Result<()>> =
                Box::new(move || verify_kv(st2.kv().snapshot()?, sets2));
            if layer == Layer::RowStore {
                let table = engine
                    .catalog()
                    .pin()
                    .table(&schema, "G07_WR")
                    .ok_or_else(|| anyhow!("g07_wr missing"))?;
                Ok(WriteRun {
                    workers: vec![Box::new(RowStoreWrite {
                        storage,
                        table,
                        sets,
                    })],
                    contract: write_contract(
                        env,
                        "snapshot_at_begin_occ_commit",
                        None,
                        "not_applicable",
                        txn_rows,
                        &[],
                    ),
                    verify,
                    keepalive: vec![Box::new(engine), Box::new(setup)],
                })
            } else {
                // Explicit transactions: autocommit off, exactly one commit per operation.
                let session = open_session(&engine, IsolationLevel::ReadCommitted, false)?;
                let mut session = session;
                let insert = if e2e {
                    None
                } else {
                    Some(session.prepare(INSERT_WR)?)
                };
                Ok(WriteRun {
                    workers: vec![Box::new(SessionWrite {
                        session,
                        insert,
                        sets,
                    })],
                    contract: write_contract(
                        env,
                        iso_label(IsolationLevel::ReadCommitted),
                        Some(false),
                        if e2e {
                            "unprepared_text_each_call"
                        } else {
                            "prepared_execute_many"
                        },
                        txn_rows,
                        &["isolation", "autocommit"],
                    ),
                    verify,
                    keepalive: vec![Box::new(engine), Box::new(setup)],
                })
            }
        }
        Layer::Physical => bail!("no public Physical write hook"),
        Layer::Wire => bail!("wire writes are built by wire_write_run"),
    }
}

#[cfg(feature = "wire")]
pub fn wire_write_run(
    env: &Env,
    txn_rows: usize,
    sets: Arc<Vec<WriteSet>>,
    e2e: bool,
) -> Result<WriteRun> {
    use crate::fixture::wire::WireFixture;
    let fix = Arc::new(WireFixture::start(env.file)?);
    let mut loader = fix.loader(IsolationLevel::ReadCommitted, true)?;
    ddl(&mut loader, &write_ddl_vec())?;
    let conn = if e2e { None } else { Some(fix.connect()?) };
    let (fix2, sets2) = (fix.clone(), sets.clone());
    let verify = Box::new(move || {
        let mut s = fix2.loader(IsolationLevel::ReadCommitted, true)?;
        let mut want_n = 0i64;
        for (n, set) in sets2.iter().enumerate() {
            for row in &set.rows {
                want_n += 1;
                let Value::Int64(id) = row[0] else {
                    bail!("op {n}: write row id is not an integer")
                };
                let got = rows_of(s.execute(
                    &format!("SELECT grp, v, s FROM g07_wr WHERE id = {id}"),
                    &[],
                )?)?;
                ensure!(
                    got.len() == 1,
                    "op {n}: id {id} missing or duplicated after the wire write"
                );
                ensure!(
                    got[0].values.len() == 3,
                    "op {n}: id {id} returned the wrong width"
                );
                ensure!(
                    got[0].values[0] == row[1],
                    "op {n}: id {id} grp differs from the precomputed row"
                );
                ensure!(
                    got[0].values[1] == row[2],
                    "op {n}: id {id} v differs from the precomputed row"
                );
                ensure!(
                    got[0].values[2] == row[3],
                    "op {n}: id {id} s differs from the precomputed row"
                );
            }
        }
        let got_n = scalar_i64(&mut s, "SELECT COUNT(*) FROM g07_wr")?;
        ensure!(
            got_n == want_n,
            "wire write verify: {got_n} rows stored, expected {want_n}"
        );
        Ok(())
    });
    let mut c = write_contract(
        env,
        "server_default",
        None,
        if e2e {
            "connection_per_operation"
        } else {
            "client_statement_per_row"
        },
        txn_rows,
        &[],
    );
    c.not_read_back.insert(
        "isolation".into(),
        "wire session isolation is the server default; no client-visible getter".into(),
    );
    Ok(WriteRun {
        workers: vec![Box::new(wire_layer::WireWrite {
            fix: fix.clone(),
            conn,
            e2e,
            sets,
        })],
        contract: c,
        verify,
        keepalive: vec![Box::new(fix), Box::new(loader)],
    })
}

/// A read worker for a session whose dialect cannot run `ALTER SESSION` (MySQL):
/// isolation and autocommit are read back from the session instead of set by SQL.
pub fn session_read_worker_raw(
    env: &Env,
    plan: &ReadPlan,
    mut session: Session,
) -> Result<(Box<dyn Worker>, ExecContract)> {
    let iso = session.isolation_level();
    let ac = session.config().autocommit;
    let prepared = Some(session.prepare(&plan.sql)?);
    let w: Box<dyn Worker> = Box::new(SessionRead {
        session,
        prepared,
        plan: plan.clone(),
        streamed: env.streamed,
    });
    let mut c = read_contract(
        env,
        "prepared",
        if env.streamed {
            "streamed_rows"
        } else {
            "owned_rows"
        },
        &["isolation", "autocommit"],
        iso_label(iso),
        Some(ac),
    );
    c.not_read_back.insert("isolation".into(), "MySQL session default read back, not set explicitly (dialect default: repeatable read / snapshot)".into());
    Ok((w, c))
}
