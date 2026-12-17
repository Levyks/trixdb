//! Targets: each one hands out a fresh, seeded database per case and reports
//! what it observes as typed [`Outcome`]s built from the source values.

#[allow(unused_imports)]
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use oracle_rs::types::{LobData, LobValue};
use oracle_rs::{Config, Connection, Value as WireValue};
use trixdb::{
    BoundParam, Database, DbError, Decimal as CoreDecimal, MemoryTemplate, Outcome as DbOutcome,
    Session, SessionConfig, StatementRef, TnsHandle, Value,
};
use trixdb_core::{ColumnMeta, DataType, TextKind};

use crate::case::{Bind, is_query};
use crate::observe::*;
use crate::render::{civil_from_days, days_from_civil};
use crate::variant::{self, Claim, PathCounts, Spec};

/// The one user/schema every target runs cases as; goldens name it.
pub const SCHEMA: &str = "CORPUS";
/// Password of the catalog account the wire targets log in with.
pub const WIRE_PASSWORD: &str = "trixdb";

pub const CASE_TIMEOUT: Duration = Duration::from_secs(20);

#[async_trait]
pub trait Conn: Send {
    async fn run(&mut self, sql: &str, binds: &[Bind]) -> Outcome;
    /// What this connection's API lets the harness separate.
    fn caps(&self) -> Caps;
    /// Counters of the paths statements took since the last reset; empty
    /// where the connection exposes none.
    fn paths(&mut self) -> PathCounts {
        PathCounts::default()
    }
    fn reset_paths(&mut self) {}
}

/// One case's private database.
#[async_trait]
pub trait Env: Send {
    async fn connect(&mut self) -> Result<Box<dyn Conn>, String>;
    /// A second view of the committed state after sessions are dropped:
    /// reopen for files, fork for memory. `None` where it does not apply.
    async fn durable(&mut self) -> Result<Option<Box<dyn Conn>>, String> {
        Ok(None)
    }
    async fn close(&mut self) {}
}

#[async_trait]
pub trait Target: Send {
    fn name(&self) -> &str;
    fn is_reference(&self) -> bool {
        false
    }
    /// The exact server build behind a reference target, once known.
    fn build(&self) -> Option<ServerBuild> {
        None
    }
    /// The session settings the reference server reported, once known.
    fn settings(&self) -> Option<Settings> {
        None
    }
    /// What this variant claims about the path its statements take.
    fn claims(&self) -> Vec<Claim> {
        Vec::new()
    }
    /// Seed group state; `dirty` says the previous case may have changed it.
    async fn prepare_group(&mut self, group: &str, seed: &[String]) -> Result<(), String>;
    async fn env(&mut self, dirty: bool) -> Result<Box<dyn Env>, String>;
}

pub(crate) fn crash(message: String) -> Outcome {
    Outcome::failure(Stage::Execute, message)
}

// ---------------------------------------------------------------------------
// Embedded
// ---------------------------------------------------------------------------

/// Client-side bookkeeping of one embedded connection.
#[derive(Default)]
struct Tally {
    prepared: u64,
    text: u64,
    fallbacks: u64,
    fetch_calls: u64,
    overruns: u64,
}

struct Inner {
    session: Session,
    tally: Tally,
}

struct Embedded {
    inner: Arc<Mutex<Inner>>,
    spec: Spec,
    dialect: Dialect,
}

/// The one place a case session is opened. It is an owner session of the
/// corpus schema. When the engine's authenticated open lands, the switch to
/// a login of the provisioned account happens here and nowhere else.
fn open_session(db: &Database, profile: &Profile) -> Session {
    let dialect = profile.dialect;
    db.session_with(if dialect.is_mysql() {
        SessionConfig {
            // The reference connection is the provisioned `difftest` account
            // in its `corpus` database with the driver's negotiated utf8mb4
            // connection collation.
            user: crate::mysql_sandbox::RUNNER_USER.to_string(),
            ..SessionConfig::mysql()
        }
    } else {
        SessionConfig {
            schema: SCHEMA.to_string(),
            release: profile.release(),
            ..SessionConfig::oracle()
        }
    })
    .expect("open embedded owner session")
}

impl Embedded {
    fn new(db: &Database, spec: &Spec, profile: &Profile) -> Self {
        let dialect = profile.dialect;
        let mut session = open_session(db, profile);
        if dialect.is_mysql() {
            // The reference runs in a `corpus` database; so do we.
            for sql in [
                "CREATE DATABASE IF NOT EXISTS corpus",
                "USE corpus",
                "SET NAMES utf8mb4 COLLATE utf8mb4_general_ci",
            ] {
                session
                    .execute(sql, &[])
                    .expect("select the corpus database");
            }
        }
        session.set_plan_controls(spec.controls);
        Self {
            inner: Arc::new(Mutex::new(Inner {
                session,
                tally: Tally::default(),
            })),
            spec: spec.clone(),
            dialect,
        }
    }
}

fn db_error(e: &DbError, stage: Stage, rows_before: usize, dialect: Dialect) -> Outcome {
    let context = trixdb_core::FaultContext::default();
    let diagnostic = if dialect.is_mysql() {
        trixdb_sql::mysql::diagnose(e, &context, &Default::default())
    } else {
        trixdb_sql::oracle::diagnose(e, &context, &Default::default())
    };
    Outcome::Error {
        code: diagnostic.code,
        message: diagnostic.text,
        stage,
        rows_before,
    }
}

