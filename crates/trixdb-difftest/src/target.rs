//! Targets: each one hands out a fresh, seeded database per case and reports
//! what it observes as typed [`Outcome`]s built from the source values.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use oracle_rs::types::{LobData, LobValue};
use oracle_rs::{Config, Connection, Value as WireValue};
use trixdb::{
    Database, DbError, MemoryTemplate, Outcome as DbOutcome, Session, SessionConfig, TnsHandle,
    Value,
};
use trixdb_core::{ColumnMeta, DataType};

use crate::case::{Bind, is_query};
use crate::observe::*;
use crate::render::{civil_from_days, days_from_civil};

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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Style {
    /// Text execution, materialized fetch.
    Text,
    /// Prepared execution, one row per fetch.
    Prepared,
    /// Text execution with indexed, cached and fast paths disabled.
    Unoptimized,
}

impl Style {
    fn caps(self) -> Caps {
        Caps {
            prepare: self == Style::Prepared,
            first_fetch: true,
            later_fetch: true,
            fetch_rows: Some(self.chunk()),
        }
    }
    fn chunk(self) -> usize {
        if self == Style::Prepared { 1 } else { 1024 }
    }
}

struct Embedded {
    session: Arc<Mutex<Session>>,
    style: Style,
    dialect: Dialect,
}

impl Embedded {
    fn new(db: &Database, style: Style, profile: &Profile) -> Self {
        let dialect = profile.dialect;
        let mut session = db.session_with(if dialect.is_mysql() {
            SessionConfig::mysql()
        } else {
            SessionConfig {
                schema: SCHEMA.to_string(),
                ..SessionConfig::oracle()
            }
        });
        if dialect.is_mysql() {
            // The reference runs in a `corpus` database; so do we.
            for sql in ["CREATE DATABASE IF NOT EXISTS corpus", "USE corpus"] {
                session.execute(sql, &[]).expect("select the corpus database");
            }
        }
        if style == Style::Unoptimized {
            session.set_plan_controls(trixdb_sql::controls::PlanControls {
                generic_only: true,
                full_decode: true,
                force_base_scan: true,
                disable_join_lookup: true,
                disable_cache: true,
                disable_pruning: true,
                ..Default::default()
            });
        }
        Self {
            session: Arc::new(Mutex::new(session)),
            style,
            dialect,
        }
    }
}

fn db_error(e: &DbError, stage: Stage, rows_before: usize, dialect: Dialect) -> Outcome {
    Outcome::Error {
        code: if dialect.is_mysql() {
            u32::from(trixdb_core::codes::mysql(e))
        } else {
            trixdb_core::codes::oracle(e)
        },
        message: e.to_string(),
        stage,
        rows_before,
    }
}

fn embedded_family(data_type: &DataType, dialect: Dialect) -> Family {
    if dialect.is_mysql() {
        return crate::mysql::embedded_family(data_type);
    }
    match data_type {
        DataType::Decimal { .. } | DataType::Int64 | DataType::Float64 => Family::Number,
        DataType::Varchar { .. } => Family::Char,
        DataType::Date | DataType::DateOnly => Family::Date,
        DataType::Timestamp { .. } | DataType::TimestampLtz { .. } => Family::Timestamp,
        DataType::TimestampTz { .. } => Family::TimestampTz,
        DataType::Time { .. } => Family::Time,
        DataType::IntervalYm { .. } => Family::IntervalYm,
        DataType::IntervalDs { .. } => Family::IntervalDs,
        DataType::Bytes => Family::Raw,
        DataType::Bool => Family::Bool,
        #[allow(unreachable_patterns)]
        _ => Family::Other,
    }
}

