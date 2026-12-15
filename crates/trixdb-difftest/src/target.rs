//! Targets: each one hands out a fresh, seeded database per case and renders
//! everything it observes into one neutral form.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use oracle_rs::types::{OracleDate, OracleTimestamp};
use oracle_rs::{Config, Connection, Value as WireValue};
use trixdb::{
    Database, DbError, MemoryTemplate, Outcome as DbOutcome, Session, SessionConfig, TnsHandle,
    Value,
};
use trixdb_core::DataType;

use crate::case::{Bind, is_query};

/// The one user/schema every target runs cases as; goldens name it.
pub const SCHEMA: &str = "CORPUS";

/// Where a failure surfaced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Execute,
    Fetch,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Rows {
        /// (name, type family)
        columns: Vec<(String, &'static str)>,
        rows: Vec<String>,
    },
    Affected(u64),
    Done,
    Error {
        code: u32,
        message: String,
        phase: Phase,
    },
}

#[async_trait]
pub trait Conn: Send {
    async fn run(&mut self, sql: &str, binds: &[Bind]) -> Outcome;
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
    /// Seed group state; `dirty` says the previous case may have changed it.
    async fn prepare_group(&mut self, group: &str, seed: &[String]) -> Result<(), String>;
    async fn env(&mut self, dirty: bool) -> Result<Box<dyn Env>, String>;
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

struct Embedded {
    session: Arc<Mutex<Session>>,
    style: Style,
}

impl Embedded {
    fn new(db: &Database, style: Style) -> Self {
        let mut session = db.session_with(SessionConfig {
            schema: SCHEMA.to_string(),
            ..SessionConfig::oracle()
        });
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
        }
    }
}

fn db_error(e: &DbError, phase: Phase) -> Outcome {
    Outcome::Error {
        code: trixdb_core::codes::oracle(e),
        message: e.to_string(),
        phase,
    }
}

fn family(data_type: &DataType) -> &'static str {
    match data_type {
        DataType::Decimal { .. } | DataType::Int64 | DataType::Float64 => "NUMBER",
        DataType::Varchar { .. } => "CHAR",
        DataType::Date | DataType::DateOnly => "DATE",
        DataType::Timestamp { .. } => "TIMESTAMP",
        DataType::TimestampTz { .. } => "TIMESTAMP WITH TIME ZONE",
        DataType::Time { .. } => "TIME",
        DataType::IntervalYm { .. } => "INTERVAL YEAR TO MONTH",
        DataType::IntervalDs { .. } => "INTERVAL DAY TO SECOND",
        DataType::Bytes => "RAW",
        DataType::Bool => "BOOL",
        #[allow(unreachable_patterns)]
        _ => "OTHER",
    }
}

fn embedded_value(value: &Value) -> String {
    match value {
        Value::Null => "NULL".into(),
        Value::Bool(b) => b.to_string(),
        Value::Int64(v) => v.to_string(),
        Value::Float64(v) => number(&v.to_string()),
        Value::Varchar(s) => s.clone(),
        Value::Bytes(b) => format!("0x{}", hex(b)),
        Value::Timestamp(micros) => micros_text(*micros),
        // Same text as the wire targets: the local reading, without the zone.
        Value::TimestampTz {
            utc_micros,
            offset_minutes,
        } => micros_text(utc_micros + i64::from(*offset_minutes) * 60_000_000),
        Value::IntervalYm(months) => trixdb_sql::datetime::interval_ym_to_string(*months),
        // A default-precision interval column shows six fraction digits.
        Value::IntervalDs(micros) => {
            let text = trixdb_sql::datetime::interval_ds_to_string(*micros);
            match text.split_once('.') {
                Some((head, fraction)) => format!("{head}.{fraction:0<6}"),
                None => format!("{text}.000000"),
            }
        }
        #[allow(unreachable_patterns)]
        other => number(&match other {
            Value::Decimal(d) => d.to_string(),
            _ => format!("{other:?}"),
        }),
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
            let secs = days * 86_400
                + i64::from(*h) * 3600
                + i64::from(*mi) * 60
                + i64::from(*s);
            Value::Timestamp(secs * 1_000_000)
        }
    }
}