fn embedded_family(data_type: &DataType, dialect: Dialect) -> Family {
    if dialect.is_mysql() {
        return crate::mysql::embedded_family(data_type);
    }
    match data_type {
        DataType::Decimal { .. }
        | DataType::BinaryDecimal { .. }
        | DataType::Int64
        | DataType::Float64
        | DataType::Float32 => Family::Number,
        DataType::Varchar { .. } | DataType::Text(_) => Family::Char,
        DataType::Date | DataType::DateOnly => Family::Date,
        DataType::Timestamp { .. } | DataType::TimestampLtz { .. } => Family::Timestamp,
        DataType::TimestampTz { .. } => Family::TimestampTz,
        DataType::Time { .. } => Family::Time,
        DataType::IntervalYm { .. } => Family::IntervalYm,
        DataType::IntervalDs { .. } => Family::IntervalDs,
        DataType::Bytes | DataType::Blob | DataType::Raw { .. } | DataType::LongRaw => Family::Raw,
        DataType::Bool => Family::Bool,
        #[allow(unreachable_patterns)]
        _ => Family::Other,
    }
}

/// The Oracle type class an engine type describes as; empty where no Oracle
/// class is modelled for it (reported, not guessed).
fn embedded_class(data_type: &DataType, dialect: Dialect) -> &'static str {
    if dialect.is_mysql() {
        return "";
    }
    match data_type {
        DataType::Decimal { .. } | DataType::BinaryDecimal { .. } | DataType::Int64 => "NUMBER",
        DataType::Float64 => "FLOAT64",
        DataType::Float32 => "BINARY_FLOAT",
        DataType::Text(text) => match text.kind {
            TextKind::Varchar2 => "VARCHAR2",
            TextKind::Char => "CHAR",
            TextKind::Nvarchar2 => "NVARCHAR2",
            TextKind::Nchar => "NCHAR",
            TextKind::Long => "LONG",
            TextKind::Nclob => "NCLOB",
        },
        DataType::Raw { .. } => "RAW",
        DataType::LongRaw => "LONG RAW",
        DataType::RowId { .. } => "ROWID",
        DataType::Varchar {
            max_len: Some(DataType::CLOB_LENGTH),
        } => "CLOB",
        DataType::Varchar { .. } => "VARCHAR2",
        DataType::Date => "DATE",
        DataType::Timestamp { .. } => "TIMESTAMP",
        DataType::TimestampLtz { .. } => "TIMESTAMP WITH LOCAL TIME ZONE",
        DataType::TimestampTz { .. } => "TIMESTAMP WITH TIME ZONE",
        DataType::IntervalYm { .. } => "INTERVALYM",
        DataType::IntervalDs { .. } => "INTERVALDS",
        DataType::Bytes => "RAW",
        DataType::Blob => "BLOB",
        DataType::Bool => "BOOLEAN",
        _ => "",
    }
}

fn embedded_descriptor(c: &ColumnMeta, dialect: Dialect) -> Descriptor {
    let native = match &c.data_type {
        DataType::Float64 => "FLOAT64".to_string(),
        other => format!("{other:?}"),
    };
    let mut d = Descriptor::new(&c.name, embedded_family(&c.data_type, dialect), &native)
        .with_class(embedded_class(&c.data_type, dialect));
    if let DataType::Decimal { precision, scale } = &c.data_type {
        d.precision = precision.map(i32::from);
        d.scale = scale.map(i32::from);
    }
    d.nullable = Some(c.nullable);
    d
}

/// Whole-second civil parts plus the sub-second nanoseconds of an instant
/// given in microseconds since the epoch (read as a local wall clock).
pub(crate) fn split_micros(micros: i64) -> (DateParts, u32) {
    let secs = micros.div_euclid(1_000_000);
    let frac = micros.rem_euclid(1_000_000) as u32;
    let (y, mo, d) = civil_from_days(secs.div_euclid(86_400));
    let t = secs.rem_euclid(86_400);
    (
        DateParts {
            year: y as i32,
            month: mo as u8,
            day: d as u8,
            hour: (t / 3600) as u8,
            minute: (t / 60 % 60) as u8,
            second: (t % 60) as u8,
        },
        frac * 1000,
    )
}

/// As [`split_micros`], for the dates MySQL has beyond the calendar.
fn mysql_parts(micros: i64) -> (DateParts, u32) {
    use trixdb_ir::mysql::temporal::{Fields, Kind};
    let fields = Fields::from_micros(micros, Kind::DateTime);
    (
        DateParts {
            year: fields.year as i32,
            month: fields.month as u8,
            day: fields.day as u8,
            hour: fields.hour as u8,
            minute: fields.minute as u8,
            second: fields.second as u8,
        },
        fields.micros as u32 * 1000,
    )
}

fn embedded_decimal(n: &trixdb_core::Number, data_type: &DataType, dialect: Dialect) -> Decimal {
    let (negative, coefficient, exp) = n.parts();
    let (mut digits, mut scale) = (coefficient.to_string(), -exp);
    // A MySQL DECIMAL(p,s) column reports every value at its declared scale.
    if dialect.is_mysql()
        && let DataType::Decimal {
            scale: Some(declared),
            ..
        } = data_type
    {
        let declared = i32::from(*declared);
        while scale < declared {
            digits.push('0');
            scale += 1;
        }
    }
    Decimal::new(negative, &digits, scale)
}

