//! MySQL-dialect targets: TrixDB behind its MySQL listener, and a real
//! MariaDB/MySQL server as the reference.

use async_trait::async_trait;
use mysql_async::consts::{ColumnFlags, ColumnType};
use mysql_async::prelude::*;
use mysql_async::{Conn, Opts, OptsBuilder, Value as My};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use trixdb::{Database, MemoryTemplate};
use trixdb_core::{DataType, Value};

use crate::case::{Bind, is_query};
use crate::mysql_sandbox::{Backend, Image, Lessee, OwnedServer, RUNNER_USER, Timing};
use crate::target::{
    CASE_TIMEOUT, Conn as DiffConn, Env, Outcome, Phase, Target, crash, datetime, hex, micros_text,
    number,
};

// ---------------------------------------------------------------------------
// Embedded rendering
// ---------------------------------------------------------------------------

pub fn embedded_family(data_type: &DataType) -> &'static str {
    match data_type {
        DataType::Decimal { .. }
        | DataType::Int64
        | DataType::Float64
        | DataType::Unsigned { .. }
        | DataType::Bool => "NUMBER",
        DataType::DateOnly => "DATE",
        DataType::Date | DataType::Timestamp { .. } | DataType::TimestampTz { .. } => "DATETIME",
        DataType::Time { .. } => "TIME",
        DataType::Bytes => "RAW",
        _ => "CHAR",
    }
}

