//! MySQL-dialect targets: TrixDB behind its MySQL listener, and a real
//! MariaDB/MySQL server as the reference.

#[allow(unused_imports)]
use async_trait::async_trait;
use mysql_async::consts::{ColumnFlags, ColumnType};
use mysql_async::prelude::*;
use mysql_async::{Conn, Opts, OptsBuilder, Value as My};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use trixdb::{Database, MemoryTemplate};
use trixdb_core::DataType;

use crate::case::{Bind, is_query};
use crate::mysql_sandbox::{Backend, Image, Lessee, OwnedServer, RUNNER_USER, Timing};
use crate::observe::*;
use crate::target::{
    CASE_TIMEOUT, Conn as DiffConn, Env, Target, WIRE_PASSWORD, crash, template_of,
};
use crate::variant::{self, Claim, PathCounts};

/// The session SQL mode both sides of a MySQL-dialect run use.
pub const SQL_MODES: [&str; 6] = [
    "ONLY_FULL_GROUP_BY",
    "STRICT_TRANS_TABLES",
    "NO_ZERO_IN_DATE",
    "NO_ZERO_DATE",
    "ERROR_FOR_DIVISION_BY_ZERO",
    "NO_ENGINE_SUBSTITUTION",
];

// ---------------------------------------------------------------------------
// Embedded descriptors
// ---------------------------------------------------------------------------

pub fn embedded_family(data_type: &DataType) -> Family {
    match data_type {
        DataType::Decimal { .. }
        | DataType::Int64
        | DataType::Float64
        | DataType::Float32
        | DataType::Year
        | DataType::Bit { .. }
        | DataType::Unsigned { .. }
        | DataType::Bool => Family::Number,
        DataType::DateOnly => Family::Date,
        DataType::Date
        | DataType::Timestamp { .. }
        | DataType::TimestampLtz { .. }
        | DataType::TimestampTz { .. } => Family::Datetime,
        DataType::Time { .. } => Family::Time,
        DataType::Bytes | DataType::Blob | DataType::Geometry { .. } => Family::Raw,
        _ => Family::Char,
    }
}

// ---------------------------------------------------------------------------
// Wire client (shared by TrixDB's listener and the reference server)
// ---------------------------------------------------------------------------

struct Client {
    conn: Conn,
    /// Binary protocol (COM_STMT_PREPARE / EXECUTE) for every statement the
    /// server allows in it.
    prepared: bool,
    counts: PathCounts,
}

fn wire_family(kind: ColumnType, flags: ColumnFlags, charset: u16) -> Family {
    use ColumnType::*;
    match kind {
        MYSQL_TYPE_DECIMAL
        | MYSQL_TYPE_NEWDECIMAL
        | MYSQL_TYPE_TINY
        | MYSQL_TYPE_SHORT
        | MYSQL_TYPE_LONG
        | MYSQL_TYPE_FLOAT
        | MYSQL_TYPE_DOUBLE
        | MYSQL_TYPE_LONGLONG
        | MYSQL_TYPE_INT24
        | MYSQL_TYPE_YEAR
        | MYSQL_TYPE_BIT => Family::Number,
        MYSQL_TYPE_DATE | MYSQL_TYPE_NEWDATE => Family::Date,
        MYSQL_TYPE_TIMESTAMP
        | MYSQL_TYPE_DATETIME
        | MYSQL_TYPE_TIMESTAMP2
        | MYSQL_TYPE_DATETIME2 => Family::Datetime,
        MYSQL_TYPE_TIME | MYSQL_TYPE_TIME2 => Family::Time,
        MYSQL_TYPE_GEOMETRY => Family::Raw,
        MYSQL_TYPE_TINY_BLOB
        | MYSQL_TYPE_MEDIUM_BLOB
        | MYSQL_TYPE_LONG_BLOB
        | MYSQL_TYPE_BLOB
        | MYSQL_TYPE_VAR_STRING
        | MYSQL_TYPE_STRING
        | MYSQL_TYPE_VARCHAR
            if flags.contains(ColumnFlags::BINARY_FLAG) && charset == 63 =>
        {
            Family::Raw
        }
        _ => Family::Char,
    }
}