fn embedded_cell(value: &Value, data_type: &DataType, dialect: Dialect) -> Cell {
    let mysql = dialect.is_mysql();
    match value {
        Value::Null => Cell::Null,
        Value::Bool(b) => Cell::Bool(*b),
        Value::Int64(v) => Cell::Exact(Decimal::from_i64(*v)),
        Value::Float64(v) if *data_type == DataType::Float32 => Cell::Float(Float::f32(*v as f32)),
        Value::Float64(v) => Cell::Float(Float::f64(*v)),
        Value::Decimal(n) => Cell::Exact(embedded_decimal(n, data_type, dialect)),
        Value::Uuid(id) => Cell::Text(trixdb_core::Uuid::from_bytes(*id).to_string()),
        Value::Varchar(s) => Cell::Text(s.clone()),
        Value::Bytes(b) => Cell::Bytes(b.clone()),
        Value::Timestamp(micros) => {
            let (date, nanos) = if mysql {
                mysql_parts(*micros)
            } else {
                split_micros(*micros)
            };
            match data_type {
                DataType::DateOnly => Cell::Date(date),
                DataType::Date if !mysql && nanos == 0 => Cell::Date(date),
                _ => Cell::Timestamp(TimeParts {
                    date,
                    nanos,
                    offset_minutes: None,
                }),
            }
        }
        Value::TimestampTz {
            utc_micros,
            offset_minutes,
        } => {
            if mysql {
                // MySQL reads the instant in the session zone (UTC here).
                let (date, nanos) = split_micros(*utc_micros);
                Cell::Timestamp(TimeParts {
                    date,
                    nanos,
                    offset_minutes: None,
                })
            } else {
                let local = utc_micros + i64::from(*offset_minutes) * 60_000_000;
                let (date, nanos) = split_micros(local);
                Cell::Timestamp(TimeParts {
                    date,
                    nanos,
                    offset_minutes: Some(*offset_minutes),
                })
            }
        }
        Value::Time(micros) => Cell::Time {
            nanos: i128::from(*micros) * 1000,
        },
        Value::IntervalYm(months) => Cell::Interval(IntervalParts::YearMonth {
            months: i64::from(*months),
        }),
        Value::IntervalDs(micros) => Cell::Interval(IntervalParts::DaySecond {
            nanos: i128::from(*micros) * 1000,
        }),
    }
}

fn embedded_bind(bind: &Bind, dialect: Dialect) -> BoundParam {
    let oracle = !dialect.is_mysql();
    match bind {
        Bind::Null => BoundParam::value(Value::Null),
        Bind::Int(v) => BoundParam::value(Value::Int64(*v)),
        // Oracle JDBC setDouble binds a NUMBER, not a binary float.
        Bind::Float(v) if oracle => {
            let exact = CoreDecimal::try_from(*v).unwrap_or_else(|_| CoreDecimal::from(0));
            BoundParam::value(Value::Decimal(exact)).with_data_type(DataType::Decimal {
                precision: None,
                scale: None,
            })
        }
        Bind::Float(v) => BoundParam::value(Value::Float64(*v)),
        Bind::Str(s) => BoundParam::value(Value::Varchar(s.clone())),
        Bind::Bytes(b) => BoundParam::value(Value::Bytes(b.clone())),
        Bind::Date(y, mo, d, h, mi, s) => {
            let days = days_from_civil(i64::from(*y), u32::from(*mo), u32::from(*d));
            let secs = days * 86_400 + i64::from(*h) * 3600 + i64::from(*mi) * 60 + i64::from(*s);
            let value = Value::Timestamp(secs * 1_000_000);
            if oracle {
                BoundParam::value(value).with_data_type(DataType::Date)
            } else {
                BoundParam::value(value)
            }
        }
    }
}

fn run_embedded(
    inner: &mut Inner,
    spec: &Spec,
    dialect: Dialect,
    sql: &str,
    binds: &[BoundParam],
) -> Outcome {
    let Inner { session, tally } = inner;
    let execution = if spec.prepared {
        // Statements the prepare surface does not take run as text, counted
        // as such so the variant reports it did not exercise its path.
        match session.prepare_typed(sql, binds) {
            Ok(prepared) => {
                tally.prepared += 1;
                session.execute_prepared_bound(&prepared, binds)
            }
            Err(DbError::Unsupported(_)) => {
                tally.fallbacks += 1;
                tally.text += 1;
                session.execute_statement_ref(StatementRef::Sql(sql), binds)
            }
            Err(e) => return db_error(&e, Stage::Prepare, 0, dialect),
        }
    } else {
        tally.text += 1;
        session.execute_statement_ref(StatementRef::Sql(sql), binds)
    };
    let execution = match execution {
        Ok(e) => e,
        Err(e) => {
            let end = db_error(&e, Stage::Execute, 0, dialect);
            let sent = session.take_partial_results();
            return if sent.is_empty() {
                end
            } else {
                Outcome::Results {
                    sets: sent
                        .into_iter()
                        .map(|cursor| fetch_all(cursor, spec, dialect, tally))
                        .collect(),
                    end: Box::new(end),
                }
            };
        }
    };
    let called = crate::case::first_word(sql) == "CALL" && dialect == Dialect::Mysql;
    match execution.outcome {
        DbOutcome::Rows(cursor) => fetch_all(cursor, spec, dialect, tally),
        DbOutcome::Call(call) if called => Outcome::Results {
            sets: call
                .results
                .into_iter()
                .map(|cursor| fetch_all(cursor, spec, dialect, tally))
                .collect(),
            end: Box::new(Outcome::Affected(call.affected)),
        },
        DbOutcome::Command if called => Outcome::Results {
            sets: Vec::new(),
            end: Box::new(Outcome::Affected(0)),
        },
        DbOutcome::Mutation(m) => Outcome::Affected(m.affected),
        _ => Outcome::Done,
    }
}

