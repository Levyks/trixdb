//! G04 listener policy over real sockets.
//!
//! One table per protocol (Oracle TNS through `oracle-rs`, MySQL through
//! `mysql_async`, both on Tokio) drives {catalog-only, development loopback}
//! x principal class against a listener bound to `127.0.0.1` from a string
//! address, recording protocol, runtime, bind policy, principal class, login
//! outcome and statement outcome in each row. A second table covers the
//! bind-address policy for string and pre-bound sockets on both protocols
//! and both TNS runtimes. Transport refusals (TLS hello, SSL request) close
//! the file.
#![cfg(all(feature = "tns", feature = "tns-smol", feature = "mysql"))]

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use std::net::{IpAddr, SocketAddr, TcpListener, UdpSocket};

use mysql_async::prelude::*;
use trixdb::{Database, ListenerAuth, MysqlOptions, TnsOptions};

#[path = "support/facade.rs"]
mod facade;
use facade::accounts::matrix::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Auth {
    CatalogOnly,
    Development,
}

#[derive(Clone, Copy, Debug)]
enum Who {
    Ghost,
    Role,
    NoVerifier,
    WrongPassword,
    OrdinaryWithDevPassword,
    NoSession,
    Ordinary,
    ViewOnly,
}

impl Who {
    fn credentials(self) -> (&'static str, &'static str) {
        match self {
            Who::Ghost => (GHOST, DEV_PASSWORD),
            Who::Role => (ROLE, DEV_PASSWORD),
            Who::NoVerifier => (NO_VERIFIER, DEV_PASSWORD),
            Who::WrongPassword => (ORDINARY, "wrong-pw"),
            Who::OrdinaryWithDevPassword => (ORDINARY, DEV_PASSWORD),
            Who::NoSession => (NO_SESSION, NO_SESSION_PASSWORD),
            Who::Ordinary => (ORDINARY, ORDINARY_PASSWORD),
            Who::ViewOnly => (VIEW_ONLY, VIEW_ONLY_PASSWORD),
        }
    }
}

/// What the statements of an accepted session may do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stmt {
    /// Login refused: no statement runs.
    LoginRefused,
    /// Development identity: not a catalog principal, so unrestricted.
    Unrestricted,
    /// CONNECT + RESOURCE: own DDL, nothing of APP.
    OwnSchema,
    /// CREATE SESSION + SELECT on one view.
    ViewRead,
}

use Auth::*;
use Stmt::*;
use Who::*;

/// (auth, principal, login accepted, statement outcome)
const TABLE: &[(Auth, Who, bool, Stmt)] = &[
    (CatalogOnly, Ghost, false, LoginRefused),
    (CatalogOnly, Role, false, LoginRefused),
    (CatalogOnly, NoVerifier, false, LoginRefused),
    (CatalogOnly, WrongPassword, false, LoginRefused),
    (CatalogOnly, NoSession, false, LoginRefused),
    (CatalogOnly, Ordinary, true, OwnSchema),
    (CatalogOnly, ViewOnly, true, ViewRead),
    (Development, Ghost, true, Unrestricted),
    (Development, Role, false, LoginRefused),
    (Development, NoVerifier, false, LoginRefused),
    (Development, WrongPassword, false, LoginRefused),
    (Development, OrdinaryWithDevPassword, false, LoginRefused),
    (Development, NoSession, false, LoginRefused),
    (Development, Ordinary, true, OwnSchema),
    (Development, ViewOnly, true, ViewRead),
];

/// What one session observed.
#[derive(Debug, PartialEq, Eq)]
struct Seen {
    select_one: bool,
    user: String,
    own_ddl: bool,
    view_rows: Option<usize>,
    base_select: bool,
    base_dml: bool,
    switched: bool,
    user_after_switch: String,
}

fn expected(who: &str, stmt: Stmt) -> Seen {
    let user = who.to_uppercase();
    let (own_ddl, view_rows, base_select, base_dml) = match stmt {
        Unrestricted => (true, Some(1), true, true),
        OwnSchema => (true, None, false, false),
        ViewRead => (false, Some(1), false, false),
        LoginRefused => unreachable!(),
    };
    Seen {
        select_one: true,
        user: user.clone(),
        own_ddl,
        view_rows,
        base_select,
        base_dml,
        switched: true,
        user_after_switch: user,
    }
}

