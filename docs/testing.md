# Replace Testcontainers

An integration test wants a real database with the SQL of production. With Testcontainers that means Docker, an image to download, and waiting for a server to start. TrixDB is a library: it starts inside the test, listens on the network like a MySQL or Oracle server, and is gone when the test ends.

Your code under test doesn't change. It keeps its driver and gets another address. This page is for Rust. For the same in other languages, see [Java](java.md#tests-that-keep-their-driver) and [.NET](dotnet.md#tests-that-keep-their-driver).

## A server for a test

```powershell
cargo add --dev trixdb --features mysql
cargo add --dev tokio --features full
cargo add --dev mysql_async
```

```rust
use mysql_async::prelude::*;
use trixdb::{Database, MysqlOptions, SessionConfig};

# async fn orders_are_counted() -> Result<(), Box<dyn std::error::Error>> {
// Any free port, and any user with this password.
let db = Database::in_memory()?;
let options = MysqlOptions::development_loopback("test")?;
let server = db.serve_mysql_with_options("127.0.0.1:0", options).await?;

// Your migrations, through a session in the same process.
let mut setup = db.session_with(SessionConfig::mysql())?;
let orders = "CREATE TABLE app.orders (id INT AUTO_INCREMENT PRIMARY KEY, total DECIMAL(10, 2))";
setup.execute(orders, &[])?;

// What your application does, with its own driver.
let url = format!("mysql://app:test@127.0.0.1:{}/app", server.local_addr().port());
let mut app = mysql_async::Conn::from_url(url).await?;
app.query_drop("INSERT INTO orders (total) VALUES (10.50), (20.00)").await?;
let count: Option<i64> = app.query_first("SELECT COUNT(*) FROM orders").await?;
assert_eq!(count, Some(2));
# app.disconnect().await?;
# server.stop().await;
# Ok(())
# }
# tokio::runtime::Runtime::new().unwrap().block_on(orders_are_counted()).unwrap();
```

For Oracle, use the feature `tns` and `serve_tns_with_options`. [Connect over the network](network.md) has both, and what to do when the tests aren't in Rust.

## A copy for every test

Migrations are usually the slow part. Run them once, keep a template, and give every test a copy of its own:

```rust
use trixdb::{Database, DbError, SessionConfig, Value};

fn main() -> Result<(), DbError> {
    let migrated = Database::in_memory()?;
    let mut session = migrated.session_with(SessionConfig::mysql())?;
    session.execute("CREATE TABLE users (id INT PRIMARY KEY, name VARCHAR(40))", &[])?;
    session.execute("INSERT INTO users VALUES (1, 'Ana')", &[])?;
    let template = migrated.memory_template()?;

    // Each test:
    let mine = template.fork()?;
    let mut session = mine.session_with(SessionConfig::mysql())?;
    session.execute("DELETE FROM users", &[])?;

    // The others don't notice.
    let another = template.fork()?;
    let mut session = another.session_with(SessionConfig::mysql())?;
    let rows = session.query("SELECT COUNT(*) FROM users", &[])?.into_rows()?;
    assert_eq!(rows[0].values[0], Value::Int64(1));
    Ok(())
}
```

A copy shares everything with its template until one of them changes it, so it costs about the same whether the tables are empty or full. Tests can run at the same time, without cleaning up and without transactions that roll back. A copy can also listen on a port of its own.

## What it costs

| | Time |
|---|---|
| A new database that listens, a client that connects, its first answer, and the end | 1 ms |
| A copy of 50 tables with 10,000 rows, an insert, a read, and the end | 60 µs |
| The same copy when the tables are empty | 60 µs |

These are medians of 200 rounds on one Windows laptop, as a release build. Tests usually run as debug builds, which are slower. Repeat it with `cargo run --release --example test_costs` in [site/playground](../site/playground/examples/test_costs.rs).

## Before you switch

- A test on TrixDB says that your code works with TrixDB. It aims to answer as MySQL 8.4 and Oracle do, down to error codes, but [some things are missing](limits.md). Keep a few tests on the real server.
- The listeners have no TLS. Keep them on `127.0.0.1`, which is also the only place where `development_loopback` agrees to listen.