/// A typed cell from the driver's value. Invalid UTF-8 in a text column or a
/// malformed DECIMAL is an error of the observation, not replacement text.
fn wire_cell(value: &My, kind: ColumnType, family: Family) -> Result<Cell, String> {
    let utf8 = |bytes: &[u8]| {
        String::from_utf8(bytes.to_vec())
            .map_err(|e| format!("column text is not valid UTF-8: {e}"))
    };
    Ok(match value {
        My::NULL => Cell::Null,
        My::Int(v) => Cell::Exact(Decimal::from_i64(*v)),
        My::UInt(v) => Cell::Exact(Decimal::new(false, &v.to_string(), 0)),
        My::Float(v) => Cell::Float(Float::f32(*v)),
        My::Double(v) => Cell::Float(Float::f64(*v)),
        My::Date(y, mo, d, h, mi, s, us) => {
            let date = DateParts {
                year: i32::from(*y),
                month: *mo,
                day: *d,
                hour: *h,
                minute: *mi,
                second: *s,
            };
            if family == Family::Date {
                Cell::Date(date)
            } else {
                Cell::Timestamp(TimeParts {
                    date,
                    nanos: *us * 1000,
                    offset_minutes: None,
                })
            }
        }
        My::Time(neg, days, h, m, s, us) => {
            let total = (i128::from(*days) * 24 + i128::from(*h)) * 3600
                + i128::from(*m) * 60
                + i128::from(*s);
            let nanos = total * 1_000_000_000 + i128::from(*us) * 1000;
            Cell::Time {
                nanos: if *neg { -nanos } else { nanos },
            }
        }
        // The text protocol sends every value as its text; the column type
        // says how to read it.
        My::Bytes(bytes) => match family {
            Family::Raw => Cell::Bytes(bytes.clone()),
            Family::Number if kind == ColumnType::MYSQL_TYPE_BIT => Cell::Exact(Decimal::new(
                false,
                &bytes
                    .iter()
                    .fold(0u128, |a, b| (a << 8) | u128::from(*b))
                    .to_string(),
                0,
            )),
            Family::Number if kind == ColumnType::MYSQL_TYPE_FLOAT => {
                let t = utf8(bytes)?;
                Cell::Float(Float::f32(
                    t.trim()
                        .parse()
                        .map_err(|_| format!("not a FLOAT: {t:?}"))?,
                ))
            }
            Family::Number if kind == ColumnType::MYSQL_TYPE_DOUBLE => {
                let t = utf8(bytes)?;
                Cell::Float(Float::f64(
                    t.trim()
                        .parse()
                        .map_err(|_| format!("not a DOUBLE: {t:?}"))?,
                ))
            }
            Family::Number => Cell::Exact(Decimal::parse(&utf8(bytes)?)?),
            Family::Date => Cell::Date(parse_datetime(&utf8(bytes)?)?.0),
            Family::Datetime => {
                let (date, nanos) = parse_datetime(&utf8(bytes)?)?;
                Cell::Timestamp(TimeParts {
                    date,
                    nanos,
                    offset_minutes: None,
                })
            }
            Family::Time => Cell::Time {
                nanos: parse_time(&utf8(bytes)?)?,
            },
            _ => Cell::Text(utf8(bytes)?),
        },
    })
}

fn fraction_nanos(frac: &str) -> Result<u32, String> {
    if frac.len() > 9 || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("bad fraction {frac:?}"));
    }
    Ok(format!("{frac:0<9}").parse().unwrap_or(0))
}

