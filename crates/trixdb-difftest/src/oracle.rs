//! The reference server, driven through `java/OracleBridge.java`.
//!
//! The `CORPUS` user is dropped and recreated per group and after any case that
//! may have changed it, so the server must be disposable.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use crate::case::Bind;
use crate::observe::*;
use crate::target::{Conn, Env, SCHEMA, Target, WIRE_PASSWORD};

const PASSWORD: &str = "Difftest1";

struct Pipe {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    connections: u64,
}

impl Drop for Pipe {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Pipe {
    fn start() -> Result<Self, String> {
        let jar = std::env::var("TRIXDB_OJDBC_JAR").unwrap_or_else(|_| {
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../target/ojdbc11-23.5.0.24.07.jar"
            )
            .to_string()
        });
        let mut child = Command::new("java")
            // Server messages and month names follow the client locale.
            .args(["-Duser.language=en", "-Duser.country=US", "-cp", &jar])
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/java/OracleBridge.java"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| format!("java: {e}"))?;
        let input = child.stdin.take().ok_or("no stdin")?;
        let output = BufReader::new(child.stdout.take().ok_or("no stdout")?);
        Ok(Self {
            child,
            input,
            output,
            connections: 0,
        })
    }

    /// Send one request and return the reply lines.
    fn call(&mut self, request: &str) -> Result<Vec<String>, String> {
        writeln!(self.input, "{request}")
            .and_then(|()| self.input.flush())
            .map_err(|e| format!("bridge: {e}"))?;
        let mut reply = Vec::new();
        loop {
            let mut line = String::new();
            let read = self
                .output
                .read_line(&mut line)
                .map_err(|e| format!("bridge: {e}"))?;
            if read == 0 {
                return Err("bridge exited".into());
            }
            let line = line.trim_end();
            if line == "END" {
                return Ok(reply);
            }
            reply.push(line.to_string());
        }
    }
}

type Bridge = Arc<Mutex<Pipe>>;

fn text(encoded: &str) -> Result<String, String> {
    String::from_utf8(unhex(encoded)?).map_err(|e| format!("bridge text is not UTF-8: {e}"))
}

fn ints<const N: usize>(payload: &str) -> Result<[i64; N], String> {
    let parts: Vec<i64> = payload
        .split(',')
        .map(|p| p.parse().map_err(|_| format!("bad bridge integer in {payload:?}")))
        .collect::<Result<_, _>>()?;
    parts
        .try_into()
        .map_err(|p: Vec<i64>| format!("expected {N} fields, got {} in {payload:?}", p.len()))
}

/// One typed bridge cell (see the protocol comment in OracleBridge.java).
fn cell(encoded: &str) -> Result<Cell, String> {
    let Some((tag, value)) = encoded.split_at_checked(1) else {
        return Err("empty bridge cell".into());
    };
    let bad = |what: &str| format!("bad {what} cell {encoded:?}");
    Ok(match tag {
        "N" => Cell::Null,
        "x" => {
            let (unscaled, scale) = value.split_once(':').ok_or_else(|| bad("number"))?;
            let unscaled = text(unscaled)?;
            let negative = unscaled.starts_with('-');
            Cell::Exact(Decimal::new(
                negative,
                unscaled.trim_start_matches('-'),
                scale.parse().map_err(|_| bad("number scale"))?,
            ))
        }
        "F" => Cell::Float(Float { bits: u64::from_str_radix(value, 16).map_err(|_| bad("float"))?, single: true }),
        "D" => Cell::Float(Float { bits: u64::from_str_radix(value, 16).map_err(|_| bad("double"))?, single: false }),
        "a" | "s" => {
            let [y, mo, d, h, mi, s, nanos] = ints::<7>(value)?;
            let date = DateParts { year: y as i32, month: mo as u8, day: d as u8, hour: h as u8, minute: mi as u8, second: s as u8 };
            if tag == "a" && nanos == 0 {
                Cell::Date(date)
            } else {
                Cell::Timestamp(TimeParts { date, nanos: nanos as u32, offset_minutes: None })
            }
        }
        "z" => {
            let [y, mo, d, h, mi, s, nanos, off] = ints::<8>(value)?;
            Cell::Timestamp(TimeParts {
                date: DateParts { year: y as i32, month: mo as u8, day: d as u8, hour: h as u8, minute: mi as u8, second: s as u8 },
                nanos: nanos as u32,
                offset_minutes: Some(off as i16),
            })
        }
        "y" => Cell::Interval(IntervalParts::YearMonth { months: value.parse().map_err(|_| bad("interval"))? }),
        "i" => Cell::Interval(IntervalParts::DaySecond { nanos: value.parse().map_err(|_| bad("interval"))? }),
        "b" => Cell::Bytes(unhex(value)?),
        "B" => Cell::Bool(match value {
            "1" => true,
            "0" => false,
            _ => return Err(bad("boolean")),
        }),
        "t" => Cell::Text(text(value)?),
        _ => return Err(bad("unknown-tag")),
    })
}

