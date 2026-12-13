//! Standalone TNS listener for manual/interop testing.
//!
//! Usage:
//!   cargo run -p trixdb --features tns --example serve -- [listen-addr] [db-path]
//!
//! Defaults: 127.0.0.1:1521, in-memory database. Pass a file path for a
//! persistent redb-backed database. The development wire password is
//! `trixdb` for any user — loopback interop testing only.

use trixdb::Database;

#[tokio::main]
async fn main() {
    let listen = std::env::args().nth(1).unwrap_or_else(|| "127.0.0.1:1521".into());
    let path = std::env::args().nth(2);
    let database = match &path {
        Some(path) => Database::open(path).expect("open database"),
        None => Database::in_memory().expect("in-memory database"),
    };
    let handle = database
        .serve_tns(&listen)
        .await
        .expect("serve TNS listener");
    eprintln!(
        "trixdb listening on {listen} ({} backing); connect with any Oracle client, password `trixdb`",
        if path.is_some() { "file" } else { "memory" },
    );
    // Serve until killed.
    std::future::pending::<()>().await;
    drop(handle);
}
