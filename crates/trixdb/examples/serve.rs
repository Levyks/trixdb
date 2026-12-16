//! Standalone TNS listener for manual/interop testing.
//!
//! Usage:
//!   cargo run -p trixdb --features tns --example serve -- [listen-addr] [db-path]
//!
//! Defaults: 127.0.0.1:1521, in-memory database. Pass a file path for a
//! persistent redb-backed database.
//!
//! Authentication is catalog-only by default: set `TRIXDB_ADMIN_USER` and
//! `TRIXDB_ADMIN_PASSWORD` to create that DBA account if it does not exist
//! yet (an existing account is never changed), then connect as that user.
//! For throwaway loopback experiments set `TRIXDB_DEV_PASSWORD` instead: any
//! name that is not a catalog user then logs in with that one password, and
//! the listener refuses to start on a non-loopback address. The listener is
//! plaintext (no TLS, no native encryption): keep it on loopback or a tunnel.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb::{Database, TnsOptions};

#[tokio::main]
async fn main() {
    let listen = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:1521".into());
    let path = std::env::args().nth(2);
    let database = match &path {
        Some(path) => Database::open(path).expect("open database"),
        None => Database::in_memory().expect("in-memory database"),
    };
    if let (Ok(user), Ok(password)) = (
        std::env::var("TRIXDB_ADMIN_USER"),
        std::env::var("TRIXDB_ADMIN_PASSWORD"),
    ) {
        database
            .ensure_bootstrap_admin(&user, &password)
            .expect("provision the administrator account");
    }
    let (options, mode) = match std::env::var("TRIXDB_DEV_PASSWORD") {
        Ok(password) => (
            TnsOptions::development_loopback(password).expect("development password"),
            "development loopback + catalog users",
        ),
        Err(_) => (TnsOptions::default(), "catalog users only"),
    };
    let handle = database
        .serve_tns_with_options(&listen, options)
        .await
        .expect("serve TNS listener");
    eprintln!(
        "trixdb listening on {listen} ({} backing, {mode})",
        if path.is_some() { "file" } else { "memory" },
    );
    // Serve until killed.
    std::future::pending::<()>().await;
    drop(handle);
}