/// `YYYY-MM-DD[ HH:MM:SS[.f]]` as the text protocol sends DATE/DATETIME.
fn parse_datetime(text: &str) -> Result<(DateParts, u32), String> {
    let bad = || format!("not a DATE/DATETIME: {text:?}");
    let (day, time) = match text.split_once(' ') {
        Some((d, t)) => (d, Some(t)),
        None => (text, None),
    };
    let mut d = day.splitn(3, '-').map(|p| p.parse::<i32>());
    let (Some(Ok(year)), Some(Ok(month)), Some(Ok(dd))) = (d.next(), d.next(), d.next()) else {
        return Err(bad());
    };
    let (mut hour, mut minute, mut second, mut nanos) = (0, 0, 0, 0);
    if let Some(t) = time {
        let (hms, frac) = t.split_once('.').unwrap_or((t, ""));
        let mut p = hms.splitn(3, ':').map(|p| p.parse::<u8>());
        let (Some(Ok(h)), Some(Ok(m)), Some(Ok(s))) = (p.next(), p.next(), p.next()) else {
            return Err(bad());
        };
        (hour, minute, second, nanos) = (h, m, s, fraction_nanos(frac)?);
    }
    Ok((
        DateParts {
            year,
            month: month as u8,
            day: dd as u8,
            hour,
            minute,
            second,
        },
        nanos,
    ))
}

/// `[-]H+:MM:SS[.f]` as the text protocol sends TIME, in nanoseconds.
fn parse_time(text: &str) -> Result<i128, String> {
    let bad = || format!("not a TIME: {text:?}");
    let (negative, body) = match text.strip_prefix('-') {
        Some(b) => (true, b),
        None => (false, text),
    };
    let (hms, frac) = body.split_once('.').unwrap_or((body, ""));
    let mut p = hms.splitn(3, ':').map(|p| p.parse::<i128>());
    let (Some(Ok(h)), Some(Ok(m)), Some(Ok(s))) = (p.next(), p.next(), p.next()) else {
        return Err(bad());
    };
    let nanos = ((h * 60 + m) * 60 + s) * 1_000_000_000 + i128::from(fraction_nanos(frac)?);
    Ok(if negative { -nanos } else { nanos })
}

fn wire_error(error: &mysql_async::Error, stage: Stage) -> Outcome {
    match error {
        mysql_async::Error::Server(server) => Outcome::Error {
            code: u32::from(server.code),
            message: server.message.clone(),
            stage,
            rows_before: 0,
        },
        // Not a server answer: a fault of the transport or the driver.
        other => Outcome::failure(stage, format!("driver error: {other}")),
    }
}

fn wire_bind(bind: &Bind) -> My {
    match bind {
        Bind::Null => My::NULL,
        Bind::Int(v) => My::Int(*v),
        Bind::Float(v) => My::Double(*v),
        Bind::Str(s) => My::Bytes(s.clone().into_bytes()),
        Bind::Bytes(b) => My::Bytes(b.clone()),
        Bind::Date(y, mo, d, h, mi, s) => My::Date(*y as u16, *mo, *d, *h, *mi, *s, 0),
    }
}

async fn finish<P: mysql_async::prelude::Protocol>(
    mut result: mysql_async::QueryResult<'_, '_, P>,
    sql: &str,
) -> Outcome {
    if crate::case::first_word(sql) == "CALL" {
        let mut sets = Vec::new();
        loop {
            if result.columns_ref().is_empty() {
                let affected = result.affected_rows();
                // A failure after the last set surfaces only now.
                let end = Box::new(match result.drop_result().await {
                    Ok(()) => Outcome::Affected(affected),
                    Err(error) => wire_error(&error, Stage::Execute),
                });
                return if sets.is_empty() && matches!(*end, Outcome::Error { .. }) {
                    *end
                } else {
                    Outcome::Results { sets, end }
                };
            }
            match read_rows(&mut result).await {
                Ok(rows) => sets.push(rows),
                Err(error) => {
                    return Outcome::Results {
                        sets,
                        end: Box::new(error),
                    };
                }
            }
        }
    }
    if !is_query(sql) {
        let affected = result.affected_rows();
        let _ = result.drop_result().await;
        let word = crate::case::first_word(sql);
        return if matches!(word.as_str(), "INSERT" | "UPDATE" | "DELETE" | "REPLACE") {
            Outcome::Affected(affected)
        } else {
            Outcome::Done
        };
    }
    read_rows(&mut result)
        .await
        .unwrap_or_else(|failure| failure)
}

