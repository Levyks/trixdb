//! The reference server, driven through `java/OracleBridge.java`, and the
//! TrixDB TNS listener read by the same JDBC driver.
//!
//! The reference is either an instance this run created and owns (see
//! `mysql_sandbox`) or an external server explicitly marked disposable. The
//! `CORPUS` user is dropped and recreated per group and after any case that
//! may have changed it, on those two kinds of server and no other.

#[allow(unused_imports)]
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use crate::case::Bind;
use crate::compare::describe;
use crate::mysql_sandbox::{AdminOp, Backend, Endpoint, Image, Lessee, OwnedServer, Secret};
use crate::observe::*;
use crate::target::{Conn, Env, SCHEMA, Target, WIRE_PASSWORD};
use crate::variant::Claim;

/// Session settings the goldens assume; applied to every reference session
/// and read back from the server before any case runs.
pub const SESSION_NLS: [(&str, &str); 4] = [
    ("NLS_DATE_FORMAT", "YYYY-MM-DD HH24:MI:SS"),
    ("NLS_TIMESTAMP_FORMAT", "YYYY-MM-DD HH24:MI:SS.FF"),
    (
        "NLS_TIMESTAMP_TZ_FORMAT",
        "YYYY-MM-DD HH24:MI:SS.FF TZH:TZM",
    ),
    ("NLS_NUMERIC_CHARACTERS", ".,"),
];
const SESSION_ZONE: &str = "+00:00";

/// What the reference gives its `CORPUS` user. The TrixDB wire account gets
/// the same list, no more.
pub const CORPUS_GRANTS: [&str; 10] = [
    "CREATE SESSION",
    "ALTER SESSION",
    "CREATE TABLE",
    "CREATE VIEW",
    "CREATE SEQUENCE",
    "CREATE PROCEDURE",
    "CREATE TRIGGER",
    "CREATE SYNONYM",
    "CREATE MATERIALIZED VIEW",
    "CREATE TYPE",
];

/// The JDBC thin jar, named by an explicit absolute path. No environment
/// variable or build-tree default is consulted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JdbcJar(PathBuf);

impl JdbcJar {
    pub fn parse(text: &str) -> Result<Self, String> {
        let path = Path::new(text);
        if !path.is_absolute() {
            return Err(format!("--ojdbc-jar needs an absolute path, got `{text}`"));
        }
        if !path.is_file() {
            return Err(format!("--ojdbc-jar {text}: not a file"));
        }
        Ok(Self(path.to_path_buf()))
    }
    pub fn path(&self) -> &Path {
        &self.0
    }
}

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
    fn start(jar: &JdbcJar) -> Result<Self, String> {
        let mut child = Command::new("java")
            // Server messages and month names follow the client locale.
            .args(["-Duser.language=en", "-Duser.country=US", "-cp"])
            .arg(jar.path())
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/java/OracleBridge.java"
            ))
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
        .map(|p| {
            p.parse()
                .map_err(|_| format!("bad bridge integer in {payload:?}"))
        })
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
        "F" => Cell::Float(Float {
            bits: u64::from_str_radix(value, 16).map_err(|_| bad("float"))?,
            single: true,
        }),
        "D" => Cell::Float(Float {
            bits: u64::from_str_radix(value, 16).map_err(|_| bad("double"))?,
            single: false,
        }),
        "a" | "s" => {
            let [y, mo, d, h, mi, s, nanos] = ints::<7>(value)?;
            let date = DateParts {
                year: y as i32,
                month: mo as u8,
                day: d as u8,
                hour: h as u8,
                minute: mi as u8,
                second: s as u8,
            };
            if tag == "a" && nanos == 0 {
                Cell::Date(date)
            } else {
                Cell::Timestamp(TimeParts {
                    date,
                    nanos: nanos as u32,
                    offset_minutes: None,
                })
            }
        }
        "z" => {
            let [y, mo, d, h, mi, s, nanos, off] = ints::<8>(value)?;
            Cell::Timestamp(TimeParts {
                date: DateParts {
                    year: y as i32,
                    month: mo as u8,
                    day: d as u8,
                    hour: h as u8,
                    minute: mi as u8,
                    second: s as u8,
                },
                nanos: nanos as u32,
                offset_minutes: Some(off as i16),
            })
        }
        "y" => Cell::Interval(IntervalParts::YearMonth {
            months: value.parse().map_err(|_| bad("interval"))?,
        }),
        "i" => Cell::Interval(IntervalParts::DaySecond {
            nanos: value.parse().map_err(|_| bad("interval"))?,
        }),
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