fn family(type_name: &str) -> Family {
    match type_name {
        "NUMBER" | "FLOAT" | "BINARY_FLOAT" | "BINARY_DOUBLE" => Family::Number,
        "CHAR" | "NCHAR" | "VARCHAR2" | "NVARCHAR2" | "CLOB" | "NCLOB" | "LONG" => Family::Char,
        "DATE" => Family::Date,
        "TIMESTAMP" | "TIMESTAMP WITH LOCAL TIME ZONE" => Family::Timestamp,
        "TIMESTAMP WITH TIME ZONE" => Family::TimestampTz,
        "INTERVALYM" => Family::IntervalYm,
        "INTERVALDS" => Family::IntervalDs,
        "RAW" | "BLOB" => Family::Raw,
        "BOOLEAN" => Family::Bool,
        _ => Family::Other,
    }
}

fn stage_of(phase: &str, delivered: usize) -> Stage {
    match phase {
        "P" => Stage::Prepare,
        "F" if delivered == 0 => Stage::FirstFetch,
        "F" => Stage::LaterFetch,
        _ => Stage::Execute,
    }
}

fn column(spec: &str) -> Result<Descriptor, String> {
    let parts: Vec<&str> = spec.split(':').collect();
    let [name, kind, precision, scale] = parts[..] else {
        return Err(format!("bad bridge column {spec:?}"));
    };
    let kind = text(kind)?;
    let mut d = Descriptor::new(&text(name)?, family(&kind), &kind);
    d.precision = precision.parse().ok();
    d.scale = scale.parse().ok();
    Ok(d)
}

fn outcome(reply: &[String]) -> Outcome {
    let crash = |message: String| Outcome::failure(Stage::Execute, message);
    // A fetch failure follows whatever was already written.
    if let Some(error) = reply.iter().find(|line| line.starts_with("ERR\t")) {
        let fields: Vec<&str> = error.split('\t').collect();
        let delivered = fields.get(4).and_then(|c| c.parse().ok()).unwrap_or(0);
        return Outcome::Error {
            code: fields.get(1).and_then(|c| c.parse().ok()).unwrap_or(0),
            message: fields.get(3).map_or_else(|| Ok(String::new()), |m| text(m)).unwrap_or_else(|e| e),
            stage: stage_of(fields.get(2).copied().unwrap_or("E"), delivered),
            rows_before: delivered,
        };
    }
    let Some(head) = reply.first() else {
        return crash("empty reply".into());
    };
    let mut fields = head.split('\t');
    match fields.next() {
        Some("DONE") => Outcome::Done,
        Some("AFFECTED") => fields
            .next()
            .and_then(|n| n.parse().ok())
            .map_or_else(|| crash(head.clone()), Outcome::Affected),
        Some("ROWS") => {
            let columns: Result<Vec<Descriptor>, String> = fields.map(column).collect();
            let columns = match columns {
                Ok(c) => c,
                Err(e) => return Outcome::failure(Stage::Describe, e),
            };
            let mut rows = Vec::with_capacity(reply.len().saturating_sub(1));
            for (n, line) in reply[1..].iter().enumerate() {
                let cells: Result<Vec<Cell>, String> = line.split('\t').skip(1).map(cell).collect();
                match cells {
                    Ok(c) if c.len() == columns.len() => rows.push(c),
                    Ok(c) => {
                        return Outcome::Error {
                            code: 0,
                            message: format!("row {n} has {} cells for {} columns", c.len(), columns.len()),
                            stage: Stage::FirstFetch,
                            rows_before: n,
                        };
                    }
                    Err(e) => {
                        return Outcome::Error { code: 0, message: format!("row {n}: {e}"), stage: Stage::FirstFetch, rows_before: n };
                    }
                }
            }
            Outcome::Rows { columns, rows }
        }
        _ => crash(head.clone()),
    }
}