/// The rows of the current result set, or the failure that ended it.
async fn read_rows<P: mysql_async::prelude::Protocol>(
    result: &mut mysql_async::QueryResult<'_, '_, P>,
) -> Result<Outcome, Outcome> {
    let meta: Vec<(Descriptor, ColumnType)> = result
        .columns()
        .map(|cols| {
            cols.iter()
                .map(|c| {
                    let family = wire_family(c.column_type(), c.flags(), c.character_set());
                    let mut d =
                        Descriptor::new(&c.name_str(), family, &format!("{:?}", c.column_type()));
                    if matches!(
                        c.column_type(),
                        ColumnType::MYSQL_TYPE_DECIMAL | ColumnType::MYSQL_TYPE_NEWDECIMAL
                    ) {
                        d.scale = Some(i32::from(c.decimals()));
                    }
                    d.nullable = Some(!c.flags().contains(ColumnFlags::NOT_NULL_FLAG));
                    (d, c.column_type())
                })
                .collect()
        })
        .unwrap_or_default();
    let rows: Vec<mysql_async::Row> = match result.collect().await {
        Ok(rows) => rows,
        Err(e) => return Err(wire_error(&e, Stage::FirstFetch)),
    };
    let mut typed = Vec::with_capacity(rows.len());
    for (n, row) in rows.iter().enumerate() {
        let mut cells = Vec::with_capacity(row.len());
        for i in 0..row.len() {
            let Some((d, kind)) = meta.get(i) else {
                return Err(Outcome::failure(
                    Stage::FirstFetch,
                    format!("row {n} has no descriptor for column {i}"),
                ));
            };
            match wire_cell(&row[i], *kind, d.family) {
                Ok(c) => cells.push(c),
                Err(m) => {
                    return Err(Outcome::failure(
                        Stage::FirstFetch,
                        format!("row {n} column {}: {m}", d.name),
                    ));
                }
            }
        }
        typed.push(cells);
    }
    Ok(Outcome::Rows {
        columns: meta.into_iter().map(|m| m.0).collect(),
        rows: typed,
    })
}

/// ER_UNSUPPORTED_PS: the statement cannot be used in the binary protocol.
const UNSUPPORTED_IN_PS: u16 = 1295;

impl Client {
    async fn execute(&mut self, sql: &str, binds: &[Bind]) -> Outcome {
        let args: Vec<My> = binds.iter().map(wire_bind).collect();
        if self.prepared || !args.is_empty() {
            match self.conn.exec_iter(sql, args.clone()).await {
                Ok(result) => {
                    // A bound statement needs the binary protocol even in the text variant.
                    self.counts.add(
                        if self.prepared {
                            variant::PREPARED_RUNS
                        } else {
                            variant::BOUND_RUNS
                        },
                        1,
                    );
                    return finish(result, sql).await;
                }
                // Only this one refusal falls back; any other prepare
                // failure is a result the reference must match.
                Err(mysql_async::Error::Server(s))
                    if self.prepared && args.is_empty() && s.code == UNSUPPORTED_IN_PS =>
                {
                    self.counts.add(variant::PREPARE_FALLBACKS, 1);
                }
                Err(e) => return wire_error(&e, Stage::Prepare),
            }
        }
        self.counts.add(variant::TEXT_RUNS, 1);
        match self.conn.query_iter(sql).await {
            Ok(result) => finish(result, sql).await,
            Err(e) => wire_error(&e, Stage::Execute),
        }
    }
}

#[async_trait]
impl DiffConn for Client {
    fn caps(&self) -> Caps {
        // mysql_async prepares, executes and buffers inside one call.
        Caps::MERGED
    }
    fn paths(&mut self) -> PathCounts {
        self.counts.clone()
    }
    fn reset_paths(&mut self) {
        self.counts = PathCounts::default();
    }
    async fn run(&mut self, sql: &str, binds: &[Bind]) -> Outcome {
        tokio::time::timeout(CASE_TIMEOUT, self.execute(sql, binds))
            .await
            .unwrap_or_else(|_| crash("timeout".into()))
    }
}

