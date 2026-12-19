//! Orchestration shared by the layer matrix and the workload grid: run
//! context, cached fixtures, and one function per kind of measured workload.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use anyhow::{Result, anyhow, ensure};
use trixdb_core::Value;
use trixdb_sql::{Engine, IsolationLevel, Session};

use crate::data::*;
use crate::fixture::*;
use crate::layers::*;
use crate::report::*;
use crate::rig::*;

pub struct Ctx {
    pub env: Env,
    pub quick: bool,
    pub scratch: Scratch,
    pub samples: Vec<Sample>,
    pub unavailable: Vec<UnavailableRecord>,
    pub grid: Vec<GridRecord>,
    pub datasets: BTreeMap<String, DatasetEntry>,
    pub failures: Vec<String>,
    pub read_fix: HashMap<(String, u64), Arc<ReadFix>>,
    #[cfg(feature = "wire")]
    pub wire_fix: HashMap<(String, u64), Arc<crate::fixture::wire::WireFixture>>,
    pub txn_rows: usize,
    pub workers: usize,
}

impl Ctx {
    pub fn new(env: Env, quick: bool) -> Result<Ctx> {
        Ok(Ctx {
            env,
            quick,
            scratch: Scratch::new()?,
            samples: vec![],
            unavailable: vec![],
            grid: vec![],
            datasets: BTreeMap::new(),
            failures: vec![],
            read_fix: HashMap::new(),
            #[cfg(feature = "wire")]
            wire_fix: HashMap::new(),
            txn_rows: 1,
            workers: 4,
        })
    }

    pub fn spec(&self) -> RunSpec {
        RunSpec {
            warmup: self.env.warmup,
            ops: self.env.ops,
            pace_ops_per_s: self.env.pace,
            tolerate_errors: false,
        }
    }

    pub fn skip(&mut self, layer: Option<Layer>, workload: &str, reason: &str, hook: Option<&str>) {
        self.unavailable.push(UnavailableRecord {
            layer,
            workload: workload.into(),
            reason: reason.into(),
            hook_needed: hook.map(str::to_string),
        });
    }

    pub fn fail(&mut self, what: &str, error: &anyhow::Error) {
        let message = format!("{what}: {error:#}");
        eprintln!("!!! FAILED {message}");
        self.unavailable.push(UnavailableRecord {
            layer: None,
            workload: what.into(),
            reason: format!("failed: {error:#}"),
            hook_needed: None,
        });
        self.failures.push(message);
    }

    pub fn push(&mut self, sample: Sample) {
        if !sample.checksum.ok {
            self.failures.push(format!(
                "{:?}/{}/{:?}: checksum expected {} observed {} errors {} notes {:?}",
                sample.layer,
                sample.workload,
                sample.variant,
                sample.checksum.expected,
                sample.checksum.observed,
                sample.errors,
                sample.notes
            ));
        }
        self.samples.push(sample);
    }

    pub fn dataset(&mut self, entry: DatasetEntry) {
        self.datasets
            .entry(entry.name.clone() + &format!("@{}", entry.rows))
            .or_insert(entry);
    }

    pub fn base_params(&self) -> BTreeMap<String, String> {
        let mut p = BTreeMap::new();
        p.insert(
            "backend".into(),
            if self.env.file {
                "file".into()
            } else {
                "memory".into()
            },
        );
        p.insert("warmup".into(), self.env.warmup.to_string());
        p.insert("ops_per_thread".into(), self.env.ops.to_string());
        p.insert(
            "pace".into(),
            self.env
                .pace
                .map(|r| r.to_string())
                .unwrap_or_else(|| "closed_loop".into()),
        );
        p
    }
}

/// An engine with the standard datasets loaded, plus raw redb copy on demand.
pub struct ReadFix {
    pub engine: Engine,
    pub schema: String,
    pub rows: u64,
    pub raw: std::sync::OnceLock<Arc<redb::Database>>,
    pub dir: std::path::PathBuf,
    /// The selected backend; the raw redb read layer must stay in memory for
    /// `--backend memory` instead of opening a file-backed database (G07.A).
    pub file: bool,
}