fn upper_user(raw: Option<String>) -> String {
    let raw = raw.unwrap_or_default().to_uppercase();
    raw.split('@').next().unwrap_or_default().to_string()
}

fn db_for(auth: Auth) -> Database {
    let _ = auth;
    facade::matrix_database()
}

fn tns_options(auth: Auth) -> TnsOptions {
    match auth {
        CatalogOnly => TnsOptions::default(),
        Development => TnsOptions::development_loopback(DEV_PASSWORD).unwrap(),
    }
}

fn mysql_options(auth: Auth) -> MysqlOptions {
    match auth {
        CatalogOnly => MysqlOptions::default(),
        Development => MysqlOptions::development_loopback(DEV_PASSWORD).unwrap(),
    }
}

async fn oracle_connect(
    host: &str,
    port: u16,
    user: &str,
    pw: &str,
) -> Result<oracle_rs::Connection, String> {
    oracle_rs::Connection::connect_with_config(oracle_rs::Config::new(
        host, port, "TRIXDB", user, pw,
    ))
    .await
    .map_err(|e| e.to_string())
}

async fn oracle_seen(conn: &oracle_rs::Connection) -> Seen {
    let ok = |sql: &'static str| async move { conn.query(sql, &[]).await.ok() };
    let select_one = ok("SELECT 1 FROM DUAL")
        .await
        .is_some_and(|r| r.rows.len() == 1);
    let user = upper_user(ok("SELECT USER FROM DUAL").await.and_then(|r| {
        r.rows
            .first()
            .and_then(|r| r.get_string(0).map(String::from))
    }));
    let own_ddl = conn
        .execute("CREATE TABLE probe_t (id NUMBER)", &[])
        .await
        .is_ok();
    let view_rows = ok("SELECT val FROM app.items_v")
        .await
        .map(|r| r.rows.len());
    let base_select = ok("SELECT val FROM app.items").await.is_some();
    let base_dml = conn
        .execute("DELETE FROM app.items WHERE id = 99", &[])
        .await
        .is_ok();
    let switched = conn
        .execute("ALTER SESSION SET CURRENT_SCHEMA = app", &[])
        .await
        .is_ok();
    let user_after_switch = upper_user(ok("SELECT USER FROM DUAL").await.and_then(|r| {
        r.rows
            .first()
            .and_then(|r| r.get_string(0).map(String::from))
    }));
    Seen {
        select_one,
        user,
        own_ddl,
        view_rows,
        base_select,
        base_dml,
        switched,
        user_after_switch,
    }
}

fn mysql_opts(host: &str, port: u16, user: &str, pw: &str) -> mysql_async::OptsBuilder {
    mysql_async::OptsBuilder::default()
        .ip_or_hostname(host.to_string())
        .tcp_port(port)
        .user(Some(user))
        .pass(Some(pw))
}

async fn mysql_connect(
    host: &str,
    port: u16,
    user: &str,
    pw: &str,
) -> Result<mysql_async::Conn, String> {
    mysql_async::Conn::new(mysql_opts(host, port, user, pw))
        .await
        .map_err(|e| e.to_string())
}

/// The MySQL session starts without a default schema (the client names one
/// with USE), so the own-schema DDL is schema-qualified.
async fn mysql_seen(conn: &mut mysql_async::Conn, own_schema: &str) -> Seen {
    let select_one = conn.query_first::<i64, _>("SELECT 1").await.ok().flatten() == Some(1);
    let user = upper_user(
        conn.query_first::<String, _>("SELECT USER()")
            .await
            .ok()
            .flatten(),
    );
    let own_ddl = conn
        .query_drop(format!("CREATE TABLE {own_schema}.probe_t (id INT)"))
        .await
        .is_ok();
    let view_rows = conn
        .query::<String, _>("SELECT val FROM app.items_v")
        .await
        .ok()
        .map(|r| r.len());
    let base_select = conn
        .query::<String, _>("SELECT val FROM app.items")
        .await
        .is_ok();
    let base_dml = conn
        .query_drop("DELETE FROM app.items WHERE id = 99")
        .await
        .is_ok();
    let switched = conn.query_drop("USE app").await.is_ok();
    let user_after_switch = upper_user(
        conn.query_first::<String, _>("SELECT USER()")
            .await
            .ok()
            .flatten(),
    );
    Seen {
        select_one,
        user,
        own_ddl,
        view_rows,
        base_select,
        base_dml,
        switched,
        user_after_switch,
    }
}