pub fn time_text(micros: i64) -> String {
    let sign = if micros < 0 { "-" } else { "" };
    let micros = micros.unsigned_abs();
    let (s, f) = (micros / 1_000_000, micros % 1_000_000);
    let text = format!("{sign}{:02}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60);
    if f == 0 {
        text
    } else {
        format!("{text}.{f:06}").trim_end_matches('0').to_string()
    }
}

fn full_datetime(micros: i64) -> String {
    let text = micros_text(micros);
    if text.contains(' ') {
        text
    } else {
        format!("{text} 00:00:00")
    }
}

pub fn embedded_value(value: &Value, data_type: &DataType) -> String {
    match value {
        Value::Null => "NULL".into(),
        Value::Bool(b) => i32::from(*b).to_string(),
        Value::Int64(v) => v.to_string(),
        Value::Float64(v) => number(&v.to_string()),
        Value::Decimal(n) => number(&n.to_string()),
        Value::Varchar(s) => s.clone(),
        Value::Bytes(b) => format!("0x{}", hex(b)),
        Value::Timestamp(micros) => {
            if matches!(data_type, DataType::DateOnly) {
                micros_text(*micros).split(' ').next().unwrap_or_default().to_string()
            } else {
                full_datetime(*micros)
            }
        }
        Value::TimestampTz { utc_micros, .. } => full_datetime(*utc_micros),
        Value::Time(micros) => time_text(*micros),
        other => format!("{other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Wire client (shared by TrixDB's listener and the reference server)
// ---------------------------------------------------------------------------

struct Client {
    conn: Conn,
}

fn wire_family(kind: ColumnType, flags: ColumnFlags, charset: u16) -> &'static str {
    use ColumnType::*;
    match kind {
        MYSQL_TYPE_DECIMAL | MYSQL_TYPE_NEWDECIMAL | MYSQL_TYPE_TINY | MYSQL_TYPE_SHORT
        | MYSQL_TYPE_LONG | MYSQL_TYPE_FLOAT | MYSQL_TYPE_DOUBLE | MYSQL_TYPE_LONGLONG
        | MYSQL_TYPE_INT24 | MYSQL_TYPE_YEAR | MYSQL_TYPE_BIT => "NUMBER",
        MYSQL_TYPE_DATE | MYSQL_TYPE_NEWDATE => "DATE",
        MYSQL_TYPE_TIMESTAMP | MYSQL_TYPE_DATETIME | MYSQL_TYPE_TIMESTAMP2
        | MYSQL_TYPE_DATETIME2 => "DATETIME",
        MYSQL_TYPE_TIME | MYSQL_TYPE_TIME2 => "TIME",
        MYSQL_TYPE_TINY_BLOB | MYSQL_TYPE_MEDIUM_BLOB | MYSQL_TYPE_LONG_BLOB | MYSQL_TYPE_BLOB
        | MYSQL_TYPE_VAR_STRING | MYSQL_TYPE_STRING | MYSQL_TYPE_VARCHAR
            if flags.contains(ColumnFlags::BINARY_FLAG) && charset == 63 =>
        {
            "RAW"
        }
        _ => "CHAR",
    }
}

fn wire_cell(value: &My, family: &str) -> String {
    match value {
        My::NULL => "NULL".into(),
        My::Int(v) => v.to_string(),
        My::UInt(v) => v.to_string(),
        My::Float(v) => number(&v.to_string()),
        My::Double(v) => number(&v.to_string()),
        My::Date(y, mo, d, h, mi, s, us) => {
            if family == "DATE" {
                format!("{y:04}-{mo:02}-{d:02}")
            } else {
                let mut out = datetime(i32::from(*y), *mo, *d, *h, *mi, *s, *us);
                if !out.contains(' ') {
                    out.push_str(" 00:00:00");
                }
                out
            }
        }
        My::Time(neg, days, h, m, s, us) => {
            let total = (i64::from(*days) * 24 + i64::from(*h)) * 3600
                + i64::from(*m) * 60
                + i64::from(*s);
            let micros = total * 1_000_000 + i64::from(*us);
            time_text(if *neg { -micros } else { micros })
        }
        My::Bytes(bytes) => match family {
            "RAW" => format!("0x{}", hex(bytes)),
            "NUMBER" => number(&String::from_utf8_lossy(bytes)),
            _ => String::from_utf8_lossy(bytes).into_owned(),
        },
    }
}

fn wire_error(error: &mysql_async::Error) -> Outcome {
    match error {
        mysql_async::Error::Server(server) => Outcome::Error {
            code: u32::from(server.code),
            message: server.message.clone(),
            phase: Phase::Execute,
        },
        other => Outcome::Error {
            code: 0,
            message: other.to_string(),
            phase: Phase::Execute,
        },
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
    let columns = result.columns();
    let rows: Vec<mysql_async::Row> = match result.collect().await {
        Ok(rows) => rows,
        Err(e) => return wire_error(&e),
    };
    let columns: Vec<(String, &'static str)> = columns
        .map(|cols| {
            cols.iter()
                .map(|c| {
                    (
                        c.name_str().into_owned(),
                        wire_family(c.column_type(), c.flags(), c.character_set()),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    let rows = rows
        .iter()
        .map(|row| {
            (0..row.len())
                .map(|i| {
                    let family = columns.get(i).map_or("CHAR", |c| c.1);
                    wire_cell(&row[i], family)
                })
                .collect::<Vec<_>>()
                .join(" | ")
        })
        .collect();
    Outcome::Rows { columns, rows }
}

impl Client {
    async fn execute(&mut self, sql: &str, binds: &[Bind]) -> Outcome {
        let args: Vec<My> = binds.iter().map(wire_bind).collect();
        if args.is_empty() {
            match self.conn.query_iter(sql).await {
                Ok(result) => finish(result, sql).await,
                Err(e) => wire_error(&e),
            }
        } else {
            match self.conn.exec_iter(sql, args).await {
                Ok(result) => finish(result, sql).await,
                Err(e) => wire_error(&e),
            }
        }
    }
}

#[async_trait]
impl DiffConn for Client {
    async fn run(&mut self, sql: &str, binds: &[Bind]) -> Outcome {
        tokio::time::timeout(CASE_TIMEOUT, self.execute(sql, binds))
            .await
            .unwrap_or_else(|_| crash("timeout".into()))
    }
}

async fn connect(options: OptsBuilder) -> Result<Box<dyn DiffConn>, String> {
    let conn = tokio::time::timeout(CASE_TIMEOUT, Conn::new(Opts::from(options)))
        .await
        .map_err(|_| "connect timeout".to_string())?
        .map_err(|e| format!("connect: {e}"))?;
    Ok(Box::new(Client { conn }))
}

// ---------------------------------------------------------------------------
// TrixDB behind the MySQL listener
// ---------------------------------------------------------------------------

pub struct MysqlWire {
    template: Option<MemoryTemplate>,
}

impl MysqlWire {
    pub fn new() -> Self {
        Self { template: None }
    }
}

struct WireEnv {
    db: Database,
    handle: Option<trixdb::MysqlHandle>,
}

#[async_trait]
impl Env for WireEnv {
    async fn connect(&mut self) -> Result<Box<dyn DiffConn>, String> {
        if self.handle.is_none() {
            self.handle = Some(self.db.serve_mysql("127.0.0.1:0").await.map_err(|e| e.to_string())?);
        }
        let address = self.handle.as_ref().ok_or("no listener")?.local_addr();
        connect(
            OptsBuilder::default()
                .ip_or_hostname("127.0.0.1")
                .tcp_port(address.port())
                .db_name(Some("corpus"))
                .user(Some("corpus"))
                .pass(Some("trixdb")),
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
        "mysql-wire"
    }
    async fn prepare_group(&mut self, _group: &str, seed: &[String]) -> Result<(), String> {
        let db = Database::in_memory().map_err(|e| e.to_string())?;
        let mut session = db.session_with(trixdb::SessionConfig::mysql());
        let setup = ["CREATE DATABASE corpus", "USE corpus"];
        for sql in setup.into_iter().chain(seed.iter().map(String::as_str)).chain(["COMMIT"]) {
            session
                .execute(sql, &[])
                .map_err(|e| format!("seed `{sql}`: {e}"))?;
        }
        drop(session);
        self.template = Some(db.memory_template().map_err(|e| e.to_string())?);
        Ok(())
    }
    async fn env(&mut self, _dirty: bool) -> Result<Box<dyn Env>, String> {
        let template = self.template.as_ref().ok_or("group not prepared")?;
        Ok(Box::new(WireEnv {
            db: template.fork().map_err(|e| e.to_string())?,
            handle: None,
        }))
    }
}

// ---------------------------------------------------------------------------
// The reference server (MariaDB or MySQL)
// ---------------------------------------------------------------------------

pub struct Reference {
    server: Arc<tokio::sync::Mutex<OwnedServer>>,
    name: &'static str,
    seed: Vec<String>,
    connections: Arc<AtomicUsize>,
}

impl Reference {
    /// The only constructor: a fresh container owned by this run. No address,
    /// credential or container name is accepted from the caller.
    pub async fn launch(backend: Box<dyn Backend>, image: Image) -> Result<(Self, Lessee), String> {
        let name = image.target_name();
        let server = Arc::new(tokio::sync::Mutex::new(
            OwnedServer::launch(backend, image, Timing::REAL).await?,
        ));
        let connections = Arc::new(AtomicUsize::new(0));
        let lessee = Lessee { server: server.clone(), connections: connections.clone() };
        Ok((Self { server, name, seed: Vec::new(), connections }, lessee))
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
        let mut conn = connect(self.options.clone()).await.map_err(|e| self.redact(e))?;
        // Mirror the session settings TrixDB's MySQL dialect runs with.
        for sql in ["SET time_zone = '+00:00'", "SET sql_mode = 'ONLY_FULL_GROUP_BY,STRICT_TRANS_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION'"] {
            if let Outcome::Error { message, .. } = conn.run(sql, &[]).await {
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
        let mut env = ReferenceEnv { options, connections: self.connections.clone(), secret };
        let mut conn = env.connect().await?;
        for sql in &self.seed {
            if let Outcome::Error { message, .. } = conn.run(sql, &[]).await {
                return Err(format!("seed `{sql}`: {message}"));
            }
        }
        if let Outcome::Error { message, .. } = conn.run("COMMIT", &[]).await {
            return Err(format!("seed commit: {message}"));
        }
        Ok(Box::new(env))
    }
}