pub fn read_fixture(ctx: &mut Ctx, dataset: &str, rows: u64) -> Result<Arc<ReadFix>> {
    let key = (dataset.to_string(), rows);
    if let Some(f) = ctx.read_fix.get(&key) {
        return Ok(f.clone());
    }
    let dir = ctx
        .scratch
        .dir
        .path()
        .join(format!("read-{dataset}-{rows}"));
    // A point that cleared the cache leaves the previous fixture's files; the
    // fixture is built afresh, so it starts from an empty directory.
    if dir.exists() {
        std::fs::remove_dir_all(&dir)?;
    }
    std::fs::create_dir_all(&dir)?;
    let engine = open_engine(ctx.env.file, &dir, "engine.redb")?;
    let mut session = open_session(&engine, IsolationLevel::ReadCommitted, true)?;
    let seed = ctx.env.seed;
    match dataset {
        "pk" => {
            load_pk(&mut session, seed, rows)?;
            let d = pk_dataset(seed, rows);
            ctx.dataset(d);
        }
        "wide12" => {
            load_wide(&mut session, seed, 12, rows)?;
            ctx.dataset(wide_dataset(seed, 12, rows));
        }
        "wide64" => {
            load_wide(&mut session, seed, 64, rows)?;
            ctx.dataset(wide_dataset(seed, 64, rows));
        }
        other => return Err(anyhow!("unknown dataset {other}")),
    }
    let schema = session.config().schema.clone();
    let file = ctx.env.file;
    let fix = Arc::new(ReadFix {
        engine,
        schema,
        rows,
        raw: std::sync::OnceLock::new(),
        dir,
        file,
    });
    ctx.read_fix.insert(key, fix.clone());
    Ok(fix)
}

impl ReadFix {
    pub fn raw_db(&self) -> Result<Arc<redb::Database>> {
        if let Some(db) = self.raw.get() {
            return Ok(db.clone());
        }
        let db = export_raw_redb(
            &self.engine.storage().kv(),
            &self.dir.join("raw.redb"),
            self.file,
        )?;
        Ok(self.raw.get_or_init(|| db).clone())
    }
    pub fn table(&self, name: &str) -> Result<Arc<trixdb_sql::catalog::TableDef>> {
        self.engine
            .catalog()
            .pin()
            .table(&self.schema, &name.to_uppercase())
            .ok_or_else(|| anyhow!("table {name} missing"))
    }
    pub fn session_config(&self) -> trixdb_sql::SessionConfig {
        trixdb_sql::SessionConfig {
            autocommit: true,
            ..trixdb_sql::SessionConfig::oracle()
        }
    }
}

#[cfg(feature = "wire")]
pub fn wire_fixture(
    ctx: &mut Ctx,
    dataset: &str,
    rows: u64,
) -> Result<Arc<crate::fixture::wire::WireFixture>> {
    use crate::fixture::wire::WireFixture;
    let key = (dataset.to_string(), rows);
    if let Some(f) = ctx.wire_fix.get(&key) {
        return Ok(f.clone());
    }
    let fix = Arc::new(WireFixture::start(ctx.env.file)?);
    let mut s = fix.loader(IsolationLevel::ReadCommitted, true)?;
    let seed = ctx.env.seed;
    match dataset {
        "pk" => {
            load_pk(&mut s, seed, rows)?;
            ctx.dataset(pk_dataset(seed, rows));
        }
        "wide12" => {
            load_wide(&mut s, seed, 12, rows)?;
            ctx.dataset(wide_dataset(seed, 12, rows));
        }
        "wide64" => {
            load_wide(&mut s, seed, 64, rows)?;
            ctx.dataset(wide_dataset(seed, 64, rows));
        }
        other => return Err(anyhow!("unknown dataset {other}")),
    }
    ctx.wire_fix.insert(key, fix.clone());
    Ok(fix)
}