/// Read a cursor to its end in the chunks `spec` asks for.
fn fetch_all(
    mut cursor: trixdb::QueryCursor,
    spec: &Spec,
    dialect: Dialect,
    tally: &mut Tally,
) -> Outcome {
    let columns: Vec<Descriptor> = cursor
        .schema()
        .iter()
        .map(|c| embedded_descriptor(c, dialect))
        .collect();
    let types: Vec<DataType> = cursor
        .schema()
        .iter()
        .map(|c| c.data_type.clone())
        .collect();
    let chunk = spec.fetch;
    let mut rows: Vec<Vec<Cell>> = Vec::new();
    let mut batches = 0usize;
    loop {
        tally.fetch_calls += 1;
        match cursor.fetch(chunk, usize::MAX) {
            Ok(batch) => {
                tally.overruns += u64::from(batch.len() > chunk);
                let done = batch.len() < chunk;
                rows.extend(batch.iter().map(|r| {
                    r.values
                        .iter()
                        .zip(&types)
                        .map(|(v, t)| embedded_cell(v, t, dialect))
                        .collect()
                }));
                batches += 1;
                if done {
                    break;
                }
            }
            Err(e) => {
                let stage = if batches == 0 {
                    Stage::FirstFetch
                } else {
                    Stage::LaterFetch
                };
                return db_error(&e, stage, rows.len(), dialect);
            }
        }
    }
    Outcome::Rows { columns, rows }
}

#[async_trait]
impl Conn for Embedded {
    fn caps(&self) -> Caps {
        Caps {
            prepare: self.spec.prepared,
            first_fetch: true,
            later_fetch: true,
            fetch_rows: Some(self.spec.fetch),
        }
    }
    fn paths(&mut self) -> PathCounts {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let st = inner.session.plan_stats();
        let mut c = PathCounts::default();
        for (key, n) in [
            (variant::SIMPLE_SELECTS, st.simple_selects),
            (variant::GENERIC_SELECTS, st.generic_selects),
            (variant::POINT_SCANS, st.point_scans),
            (variant::INDEX_SCANS, st.index_scans),
            (variant::COVERING_SCANS, st.covering_index_scans),
            (variant::FULL_SCANS, st.full_scans),
            (variant::JOIN_LOOKUPS, st.join_lookup_scans),
            (variant::PROJECTED_DECODES, st.projected_row_decodes),
            (variant::FULL_DECODES, st.full_row_decodes),
            (variant::PARSE_HITS, st.parse_cache_hits),
            (variant::PLAN_HITS, st.simple_plan_cache_hits),
            (variant::PRUNED, st.partitions_pruned),
            (variant::PREPARED_RUNS, inner.tally.prepared),
            (variant::TEXT_RUNS, inner.tally.text),
            (variant::PREPARE_FALLBACKS, inner.tally.fallbacks),
            (variant::FETCH_CALLS, inner.tally.fetch_calls),
            (variant::FETCH_OVERRUNS, inner.tally.overruns),
        ] {
            c.set(key, n);
        }
        c
    }
    fn reset_paths(&mut self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.session.reset_plan_stats();
        inner.tally = Tally::default();
    }
    async fn run(&mut self, sql: &str, binds: &[Bind]) -> Outcome {
        let inner = Arc::clone(&self.inner);
        let cancel = inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .session
            .cancellation();
        let (spec, dialect) = (self.spec.clone(), self.dialect);
        let sql = sql.to_string();
        let binds: Vec<BoundParam> = binds.iter().map(|b| embedded_bind(b, dialect)).collect();
        let work = tokio::task::spawn_blocking(move || {
            let mut inner = inner.lock().unwrap_or_else(|e| e.into_inner());
            run_embedded(&mut inner, &spec, dialect, &sql, &binds)
        });
        match tokio::time::timeout(CASE_TIMEOUT, work).await {
            Ok(Ok(outcome)) => outcome,
            Ok(Err(join)) => crash(format!("engine panicked: {join}")),
            Err(_) => {
                cancel.cancel();
                crash("timeout".into())
            }
        }
    }
}

/// What the reference's corpus account is granted, as the one list both the
/// reference (`oracle::CORPUS_GRANTS`) and the TrixDB wire account use.
pub use crate::oracle::CORPUS_GRANTS;

/// Statements TrixDB could not run when giving its wire account the
/// reference's grants, as `statement: error`. Reported at the end of a run.
static GRANT_GAPS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

pub fn grant_gaps() -> Vec<String> {
    GRANT_GAPS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .cloned()
        .collect()
}