async fn connect(options: OptsBuilder, prepared: bool) -> Result<Box<dyn DiffConn>, String> {
    let conn = tokio::time::timeout(CASE_TIMEOUT, Conn::new(Opts::from(options)))
        .await
        .map_err(|_| "connect timeout".to_string())?
        .map_err(|e| format!("connect: {e}"))?;
    Ok(Box::new(Client {
        conn,
        prepared,
        counts: PathCounts::default(),
    }))
}

// ---------------------------------------------------------------------------
// TrixDB behind the MySQL listener
// ---------------------------------------------------------------------------

pub struct MysqlWire {
    name: String,
    prepared: bool,
    template: Option<MemoryTemplate>,
    profile: Arc<Profile>,
}

impl MysqlWire {
    pub fn new(name: &str, prepared: bool, profile: Arc<Profile>) -> Self {
        Self {
            name: name.into(),
            prepared,
            template: None,
            profile,
        }
    }
}

struct WireEnv {
    db: Database,
    prepared: bool,
    handle: Option<trixdb::MysqlHandle>,
}

#[async_trait]
impl Env for WireEnv {
    async fn connect(&mut self) -> Result<Box<dyn DiffConn>, String> {
        if self.handle.is_none() {
            self.handle = Some(
                self.db
                    .serve_mysql("127.0.0.1:0")
                    .await
                    .map_err(|e| e.to_string())?,
            );
        }
        let address = self.handle.as_ref().ok_or("no listener")?.local_addr();
        connect(
            OptsBuilder::default()
                .ip_or_hostname("127.0.0.1")
                .tcp_port(address.port())
                .db_name(Some("corpus"))
                .user(Some(RUNNER_USER))
                .pass(Some(WIRE_PASSWORD)),
            self.prepared,
        )
        .await
    }
    async fn close(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.stop().await;
        }
    }
}

#[async_trait]
impl Target for MysqlWire {
    fn name(&self) -> &str {
        &self.name
    }
    fn claims(&self) -> Vec<Claim> {
        vec![if self.prepared {
            Claim::BinaryProtocol
        } else {
            Claim::Text
        }]
    }
    async fn prepare_group(&mut self, _group: &str, seed: &[String]) -> Result<(), String> {
        self.template = Some(template_of(seed, &self.profile).await?);
        Ok(())
    }
    async fn env(&mut self, _dirty: bool) -> Result<Box<dyn Env>, String> {
        let template = self.template.as_ref().ok_or("group not prepared")?;
        Ok(Box::new(WireEnv {
            db: template.fork().map_err(|e| e.to_string())?,
            prepared: self.prepared,
            handle: None,
        }))
    }
}

// ---------------------------------------------------------------------------
// The reference server (MariaDB or MySQL)
// ---------------------------------------------------------------------------

/// The message of a failed setup or seed statement: a server error or a
/// harness fault, both of which stop the run.
fn failure_message(outcome: &Outcome) -> Option<String> {
    match outcome {
        Outcome::Error { message, .. } | Outcome::Fault { message, .. } => Some(message.clone()),
        _ => None,
    }
}

pub struct Reference {
    server: Arc<tokio::sync::Mutex<OwnedServer>>,
    name: &'static str,
    seed: Vec<String>,
    connections: Arc<AtomicUsize>,
    build: ServerBuild,
    settings: Settings,
}

impl Reference {
    /// The only constructor: a fresh container owned by this run. No address,
    /// credential or container name is accepted from the caller. The session
    /// settings are read back from the running server before any case.
    pub async fn launch(backend: Box<dyn Backend>, image: Image) -> Result<(Self, Lessee), String> {
        let name = image.target_name();
        let product = if name == "mariadb" {
            "mariadb"
        } else {
            "mysql"
        };
        let owned = OwnedServer::launch(backend, image, Timing::REAL).await?;
        let build = ServerBuild {
            product: product.into(),
            version: if owned.version.is_empty() {
                "unknown".into()
            } else {
                owned.version.clone()
            },
            image_digest: Some(owned.image_id.clone()),
            detail: owned.version.clone(),
        };
        let server = Arc::new(tokio::sync::Mutex::new(owned));
        let connections = Arc::new(AtomicUsize::new(0));
        let lessee = Lessee {
            server: server.clone(),
            connections: connections.clone(),
        };
        let settings = match Self::probe(&server).await {
            Ok(s) => s,
            Err(e) => {
                return Err(match lessee.cleanup().await {
                    Ok(()) => format!("{e} (the owned container was removed)"),
                    Err(c) => format!("{e}; cleanup failed: {c}"),
                });
            }
        };
        Ok((
            Self {
                server,
                name,
                seed: Vec::new(),
                connections,
                build,
                settings,
            },
            lessee,
        ))
    }