fn check(
    protocol: &str,
    auth: Auth,
    who: Who,
    accepted: bool,
    login: Result<(), String>,
    stmt: Stmt,
    seen: Option<Seen>,
) {
    let (name, _) = who.credentials();
    let row = format!(
        "| {protocol} | tokio | 127.0.0.1:0 string | {auth:?} | {who:?} | login accepted={accepted} | {stmt:?} |"
    );
    println!(
        "{row}  observed login={:?}",
        login.as_ref().map(|_| "accepted").map_err(|e| e.as_str())
    );
    assert_eq!(login.is_ok(), accepted, "{row}: {login:?}");
    if accepted {
        assert_eq!(seen.expect("session probed"), expected(name, stmt), "{row}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tns_listener_matrix() {
    for auth in [CatalogOnly, Development] {
        let db = db_for(auth);
        let listener = db
            .serve_tns_with_options("127.0.0.1:0", tns_options(auth))
            .await
            .unwrap();
        let port = listener.local_addr().port();
        for &(row_auth, who, accepted, stmt) in TABLE.iter().filter(|r| r.0 == auth) {
            let (user, pw) = who.credentials();
            let (login, seen) = match oracle_connect("127.0.0.1", port, user, pw).await {
                Ok(conn) => {
                    let seen = oracle_seen(&conn).await;
                    let _ = conn.close().await;
                    (Ok(()), Some(seen))
                }
                Err(e) => (Err(e), None),
            };
            check("tns/oracle-rs", row_auth, who, accepted, login, stmt, seen);
        }
        listener.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mysql_listener_matrix() {
    for auth in [CatalogOnly, Development] {
        let db = db_for(auth);
        let listener = db
            .serve_mysql_with_options("127.0.0.1:0", mysql_options(auth))
            .await
            .unwrap();
        let port = listener.local_addr().port();
        for &(row_auth, who, accepted, stmt) in TABLE.iter().filter(|r| r.0 == auth) {
            let (user, pw) = who.credentials();
            let (login, seen) = match mysql_connect("127.0.0.1", port, user, pw).await {
                Ok(mut conn) => {
                    let seen = mysql_seen(&mut conn, user).await;
                    drop(conn);
                    (Ok(()), Some(seen))
                }
                Err(e) => (Err(e), None),
            };
            check(
                "mysql/mysql_async",
                row_auth,
                who,
                accepted,
                login,
                stmt,
                seen,
            );
        }
        listener.stop().await;
    }
}

// ---------------------------------------------------------------------------
// Bind policy

#[derive(Clone, Copy, Debug)]
enum Proto {
    TnsTokio,
    TnsSmol,
    Mysql,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bind {
    Accepted,
    /// Refused by the listener's policy.
    Refused,
}

/// Outcome of trying to start one listener.
#[allow(dead_code)]
enum Started {
    Up(
        u16,
        Option<std::thread::JoinHandle<()>>,
        Option<smol::channel::Sender<()>>,
        Option<Box<dyn std::any::Any + Send>>,
    ),
    Err(String),
}

enum Source<'a> {
    Text(&'a str),
    Prebound(TcpListener),
}

async fn start(proto: Proto, auth: Auth, source: Source<'_>) -> Started {
    let db = db_for(auth);
    match proto {
        Proto::TnsTokio => {
            let r = match source {
                Source::Text(a) => db.serve_tns_with_options(a, tns_options(auth)).await,
                Source::Prebound(l) => db.serve_tns_with_listener(l, tns_options(auth)).await,
            };
            match r {
                Ok(h) => Started::Up(h.local_addr().port(), None, None, Some(Box::new(h))),
                Err(e) => Started::Err(e.to_string()),
            }
        }
        Proto::Mysql => {
            let r = match source {
                Source::Text(a) => db.serve_mysql_with_options(a, mysql_options(auth)).await,
                Source::Prebound(l) => db.serve_mysql_with_listener(l, mysql_options(auth)).await,
            };
            match r {
                Ok(h) => Started::Up(h.local_addr().port(), None, None, Some(Box::new(h))),
                Err(e) => Started::Err(e.to_string()),
            }
        }
        Proto::TnsSmol => {
            let text = match &source {
                Source::Text(a) => Some(a.to_string()),
                Source::Prebound(_) => None,
            };
            let prebound = match source {
                Source::Prebound(l) => Some(l),
                Source::Text(_) => None,
            };
            let (tx, rx) = std::sync::mpsc::channel::<Result<u16, String>>();
            let (stop_tx, stop_rx) = smol::channel::bounded::<()>(1);
            let thread = std::thread::spawn(move || {
                smol::block_on(async move {
                    let options = tns_options(auth);
                    let r = match (text, prebound) {
                        (Some(a), _) => {
                            db.serve_tns_with_options_and_runtime(&a, options, trixdb::SmolRuntime)
                                .await
                        }
                        (_, Some(l)) => {
                            l.set_nonblocking(true).unwrap();
                            let l = smol::net::TcpListener::try_from(l).unwrap();
                            db.serve_tns_with_listener_and_runtime(
                                trixdb::SmolTcpListener::new(l),
                                options,
                                trixdb::SmolRuntime,
                            )
                            .await
                        }
                        _ => unreachable!(),
                    };
                    match r {
                        Ok(h) => {
                            tx.send(Ok(h.local_addr().port())).unwrap();
                            let _ = stop_rx.recv().await;
                            let _ = h.shutdown(std::time::Duration::from_millis(200)).await;
                        }
                        Err(e) => tx.send(Err(e.to_string())).unwrap(),
                    }
                })
            });
            match rx.recv().unwrap() {
                Ok(port) => Started::Up(port, Some(thread), Some(stop_tx), None),
                Err(e) => {
                    thread.join().unwrap();
                    Started::Err(e)
                }
            }
        }
    }
}

fn stop(started: Started) {
    if let Started::Up(_, thread, tx, _) = started {
        if let Some(tx) = tx {
            let _ = tx.try_send(());
        }
        if let Some(t) = thread {
            t.join().unwrap();
        }
    }
}

/// An address of this host that is neither loopback nor wildcard, if any
/// (a UDP `connect` sends no packet).
fn external_ip() -> Option<IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn development_bind_policy_uses_the_actual_bound_address() {
    let external = external_ip();
    println!("external interface address: {external:?}");
    // (bind text, expected under Development)
    let mut specs: Vec<(String, Bind)> = vec![
        ("127.0.0.1:0".into(), Bind::Accepted),
        ("[::1]:0".into(), Bind::Accepted),
        ("0.0.0.0:0".into(), Bind::Refused),
        ("[::]:0".into(), Bind::Refused),
        ("[::ffff:0.0.0.0]:0".into(), Bind::Refused),
        ("[::ffff:127.0.0.1]:0".into(), Bind::Refused),
    ];
    if let Some(ip) = external {
        specs.push((SocketAddr::new(ip, 0).to_string(), Bind::Refused));
    }
    let mut table = Vec::new();
    let mut unbindable: Vec<String> = Vec::new();
    for proto in [Proto::TnsTokio, Proto::TnsSmol, Proto::Mysql] {
        for (spec, want) in &specs {
            for prebound in [false, true] {
                let kind = if prebound { "pre-bound" } else { "string" };
                let source = if prebound {
                    match TcpListener::bind(spec.as_str()) {
                        Ok(l) => Source::Prebound(l),
                        Err(e) => {
                            // The OS could not create this socket at all, so the
                            // policy never saw it; it is not an accepted listener.
                            table.push(format!("| {proto:?} | Development | {spec} | {kind} | os-bind-failed ({e}) |"));
                            unbindable.push(format!("{proto:?} {spec} {kind}"));
                            assert!(
                                !spec.starts_with("127.") && !spec.starts_with("[::1]"),
                                "{spec}: {e}"
                            );
                            continue;
                        }
                    }
                } else {
                    Source::Text(spec)
                };
                let started = start(proto, Development, source).await;
                let got = match &started {
                    Started::Up(..) => Bind::Accepted,
                    Started::Err(e)
                        if e.contains("development loopback authentication refused") =>
                    {
                        Bind::Refused
                    }
                    Started::Err(e)
                        if !prebound && !spec.starts_with("127.") && !spec.starts_with("[::1]") =>
                    {
                        table.push(format!(
                            "| {proto:?} | Development | {spec} | {kind} | os-bind-failed ({e}) |"
                        ));
                        unbindable.push(format!("{proto:?} {spec} {kind}"));
                        continue;
                    }
                    Started::Err(e) => panic!("{proto:?} {spec} {kind}: unexpected error {e}"),
                };
                table.push(format!(
                    "| {proto:?} | Development | {spec} | {kind} | {got:?} |"
                ));
                assert_eq!(got, *want, "{proto:?} {spec} {kind}");
                stop(started);
            }
        }
    }
    println!("{}", table.join("\n"));
    // Specs the OS would not create are reported, never silently skipped, and
    // only IPv4-mapped forms may be among them (the policy itself refuses
    // those in `g04_auth::listener_bind_validation_and_secret_redaction`).
    eprintln!("specs the OS refused to bind (policy not reached): {unbindable:?}");
    assert!(
        unbindable.iter().all(|spec| spec.contains("ffff")),
        "only IPv4-mapped specs may be unbindable: {unbindable:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refused_prebound_socket_is_closed_before_accepting() {
    for proto in [Proto::TnsTokio, Proto::TnsSmol, Proto::Mysql] {
        let socket = TcpListener::bind("0.0.0.0:0").unwrap();
        let port = socket.local_addr().unwrap().port();
        let started = start(proto, Development, Source::Prebound(socket)).await;
        assert!(matches!(started, Started::Err(_)), "{proto:?}");
        let attempt = tokio::net::TcpStream::connect(("127.0.0.1", port)).await;
        assert!(
            attempt.is_err(),
            "{proto:?}: the refused socket must be closed, not listening"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_only_is_not_bind_restricted_and_serves_ipv6_loopback() {
    for proto in [Proto::TnsTokio, Proto::Mysql] {
        let started = start(proto, CatalogOnly, Source::Text("[::1]:0")).await;
        let Started::Up(port, ..) = &started else {
            panic!(
                "{proto:?}: {}",
                match &started {
                    Started::Err(e) => e.clone(),
                    _ => String::new(),
                }
            )
        };
        match proto {
            Proto::Mysql => {
                let mut c = mysql_connect("::1", *port, ORDINARY, ORDINARY_PASSWORD)
                    .await
                    .expect("::1 login");
                assert_eq!(c.query_first::<i64, _>("SELECT 1").await.unwrap(), Some(1));
            }
            _ => {
                let c = oracle_connect("::1", *port, ORDINARY, ORDINARY_PASSWORD)
                    .await
                    .expect("::1 login");
                assert_eq!(
                    c.query("SELECT 1 FROM DUAL", &[]).await.unwrap().rows.len(),
                    1
                );
            }
        }
        stop(started);
    }
}

#[test]
fn empty_development_password_is_an_error_and_secrets_stay_out_of_debug() {
    assert!(TnsOptions::development_loopback("").is_err());
    assert!(MysqlOptions::development_loopback("").is_err());
    assert!(ListenerAuth::development_loopback("").is_err());
    let options = TnsOptions {
        bootstrap_admin: Some(("boss".into(), "bootstrap-secret".into())),
        ..TnsOptions::development_loopback("dev-secret").unwrap()
    };
    let shown = format!(
        "{options:?} {:?}",
        MysqlOptions::development_loopback("dev-secret").unwrap()
    );
    assert!(!shown.contains("secret"), "{shown}");
}

// ---------------------------------------------------------------------------
// Transport refusals

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tns_listener_answers_a_tls_hello_with_an_alert_and_keeps_serving() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let db = facade::matrix_database();
    let listener = db.serve_tns("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().port();
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    // Record header of a TLS 1.2 ClientHello (handshake, version 3.3).
    stream
        .write_all(&[0x16, 0x03, 0x01, 0x00, 0x04, 0x01, 0x00, 0x00, 0x00])
        .await
        .unwrap();
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).await.unwrap();
    assert_eq!(
        reply,
        [0x15, 0x03, 0x03, 0x00, 0x02, 0x02, 0x28],
        "fatal handshake_failure alert, then close"
    );
    let c = oracle_connect("127.0.0.1", port, ORDINARY, ORDINARY_PASSWORD)
        .await
        .expect("plain client still served");
    assert_eq!(
        c.query("SELECT 1 FROM DUAL", &[]).await.unwrap().rows.len(),
        1
    );
    listener.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mysql_listener_closes_an_unadvertised_ssl_request_before_authenticating() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let db = facade::matrix_database();
    let listener = db.serve_mysql("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().port();
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let mut header = [0u8; 4];
    stream.read_exact(&mut header).await.unwrap();
    let mut greeting = vec![0u8; u32::from_le_bytes([header[0], header[1], header[2], 0]) as usize];
    stream.read_exact(&mut greeting).await.unwrap();
    // Server capability flags must not include CLIENT_SSL (0x0800).
    let nul = greeting[1..].iter().position(|b| *b == 0).unwrap() + 1;
    let caps_at = nul + 1 + 4 + 8 + 1;
    let caps_low = u16::from_le_bytes([greeting[caps_at], greeting[caps_at + 1]]);
    assert_eq!(caps_low & 0x0800, 0, "SSL must not be advertised");
    // SSLRequest despite that: 32-byte payload, CLIENT_PROTOCOL_41 | CLIENT_SSL | SECURE_CONNECTION.
    let mut request = vec![32, 0, 0, 1];
    request.extend_from_slice(&(0x0200u32 | 0x0800 | 0x8000).to_le_bytes());
    request.extend_from_slice(&[0, 0, 0, 1, 45]);
    request.extend_from_slice(&[0u8; 23]);
    stream.write_all(&request).await.unwrap();
    let mut rest = Vec::new();
    let ended = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        stream.read_to_end(&mut rest),
    )
    .await;
    assert!(
        ended.is_ok(),
        "the connection must be closed, not left waiting"
    );
    assert!(
        rest.is_empty(),
        "no packet is sent (opensrv-mysql has no hook for an ERR here): {rest:?}"
    );
    let mut c = mysql_connect("127.0.0.1", port, ORDINARY, ORDINARY_PASSWORD)
        .await
        .expect("plain client still served");
    assert_eq!(c.query_first::<i64, _>("SELECT 1").await.unwrap(), Some(1));
    // A client that requires SSL stops itself because the server never offers it.
    let strict = mysql_opts("127.0.0.1", port, ORDINARY, ORDINARY_PASSWORD)
        .ssl_opts(Some(mysql_async::SslOpts::default()));
    assert!(mysql_async::Conn::new(strict).await.is_err());
    listener.stop().await;
}

// ---------------------------------------------------------------------------
// Native network encryption / checksumming demands (ANO), real ojdbc offers

/// First 66 payload bytes of the TNS Connect ojdbc11 23.5.0.24.07 thin sent
/// (version, service options 0x0c41, SDU/TDU, flags); the connect
/// descriptor that follows is generated below so that no host or user name
/// from the capturing machine is stored.
const OJDBC_CONNECT_PREFIX: &str = "013f012c0c412000ffff4f980000000100c9004a00000000818100000000000000000000000000000000000000000000000000002000002000000000000000000001";
/// ANO offers captured from the same driver against this listener.
const OFFER_DEFAULT: &str = "0000deadbeef008c175018070004000004000300000000000400051750180700080001090909090909090900120001deadbeef00030000000400040001000200030001000300000000000400051750180700020003e0e100020006fcff0002000200000000000400051750180700040001000f101100030002000000000004000517501807000500010003040506";
const OFFER_REQUESTED: &str = "0000deadbeef008c175018070004000004000300000000000400051750180700080001090909090909090900120001deadbeef00030000000400040001000200030001000300000000000400051750180700020003e0e100020006fcff00020002000000000004000517501807000400010f10110000030002000000000004000517501807000500010304050600";
const OFFER_ENCRYPTION_REQUIRED: &str = "0000deadbeef008b175018070004000004000300000000000400051750180700080001090909090909090900120001deadbeef00030000000400040001000200030001000300000000000400051750180700020003e0e100020006fcff00020002000000000004000517501807000300010f101100030002000000000004000517501807000500010003040506";
const OFFER_CHECKSUM_REQUIRED: &str = "0000deadbeef008b175018070004000004000300000000000400051750180700080001090909090909090900120001deadbeef00030000000400040001000200030001000300000000000400051750180700020003e0e100020006fcff0002000200000000000400051750180700040001000f1011000300020000000000040005175018070004000103040506";

fn unhex(h: &str) -> Vec<u8> {
    let h: String = h.split_whitespace().collect();
    (0..h.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap())
        .collect()
}

/// One TNS packet: 8-byte header (`large` selects the 4-byte length form that
/// follows ACCEPT) and payload.
async fn tns_send(s: &mut tokio::net::TcpStream, large: bool, kind: u8, payload: &[u8]) {
    use tokio::io::AsyncWriteExt;
    let total = (8 + payload.len()) as u32;
    let mut p = if large {
        total.to_be_bytes().to_vec()
    } else {
        vec![(total >> 8) as u8, total as u8, 0, 0]
    };
    p.extend_from_slice(&[kind, 0, 0, 0]);
    p.extend_from_slice(payload);
    s.write_all(&p).await.unwrap();
}

async fn tns_recv(s: &mut tokio::net::TcpStream, large: bool) -> (u8, Vec<u8>) {
    use tokio::io::AsyncReadExt;
    let mut h = [0u8; 8];
    s.read_exact(&mut h).await.unwrap();
    let total = if large {
        u32::from_be_bytes([h[0], h[1], h[2], h[3]])
    } else {
        u16::from_be_bytes([h[0], h[1]]) as u32
    };
    let mut body = vec![0u8; total as usize - 8];
    s.read_exact(&mut body).await.unwrap();
    (h[4], body)
}

/// Connect, answer RESEND if asked, read ACCEPT, send `offer`, return the reply.
async fn ano_exchange(port: u16, offer: &str) -> (u8, Vec<u8>) {
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let mut connect = unhex(OJDBC_CONNECT_PREFIX);
    connect.extend_from_slice(b"(DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST=127.0.0.1)(PORT=1))(CONNECT_DATA=(SERVICE_NAME=TRIXDB)))");
    tns_send(&mut s, false, 1, &connect).await;
    let (mut kind, _) = tns_recv(&mut s, false).await;
    if kind == 11 {
        tns_send(&mut s, false, 1, &connect).await;
        kind = tns_recv(&mut s, false).await.0;
    }
    assert_eq!(kind, 2, "ACCEPT");
    tns_send(&mut s, true, 6, &unhex(offer)).await;
    tns_recv(&mut s, true).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tns_required_protection_is_refused_with_ora_12660_and_the_rest_negotiate_down() {
    let db = facade::matrix_database();
    let listener = db.serve_tns("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().port();
    for (name, offer, refused) in [
        ("ojdbc default (ACCEPTED)", OFFER_DEFAULT, false),
        ("ojdbc REQUESTED", OFFER_REQUESTED, false),
        ("ojdbc encryption REQUIRED", OFFER_ENCRYPTION_REQUIRED, true),
        ("ojdbc checksum REQUIRED", OFFER_CHECKSUM_REQUIRED, true),
    ] {
        let (kind, body) = ano_exchange(port, offer).await;
        let text = String::from_utf8_lossy(&body).into_owned();
        println!("| tns/ojdbc-offer | {name} | packet type {kind} | refused={refused} |");
        if refused {
            assert_eq!(kind, 4, "{name}: REFUSE packet");
            assert!(text.contains("ERR=12660"), "{name}: {text}");
        } else {
            assert_eq!(kind, 6, "{name}: DATA packet with the null-adapter reply");
            assert_eq!(&body[2..6], [0xde, 0xad, 0xbe, 0xef], "{name}");
        }
    }
    listener.stop().await;
}