/// Give the corpus user a catalog account the wire listeners (which
/// authenticate against the catalog only) accept, with exactly the grants
/// the Oracle reference gives its `CORPUS` user, not DBA. A statement the
/// engine cannot run is recorded as a gap, not hidden by a wider grant.
fn provision(db: &Database, profile: &Profile) -> Result<(), String> {
    if profile.dialect.is_mysql() {
        return db
            .ensure_bootstrap_admin(crate::mysql_sandbox::RUNNER_USER, WIRE_PASSWORD)
            .map_err(|e| format!("provision {SCHEMA}: {e}"));
    }
    let mut admin = db.session().unwrap();
    let create = format!("CREATE USER \"{SCHEMA}\" IDENTIFIED BY \"{WIRE_PASSWORD}\"");
    admin
        .execute(&create, &[])
        .map_err(|e| format!("provision {SCHEMA}: `{create}`: {e}"))?;
    for grant in CORPUS_GRANTS {
        let sql = format!("GRANT {grant} TO \"{SCHEMA}\"");
        if let Err(e) = admin.execute(&sql, &[]) {
            GRANT_GAPS
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(format!("{grant}: {e}"));
        }
    }
    Ok(())
}

async fn seed_database(db: &Database, seed: &[String], profile: &Profile) -> Result<(), String> {
    provision(db, profile)?;
    let mut conn = Embedded::new(db, &Spec::text(), profile);
    // Collected first: the adapter chain held across `.await` can trip the
    // higher-ranked `Send` check.
    let statements: Vec<&str> = seed.iter().map(String::as_str).chain(["COMMIT"]).collect();
    for sql in statements {
        if let Outcome::Error { message, .. } | Outcome::Fault { message, .. } =
            conn.run(sql, &[]).await
        {
            return Err(format!("seed `{sql}`: {message}"));
        }
    }
    Ok(())
}

pub struct Memory {
    name: String,
    spec: Spec,
    profile: Arc<Profile>,
    template: Option<MemoryTemplate>,
}

impl Memory {
    pub fn new(name: &str, spec: Spec, profile: Arc<Profile>) -> Self {
        Self {
            name: name.into(),
            spec,
            profile,
            template: None,
        }
    }
}

struct MemoryEnv {
    db: Database,
    spec: Spec,
    profile: Arc<Profile>,
}

#[async_trait]
impl Env for MemoryEnv {
    async fn connect(&mut self) -> Result<Box<dyn Conn>, String> {
        Ok(Box::new(Embedded::new(&self.db, &self.spec, &self.profile)))
    }
    async fn durable(&mut self) -> Result<Option<Box<dyn Conn>>, String> {
        let fork = self.db.fork_in_memory().map_err(|e| e.to_string())?;
        Ok(Some(Box::new(Embedded::new(
            &fork,
            &self.spec,
            &self.profile,
        ))))
    }
}

pub(crate) async fn template_of(
    seed: &[String],
    profile: &Profile,
) -> Result<MemoryTemplate, String> {
    let db = Database::in_memory().map_err(|e| e.to_string())?;
    seed_database(&db, seed, profile).await?;
    db.memory_template().map_err(|e| e.to_string())
}

#[async_trait]
impl Target for Memory {
    fn name(&self) -> &str {
        &self.name
    }
    fn claims(&self) -> Vec<Claim> {
        self.spec.claims.clone()
    }
    async fn prepare_group(&mut self, _group: &str, seed: &[String]) -> Result<(), String> {
        self.template = Some(template_of(seed, &self.profile).await?);
        Ok(())
    }
    /// Every case gets its own fork of the committed template: a mutation
    /// can never reach the template or another case.
    async fn env(&mut self, _dirty: bool) -> Result<Box<dyn Env>, String> {
        let template = self.template.as_ref().ok_or("group not prepared")?;
        Ok(Box::new(MemoryEnv {
            db: template.fork().map_err(|e| e.to_string())?,
            spec: self.spec.clone(),
            profile: self.profile.clone(),
        }))
    }
}

pub struct Redb {
    name: String,
    seed: Vec<String>,
    profile: Arc<Profile>,
}

impl Redb {
    pub fn new(name: &str, profile: Arc<Profile>) -> Self {
        Self {
            name: name.into(),
            seed: Vec::new(),
            profile,
        }
    }
}

struct RedbEnv {
    db: Option<Database>,
    dir: tempfile::TempDir,
    profile: Arc<Profile>,
}

#[async_trait]
impl Env for RedbEnv {
    async fn connect(&mut self) -> Result<Box<dyn Conn>, String> {
        let db = self.db.as_ref().ok_or("database closed")?;
        Ok(Box::new(Embedded::new(db, &Spec::text(), &self.profile)))
    }
    async fn durable(&mut self) -> Result<Option<Box<dyn Conn>>, String> {
        self.db = None;
        let db = Database::open(self.dir.path().join("db")).map_err(|e| format!("reopen: {e}"))?;
        let conn = Embedded::new(&db, &Spec::text(), &self.profile);
        self.db = Some(db);
        Ok(Some(Box::new(conn)))
    }
}

#[async_trait]
impl Target for Redb {
    fn name(&self) -> &str {
        &self.name
    }
    fn claims(&self) -> Vec<Claim> {
        vec![Claim::Reopen]
    }
    async fn prepare_group(&mut self, _group: &str, seed: &[String]) -> Result<(), String> {
        self.seed = seed.to_vec();
        Ok(())
    }
    /// A file database cannot be forked: each case gets a fresh directory,
    /// seeded from the same statements, so it is isolated all the same.
    async fn env(&mut self, _dirty: bool) -> Result<Box<dyn Env>, String> {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let db = Database::open(dir.path().join("db")).map_err(|e| e.to_string())?;
        seed_database(&db, &self.seed, &self.profile).await?;
        Ok(Box::new(RedbEnv {
            db: Some(db),
            dir,
            profile: self.profile.clone(),
        }))
    }
}