fn run_embedded(session: &mut Session, style: Style, sql: &str, binds: &[Value]) -> Outcome {
    let execution = if style == Style::Prepared {
        // Statements the prepare surface does not take run as text.
        match session.prepare(sql) {
            Ok(prepared) => session.execute_prepared(&prepared, binds),
            Err(DbError::Unsupported(_)) => session.execute(sql, binds),
            Err(e) => return db_error(&e, Phase::Execute),
        }
    } else {
        session.execute(sql, binds)
    };
    let execution = match execution {
        Ok(e) => e,
        Err(e) => return db_error(&e, Phase::Execute),
    };
    match execution.outcome {
        DbOutcome::Rows(mut cursor) => {
            let columns = cursor
                .schema()
                .iter()
                .map(|c| (c.name.clone(), family(&c.data_type)))
                .collect();
            let chunk = if style == Style::Prepared { 1 } else { 1024 };
            let mut rows = Vec::new();
            loop {
                match cursor.fetch(chunk, usize::MAX) {
                    Ok(batch) => {
                        let done = batch.len() < chunk;
                        rows.extend(batch.iter().map(|r| {
                            r.values
                                .iter()
                                .map(embedded_value)
                                .collect::<Vec<_>>()
                                .join(" | ")
                        }));
                        if done {
                            break;
                        }
                    }
                    Err(e) => return db_error(&e, Phase::Fetch),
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
    async fn run(&mut self, sql: &str, binds: &[Bind]) -> Outcome {
        let session = Arc::clone(&self.session);
        let cancel = session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancellation();
        let style = self.style;
        let sql = sql.to_string();
        let binds: Vec<Value> = binds.iter().map(embedded_bind).collect();
        let work = tokio::task::spawn_blocking(move || {
            let mut session = session.lock().unwrap_or_else(|e| e.into_inner());
            run_embedded(&mut session, style, &sql, &binds)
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

pub const CASE_TIMEOUT: Duration = Duration::from_secs(20);

fn crash(message: String) -> Outcome {
    Outcome::Error {
        code: 0,
        message,
        phase: Phase::Execute,
    }
}

async fn seed_database(db: &Database, seed: &[String]) -> Result<(), String> {
    let mut conn = Embedded::new(db, Style::Text);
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
    template: Option<MemoryTemplate>,
}

impl Memory {
    pub fn new(name: &str, style: Style) -> Self {
        Self {
            name: name.into(),
            style,
            template: None,
        }
    }
}

struct MemoryEnv {
    db: Database,
    style: Style,
}

#[async_trait]
impl Env for MemoryEnv {
    async fn connect(&mut self) -> Result<Box<dyn Conn>, String> {
        Ok(Box::new(Embedded::new(&self.db, self.style)))
    }
    async fn durable(&mut self) -> Result<Option<Box<dyn Conn>>, String> {
        let fork = self.db.fork_in_memory().map_err(|e| e.to_string())?;
        Ok(Some(Box::new(Embedded::new(&fork, self.style))))
    }
}

async fn template_of(seed: &[String]) -> Result<MemoryTemplate, String> {
    let db = Database::in_memory().map_err(|e| e.to_string())?;
    seed_database(&db, seed).await?;
    db.memory_template().map_err(|e| e.to_string())
}

#[async_trait]
impl Target for Memory {
    fn name(&self) -> &str {
        &self.name
    }
    async fn prepare_group(&mut self, _group: &str, seed: &[String]) -> Result<(), String> {
        self.template = Some(template_of(seed).await?);
        Ok(())
    }
    async fn env(&mut self, _dirty: bool) -> Result<Box<dyn Env>, String> {
        let template = self.template.as_ref().ok_or("group not prepared")?;
        Ok(Box::new(MemoryEnv {
            db: template.fork().map_err(|e| e.to_string())?,
            style: self.style,
        }))
    }
}

pub struct Redb {
    seed: Vec<String>,
}

impl Redb {
    pub fn new() -> Self {
        Self { seed: Vec::new() }
    }
}

struct RedbEnv {
    db: Option<Database>,
    dir: tempfile::TempDir,
}

#[async_trait]
impl Env for RedbEnv {
    async fn connect(&mut self) -> Result<Box<dyn Conn>, String> {
        let db = self.db.as_ref().ok_or("database closed")?;
        Ok(Box::new(Embedded::new(db, Style::Text)))
    }
    async fn durable(&mut self) -> Result<Option<Box<dyn Conn>>, String> {
        self.db = None;
        let db = Database::open(self.dir.path().join("db"))
            .map_err(|e| format!("reopen: {e}"))?;
        let conn = Embedded::new(&db, Style::Text);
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
        seed_database(&db, &self.seed).await?;
        Ok(Box::new(RedbEnv { db: Some(db), dir }))
    }
}

// ---------------------------------------------------------------------------
// Wire (TrixDB listener and Oracle share one client and one renderer)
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

fn wire_error(e: &oracle_rs::Error, phase: Phase) -> Outcome {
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
    Outcome::Error {
        code,
        message,
        phase,
    }
}

fn wire_bind(bind: &Bind) -> WireValue {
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

fn wire_family(debug: &str) -> &'static str {
    let t = debug.to_ascii_lowercase();
    if t.contains("number") || t.contains("integer") || t.contains("binary") || t.contains("float")
    {
        "NUMBER"
    } else if t.contains("char") || t.contains("clob") || t.contains("long") {
        "CHAR"
    } else if t == "timestamptz" {
        "TIMESTAMP WITH TIME ZONE"
    } else if t.contains("timestamp") {
        "TIMESTAMP"
    } else if t == "intervalym" {
        "INTERVAL YEAR TO MONTH"
    } else if t == "intervalds" {
        "INTERVAL DAY TO SECOND"
    } else if t == "date" {
        "DATE"
    } else if t.contains("raw") || t.contains("blob") {
        "RAW"
    } else if t.contains("bool") {
        "BOOL"
    } else {
        "OTHER"
    }
}

impl Wire {
    async fn value(&self, value: &WireValue) -> String {
        match value {
            WireValue::Null => "NULL".into(),
            WireValue::String(s) => s.clone(),
            WireValue::Integer(v) => v.to_string(),
            WireValue::Float(v) => number(&v.to_string()),
            WireValue::Number(n) => number(n.as_str()),
            WireValue::Boolean(b) => b.to_string(),
            WireValue::Bytes(b) => format!("0x{}", hex(b)),
            WireValue::Date(d) => datetime(d.year, d.month, d.day, d.hour, d.minute, d.second, 0),
            WireValue::Timestamp(t) => timestamp(t),
            WireValue::Lob(oracle_rs::types::LobValue::Locator(locator)) => {
                match self.conn.read_lob(locator).await {
                    Ok(oracle_rs::types::LobData::String(s)) => s,
                    Ok(oracle_rs::types::LobData::Bytes(b)) => format!("0x{}", hex(&b)),
                    Err(e) => format!("<lob read failed: {e}>"),
                }
            }
            other => format!("{other:?}"),
        }
    }

    async fn query(&mut self, sql: &str, binds: &[WireValue]) -> Outcome {
        let mut result = match self.conn.query(sql, binds).await {
            Ok(r) => r,
            Err(e) => return wire_error(&e, Phase::Execute),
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
                Err(e) => return wire_error(&e, Phase::Fetch),
            }
        }
        let mut rows = Vec::with_capacity(raw.len());
        for row in &raw {
            let mut cells = Vec::with_capacity(row.len());
            for i in 0..row.len() {
                cells.push(match row.get(i) {
                    Some(v) => self.value(v).await,
                    None => "NULL".into(),
                });
            }
            rows.push(cells.join(" | "));
        }
        Outcome::Rows {
            columns: columns
                .iter()
                .map(|c| (c.name.clone(), wire_family(&format!("{:?}", c.oracle_type))))
                .collect(),
            rows,
        }
    }

    async fn statement(&mut self, sql: &str, binds: &[WireValue]) -> Outcome {
        match first(sql).as_str() {
            "COMMIT" if sql.split_whitespace().count() == 1 => match self.conn.commit().await {
                Ok(()) => Outcome::Done,
                Err(e) => wire_error(&e, Phase::Execute),
            },
            "ROLLBACK" if sql.split_whitespace().count() == 1 => {
                match self.conn.rollback().await {
                    Ok(()) => Outcome::Done,
                    Err(e) => wire_error(&e, Phase::Execute),
                }
            }
            word => match self.conn.execute(sql, binds).await {
                Ok(r) if matches!(word, "INSERT" | "UPDATE" | "DELETE" | "MERGE") => {
                    Outcome::Affected(r.rows_affected)
                }
                Ok(_) => Outcome::Done,
                Err(e) => wire_error(&e, Phase::Execute),
            },
        }
    }
}

fn first(sql: &str) -> String {
    crate::case::first_word(sql)
}

#[async_trait]
impl Conn for Wire {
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
}

impl Tns {
    pub fn new() -> Self {
        Self { template: None }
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
            self.handle = Some(
                self.db
                    .serve_tns("127.0.0.1:0")
                    .await
                    .map_err(|e| e.to_string())?,
            );
        }
        let address = self.handle.as_ref().ok_or("no listener")?.local_addr();
        let wire = wire_connect(&address.to_string(), "FREEPDB1", SCHEMA, "trixdb").await?;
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
        self.template = Some(template_of(seed).await?);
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

/// The reference server. The `CORPUS` user is dropped and recreated per group
/// and after any case that may have changed it, so the server must be
/// disposable.
pub struct Oracle {
    address: String,
    service: String,
    admin: (String, String),
    seed: Vec<String>,
    stale: bool,
}

const ORACLE_PASSWORD: &str = "Difftest1";

impl Oracle {
    /// `spec` is `host:port/service`; `admin` is `user/password`.
    pub fn new(spec: &str, admin: &str) -> Result<Self, String> {
        let (address, service) = spec.split_once('/').ok_or("oracle: host:port/service")?;
        let (user, pass) = admin.split_once('/').ok_or("oracle admin: user/password")?;
        Ok(Self {
            address: address.into(),
            service: service.into(),
            admin: (user.into(), pass.into()),
            seed: Vec::new(),
            stale: true,
        })
    }

    async fn rebuild(&mut self) -> Result<(), String> {
        let mut admin = wire_connect(&self.address, &self.service, &self.admin.0, &self.admin.1)
            .await?;
        // ORA-01918 (no such user) is expected on the first build.
        admin.run(&format!("DROP USER {SCHEMA} CASCADE"), &[]).await;
        for sql in [
            format!(
                "CREATE USER {SCHEMA} IDENTIFIED BY {ORACLE_PASSWORD} DEFAULT TABLESPACE USERS QUOTA UNLIMITED ON USERS"
            ),
            format!(
                "GRANT CREATE SESSION, CREATE TABLE, CREATE VIEW, CREATE SEQUENCE, CREATE PROCEDURE, \
                 CREATE TRIGGER, CREATE SYNONYM, CREATE MATERIALIZED VIEW, CREATE TYPE TO {SCHEMA}"
            ),
        ] {
            if let Outcome::Error { message, .. } = admin.run(&sql, &[]).await {
                return Err(format!("oracle `{sql}`: {message}"));
            }
        }
        let mut owner = self.session().await?;
        for sql in self.seed.iter().map(String::as_str).chain(["COMMIT"]) {
            if let Outcome::Error { message, .. } = owner.run(sql, &[]).await {
                return Err(format!("oracle seed `{sql}`: {message}"));
            }
        }
        self.stale = false;
        Ok(())
    }

    async fn session(&self) -> Result<Wire, String> {
        session(&self.address, &self.service).await
    }
}

async fn session(address: &str, service: &str) -> Result<Wire, String> {
    let mut wire = wire_connect(address, service, SCHEMA, ORACLE_PASSWORD).await?;
    for setting in [
        "NLS_DATE_FORMAT = 'YYYY-MM-DD HH24:MI:SS'",
        "NLS_TIMESTAMP_FORMAT = 'YYYY-MM-DD HH24:MI:SS.FF'",
        "NLS_TIMESTAMP_TZ_FORMAT = 'YYYY-MM-DD HH24:MI:SS.FF TZH:TZM'",
        "NLS_NUMERIC_CHARACTERS = '.,'",
        "TIME_ZONE = 'UTC'",
    ] {
        let sql = format!("ALTER SESSION SET {setting}");
        if let Outcome::Error { message, .. } = wire.run(&sql, &[]).await {
            return Err(format!("oracle `{sql}`: {message}"));
        }
    }
    Ok(wire)
}

struct OracleEnv {
    address: String,
    service: String,
}

#[async_trait]
impl Env for OracleEnv {
    async fn connect(&mut self) -> Result<Box<dyn Conn>, String> {
        Ok(Box::new(
            session(&self.address, &self.service).await?,
        ))
    }
}

#[async_trait]
impl Target for Oracle {
    fn name(&self) -> &str {
        "oracle"
    }
    fn is_reference(&self) -> bool {
        true
    }
    async fn prepare_group(&mut self, _group: &str, seed: &[String]) -> Result<(), String> {
        self.seed = seed.to_vec();
        self.stale = true;
        Ok(())
    }
    async fn env(&mut self, dirty: bool) -> Result<Box<dyn Env>, String> {
        if self.stale || dirty {
            self.rebuild().await?;
        }
        Ok(Box::new(OracleEnv {
            address: self.address.clone(),
            service: self.service.clone(),
        }))
    }
}

// ---------------------------------------------------------------------------
// Rendering shared by all targets
// ---------------------------------------------------------------------------

/// Canonical decimal text: no trailing fraction zeros, a leading zero.
pub fn number(text: &str) -> String {
    let mut s = text.to_string();
    if s.contains('.') && !s.contains(['e', 'E']) {
        s.truncate(s.trim_end_matches('0').trim_end_matches('.').len());
    }
    if s.starts_with('.') {
        s.insert(0, '0');
    } else if s.starts_with("-.") {
        s.insert(1, '0');
    }
    if s.is_empty() || s == "-0" {
        s = "0".into();
    }
    s
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn datetime(y: i32, mo: u8, d: u8, h: u8, mi: u8, s: u8, micros: u32) -> String {
    let mut out = format!("{y:04}-{mo:02}-{d:02}");
    if h != 0 || mi != 0 || s != 0 || micros != 0 {
        out.push_str(&format!(" {h:02}:{mi:02}:{s:02}"));
        if micros != 0 {
            out.push_str(format!(".{micros:06}").trim_end_matches('0'));
        }
    }
    out
}

fn timestamp(t: &OracleTimestamp) -> String {
    let mut out = datetime(
        t.year,
        t.month,
        t.day,
        t.hour,
        t.minute,
        t.second,
        t.microsecond,
    );
    if t.tz_hour_offset != 0 || t.tz_minute_offset != 0 {
        let sign = if t.tz_hour_offset < 0 || t.tz_minute_offset < 0 {
            '-'
        } else {
            '+'
        };
        out.push_str(&format!(
            " {sign}{:02}:{:02}",
            t.tz_hour_offset.unsigned_abs(),
            t.tz_minute_offset.unsigned_abs()
        ));
    }
    out
}

fn micros_text(micros: i64) -> String {
    let secs = micros.div_euclid(1_000_000);
    let frac = micros.rem_euclid(1_000_000) as u32;
    let (y, mo, d) = civil_from_days(secs.div_euclid(86_400));
    let t = secs.rem_euclid(86_400);
    datetime(
        y as i32,
        mo as u8,
        d as u8,
        (t / 3600) as u8,
        (t / 60 % 60) as u8,
        (t % 60) as u8,
        frac,
    )
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = i64::from((m + 9) % 12);
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}