/// Run one prepared set of workers and turn the result into a sample.
#[allow(clippy::too_many_arguments)]
pub fn measure(
    ctx: &Ctx,
    layer: Layer,
    workload: &str,
    variant: Variant,
    mut params: BTreeMap<String, String>,
    workers: Vec<Box<dyn Worker>>,
    contract: ExecContract,
    expected_sink: u64,
    notes: Vec<String>,
    copied_unavailable: Option<&str>,
    tolerate_errors: bool,
) -> Result<Sample> {
    for (k, v) in ctx.base_params() {
        params.entry(k).or_insert(v);
    }
    let mut spec = ctx.spec();
    spec.tolerate_errors = tolerate_errors;
    let threads = workers.len();
    let result = run(&spec, workers)?;
    let d = Descriptor {
        layer,
        workload: workload.into(),
        variant,
        params,
        seed: ctx.env.seed,
        contract,
        expected_sink,
        notes,
        copied_unavailable: copied_unavailable.map(str::to_string),
        extra_unavailable: BTreeMap::new(),
    };
    let _ = threads;
    Ok(to_sample(d, result))
}

pub const NO_COMMIT_PATH: &str = "read-only operation: the commit coordinator is not on this path, so engine commit counters do not describe copying";

/// One read plan through the selected layers and variants.
pub fn read_layers(
    ctx: &mut Ctx,
    fix: &Arc<ReadFix>,
    plan: &ReadPlan,
    layers: &[Layer],
    variants: &[Variant],
    wire: Option<Arc<WireHandle>>,
    extra: &BTreeMap<String, String>,
) -> Vec<Sample> {
    let mut out = Vec::new();
    for &layer in layers {
        for &variant in variants {
            let e2e = variant == Variant::EndToEnd;
            let label = format!("{layer:?}/{}/{variant:?}", plan.name);
            let env = ctx.env.clone();
            let mut params = extra.clone();
            params.insert("rows".into(), fix.rows.to_string());
            params.insert("rows_per_op".into(), plan.rows_per_op.to_string());
            let built: Result<(Vec<Box<dyn Worker>>, ExecContract)> = (|| {
                Ok(match layer {
                    Layer::Redb | Layer::OrderedKv | Layer::Transaction if plan.keys.is_none() => {
                        return Err(anyhow!("raw layers implement PK point reads only"));
                    }
                    Layer::Redb => redb_read(&env, plan, fix.raw_db()?, e2e),
                    Layer::OrderedKv => kv_read(&env, plan, fix.engine.storage().kv(), e2e),
                    Layer::Transaction => txn_read(&env, plan, fix.engine.storage().clone(), e2e),
                    Layer::RowStore => rowstore_read(&env, plan, &fix.engine, &fix.schema, e2e)?,
                    Layer::Physical => {
                        physical_read(&env, plan, &fix.engine, fix.session_config(), e2e)
                    }
                    Layer::Session => {
                        let session = fix.engine.session(fix.session_config());
                        let (w, c) = session_read_worker(
                            &env,
                            plan,
                            session,
                            e2e,
                            IsolationLevel::ReadCommitted,
                            true,
                        )?;
                        (vec![w], c)
                    }
                    Layer::Wire => wire_read_for(&env, plan, wire.as_ref(), e2e)?,
                })
            })();
            let (workers, contract) = match built {
                Ok(b) => b,
                Err(e) => {
                    if plan.keys.is_none()
                        && matches!(layer, Layer::Redb | Layer::OrderedKv | Layer::Transaction)
                    {
                        ctx.skip(Some(layer), &plan.name, "raw ordered-key layers do not evaluate predicates or scans; scan workloads start at RowStore", Some("none: by design"));
                    } else {
                        ctx.fail(&label, &e);
                    }
                    break;
                }
            };
            let mut notes = Vec::new();
            if layer == Layer::Physical {
                notes.push("Physical = parse (e2e only) + bind + optimize + lower + instantiate + drain via planner::plan_query; no cached compiled program is reachable without a Session, so program-hit cost is not separable (hook needed: public compiled-program cache lookup + instantiate)".into());
            }
            if layer == Layer::RowStore && plan.keys.is_none() {
                notes.push("RowStore scan evaluates the predicate in scan_table_rows and the harness folds projected columns from LocatedRow; upper layers add executor projection".into());
            }
            let copied = Some(NO_COMMIT_PATH);
            let end_to_end = e2e;
            let _ = end_to_end;
            // Wire connection per op is slow: run fewer operations.
            let expected = plan
                .one_sink
                .map(|o| o.wrapping_mul(ctx.env.ops as u64))
                .unwrap_or(plan.expected_sink);
            let sample = measure(
                ctx, layer, &plan.name, variant, params, workers, contract, expected, notes,
                copied, false,
            );
            match sample {
                Ok(s) => out.push(s),
                Err(e) => ctx.fail(&label, &e),
            }
        }
    }
    out
}