/// The type class of a JDBC type name. FLOAT is a NUMBER subtype on the wire;
/// a name this harness has no model of yields an empty class.
fn class(type_name: &str) -> &'static str {
    match type_name {
        "NUMBER" | "FLOAT" => "NUMBER",
        "BINARY_FLOAT" => "BINARY_FLOAT",
        "BINARY_DOUBLE" => "BINARY_DOUBLE",
        "CHAR" => "CHAR",
        "NCHAR" => "NCHAR",
        "VARCHAR2" => "VARCHAR2",
        "NVARCHAR2" => "NVARCHAR2",
        "CLOB" => "CLOB",
        "NCLOB" => "NCLOB",
        "LONG" => "LONG",
        "DATE" => "DATE",
        "TIMESTAMP" => "TIMESTAMP",
        "TIMESTAMP WITH LOCAL TIME ZONE" => "TIMESTAMP WITH LOCAL TIME ZONE",
        "TIMESTAMP WITH TIME ZONE" => "TIMESTAMP WITH TIME ZONE",
        "INTERVALYM" => "INTERVALYM",
        "INTERVALDS" => "INTERVALDS",
        "RAW" => "RAW",
        "LONG RAW" => "LONG RAW",
        "BLOB" => "BLOB",
        "BOOLEAN" => "BOOLEAN",
        _ => "",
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
    let [name, kind, precision, scale, nullable] = parts[..] else {
        return Err(format!("bad bridge column {spec:?}"));
    };
    let kind = text(kind)?;
    let class = class(&kind);
    let mut d =
        Descriptor::new(&text(name)?, crate::target::class_family(class), &kind).with_class(class);
    // Only a constrained NUMBER reports a precision and scale (JDBC says 0
    // and -127 for an unconstrained one).
    let precision: i32 = precision
        .parse()
        .map_err(|_| format!("bad precision in {spec:?}"))?;
    let scale: i32 = scale
        .parse()
        .map_err(|_| format!("bad scale in {spec:?}"))?;
    if class == "NUMBER" && precision > 0 {
        d.precision = Some(precision);
        d.scale = Some(scale);
    }
    d.nullable = match nullable {
        "0" => Some(false),
        "1" => Some(true),
        _ => None,
    };
    Ok(d)
}