// ---------------------------------------------------------------------------
// Wire (the TrixDB listener, read by oracle-rs)
// ---------------------------------------------------------------------------

/// How a TNS wire client is configured for a variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WireSpec {
    /// Statement cache entries (0: every execution is parsed afresh).
    pub cache: usize,
    /// Rows requested per later fetch call.
    pub fetch: usize,
    /// Execute a query twice on one connection and report the second result
    /// (a cursor re-execution).
    pub repeat: bool,
}

impl WireSpec {
    /// The unvaried client: default cache, 1000-row fetches.
    pub const DEFAULT: WireSpec = WireSpec {
        cache: 20,
        fetch: 1000,
        repeat: false,
    };

    pub fn claims(&self) -> Vec<Claim> {
        let mut out = Vec::new();
        if self.cache == 0 {
            out.push(Claim::WireText);
        }
        if self.repeat {
            out.push(Claim::WirePrepared);
        }
        if self.fetch != Self::DEFAULT.fetch {
            out.push(Claim::WireFetch(self.fetch));
        }
        out
    }

    /// The wire variants by suffix after `tns-`.
    pub fn named(suffix: &str) -> Option<WireSpec> {
        let d = Self::DEFAULT;
        match suffix {
            "" => Some(d),
            "text" => Some(WireSpec { cache: 0, ..d }),
            "prepared" => Some(WireSpec { repeat: true, ..d }),
            other => variant::FETCH_SIZES
                .iter()
                .find(|(n, _)| *n == other)
                .map(|(_, n)| WireSpec { fetch: *n, ..d }),
        }
    }
}

struct Wire {
    conn: Connection,
    spec: WireSpec,
    counts: PathCounts,
}

async fn wire_connect(
    address: &str,
    service: &str,
    user: &str,
    pass: &str,
    spec: WireSpec,
) -> Result<Wire, String> {
    let (host, port) = address.rsplit_once(':').ok_or("address needs host:port")?;
    let port = port.parse().map_err(|_| "bad port".to_string())?;
    let config = Config::new(host, port, service, user, pass).stmtcachesize(spec.cache);
    let conn = tokio::time::timeout(CASE_TIMEOUT, Connection::connect_with_config(config))
        .await
        .map_err(|_| "connect timeout".to_string())?
        .map_err(|e| format!("connect: {e}"))?;
    Ok(Wire {
        conn,
        spec,
        counts: PathCounts::default(),
    })
}

/// A server-reported error carries its ORA code; anything else (transport,
/// protocol, decoding) is a fault of the harness or its driver.
fn wire_error(e: &oracle_rs::Error, stage: Stage, rows_before: usize) -> Outcome {
    let message = e.to_string();
    let code = match e {
        oracle_rs::Error::OracleError { code, .. } => Some(*code),
        _ => message.split_once("ORA-").and_then(|(_, rest)| {
            rest.chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
                .parse()
                .ok()
        }),
    };
    match code {
        Some(code) if code > 0 => Outcome::Error {
            code,
            message,
            stage,
            rows_before,
        },
        _ => Outcome::failure(
            stage,
            format!("driver error without an ORA code: {message}"),
        ),
    }
}

fn wire_bind(bind: &Bind) -> WireValue {
    use oracle_rs::types::OracleDate;
    match bind {
        Bind::Null => WireValue::Null,
        Bind::Int(v) => WireValue::Integer(*v),
        Bind::Float(v) => WireValue::Float(*v),
        Bind::Str(s) => WireValue::String(s.clone()),
        Bind::Bytes(b) => WireValue::Bytes(b.clone()),
        Bind::Date(y, mo, d, h, mi, s) => WireValue::Date(OracleDate {
            year: *y,
            month: *mo,
            day: *d,
            hour: *h,
            minute: *mi,
            second: *s,
        }),
    }
}

/// The character-set form of a column in the national character set.
const NATIONAL_FORM: u8 = 2;

/// The type class of an oracle-rs column type, by the driver's variant name;
/// empty for a type this harness has no model of.
fn wire_class(debug: &str) -> &'static str {
    match debug {
        "Varchar" => "VARCHAR2",
        "Number" => "NUMBER",
        "Long" => "LONG",
        "Date" => "DATE",
        "Raw" => "RAW",
        "LongRaw" => "LONG RAW",
        "Char" => "CHAR",
        "BinaryFloat" => "BINARY_FLOAT",
        "BinaryDouble" => "BINARY_DOUBLE",
        "Clob" => "CLOB",
        "Blob" => "BLOB",
        "Timestamp" => "TIMESTAMP",
        "TimestampTz" => "TIMESTAMP WITH TIME ZONE",
        "TimestampLtz" => "TIMESTAMP WITH LOCAL TIME ZONE",
        "IntervalYm" => "INTERVALYM",
        "IntervalDs" => "INTERVALDS",
        "Boolean" => "BOOLEAN",
        _ => "",
    }
}

/// The comparison family of a type class. An unmodelled class is `Other`,
/// which the column comparison reports; nothing is defaulted to a family.
pub(crate) fn class_family(class: &str) -> Family {
    match class {
        "NUMBER" | "BINARY_FLOAT" | "BINARY_DOUBLE" => Family::Number,
        "VARCHAR2" | "CHAR" | "NCHAR" | "NVARCHAR2" | "CLOB" | "NCLOB" | "LONG" => Family::Char,
        "DATE" => Family::Date,
        "TIMESTAMP" | "TIMESTAMP WITH LOCAL TIME ZONE" => Family::Timestamp,
        "TIMESTAMP WITH TIME ZONE" => Family::TimestampTz,
        "INTERVALYM" => Family::IntervalYm,
        "INTERVALDS" => Family::IntervalDs,
        "RAW" | "LONG RAW" | "BLOB" => Family::Raw,
        "BOOLEAN" => Family::Bool,
        _ => Family::Other,
    }
}