    /// Open the session the cases run in and read its settings back.
    async fn probe(server: &Arc<tokio::sync::Mutex<OwnedServer>>) -> Result<Settings, String> {
        let (port, secret) = {
            let mut s = server.lock().await;
            let port = s.reset_case_state().await?;
            (port, s.runner_password().expose().to_string())
        };
        let options = OptsBuilder::default()
            .ip_or_hostname("127.0.0.1")
            .tcp_port(port)
            .user(Some(RUNNER_USER))
            .pass(Some(secret.clone()));
        let mut env = ReferenceEnv {
            options,
            connections: Arc::new(AtomicUsize::new(0)),
            secret,
        };
        let mut conn = env.connect().await?;
        let read = conn
            .run(
                "SELECT @@sql_mode, @@session.time_zone, @@character_set_client, @@character_set_connection, \
                 @@character_set_results, @@collation_connection",
                &[],
            )
            .await;
        let Outcome::Rows { rows, .. } = read else {
            return Err(format!("cannot read the session settings back: {read:?}"));
        };
        let text = |i: usize| match rows.first().and_then(|r| r.get(i)) {
            Some(Cell::Text(t)) => Ok(t.clone()),
            other => Err(format!("session setting {i} is not text: {other:?}")),
        };
        let modes: Vec<String> = text(0)?
            .split(',')
            .filter(|m| !m.is_empty())
            .map(str::to_string)
            .collect();
        let (zone, client, connection, results, collation) =
            (text(1)?, text(2)?, text(3)?, text(4)?, text(5)?);
        // What the reference runs with must be what the embedded targets run with.
        let mut want: Vec<&str> = SQL_MODES.to_vec();
        want.sort_unstable();
        let mut got: Vec<&str> = modes.iter().map(String::as_str).collect();
        got.sort_unstable();
        if want != got {
            return Err(format!(
                "the reference session reports sql_mode {got:?}, not the configured {want:?}"
            ));
        }
        if zone != "+00:00" {
            return Err(format!(
                "the reference session reports time_zone {zone:?}, not +00:00"
            ));
        }
        Ok(Settings {
            driver: "mysql_async 0.36 (text and binary protocol)".into(),
            sql_modes: modes,
            charset: format!(
                "client {client}; connection {connection}; results {results}; collation {collation}"
            ),
            zone,
            nls: Vec::new(),
        })
    }
}

struct ReferenceEnv {
    options: OptsBuilder,
    connections: Arc<AtomicUsize>,
    secret: String,
}

impl ReferenceEnv {
    fn redact(&self, text: String) -> String {
        text.replace(&self.secret, "<redacted>")
    }
}

#[async_trait]
impl Env for ReferenceEnv {
    async fn connect(&mut self) -> Result<Box<dyn DiffConn>, String> {
        self.connections.fetch_add(1, Ordering::Relaxed);
        let mut conn = connect(self.options.clone(), false)
            .await
            .map_err(|e| self.redact(e))?;
        // Mirror the session settings TrixDB's MySQL dialect runs with.
        for sql in [
            "SET time_zone = '+00:00'".to_string(),
            format!("SET sql_mode = '{}'", SQL_MODES.join(",")),
        ] {
            if let Some(message) = failure_message(&conn.run(&sql, &[]).await) {
                return Err(format!("`{sql}`: {message}"));
            }
        }
        Ok(conn)
    }
}