#[cfg(feature = "wire")]
pub type WireHandle = crate::fixture::wire::WireFixture;
#[cfg(not(feature = "wire"))]
pub struct WireHandle;

#[cfg(feature = "wire")]
fn wire_read_for(
    env: &Env,
    plan: &ReadPlan,
    wire: Option<&Arc<WireHandle>>,
    e2e: bool,
) -> Result<(Vec<Box<dyn Worker>>, ExecContract)> {
    let fix = wire
        .ok_or_else(|| anyhow!("wire fixture not prepared"))?
        .clone();
    Ok(crate::layers::wire_layer::wire_read(env, plan, fix, e2e))
}
#[cfg(not(feature = "wire"))]
fn wire_read_for(
    _: &Env,
    _: &ReadPlan,
    _: Option<&Arc<WireHandle>>,
    _: bool,
) -> Result<(Vec<Box<dyn Worker>>, ExecContract)> {
    Err(anyhow!("built without the `wire` feature"))
}

/// The write chain through the requested layers.
pub fn write_layers(
    ctx: &mut Ctx,
    layers: &[Layer],
    txn_rows: usize,
    extra: &BTreeMap<String, String>,
) -> Result<()> {
    let total = ctx.env.warmup + ctx.env.ops;
    // Scratch engine supplies key bytes via the real RowStore path.
    let sdir = ctx.scratch.unique_dir(&format!("keys-{txn_rows}"))?;
    let scratch_engine = open_engine(false, &sdir, "scratch")?;
    let mut s = open_session(&scratch_engine, IsolationLevel::ReadCommitted, true)?;
    ddl(&mut s, &write_ddl_vec())?;
    let schema = s.config().schema.clone();
    let sets = Arc::new(precompute_writes(
        ctx.env.seed,
        txn_rows,
        total,
        &scratch_engine,
        &schema,
    )?);
    let write_digest = hash_value_rows(sets.iter().flat_map(|set| set.rows.iter()));
    let write_rows_total = sets.len() as u64 * txn_rows as u64;
    ctx.dataset(DatasetEntry {
        name: format!("write_chain_txn{txn_rows}"),
        rows: write_rows_total,
        seed: ctx.env.seed,
        schema_sql: write_ddl_vec(),
        sha256: write_digest,
    });
    let expected = write_expected(&sets, ctx.env.warmup);
    for &layer in layers {
        let variants: Vec<Variant> = match layer {
            Layer::Session | Layer::Wire => vec![Variant::Close, Variant::EndToEnd],
            _ => vec![Variant::Close],
        };
        if layer == Layer::Physical {
            ctx.skip(
                Some(layer),
                "write_chain",
                "no public entry executes a bound INSERT without a Session (dml::insert needs session-owned context)",
                Some("a pub dml/executor::dml entry taking (ReadContext, Transaction, bound statement)"),
            );
            continue;
        }
        for variant in variants {
            let e2e = variant == Variant::EndToEnd;
            let label = format!("{layer:?}/write_chain/{variant:?}");
            let run = match layer {
                Layer::Wire => wire_write_for(&ctx.env, txn_rows, sets.clone(), e2e),
                _ => write_run(&ctx.env, layer, e2e, txn_rows, sets.clone(), &ctx.scratch),
            };
            let run = match run {
                Ok(r) => r,
                Err(e) => {
                    ctx.fail(&label, &e);
                    continue;
                }
            };
            let mut params = extra.clone();
            params.insert("txn_rows".into(), txn_rows.to_string());
            params.insert("indexes".into(), "pk+idx(grp)+unique(s)".into());
            let notes = vec!["identical row/index/guard keys: write set precomputed by the RowStore path and replayed verbatim at Redb/OrderedKv/Transaction".to_string()];
            let WriteRun {
                workers,
                contract,
                verify,
                keepalive,
            } = run;
            let copied = matches!(layer, Layer::Redb | Layer::OrderedKv).then_some("no commit coordinator on this layer's path: the engine copied-bytes counter does not describe it");
            let sample = measure(
                ctx,
                layer,
                "write_chain",
                variant,
                params,
                workers,
                contract,
                expected,
                notes,
                copied,
                false,
            );
            match sample {
                Ok(mut s) => {
                    if matches!(layer, Layer::Redb | Layer::OrderedKv) {
                        s.counters.commit = None;
                        s.unavailable.insert(
                            "counters.commit".into(),
                            "no commit coordinator on this raw layer's path; CommitMetrics do not describe it".into(),
                        );
                    }
                    if let Err(e) = verify() {
                        s.checksum.ok = false;
                        s.checksum.observed = "state_verification_failed".into();
                        s.notes.push(format!("state verification: {e:#}"));
                    } else {
                        s.notes.push("post-run state verification passed: every precomputed key present with the precomputed value".into());
                    }
                    ctx.push(s);
                }
                Err(e) => ctx.fail(&label, &e),
            }
            drop(keepalive);
        }
    }
    Ok(())
}