impl Wire {
    /// A typed cell from the driver's value. An unsupported value or a failed
    /// LOB read is an error of the whole observation, never cell text.
    async fn value(&self, value: &WireValue, desc: &Descriptor) -> Result<Cell, String> {
        Ok(match value {
            WireValue::Null => Cell::Null,
            // The driver hands a NUMBER column's value over as its decimal
            // text when it is declared NUMBER (observed against the TrixDB
            // listener); the column type, not the text, says it is a number.
            WireValue::String(s) if desc.class == "NUMBER" => {
                Cell::Exact(Decimal::parse(s).map_err(|e| {
                    format!("column {} is NUMBER but its text is not: {e}", desc.name)
                })?)
            }
            WireValue::String(s) => Cell::Text(s.clone()),
            WireValue::Integer(v) => Cell::Exact(Decimal::from_i64(*v)),
            WireValue::Float(v) => {
                if desc.class == "BINARY_FLOAT" {
                    Cell::Float(Float::f32(*v as f32))
                } else {
                    Cell::Float(Float::f64(*v))
                }
            }
            WireValue::Number(n) => Cell::Exact(Decimal::parse(n.as_str())?),
            WireValue::Boolean(b) => Cell::Bool(*b),
            WireValue::Bytes(b) => Cell::Bytes(b.clone()),
            WireValue::Date(d) => Cell::Date(DateParts {
                year: d.year,
                month: d.month,
                day: d.day,
                hour: d.hour,
                minute: d.minute,
                second: d.second,
            }),
            WireValue::IntervalYm(months) => Cell::Interval(IntervalParts::YearMonth {
                months: i64::from(*months),
            }),
            WireValue::IntervalDs(micros) => Cell::Interval(IntervalParts::DaySecond {
                nanos: i128::from(*micros) * 1000,
            }),
            WireValue::Timestamp(t) => {
                let offset = (desc.family == Family::TimestampTz).then(|| {
                    let sign = if t.tz_hour_offset < 0 || t.tz_minute_offset < 0 {
                        -1
                    } else {
                        1
                    };
                    sign * (i16::from(t.tz_hour_offset.unsigned_abs()) * 60
                        + i16::from(t.tz_minute_offset.unsigned_abs()))
                });
                Cell::Timestamp(TimeParts {
                    date: DateParts {
                        year: t.year,
                        month: t.month,
                        day: t.day,
                        hour: t.hour,
                        minute: t.minute,
                        second: t.second,
                    },
                    nanos: t.microsecond * 1000,
                    offset_minutes: offset,
                })
            }
            WireValue::Lob(LobValue::Locator(locator)) => match self.conn.read_lob(locator).await {
                Ok(LobData::String(s)) => Cell::Text(s),
                Ok(LobData::Bytes(b)) => Cell::Bytes(b.to_vec()),
                Err(e) => return Err(format!("lob read failed: {e}")),
            },
            other => {
                return Err(format!(
                    "unsupported wire value in column {}: {other:?}",
                    desc.name
                ));
            }
        })
    }

    async fn query(&mut self, sql: &str, binds: &[WireValue]) -> Outcome {
        self.counts.add(variant::TEXT_RUNS, 1);
        let mut result = match self.conn.query(sql, binds).await {
            Ok(r) => r,
            Err(e) => return wire_error(&e, Stage::Execute, 0),
        };
        if self.spec.repeat {
            // Re-execute on the same connection: the second run reuses the
            // cursor the first one cached. Only the second result is judged.
            self.counts.add(variant::REEXECUTIONS, 1);
            result = match self.conn.query(sql, binds).await {
                Ok(r) => r,
                Err(e) => return wire_error(&e, Stage::Execute, 0),
            };
        }
        let columns = result.columns.clone();
        let mut raw = std::mem::take(&mut result.rows);
        let mut more = result.has_more_rows;
        while more && result.cursor_id != 0 {
            self.counts.add(variant::FETCH_CALLS, 1);
            match self
                .conn
                .fetch_more(result.cursor_id, &columns, self.spec.fetch as u32)
                .await
            {
                Ok(batch) => {
                    if batch.rows.len() > self.spec.fetch {
                        self.counts.add(variant::FETCH_OVERRUNS, 1);
                    }
                    more = batch.has_more_rows;
                    raw.extend(batch.rows);
                }
                Err(e) => return wire_error(&e, Stage::LaterFetch, raw.len()),
            }
        }
        let descriptors: Vec<Descriptor> = columns
            .iter()
            .map(|c| {
                let native = format!("{:?}", c.oracle_type);
                let class = match (wire_class(&native), c.csfrm) {
                    ("VARCHAR2", NATIONAL_FORM) => "NVARCHAR2",
                    ("CHAR", NATIONAL_FORM) => "NCHAR",
                    ("CLOB", NATIONAL_FORM) => "NCLOB",
                    (class, _) => class,
                };
                let mut d =
                    Descriptor::new(&c.name, class_family(class), &native).with_class(class);
                // Only a constrained NUMBER reports a precision and scale.
                if class == "NUMBER" && c.precision > 0 {
                    d.precision = Some(i32::from(c.precision));
                    d.scale = Some(i32::from(c.scale));
                }
                d.nullable = Some(c.nullable);
                d
            })
            .collect();
        if std::env::var_os("DIFFTEST_DEBUG_WIRE").is_some() {
            eprintln!(
                "wire columns {:?}; first row {:?}",
                columns
                    .iter()
                    .map(|c| (&c.name, &c.oracle_type))
                    .collect::<Vec<_>>(),
                raw.first()
                    .map(|r| (0..r.len()).map(|i| r.get(i).cloned()).collect::<Vec<_>>())
            );
        }
        let mut rows = Vec::with_capacity(raw.len());
        for (n, row) in raw.iter().enumerate() {
            let mut cells = Vec::with_capacity(row.len());
            for i in 0..row.len() {
                let cell = match (row.get(i), descriptors.get(i)) {
                    (Some(v), Some(d)) => self.value(v, d).await,
                    _ => Err(format!("row {n} column {i} has no value or descriptor")),
                };
                match cell {
                    Ok(c) => cells.push(c),
                    Err(m) => return Outcome::failure(Stage::FirstFetch, format!("row {n}: {m}")),
                }
            }
            rows.push(cells);
        }
        Outcome::Rows {
            columns: descriptors,
            rows,
        }
    }

