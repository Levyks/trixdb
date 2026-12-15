//! The reference server, driven through `java/OracleBridge.java`.
//!
//! The `CORPUS` user is dropped and recreated per group and after any case that
//! may have changed it, so the server must be disposable.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use crate::case::Bind;
use crate::target::{Conn, Env, Outcome, Phase, SCHEMA, Target, hex, number};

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

fn text(encoded: &str) -> String {
    let bytes: Vec<u8> = (0..encoded.len() / 2)
        .filter_map(|i| u8::from_str_radix(encoded.get(i * 2..i * 2 + 2)?, 16).ok())
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn cell(encoded: &str) -> String {
    let Some((tag, value)) = encoded.split_at_checked(1) else {
        return "?".into();
    };
    let value = text(value);
    match tag {
        "N" => "NULL".into(),
        "n" => number(&value),
        "y" => value
            .parse()
            .map(trixdb_core::datetime::interval_ym_to_string)
            .unwrap_or(value),
        "i" => value.parse().map_or(value, crate::target::interval_ds),
        _ => value,
    }
}

fn family(type_name: &str) -> &'static str {
    match type_name {
        "NUMBER" | "FLOAT" | "BINARY_FLOAT" | "BINARY_DOUBLE" => "NUMBER",
        "CHAR" | "NCHAR" | "VARCHAR2" | "NVARCHAR2" | "CLOB" | "NCLOB" | "LONG" => "CHAR",
        "DATE" => "DATE",
        "TIMESTAMP" | "TIMESTAMP WITH LOCAL TIME ZONE" => "TIMESTAMP",
        "TIMESTAMP WITH TIME ZONE" => "TIMESTAMP WITH TIME ZONE",
        "INTERVALYM" => "INTERVAL YEAR TO MONTH",
        "INTERVALDS" => "INTERVAL DAY TO SECOND",
        "RAW" | "BLOB" => "RAW",
        "BOOLEAN" => "BOOL",
        _ => "OTHER",
    }
}

fn outcome(reply: &[String]) -> Outcome {
    let crash = |message: String| Outcome::Error {
        code: 0,
        message,
        phase: Phase::Execute,
    };
    // A fetch failure follows whatever was already written.
    if let Some(error) = reply.iter().find(|line| line.starts_with("ERR\t")) {
        let fields: Vec<&str> = error.split('\t').collect();
        return Outcome::Error {
            code: fields.get(1).and_then(|c| c.parse().ok()).unwrap_or(0),
            message: fields.get(3).map_or_else(String::new, |m| text(m)),
            phase: if fields.get(2) == Some(&"F") {
                Phase::Fetch
            } else {
                Phase::Execute
            },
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
        Some("ROWS") => Outcome::Rows {
            columns: fields
                .filter_map(|column| column.split_once(':'))
                .map(|(name, kind)| (text(name), family(&text(kind))))
                .collect(),
            rows: reply[1..]
                .iter()
                .map(|row| {
                    row.split('\t')
                        .skip(1)
                        .map(cell)
                        .collect::<Vec<_>>()
                        .join(" | ")
                })
                .collect(),
        },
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
            _ => Ok(Self {
                bridge: Arc::clone(bridge),
                id,
            }),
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
            Err(message) => Outcome::Error {
                code: 0,
                message,
                phase: Phase::Execute,
            },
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
        })
    }

    fn rebuild(&mut self) -> Result<(), String> {
        let server = &self.server;
        let mut admin = Session::open(&server.bridge, &server.url, &self.admin.0, &self.admin.1)?;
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
}

impl TnsJdbc {
    pub fn new() -> Result<Self, String> {
        Ok(Self {
            bridge: Arc::new(Mutex::new(Pipe::start()?)),
            template: None,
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
            Session::open(&bridge, &url, SCHEMA, "trixdb")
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
        self.template = Some(crate::target::template_of(seed).await?);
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