#[cfg(feature = "wire")]
fn wire_write_for(
    env: &Env,
    txn_rows: usize,
    sets: Arc<Vec<WriteSet>>,
    e2e: bool,
) -> Result<WriteRun> {
    wire_write_run(env, txn_rows, sets, e2e)
}
#[cfg(not(feature = "wire"))]
fn wire_write_for(_: &Env, _: usize, _: Arc<Vec<WriteSet>>, _: bool) -> Result<WriteRun> {
    Err(anyhow!("built without the `wire` feature"))
}

// ---------- closure worker for session-level patterns ----------

pub type SessionOp = Box<dyn FnMut(&mut Session, usize) -> Result<OpOut> + Send>;

pub struct SessionClosure {
    pub session: Session,
    pub op: SessionOp,
}

impl Worker for SessionClosure {
    fn begin(&mut self) {
        session_reset(&mut self.session);
    }
    fn op(&mut self, i: usize) -> Result<OpOut> {
        (self.op)(&mut self.session, i)
    }
    fn finish(&mut self) -> WorkerExtra {
        let mut extra = session_extra(&self.session);
        extra.profile = None;
        extra
    }
}

pub fn is_conflict(e: &trixdb_core::DbError) -> bool {
    let text = e.to_string().to_lowercase();
    text.contains("conflict")
        || text.contains("serializ")
        || text.contains("deadlock")
        || text.contains("lock")
        || text.contains("retry")
}

pub fn expect_eq<T: PartialEq + std::fmt::Debug>(what: &str, a: T, b: T) -> Result<()> {
    ensure!(a == b, "{what}: {a:?} != {b:?}");
    Ok(())
}

pub fn value_i64(v: &Value) -> Option<i64> {
    match v {
        Value::Int64(i) => Some(*i),
        Value::Decimal(n) => n.to_i64(),
        _ => None,
    }
}