/// JDBC binds by position, one value per placeholder occurrence, where the
/// cases give one value per distinct placeholder.
fn by_occurrence<'a>(sql: &str, binds: &'a [Bind]) -> Vec<&'a Bind> {
    let mut names: Vec<&str> = Vec::new();
    let mut out = Vec::new();
    let mut quote = None;
    for (at, c) in sql.char_indices() {
        match quote {
            Some(open) if c == open => quote = None,
            Some(_) => {}
            None if c == '\'' || c == '"' => quote = Some(c),
            None if c == ':' => {
                let rest = &sql[at + 1..];
                let end = rest
                    .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .unwrap_or(rest.len());
                if end == 0 {
                    continue;
                }
                let name = &rest[..end];
                let index = names
                    .iter()
                    .position(|known| known.eq_ignore_ascii_case(name))
                    .unwrap_or_else(|| {
                        names.push(name);
                        names.len() - 1
                    });
                out.extend(binds.get(index));
            }
            None => {}
        }
    }
    if out.is_empty() {
        return binds.iter().collect();
    }
    out
}

struct Session {
    bridge: Bridge,
    id: u64,
    /// Product and version the server reported when this session opened.
    server: Option<(String, String)>,
}

impl Session {
    fn open(bridge: &Bridge, url: &str, user: &str, password: &str) -> Result<Self, String> {
        let mut pipe = bridge.lock().unwrap_or_else(|e| e.into_inner());
        pipe.connections += 1;
        let id = pipe.connections;
        let reply = pipe.call(&format!(
            "O\t{id}\t{}\t{}\t{}",
            hex(url.as_bytes()),
            hex(user.as_bytes()),
            hex(password.as_bytes())
        ))?;
        match outcome(&reply) {
            Outcome::Error { message, .. } => Err(format!("connect: {message}")),
            _ => {
                let server = reply.first().and_then(|head| {
                    let mut f = head.split('\t').skip(1);
                    Some((text(f.next()?).ok()?, text(f.next()?).ok()?))
                });
                Ok(Self { bridge: Arc::clone(bridge), id, server })
            }
        }
    }