fn embedded_descriptor(c: &ColumnMeta, dialect: Dialect) -> Descriptor {
    let native = match &c.data_type {
        DataType::Float64 => "FLOAT64".to_string(),
        other => format!("{other:?}"),
    };
    let mut d = Descriptor::new(&c.name, embedded_family(&c.data_type, dialect), &native);
    if let DataType::Decimal { precision, scale } = &c.data_type {
        d.precision = precision.map(i32::from);
        d.scale = scale.map(i32::from);
    }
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

fn embedded_decimal(n: &trixdb_core::Number, data_type: &DataType, dialect: Dialect) -> Decimal {
    let (negative, coefficient, exp) = n.parts();
    let (mut digits, mut scale) = (coefficient.to_string(), -exp);
    // A MySQL DECIMAL(p,s) column reports every value at its declared scale.
    if dialect.is_mysql()
        && let DataType::Decimal { scale: Some(declared), .. } = data_type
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
        Value::Float64(v) => Cell::Float(Float::f64(*v)),
        Value::Decimal(n) => Cell::Exact(embedded_decimal(n, data_type, dialect)),
        Value::Varchar(s) => Cell::Text(s.clone()),
        Value::Bytes(b) => Cell::Bytes(b.clone()),
        Value::Timestamp(micros) => {
            let (date, nanos) = split_micros(*micros);
            match data_type {
                DataType::DateOnly => Cell::Date(date),
                DataType::Date if !mysql && nanos == 0 => Cell::Date(date),
                _ => Cell::Timestamp(TimeParts { date, nanos, offset_minutes: None }),
            }
        }
        Value::TimestampTz { utc_micros, offset_minutes } => {
            if mysql {
                // MySQL reads the instant in the session zone (UTC here).
                let (date, nanos) = split_micros(*utc_micros);
                Cell::Timestamp(TimeParts { date, nanos, offset_minutes: None })
            } else {
                let local = utc_micros + i64::from(*offset_minutes) * 60_000_000;
                let (date, nanos) = split_micros(local);
                Cell::Timestamp(TimeParts { date, nanos, offset_minutes: Some(*offset_minutes) })
            }
        }
        Value::Time(micros) => Cell::Time { nanos: i128::from(*micros) * 1000 },
        Value::IntervalYm(months) => Cell::Interval(IntervalParts::YearMonth { months: i64::from(*months) }),
        Value::IntervalDs(micros) => Cell::Interval(IntervalParts::DaySecond { nanos: i128::from(*micros) * 1000 }),
    }
}

fn embedded_bind(bind: &Bind) -> Value {
    match bind {
        Bind::Null => Value::Null,
        Bind::Int(v) => Value::Int64(*v),
        Bind::Float(v) => Value::Float64(*v),
        Bind::Str(s) => Value::Varchar(s.clone()),
        Bind::Bytes(b) => Value::Bytes(b.clone()),
        Bind::Date(y, mo, d, h, mi, s) => {
            let days = days_from_civil(i64::from(*y), u32::from(*mo), u32::from(*d));
            let secs = days * 86_400 + i64::from(*h) * 3600 + i64::from(*mi) * 60 + i64::from(*s);
            Value::Timestamp(secs * 1_000_000)
        }
    }
}

fn run_embedded(session: &mut Session, style: Style, dialect: Dialect, sql: &str, binds: &[Value]) -> Outcome {
    let execution = if style == Style::Prepared {
        // Statements the prepare surface does not take run as text.
        match session.prepare(sql) {
            Ok(prepared) => session.execute_prepared(&prepared, binds),
            Err(DbError::Unsupported(_)) => session.execute(sql, binds),
            Err(e) => return db_error(&e, Stage::Prepare, 0, dialect),
        }
    } else {
        session.execute(sql, binds)
    };
    let execution = match execution {
        Ok(e) => e,
        Err(e) => return db_error(&e, Stage::Execute, 0, dialect),
    };
    match execution.outcome {
        DbOutcome::Rows(mut cursor) => {
            let columns: Vec<Descriptor> = cursor
                .schema()
                .iter()
                .map(|c| embedded_descriptor(c, dialect))
                .collect();
            let types: Vec<DataType> = cursor.schema().iter().map(|c| c.data_type.clone()).collect();
            let chunk = style.chunk();
            let mut rows: Vec<Vec<Cell>> = Vec::new();
            let mut batches = 0usize;
            loop {
                match cursor.fetch(chunk, usize::MAX) {
                    Ok(batch) => {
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
                        let stage = if batches == 0 { Stage::FirstFetch } else { Stage::LaterFetch };
                        return db_error(&e, stage, rows.len(), dialect);
                    }
                }
            }
            Outcome::Rows { columns, rows }
        }
        DbOutcome::Mutation(m) => Outcome::Affected(m.affected),
        _ => Outcome::Done,
    }
}