    async fn statement(&mut self, sql: &str, binds: &[WireValue]) -> Outcome {
        self.counts.add(variant::TEXT_RUNS, 1);
        match crate::case::first_word(sql).as_str() {
            "COMMIT" if sql.split_whitespace().count() == 1 => match self.conn.commit().await {
                Ok(()) => Outcome::Done,
                Err(e) => wire_error(&e, Stage::Commit, 0),
            },
            "ROLLBACK" if sql.split_whitespace().count() == 1 => match self.conn.rollback().await {
                Ok(()) => Outcome::Done,
                Err(e) => wire_error(&e, Stage::Rollback, 0),
            },
            word => match self.conn.execute(sql, binds).await {
                Ok(r) if matches!(word, "INSERT" | "UPDATE" | "DELETE" | "MERGE") => {
                    Outcome::Affected(r.rows_affected)
                }
                Ok(_) => Outcome::Done,
                Err(e) => wire_error(&e, Stage::Execute, 0),
            },
        }
    }
}

#[async_trait]
impl Conn for Wire {
    fn caps(&self) -> Caps {
        // oracle-rs returns the first rows (a fixed prefetch of 100) with
        // the execute; later fetches are separate calls of the chosen size.
        Caps {
            prepare: false,
            first_fetch: false,
            later_fetch: true,
            fetch_rows: Some(self.spec.fetch),
        }
    }
    fn paths(&mut self) -> PathCounts {
        self.counts.clone()
    }
    fn reset_paths(&mut self) {
        self.counts = PathCounts::default();
    }
    async fn run(&mut self, sql: &str, binds: &[Bind]) -> Outcome {
        let binds: Vec<WireValue> = binds.iter().map(wire_bind).collect();
        let work = async {
            if is_query(sql) {
                self.query(sql, &binds).await
            } else {
                self.statement(sql, &binds).await
            }
        };
        tokio::time::timeout(CASE_TIMEOUT, work)
            .await
            .unwrap_or_else(|_| crash("timeout".into()))
    }
}

/// TrixDB behind its own TNS listener.
pub struct Tns {
    name: String,
    spec: WireSpec,
    template: Option<MemoryTemplate>,
    profile: Arc<Profile>,
}

impl Tns {
    pub fn new(name: &str, spec: WireSpec, profile: Arc<Profile>) -> Self {
        Self {
            name: name.into(),
            spec,
            template: None,
            profile,
        }
    }
}

struct TnsEnv {
    db: Database,
    release: trixdb_core::Release,
    spec: WireSpec,
    handle: Option<TnsHandle>,
}

#[async_trait]
impl Env for TnsEnv {
    async fn connect(&mut self) -> Result<Box<dyn Conn>, String> {
        if self.handle.is_none() {
            self.handle = Some(
                self.db
                    .serve_tns_with_options(
                        "127.0.0.1:0",
                        trixdb::TnsOptions {
                            release: self.release,
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(|e| e.to_string())?,
            );
        }
        let address = self.handle.as_ref().ok_or("no listener")?.local_addr();
        let wire = wire_connect(
            &address.to_string(),
            "FREEPDB1",
            SCHEMA,
            WIRE_PASSWORD,
            self.spec,
        )
        .await?;
        Ok(Box::new(wire))
    }
    async fn close(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.stop().await;
        }
    }
}

#[async_trait]
impl Target for Tns {
    fn name(&self) -> &str {
        &self.name
    }
    fn claims(&self) -> Vec<Claim> {
        self.spec.claims()
    }
    async fn prepare_group(&mut self, _group: &str, seed: &[String]) -> Result<(), String> {
        self.template = Some(template_of(seed, &self.profile).await?);
        Ok(())
    }
    async fn env(&mut self, _dirty: bool) -> Result<Box<dyn Env>, String> {
        let template = self.template.as_ref().ok_or("group not prepared")?;
        Ok(Box::new(TnsEnv {
            release: self.profile.release(),
            db: template.fork().map_err(|e| e.to_string())?,
            spec: self.spec,
            handle: None,
        }))
    }
}