    fn execute(&mut self, sql: &str, binds: &[Bind]) -> Outcome {
        let mut request = format!("R\t{}\t{}", self.id, hex(sql.as_bytes()));
        for bind in by_occurrence(sql, binds) {
            let (tag, value) = match bind {
                Bind::Null => ("n", String::new()),
                Bind::Int(v) => ("i", v.to_string()),
                Bind::Float(v) => ("f", v.to_string()),
                Bind::Str(s) => ("s", s.clone()),
                Bind::Bytes(b) => ("b", hex(b)),
                Bind::Date(y, mo, d, h, mi, s) => {
                    ("d", format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}"))
                }
            };
            request.push_str(&format!("\t{tag}\t{}", hex(value.as_bytes())));
        }
        let mut pipe = self.bridge.lock().unwrap_or_else(|e| e.into_inner());
        match pipe.call(&request) {
            Ok(reply) => outcome(&reply),
            Err(message) => Outcome::failure(Stage::Execute, message),
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let mut pipe = self.bridge.lock().unwrap_or_else(|e| e.into_inner());
        let _ = pipe.call(&format!("C\t{}", self.id));
    }
}

#[async_trait]
impl Conn for Session {
    fn caps(&self) -> Caps {
        // JDBC separates prepare and execute; the driver prefetches rows
        // with the execute and hides fetch boundaries (failures carry the
        // count of rows delivered, which is all the harness can know).
        Caps { prepare: true, first_fetch: false, later_fetch: false, fetch_rows: None }
    }
    async fn run(&mut self, sql: &str, binds: &[Bind]) -> Outcome {
        self.execute(sql, binds)
    }
}

#[derive(Clone)]
struct Server {
    bridge: Bridge,
    /// `host:port/service`
    url: String,
}

impl Server {
    /// A session of the corpus user with the settings goldens assume.
    fn corpus_session(&self) -> Result<Session, String> {
        let mut session = Session::open(&self.bridge, &self.url, SCHEMA, PASSWORD)?;
        for setting in [
            "NLS_DATE_FORMAT = 'YYYY-MM-DD HH24:MI:SS'",
            "NLS_TIMESTAMP_FORMAT = 'YYYY-MM-DD HH24:MI:SS.FF'",
            "NLS_TIMESTAMP_TZ_FORMAT = 'YYYY-MM-DD HH24:MI:SS.FF TZH:TZM'",
            "NLS_NUMERIC_CHARACTERS = '.,'",
            "TIME_ZONE = '+00:00'",
        ] {
            let sql = format!("ALTER SESSION SET {setting}");
            if let Outcome::Error { message, .. } = session.execute(&sql, &[]) {
                return Err(format!("oracle `{sql}`: {message}"));
            }
        }
        Ok(session)
    }
}

pub struct Oracle {
    server: Server,
    admin: (String, String),
    seed: Vec<String>,
    stale: bool,
    /// A read-only or serializable transaction refuses a table created within
    /// the last few seconds (ORA-01466), so those groups wait after a rebuild.
    settle: bool,
    /// Product and version as the server reported them to the JDBC driver.
    build: Option<ServerBuild>,
}

impl Oracle {
    /// `url` is `host:port/service`; `admin` is `user/password`.
    pub fn new(url: &str, admin: &str) -> Result<Self, String> {
        let (user, pass) = admin.split_once('/').ok_or("oracle admin: user/password")?;
        Ok(Self {
            server: Server {
                bridge: Arc::new(Mutex::new(Pipe::start()?)),
                url: url.into(),
            },
            admin: (user.into(), pass.into()),
            seed: Vec::new(),
            stale: true,
            settle: false,
            build: None,
        })
    }