#[async_trait]
impl Target for Reference {
    fn name(&self) -> &str {
        self.name
    }
    fn is_reference(&self) -> bool {
        true
    }
    fn build(&self) -> Option<ServerBuild> {
        Some(self.build.clone())
    }
    fn settings(&self) -> Option<Settings> {
        Some(self.settings.clone())
    }
    /// Seed capture only; nothing is administered here.
    async fn prepare_group(&mut self, _group: &str, seed: &[String]) -> Result<(), String> {
        self.seed = seed.to_vec();
        Ok(())
    }
    async fn env(&mut self, _dirty: bool) -> Result<Box<dyn Env>, String> {
        // Ownership is re-verified and `corpus` recreated on the owned server
        // only; a failure at any point leaves no half-seeded state behind
        // because the next case recreates the schema before seeding.
        let (port, secret) = {
            let mut server = self.server.lock().await;
            let port = server.reset_case_state().await?;
            (port, server.runner_password().expose().to_string())
        };
        let options = OptsBuilder::default()
            .ip_or_hostname("127.0.0.1")
            .tcp_port(port)
            .user(Some(RUNNER_USER))
            .pass(Some(secret.clone()))
            .db_name(Some("corpus"));
        let mut env = ReferenceEnv {
            options,
            connections: self.connections.clone(),
            secret,
        };
        let mut conn = env.connect().await?;
        for sql in &self.seed {
            if let Some(message) = failure_message(&conn.run(sql, &[]).await) {
                return Err(format!("seed `{sql}`: {message}"));
            }
        }
        if let Some(message) = failure_message(&conn.run("COMMIT", &[]).await) {
            return Err(format!("seed commit: {message}"));
        }
        Ok(Box::new(env))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_and_seed_stop_on_faults_as_well_as_errors() {
        let error = Outcome::Error {
            code: 1064,
            message: "e".into(),
            stage: Stage::Execute,
            rows_before: 0,
        };
        assert!(failure_message(&error).is_some());
        assert!(failure_message(&Outcome::failure(Stage::Execute, "timeout")).is_some());
        assert!(
            failure_message(&Outcome::Done).is_none()
                && failure_message(&Outcome::Affected(1)).is_none()
        );
    }

    #[test]
    fn text_protocol_values_are_read_by_column_type() {
        let b = |t: &str| My::Bytes(t.as_bytes().to_vec());
        let cell = |t: &str, kind, fam| wire_cell(&b(t), kind, fam).unwrap();
        assert_eq!(
            cell(
                "2024-03-05 10:20:30.5",
                ColumnType::MYSQL_TYPE_DATETIME,
                Family::Datetime
            ),
            Cell::Timestamp(TimeParts {
                date: DateParts {
                    year: 2024,
                    month: 3,
                    day: 5,
                    hour: 10,
                    minute: 20,
                    second: 30
                },
                nanos: 500_000_000,
                offset_minutes: None
            })
        );
        assert!(matches!(
            cell("2024-03-05", ColumnType::MYSQL_TYPE_DATE, Family::Date),
            Cell::Date(_)
        ));
        assert_eq!(
            cell("-838:59:59", ColumnType::MYSQL_TYPE_TIME, Family::Time),
            Cell::Time {
                nanos: -(838 * 3600 + 59 * 60 + 59) * 1_000_000_000
            }
        );
        assert_eq!(
            cell("1.9", ColumnType::MYSQL_TYPE_DOUBLE, Family::Number),
            Cell::Float(Float::f64(1.9))
        );
        assert_eq!(
            cell("1.90", ColumnType::MYSQL_TYPE_NEWDECIMAL, Family::Number),
            Cell::Exact(Decimal::parse("1.90").unwrap())
        );
        // Non-UTF-8 text and malformed temporal text are failures, not cells.
        assert!(
            wire_cell(
                &My::Bytes(vec![0xff, 0xfe]),
                ColumnType::MYSQL_TYPE_VAR_STRING,
                Family::Char
            )
            .is_err()
        );
        assert!(wire_cell(&b("yesterday"), ColumnType::MYSQL_TYPE_DATE, Family::Date).is_err());
        // NULL text is not NULL.
        assert_eq!(
            cell("NULL", ColumnType::MYSQL_TYPE_VAR_STRING, Family::Char),
            Cell::Text("NULL".into())
        );
    }
}
