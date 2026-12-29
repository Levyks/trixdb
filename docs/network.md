# Connect over the network

TrixDB can listen like a MySQL server and like an Oracle server, at the same time, on the same data. Clients use the driver they already have.

## A small server

This program is all it takes. It works for tests and tools in any language:

```powershell
cargo new trix-server
cd trix-server
cargo add trixdb --features mysql,tns
cargo add tokio --features full
```

```rust,no_run
use trixdb::{Database, MysqlOptions, TnsOptions};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let db = Database::in_memory()?; // or Database::open("data.trix")?
    let options = MysqlOptions::development_loopback("test")?;
    let mysql = db.serve_mysql_with_options("127.0.0.1:3306", options).await?;
    let options = TnsOptions::development_loopback("test")?;
    let oracle = db.serve_tns_with_options("127.0.0.1:1521", options).await?;
    println!("MySQL on {}, Oracle on {}", mysql.local_addr(), oracle.local_addr());
    tokio::signal::ctrl_c().await?;
    Ok(())
}
```

Then connect as any user, with the password `test`. The database `app` is the schema of the user `app`, so both dialects find the same tables:

| Client | Address |
|---|---|
| `mysql` | `mysql -h 127.0.0.1 -P 3306 -u app -ptest app` |
| JDBC, MySQL | `jdbc:mysql://127.0.0.1:3306/app?user=app&password=test&useSSL=false` |
| JDBC, Oracle thin | `jdbc:oracle:thin:app/test@//127.0.0.1:1521/TRIXDB` |
| python-oracledb, thin mode | `oracledb.connect(user="app", password="test", dsn="127.0.0.1:1521/TRIXDB")` |

The repository tests the Oracle listener with JDBC thin, python-oracledb, ODP.NET and oracle-thin, and the MySQL one with mysql_async. Others may need something that isn't there yet.

## Real users

`development_loopback` lets anyone with the password do anything, and refuses to listen anywhere but on your own machine. Without it, only users you created can log in, and there is no default password:

```rust
use trixdb::{Database, SessionConfig};

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
let db = Database::in_memory()?;
let mut owner = db.session()?;
owner.execute("CREATE USER app IDENTIFIED BY \"s3cret\"", &[])?;
owner.execute("GRANT CREATE SESSION, CREATE TABLE TO app", &[])?;

let server = db.serve_mysql("127.0.0.1:0").await?;
println!("listening on {}", server.local_addr());
# server.stop().await;
# Ok(())
# }
# tokio::runtime::Runtime::new().unwrap().block_on(run()).unwrap();
```

Traffic isn't encrypted. Beyond your own machine, put the listener behind a tunnel or a VPN.

## Stop it

Dropping the handle stops accepting clients. `shutdown` also waits for the work in progress:

```rust
use std::time::Duration;
use trixdb::Database;

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
let db = Database::in_memory()?;
let server = db.serve_mysql("127.0.0.1:0").await?;
let report = server.shutdown(Duration::from_secs(5)).await;
assert_eq!(report.outstanding_workers, 0);
# Ok(())
# }
# tokio::runtime::Runtime::new().unwrap().block_on(run()).unwrap();
```

The MySQL listener needs Tokio. The Oracle one also runs on smol, with the feature `tns-smol`.

## Java and .NET

You don't need this server there. The packages for [Java](java.md) and [.NET](dotnet.md) start the same listeners from inside a test, and have drivers of their own besides.