#[async_trait]
impl Conn for Embedded {
    fn caps(&self) -> Caps {
        self.style.caps()
    }
    async fn run(&mut self, sql: &str, binds: &[Bind]) -> Outcome {
        let session = Arc::clone(&self.session);
        let cancel = session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancellation();
        let (style, dialect) = (self.style, self.dialect);
        let sql = sql.to_string();
        let binds: Vec<Value> = binds.iter().map(embedded_bind).collect();
        let work = tokio::task::spawn_blocking(move || {
            let mut session = session.lock().unwrap_or_else(|e| e.into_inner());
            run_embedded(&mut session, style, dialect, &sql, &binds)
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

/// Give the corpus user a real catalog account, so the wire listeners (which
/// authenticate against the catalog only) accept the harness client. Both
/// listeners fold the login name the same way, so one account serves both.
fn provision(db: &Database, _profile: &Profile) -> Result<(), String> {
    db.ensure_bootstrap_admin(SCHEMA, WIRE_PASSWORD)
        .map_err(|e| format!("provision {SCHEMA}: {e}"))
}

async fn seed_database(db: &Database, seed: &[String], profile: &Profile) -> Result<(), String> {
    provision(db, profile)?;
    let mut conn = Embedded::new(db, Style::Text, profile);
    for sql in seed.iter().map(String::as_str).chain(["COMMIT"]) {
        if let Outcome::Error { message, .. } = conn.run(sql, &[]).await {
            return Err(format!("seed `{sql}`: {message}"));
        }
    }
    Ok(())
}

pub struct Memory {
    name: String,
    style: Style,
    profile: Arc<Profile>,
    template: Option<MemoryTemplate>,
}

impl Memory {
    pub fn new(name: &str, style: Style, profile: Arc<Profile>) -> Self {
        Self {
            name: name.into(),
            style,
            profile,
            template: None,
        }
    }
}

struct MemoryEnv {
    db: Database,
    style: Style,
    profile: Arc<Profile>,
}

#[async_trait]
impl Env for MemoryEnv {
    async fn connect(&mut self) -> Result<Box<dyn Conn>, String> {
        Ok(Box::new(Embedded::new(&self.db, self.style, &self.profile)))
    }
    async fn durable(&mut self) -> Result<Option<Box<dyn Conn>>, String> {
        let fork = self.db.fork_in_memory().map_err(|e| e.to_string())?;
        Ok(Some(Box::new(Embedded::new(&fork, self.style, &self.profile))))
    }
}

pub(crate) async fn template_of(seed: &[String], profile: &Profile) -> Result<MemoryTemplate, String> {
    let db = Database::in_memory().map_err(|e| e.to_string())?;
    seed_database(&db, seed, profile).await?;
    db.memory_template().map_err(|e| e.to_string())
}

#[async_trait]
impl Target for Memory {
    fn name(&self) -> &str {
        &self.name
    }
    async fn prepare_group(&mut self, _group: &str, seed: &[String]) -> Result<(), String> {
        self.template = Some(template_of(seed, &self.profile).await?);
        Ok(())
    }
    async fn env(&mut self, _dirty: bool) -> Result<Box<dyn Env>, String> {
        let template = self.template.as_ref().ok_or("group not prepared")?;
        Ok(Box::new(MemoryEnv {
            db: template.fork().map_err(|e| e.to_string())?,
            style: self.style,
            profile: self.profile.clone(),
        }))
    }
}

pub struct Redb {
    seed: Vec<String>,
    profile: Arc<Profile>,
}

impl Redb {
    pub fn new(profile: Arc<Profile>) -> Self {
        Self { seed: Vec::new(), profile }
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
        Ok(Box::new(Embedded::new(db, Style::Text, &self.profile)))
    }
    async fn durable(&mut self) -> Result<Option<Box<dyn Conn>>, String> {
        self.db = None;
        let db = Database::open(self.dir.path().join("db")).map_err(|e| format!("reopen: {e}"))?;
        let conn = Embedded::new(&db, Style::Text, &self.profile);
        self.db = Some(db);
        Ok(Some(Box::new(conn)))
    }
}

#[async_trait]
impl Target for Redb {
    fn name(&self) -> &str {
        "redb"
    }
    async fn prepare_group(&mut self, _group: &str, seed: &[String]) -> Result<(), String> {
        self.seed = seed.to_vec();
        Ok(())
    }
    async fn env(&mut self, _dirty: bool) -> Result<Box<dyn Env>, String> {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let db = Database::open(dir.path().join("db")).map_err(|e| e.to_string())?;
        seed_database(&db, &self.seed, &self.profile).await?;
        Ok(Box::new(RedbEnv { db: Some(db), dir, profile: self.profile.clone() }))
    }
}

// ---------------------------------------------------------------------------
// Wire (TrixDB listener and Oracle share one client)
// ---------------------------------------------------------------------------

struct Wire {
    conn: Connection,
}

async fn wire_connect(address: &str, service: &str, user: &str, pass: &str) -> Result<Wire, String> {
    let (host, port) = address.rsplit_once(':').ok_or("address needs host:port")?;
    let port = port.parse().map_err(|_| "bad port".to_string())?;
    let config = Config::new(host, port, service, user, pass);
    let conn = tokio::time::timeout(CASE_TIMEOUT, Connection::connect_with_config(config))
        .await
        .map_err(|_| "connect timeout".to_string())?
        .map_err(|e| format!("connect: {e}"))?;
    Ok(Wire { conn })
}

fn wire_error(e: &oracle_rs::Error, stage: Stage, rows_before: usize) -> Outcome {
    let message = e.to_string();
    let code = match e {
        oracle_rs::Error::OracleError { code, .. } => *code,
        _ => message
            .split_once("ORA-")
            .and_then(|(_, rest)| {
                rest.chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>()
                    .parse()
                    .ok()
            })
            .unwrap_or(0),
    };
    Outcome::Error { code, message, stage, rows_before }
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

fn wire_family(debug: &str) -> Family {
    let t = debug.to_ascii_lowercase();
    if t.contains("number") || t.contains("integer") || t.contains("binary") || t.contains("float") {
        Family::Number
    } else if t.contains("char") || t.contains("clob") || t.contains("long") {
        Family::Char
    } else if t == "timestamptz" {
        Family::TimestampTz
    } else if t.contains("timestamp") {
        Family::Timestamp
    } else if t == "intervalym" {
        Family::IntervalYm
    } else if t == "intervalds" {
        Family::IntervalDs
    } else if t == "date" {
        Family::Date
    } else if t.contains("raw") || t.contains("blob") {
        Family::Raw
    } else if t.contains("bool") {
        Family::Bool
    } else {
        Family::Other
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
            WireValue::String(s) if desc.family == Family::Number => Cell::Exact(
                Decimal::parse(s).map_err(|e| format!("column {} is NUMBER but its text is not: {e}", desc.name))?,
            ),
            WireValue::String(s) => Cell::Text(s.clone()),
            WireValue::Integer(v) => Cell::Exact(Decimal::from_i64(*v)),
            WireValue::Float(v) => {
                if desc.native == "BinaryFloat" {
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
            WireValue::Timestamp(t) => {
                let offset = (desc.family == Family::TimestampTz).then(|| {
                    let sign = if t.tz_hour_offset < 0 || t.tz_minute_offset < 0 { -1 } else { 1 };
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
            other => return Err(format!("unsupported wire value in column {}: {other:?}", desc.name)),
        })
    }

    async fn query(&mut self, sql: &str, binds: &[WireValue]) -> Outcome {
        let mut result = match self.conn.query(sql, binds).await {
            Ok(r) => r,
            Err(e) => return wire_error(&e, Stage::Execute, 0),
        };
        let columns = result.columns.clone();
        let mut raw = std::mem::take(&mut result.rows);
        let mut more = result.has_more_rows;
        while more && result.cursor_id != 0 {
            match self.conn.fetch_more(result.cursor_id, &columns, 1000).await {
                Ok(batch) => {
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
                let mut d = Descriptor::new(&c.name, wire_family(&native), &native);
                d.precision = Some(i32::from(c.precision));
                d.scale = Some(i32::from(c.scale));
                d
            })
            .collect();
        if std::env::var_os("DIFFTEST_DEBUG_WIRE").is_some() {
            eprintln!("wire columns {:?}; first row {:?}", columns.iter().map(|c| (&c.name, &c.oracle_type)).collect::<Vec<_>>(), raw.first().map(|r| (0..r.len()).map(|i| r.get(i).cloned()).collect::<Vec<_>>()));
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
                    Err(m) => return Outcome::Error { code: 0, message: m, stage: Stage::FirstFetch, rows_before: n },
                }
            }
            rows.push(cells);
        }
        Outcome::Rows { columns: descriptors, rows }
    }

    async fn statement(&mut self, sql: &str, binds: &[WireValue]) -> Outcome {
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
                Ok(r) if matches!(word, "INSERT" | "UPDATE" | "DELETE" | "MERGE") => Outcome::Affected(r.rows_affected),
                Ok(_) => Outcome::Done,
                Err(e) => wire_error(&e, Stage::Execute, 0),
            },
        }
    }
}

#[async_trait]
impl Conn for Wire {
    fn caps(&self) -> Caps {
        // oracle-rs returns the first rows with the execute; later fetches
        // are separate calls of a fixed size.
        Caps { prepare: false, first_fetch: false, later_fetch: true, fetch_rows: Some(1000) }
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
    template: Option<MemoryTemplate>,
    profile: Arc<Profile>,
}

impl Tns {
    pub fn new(profile: Arc<Profile>) -> Self {
        Self { template: None, profile }
    }
}

struct TnsEnv {
    db: Database,
    handle: Option<TnsHandle>,
}

#[async_trait]
impl Env for TnsEnv {
    async fn connect(&mut self) -> Result<Box<dyn Conn>, String> {
        if self.handle.is_none() {
            self.handle = Some(self.db.serve_tns("127.0.0.1:0").await.map_err(|e| e.to_string())?);
        }
        let address = self.handle.as_ref().ok_or("no listener")?.local_addr();
        let wire = wire_connect(&address.to_string(), "FREEPDB1", SCHEMA, WIRE_PASSWORD).await?;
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
        "tns"
    }
    async fn prepare_group(&mut self, _group: &str, seed: &[String]) -> Result<(), String> {
        self.template = Some(template_of(seed, &self.profile).await?);
        Ok(())
    }
    async fn env(&mut self, _dirty: bool) -> Result<Box<dyn Env>, String> {
        let template = self.template.as_ref().ok_or("group not prepared")?;
        Ok(Box::new(TnsEnv {
            db: template.fork().map_err(|e| e.to_string())?,
            handle: None,
        }))
    }
}