fn outcome(reply: &[String]) -> Outcome {
    let crash = |message: String| Outcome::failure(Stage::Execute, message);
    // A fetch failure follows whatever was already written.
    if let Some(error) = reply.iter().find(|line| line.starts_with("ERR\t")) {
        let fields: Vec<&str> = error.split('\t').collect();
        let delivered = fields.get(4).and_then(|c| c.parse().ok()).unwrap_or(0);
        let stage = stage_of(fields.get(2).copied().unwrap_or("E"), delivered);
        let message = match fields.get(3).map(|m| text(m)) {
            Some(Ok(m)) => m,
            Some(Err(e)) => {
                return Outcome::failure(stage, format!("undecodable bridge error: {e}"));
            }
            None => String::new(),
        };
        // A vendor code of zero or none is a bridge or driver exception, not
        // a statement outcome.
        return match fields
            .get(1)
            .and_then(|c| c.parse::<u32>().ok())
            .filter(|c| *c > 0)
        {
            Some(code) => Outcome::Error {
                code,
                message,
                stage,
                rows_before: delivered,
            },
            None => Outcome::failure(
                stage,
                format!("bridge exception without an ORA code: {message}"),
            ),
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
                        return Outcome::failure(
                            Stage::FirstFetch,
                            format!(
                                "row {n} has {} cells for {} columns",
                                c.len(),
                                columns.len()
                            ),
                        );
                    }
                    Err(e) => return Outcome::failure(Stage::FirstFetch, format!("row {n}: {e}")),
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
    /// Product, version and JDBC driver version the server and driver
    /// reported when this session opened.
    server: Option<(String, String, String)>,
}

impl Session {
    fn open(
        bridge: &Bridge,
        url: &str,
        user: &str,
        password: &str,
        prefetch: Option<usize>,
    ) -> Result<Self, String> {
        let mut pipe = bridge.lock().unwrap_or_else(|e| e.into_inner());
        pipe.connections += 1;
        let id = pipe.connections;
        let reply = pipe.call(&format!(
            "O\t{id}\t{}\t{}\t{}\t{}",
            hex(url.as_bytes()),
            hex(user.as_bytes()),
            hex(password.as_bytes()),
            prefetch.map(|n| n.to_string()).unwrap_or_default(),
        ))?;
        match outcome(&reply) {
            Outcome::Error { message, .. } | Outcome::Fault { message, .. } => {
                Err(format!("connect: {message}"))
            }
            _ => {
                let server = reply.first().and_then(|head| {
                    let mut f = head.split('\t').skip(1);
                    Some((
                        text(f.next()?).ok()?,
                        text(f.next()?).ok()?,
                        text(f.next()?).ok()?,
                    ))
                });
                Ok(Self {
                    bridge: Arc::clone(bridge),
                    id,
                    server,
                })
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

    /// The first column of every row of a query, as text.
    fn first_column(&mut self, sql: &str) -> Result<Vec<String>, String> {
        match self.execute(sql, &[]) {
            Outcome::Rows { rows, .. } => Ok(rows
                .iter()
                .filter_map(|r| r.first())
                .map(|c| match c {
                    Cell::Text(t) => t.clone(),
                    Cell::Exact(d) => d.plain(),
                    other => other.to_string(),
                })
                .collect()),
            Outcome::Error { message, .. } | Outcome::Fault { message, .. } => Err(message),
            _ => Ok(Vec::new()),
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
        // JDBC thin sends the parse with the execute, so a statement the
        // server refuses to parse fails there and `prepareStatement` says
        // nothing. The driver also prefetches rows with the execute and hides
        // fetch boundaries (failures carry the count of rows delivered, which
        // is all the harness can know).
        Caps {
            prepare: false,
            first_fetch: false,
            later_fetch: false,
            fetch_rows: None,
        }
    }
    async fn run(&mut self, sql: &str, binds: &[Bind]) -> Outcome {
        self.execute(sql, binds)
    }
}

/// Run administrative operations on an owned instance, as SYSTEM with the
/// run's generated password, over JDBC. Called by the container backend only.
pub fn admin(
    jar: &JdbcJar,
    at: &Endpoint,
    root: &Secret,
    ops: &[AdminOp],
) -> Result<Vec<Vec<String>>, String> {
    let bridge: Bridge = Arc::new(Mutex::new(Pipe::start(jar)?));
    let url = format!("127.0.0.1:{}/{}", at.port, at.service);
    let mut session = Session::open(&bridge, &url, "SYSTEM", root.expose(), None)?;
    let mut results = Vec::new();
    for op in ops {
        let mut first = Vec::new();
        for sql in op.statements() {
            for attempt in 0.. {
                match session.execute(&sql, &[]) {
                    Outcome::Rows { rows, .. } => {
                        first.extend(rows.iter().filter_map(|r| r.first()).map(|c| match c {
                            Cell::Text(t) => t.clone(),
                            other => other.to_string(),
                        }));
                        break;
                    }
                    // ORA-01918: no such user, dropping what this run never created.
                    Outcome::Error { code: 1918, .. }
                        if matches!(op, AdminOp::OracleDropCorpus) =>
                    {
                        break;
                    }
                    // ORA-01940: a closed session the server has yet to reap.
                    Outcome::Error { code: 1940, .. }
                        if matches!(op, AdminOp::OracleDropCorpus) && attempt < 100 =>
                    {
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                    Outcome::Error { message, .. } | Outcome::Fault { message, .. } => {
                        return Err(format!("admin statement failed: {message}"));
                    }
                    _ => break,
                }
            }
        }
        results.push(first);
    }
    Ok(results)
}

/// Product and version in the form ledger keys carry, from the JDBC banner
/// (`Oracle Database 23ai Free Release 23.0.0.0.0 - ...`).
fn build_of(banner: &str, digest: Option<String>) -> ServerBuild {
    let product = if banner.contains("Free") {
        "oracle-free"
    } else if banner.contains("Express") {
        "oracle-xe"
    } else {
        "oracle"
    };
    let version = banner
        .split_once("Release ")
        .and_then(|(_, rest)| rest.split_whitespace().next())
        .unwrap_or("unknown");
    ServerBuild {
        product: product.into(),
        version: version.into(),
        image_digest: digest,
        detail: banner.to_string(),
    }
}

fn exec_ok(session: &mut Session, sql: &str) -> Result<(), String> {
    match session.execute(sql, &[]) {
        Outcome::Error { message, .. } | Outcome::Fault { message, .. } => {
            Err(format!("oracle `{sql}`: {message}"))
        }
        _ => Ok(()),
    }
}

/// Apply the session settings the goldens assume, then read back what the
/// server says it runs with. A setting the server did not take is an error:
/// the run's profile is what the server reported, never what was asked for.
fn configure(session: &mut Session) -> Result<Settings, String> {
    for (key, value) in SESSION_NLS {
        exec_ok(session, &format!("ALTER SESSION SET {key} = '{value}'"))?;
    }
    exec_ok(
        session,
        &format!("ALTER SESSION SET TIME_ZONE = '{SESSION_ZONE}'"),
    )?;
    let keys = SESSION_NLS
        .iter()
        .map(|(k, _)| format!("'{k}'"))
        .collect::<Vec<_>>()
        .join(", ");
    let rows = match session.execute(
        &format!("SELECT parameter, value FROM nls_session_parameters WHERE parameter IN ({keys}) ORDER BY parameter"),
        &[],
    ) {
        Outcome::Rows { rows, .. } => rows,
        other => {
            return Err(format!(
                "cannot read the NLS session settings back: {}",
                describe(&other, |c| format!("ORA-{c:05}"))
            ));
        }
    };
    let mut nls = Vec::new();
    for row in rows {
        if let [Cell::Text(k), Cell::Text(v), ..] = &row[..] {
            nls.push((k.clone(), v.clone()));
        }
    }
    for (key, want) in SESSION_NLS {
        match nls.iter().find(|(k, _)| k == key) {
            Some((_, got)) if got == want => {}
            other => {
                return Err(format!(
                    "the server did not take {key} = {want:?}: it reports {other:?}"
                ));
            }
        }
    }
    let zone = session
        .first_column("SELECT SESSIONTIMEZONE FROM dual")?
        .into_iter()
        .next()
        .unwrap_or_default();
    if zone != SESSION_ZONE {
        return Err(format!(
            "the server did not take TIME_ZONE {SESSION_ZONE}: it reports {zone:?}"
        ));
    }
    let charsets = session.first_column(
        "SELECT value FROM nls_database_parameters WHERE parameter IN ('NLS_CHARACTERSET', 'NLS_NCHAR_CHARACTERSET') ORDER BY parameter",
    )?;
    let driver = session
        .server
        .as_ref()
        .map_or("unknown".to_string(), |(_, _, d)| d.clone());
    Ok(Settings {
        driver: format!("ojdbc {driver} (JDBC thin)"),
        sql_modes: Vec::new(),
        charset: format!("database {}", charsets.join(" / ")),
        zone,
        nls,
    })
}

/// Who may have `CORPUS` dropped and recreated.
enum Authority {
    /// A container this run created, labelled and inspected.
    Owned {
        server: Arc<tokio::sync::Mutex<OwnedServer>>,
    },
    /// An external server whose operator marked it disposable.
    Disposable {
        url: String,
        admin: (String, String),
    },
}

const DISPOSABLE_PASSWORD: &str = "Difftest1";

pub struct Oracle {
    authority: Authority,
    bridge: Bridge,
    seed: Vec<String>,
    stale: bool,
    /// A read-only or serializable transaction refuses a table created within
    /// the last few seconds (ORA-01466), so those groups wait after a rebuild.
    settle: bool,
    build: ServerBuild,
    settings: Settings,
    connections: Arc<AtomicUsize>,
}

impl Oracle {
    /// An external server. `CORPUS` is dropped and recreated on it, so it must
    /// be explicitly marked disposable; nothing is started or contacted
    /// before that is checked.
    pub fn external(
        url: &str,
        admin: &str,
        disposable: bool,
        jar: &JdbcJar,
    ) -> Result<Self, String> {
        if !disposable {
            return Err(
                "an external Oracle server has its CORPUS user dropped and recreated; mark it disposable \
                 (TRIXDB_ORACLE_DISPOSABLE=1) or let the run own its reference with --managed-oracle IMAGE"
                    .into(),
            );
        }
        let (user, pass) = admin.split_once('/').ok_or("oracle admin: user/password")?;
        let bridge: Bridge = Arc::new(Mutex::new(Pipe::start(jar)?));
        let authority = Authority::Disposable {
            url: url.into(),
            admin: (user.into(), pass.into()),
        };
        Self::probed(authority, bridge, None)
    }

    /// A reference this run owns: launch, inspect and label a container.
    pub async fn launch(
        backend: Box<dyn Backend>,
        image: Image,
        jar: &JdbcJar,
    ) -> Result<(Self, Lessee), String> {
        let owned = OwnedServer::launch(backend, image.clone(), image.timing()).await?;
        let digest = Some(owned.image_id.clone());
        let server = Arc::new(tokio::sync::Mutex::new(owned));
        let connections = Arc::new(AtomicUsize::new(0));
        let lessee = Lessee {
            server: server.clone(),
            connections: connections.clone(),
        };
        // From here the lessee owns the container: on any failure it is
        // removed through it and both outcomes are reported.
        let probed = Pipe::start(jar)
            .map(|p| Arc::new(Mutex::new(p)))
            .and_then(|bridge| {
                tokio::task::block_in_place(|| {
                    Self::probed(Authority::Owned { server }, bridge, digest)
                })
            });
        match probed {
            Ok(mut oracle) => {
                oracle.connections = connections;
                Ok((oracle, lessee))
            }
            Err(e) => match lessee.cleanup().await {
                Ok(()) => Err(format!("{e} (the owned container was removed)")),
                Err(c) => Err(format!("{e}; cleanup failed: {c}")),
            },
        }
    }

    /// Build the corpus account once and read the server's identity and
    /// session settings, before any case runs.
    fn probed(
        authority: Authority,
        bridge: Bridge,
        digest: Option<String>,
    ) -> Result<Self, String> {
        let mut oracle = Self {
            authority,
            bridge,
            seed: Vec::new(),
            stale: true,
            settle: false,
            build: ServerBuild::default(),
            settings: Settings {
                driver: String::new(),
                sql_modes: Vec::new(),
                charset: String::new(),
                zone: String::new(),
                nls: Vec::new(),
            },
            connections: Arc::new(AtomicUsize::new(0)),
        };
        let (url, password) = oracle.reset()?;
        let mut session = Session::open(&oracle.bridge, &url, SCHEMA, &password, None)?;
        let banner = session
            .server
            .as_ref()
            .map(|(_, v, _)| v.clone())
            .ok_or("the server reported no version")?;
        oracle.build = build_of(&banner, digest);
        oracle.settings = configure(&mut session)?;
        Ok(oracle)
    }

    /// A clean `CORPUS` user: returns the endpoint URL and its password.
    fn reset(&mut self) -> Result<(String, String), String> {
        match &self.authority {
            Authority::Owned { server } => {
                // Ownership is re-inspected before any drop; that is async.
                let server = server.clone();
                let handle = tokio::runtime::Handle::current();
                let (port, password, service) = tokio::task::block_in_place(|| {
                    handle.block_on(async {
                        let mut s = server.lock().await;
                        let port = s.reset_case_state().await?;
                        Ok::<_, String>((
                            port,
                            s.runner_password().expose().to_string(),
                            s.service(),
                        ))
                    })
                })?;
                Ok((format!("127.0.0.1:{port}/{service}"), password))
            }
            Authority::Disposable { url, admin } => {
                let mut session = Session::open(&self.bridge, url, &admin.0, &admin.1, None)?;
                for attempt in 0.. {
                    match session.execute(&format!("DROP USER {SCHEMA} CASCADE"), &[]) {
                        // ORA-01918: no such user, on the first build.
                        Outcome::Error { code: 1918, .. } => break,
                        // ORA-01940: a closed session the server has yet to reap.
                        Outcome::Error { code: 1940, .. } if attempt < 100 => {
                            std::thread::sleep(std::time::Duration::from_millis(100));
                        }
                        Outcome::Error { message, .. } | Outcome::Fault { message, .. } => {
                            return Err(format!("oracle drop user: {message}"));
                        }
                        _ => break,
                    }
                }
                exec_ok(
                    &mut session,
                    &format!(
                        "CREATE USER {SCHEMA} IDENTIFIED BY {DISPOSABLE_PASSWORD} DEFAULT TABLESPACE USERS QUOTA UNLIMITED ON USERS"
                    ),
                )?;
                exec_ok(
                    &mut session,
                    &format!("GRANT {} TO {SCHEMA}", CORPUS_GRANTS.join(", ")),
                )?;
                Ok((url.clone(), DISPOSABLE_PASSWORD.to_string()))
            }
        }
    }

    fn rebuild(&mut self) -> Result<(String, String), String> {
        let (url, password) = self.reset()?;
        let mut owner = Session::open(&self.bridge, &url, SCHEMA, &password, None)?;
        configure(&mut owner)?;
        for sql in self.seed.iter().map(String::as_str).chain(["COMMIT"]) {
            exec_ok(&mut owner, sql).map_err(|e| format!("seed: {e}"))?;
        }
        if self.settle {
            std::thread::sleep(std::time::Duration::from_secs(5));
        }
        self.stale = false;
        Ok((url, password))
    }
}

/// A case's environment on the reference.
struct Server {
    bridge: Bridge,
    url: String,
    password: String,
}

impl Server {
    /// A session of the corpus user with the settings goldens assume.
    fn corpus_session(&self) -> Result<Session, String> {
        let mut session = Session::open(&self.bridge, &self.url, SCHEMA, &self.password, None)?;
        configure(&mut session)?;
        Ok(session)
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
        Some(self.build.clone())
    }
    fn settings(&self) -> Option<Settings> {
        Some(self.settings.clone())
    }
    async fn prepare_group(&mut self, group: &str, seed: &[String]) -> Result<(), String> {
        self.settle = group.starts_with("transactions");
        self.seed = seed.to_vec();
        self.stale = true;
        Ok(())
    }
    async fn env(&mut self, dirty: bool) -> Result<Box<dyn Env>, String> {
        let (url, password) = if self.stale || dirty {
            tokio::task::block_in_place(|| self.rebuild())?
        } else {
            match &self.authority {
                Authority::Disposable { url, .. } => (url.clone(), DISPOSABLE_PASSWORD.to_string()),
                Authority::Owned { server } => {
                    let s = server.lock().await;
                    (
                        format!("127.0.0.1:{}/{}", s.port(), s.service()),
                        s.runner_password().expose().to_string(),
                    )
                }
            }
        };
        self.connections
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(Box::new(Server {
            bridge: Arc::clone(&self.bridge),
            url,
            password,
        }))
    }
}

/// TrixDB behind its own TNS listener, read by the JDBC thin driver: the
/// reference client of the Oracle server, so the wire is judged by the same
/// decoder (INTERVAL, parenthesised set operations) that Oracle's own
/// results go through.
pub struct TnsJdbc {
    name: String,
    bridge: Bridge,
    /// Rows per round trip the driver is configured for, when varied.
    prefetch: Option<usize>,
    template: Option<trixdb::MemoryTemplate>,
    profile: Arc<Profile>,
}

impl TnsJdbc {
    pub fn new(
        name: &str,
        prefetch: Option<usize>,
        profile: Arc<Profile>,
        jar: &JdbcJar,
    ) -> Result<Self, String> {
        Ok(Self {
            name: name.into(),
            bridge: Arc::new(Mutex::new(Pipe::start(jar)?)),
            prefetch,
            template: None,
            profile,
        })
    }
}

struct TnsJdbcEnv {
    release: trixdb_core::Release,
    bridge: Bridge,
    prefetch: Option<usize>,
    db: trixdb::Database,
    handle: Option<trixdb::TnsHandle>,
}

#[async_trait]
impl Env for TnsJdbcEnv {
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
        let url = format!("{address}/FREEPDB1");
        let bridge = Arc::clone(&self.bridge);
        let prefetch = self.prefetch;
        let session = tokio::task::spawn_blocking(move || {
            Session::open(&bridge, &url, SCHEMA, WIRE_PASSWORD, prefetch)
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
        &self.name
    }
    fn claims(&self) -> Vec<Claim> {
        self.prefetch.map(Claim::HiddenFetch).into_iter().collect()
    }
    async fn prepare_group(&mut self, _group: &str, seed: &[String]) -> Result<(), String> {
        self.template = Some(crate::target::template_of(seed, &self.profile).await?);
        Ok(())
    }
    async fn env(&mut self, _dirty: bool) -> Result<Box<dyn Env>, String> {
        let template = self.template.as_ref().ok_or("group not prepared")?;
        Ok(Box::new(TnsJdbcEnv {
            release: self.profile.release(),
            bridge: Arc::clone(&self.bridge),
            prefetch: self.prefetch,
            db: template.fork().map_err(|e| e.to_string())?,
            handle: None,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_servers_are_refused_unless_marked_disposable_and_nothing_starts() {
        // A jar that does not exist: the refusal must come before the bridge
        // process or any connection is attempted.
        let jar = JdbcJar(PathBuf::from("/definitely/not/a/jar.jar"));
        let err = Oracle::external("db.example:1521/PROD", "system/secret", false, &jar)
            .err()
            .unwrap();
        assert!(
            err.contains("disposable") && err.contains("--managed-oracle"),
            "{err}"
        );
    }

    #[test]
    fn the_jdbc_jar_needs_an_absolute_existing_path() {
        assert!(
            JdbcJar::parse("relative/ojdbc11.jar")
                .unwrap_err()
                .contains("absolute")
        );
        let missing = std::env::temp_dir().join("no-such-ojdbc.jar");
        assert!(
            JdbcJar::parse(&missing.display().to_string())
                .unwrap_err()
                .contains("not a file")
        );
        let real = std::env::temp_dir().join(format!("difftest-jar-{}.jar", std::process::id()));
        std::fs::write(&real, b"x").unwrap();
        assert_eq!(
            JdbcJar::parse(&real.display().to_string()).unwrap().path(),
            real
        );
        std::fs::remove_file(real).unwrap();
    }

    #[test]
    fn builds_are_named_from_the_banner() {
        let free = build_of(
            "Oracle Database 23ai Free Release 23.0.0.0.0 - Develop, Learn, and Run for Free",
            Some("sha256:ab".into()),
        );
        assert_eq!(
            (free.product.as_str(), free.version.as_str()),
            ("oracle-free", "23.0.0.0.0")
        );
        let xe = build_of(
            "Oracle Database 11g Express Edition Release 11.2.0.2.0 - 64bit Production",
            None,
        );
        assert_eq!(
            (xe.product.as_str(), xe.version.as_str()),
            ("oracle-xe", "11.2.0.2.0")
        );
        assert_ne!(free.id(), xe.id());
    }

    #[test]
    fn bridge_failures_without_an_ora_code_are_faults_and_server_errors_are_not() {
        let err = |code: &str| vec![format!("ERR\t{code}\tE\t{}\t0", hex(b"boom"))];
        assert!(outcome(&err("0")).is_fault());
        assert!(outcome(&err("x")).is_fault());
        assert!(matches!(
            outcome(&err("942")),
            Outcome::Error { code: 942, .. }
        ));
        // An undecodable message is a fault too, never an empty error.
        assert!(outcome(&["ERR\t942\tE\tzz\t0".to_string()]).is_fault());
        // A malformed row is a fault.
        let bad = vec![
            format!("ROWS\t{}:{}:0:0:1", hex(b"c"), hex(b"NUMBER")),
            "R\tqq".to_string(),
        ];
        assert!(outcome(&bad).is_fault());
    }

    #[test]
    fn columns_carry_class_precision_and_nullability() {
        let c = column(&format!("{}:{}:10:2:0", hex(b"AMT"), hex(b"NUMBER"))).unwrap();
        assert_eq!(
            (c.class.as_str(), c.precision, c.scale, c.nullable),
            ("NUMBER", Some(10), Some(2), Some(false))
        );
        // Unconstrained NUMBER, unknown nullability, an unmodelled type.
        let c = column(&format!("{}:{}:0:-127:2", hex(b"N"), hex(b"FLOAT"))).unwrap();
        assert_eq!(
            (c.class.as_str(), c.precision, c.nullable),
            ("NUMBER", None, None)
        );
        let c = column(&format!("{}:{}:0:0:1", hex(b"X"), hex(b"SDO_GEOMETRY"))).unwrap();
        assert_eq!((c.class.as_str(), c.family), ("", Family::Other));
        assert_ne!(class("BINARY_DOUBLE"), class("NUMBER"));
        assert_ne!(class("CLOB"), class("VARCHAR2"));
        assert_ne!(class("CHAR"), class("VARCHAR2"));
    }
}