    fn rebuild(&mut self) -> Result<(), String> {
        let server = &self.server;
        let mut admin = Session::open(&server.bridge, &server.url, &self.admin.0, &self.admin.1)?;
        if let Some((product, version)) = admin.server.clone() {
            // Not a managed image: recorded as such, not guessed.
            self.build = Some(ServerBuild { product: "oracle".into(), version: format!("{product} {version}"), image_digest: None });
        }
        for attempt in 0.. {
            match admin.execute(&format!("DROP USER {SCHEMA} CASCADE"), &[]) {
                // ORA-01918: no such user, on the first build.
                Outcome::Error { code: 1918, .. } => break,
                // ORA-01940: a closed session the server has yet to reap.
                Outcome::Error { code: 1940, .. } if attempt < 100 => {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                Outcome::Error { message, .. } => {
                    return Err(format!("oracle drop user: {message}"));
                }
                _ => break,
            }
        }
        for sql in [
            format!(
                "CREATE USER {SCHEMA} IDENTIFIED BY {PASSWORD} DEFAULT TABLESPACE USERS QUOTA UNLIMITED ON USERS"
            ),
            format!(
                "GRANT CREATE SESSION, ALTER SESSION, CREATE TABLE, CREATE VIEW, CREATE SEQUENCE, CREATE PROCEDURE, \
                 CREATE TRIGGER, CREATE SYNONYM, CREATE MATERIALIZED VIEW, CREATE TYPE TO {SCHEMA}"
            ),
        ] {
            if let Outcome::Error { message, .. } = admin.execute(&sql, &[]) {
                return Err(format!("oracle `{sql}`: {message}"));
            }
        }
        let mut owner = server.corpus_session()?;
        for sql in self.seed.iter().map(String::as_str).chain(["COMMIT"]) {
            if let Outcome::Error { message, .. } = owner.execute(sql, &[]) {
                return Err(format!("oracle seed `{sql}`: {message}"));
            }
        }
        if self.settle {
            std::thread::sleep(std::time::Duration::from_secs(5));
        }
        self.stale = false;
        Ok(())
    }
}

#[async_trait]
impl Env for Server {
    async fn connect(&mut self) -> Result<Box<dyn Conn>, String> {
        Ok(Box::new(self.corpus_session()?))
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
    fn build(&self) -> Option<ServerBuild> {
        self.build.clone()
    }
    async fn prepare_group(&mut self, group: &str, seed: &[String]) -> Result<(), String> {
        self.settle = group.starts_with("transactions");
        self.seed = seed.to_vec();
        self.stale = true;
        Ok(())
    }
    async fn env(&mut self, dirty: bool) -> Result<Box<dyn Env>, String> {
        if self.stale || dirty {
            self.rebuild()?;
        }
        Ok(Box::new(self.server.clone()))
    }
}

/// TrixDB behind its own TNS listener, read by the JDBC thin driver: the
/// reference client of the Oracle server, so the wire is judged by the same
/// decoder (INTERVAL, parenthesised set operations) that Oracle's own
/// results go through.
pub struct TnsJdbc {
    bridge: Bridge,
    template: Option<trixdb::MemoryTemplate>,
    profile: Arc<Profile>,
}

impl TnsJdbc {
    pub fn new(profile: Arc<Profile>) -> Result<Self, String> {
        Ok(Self {
            bridge: Arc::new(Mutex::new(Pipe::start()?)),
            template: None,
            profile,
        })
    }
}

struct TnsJdbcEnv {
    bridge: Bridge,
    db: trixdb::Database,
    handle: Option<trixdb::TnsHandle>,
}

#[async_trait]
impl Env for TnsJdbcEnv {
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
        let url = format!("{address}/FREEPDB1");
        let bridge = Arc::clone(&self.bridge);
        let session = tokio::task::spawn_blocking(move || {
            Session::open(&bridge, &url, SCHEMA, WIRE_PASSWORD)
        })
        .await
        .map_err(|e| e.to_string())??;
        Ok(Box::new(session))
    }
    async fn close(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.stop().await;
        }
    }
}

#[async_trait]
impl Target for TnsJdbc {
    fn name(&self) -> &str {
        "tns-jdbc"
    }
    async fn prepare_group(&mut self, _group: &str, seed: &[String]) -> Result<(), String> {
        self.template = Some(crate::target::template_of(seed, &self.profile).await?);
        Ok(())
    }
    async fn env(&mut self, _dirty: bool) -> Result<Box<dyn Env>, String> {
        let template = self.template.as_ref().ok_or("group not prepared")?;
        Ok(Box::new(TnsJdbcEnv {
            bridge: Arc::clone(&self.bridge),
            db: template.fork().map_err(|e| e.to_string())?,
            handle: None,
        }))
    }
}
