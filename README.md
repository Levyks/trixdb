# TrixDB

TrixDB is a pre-release embedded OLTP database written in Rust. Oracle and MySQL frontends share a catalog and transaction engine. Applications use the synchronous `trixdb` crate, with an in-memory tree for disposable fixtures and redb for persistent files. Optional adapters expose TNS and MySQL listeners.

The [website](https://levyks.github.io/trixdb/) has the guides, and a [playground](https://levyks.github.io/trixdb/playground/) that runs TrixDB in the browser. Its sources are in [docs](docs) and [site](site/README.md).

The workspace resolves the adjacent clean `../tnswire` checkout by path. CI pins `1911b12db6ada652879867bd5baaa4a7515f3edf` from `Levyks/tnswire` directly and applies no downstream patch. Check the [wire dependency instructions](ROADMAP.md#wire-dependency) before building on a fresh machine. [Campaign 2](ROADMAP.md#current-position) has reached its minimal usable product. See the [production roadmap](ROADMAP.md), [compatibility matrix](COMPATIBILITY.md) and [contributor guide](AGENTS.md).

## Embedded quickstart

```rust
use trixdb::{Database, Outcome, Value};

fn main() {
    // Ephemeral in-memory database; use Database::open(path) for persistence.
    let db = Database::in_memory().unwrap();
    let mut session = db.session().unwrap();
    session
        .execute("CREATE TABLE people (id NUMBER PRIMARY KEY, name VARCHAR2(100))", &[])
        .unwrap();
    session
        .execute("INSERT INTO people VALUES (:1, :2)", &[Value::Int64(1), Value::Varchar("ada".into())])
        .unwrap();
    session.commit().unwrap();

    let Outcome::Rows(rows) = session
        .execute("SELECT name FROM people WHERE id = :1", &[Value::Int64(1)])
        .unwrap()
        .outcome
    else {
        panic!("expected rows");
    };
    assert_eq!(
        rows.into_rows().unwrap()[0].values[0],
        Value::Varchar("ada".into())
    );
}
```

The default facade includes redb. Use `--no-default-features` for the memory-only build. Enable `tns` for Tokio, `tns-smol` for smol or `mysql` for the MySQL listener.

### Selecting MySQL explicitly

`Database::session()` opens a trusted Oracle owner session. For a trusted MySQL session, select the profile at creation. MySQL defaults to autocommit. The profile choice and the optional network listener are independent.

```rust
use trixdb::{Database, DbError, SessionConfig, Value};

fn main() -> Result<(), DbError> {
    let db = Database::in_memory()?;
    let mut session = db.session_with(SessionConfig::mysql())?;
    session.execute("CREATE TABLE people (id INT PRIMARY KEY)", &[])?;
    session.execute("INSERT INTO people (id) VALUES (?)", &[Value::Int64(1)])?;
    Ok(())
}
```

See the [MySQL requirements](MYSQL.md), [Oracle requirements](ORACLE.md) and [mixed-dialect contract](ARCHITECTURE.md#shared-database-contract). These describe the target behavior. [Current support](COMPATIBILITY.md) remains under qualification.

## Builder, transaction guards and typed results

```rust
use trixdb::{Database, DbError, params, query_one, query_optional_scalar};

fn main() -> Result<(), DbError> {
    // `Database::builder().open(path)` configures a persistent database;
    // durability defaults to `Durability::Immediate`, and up to 256 MB of the
    // file's pages stay in memory unless `page_cache_bytes` says otherwise.
    // No listener starts.
    let db = Database::builder().in_memory()?;
    let mut s = db.session()?;
    s.execute("CREATE TABLE t (id NUMBER PRIMARY KEY, note VARCHAR2(20))", &[])?;

    let mut tx = trixdb::TransactionGuard::begin(&mut s)?;
    tx.execute("INSERT INTO t VALUES (:1, :2)", params![1_i64, "a"])?;
    tx.commit()?; // dropping an uncommitted guard rolls back

    let stmt = s.prepare("SELECT note FROM t WHERE id = :1")?;
    let row = query_one(&mut s, &stmt, params![1_i64])?;
    let note: &str = row.get("note")?;
    assert_eq!(note, "a");
    let missing: Option<String> = query_optional_scalar(&mut s, &stmt, params![2_i64])?;
    assert!(missing.is_none());
    Ok(())
}
```

`query`, `query_one`, `query_optional`, `query_scalar` and
`query_optional_scalar` accept row-producing statements only and refuse
others before execution. `Session::execute_many_stream` takes streamed rows
with an explicit `BatchMode::Atomic` (byte-bounded) or `BatchMode::ChunkCommit`.
`Database::close` stops maintenance and syncs; `Database::shutdown` also
refuses new sessions while open sessions finish.

## Disposable fixtures: memory templates

Seed a database once and fork independent children for each test.

```rust
let seed = Database::in_memory().unwrap();
// …create schema, insert fixture rows, commit…
let template = seed.memory_template().unwrap();   // frozen committed instant

let child_a = template.fork().unwrap();           // independent database
let child_b = template.fork().unwrap();           // sees the same seed only
```

Capture a template after committing the seed data. Only in-memory databases support templates. Use a fresh `Database::in_memory()` when no seed is needed.

## TNS listener lifecycle

```rust
let db = Database::in_memory().unwrap();
db.ensure_bootstrap_admin("admin", "choose-a-password").unwrap(); // catalog-only login
let listener = db.serve_tns("127.0.0.1:0").await.unwrap();
let port = listener.local_addr().port();
// …Oracle clients connect: oracle-thin, python-oracledb thin, JDBC thin, ODP.NET…
let report = listener.shutdown(std::time::Duration::from_secs(5)).await.unwrap();
```

Explicit shutdown stops admission and returns a report. Inspect outstanding workers before assuming all engine work has settled. Dropping a transport task may leave a blocking operation in flight. The host controls signal handling.

### Listener authentication and transport

Both listeners (`serve_tns`, `serve_mysql`) authenticate against the catalog
by default and there is no default password: a login succeeds only for a user
created with `CREATE USER ... IDENTIFIED BY ...` that holds `CREATE SESSION`.
Unknown names, roles and users without a stored verifier are refused.
Provision accounts through an embedded owner session, or with
`Database::ensure_bootstrap_admin` (or `TnsOptions::bootstrap_admin`).

```rust
let mut owner = db.session()?;
owner.execute("CREATE USER app IDENTIFIED BY \"s3cret\"", &[])?;
owner.execute("GRANT CREATE SESSION, CREATE TABLE TO app", &[])?;
```

Throwaway local experiments can opt in to development access explicitly with
`TnsOptions::development_loopback(password)` /
`MysqlOptions::development_loopback(password)` (an empty password is an
error): a name that is not a catalog principal then logs in with that one
password and is an unrestricted development identity (the matrix test
observes it reading other schemas: it is not a security boundary); catalog
users still use their stored verifiers. The address the socket is *actually bound to* is
checked before any connection is accepted, for string addresses and for
pre-bound sockets alike (`serve_tns_with_listener`,
`serve_mysql_with_listener`, ...). Development mode is refused on wildcard
(`0.0.0.0`, `::`), external and IPv4-mapped IPv6 addresses, including the
mapped loopback `::ffff:127.0.0.1`; only `127.0.0.0/8` and `::1` pass.

The listeners are plaintext and rely on loopback or a tunnel (SSH, VPN,
stunnel) for confidentiality: no TLS is offered. TNS clients that require
Native Network Encryption or checksumming (`ENCRYPTION_CLIENT=REQUIRED`,
`CRYPTO_CHECKSUM_CLIENT=REQUIRED`) are refused with ORA-12660 instead of
being answered with null adapters, `ACCEPTED`/`REQUESTED` clients negotiate
down to none, and a `tcps` client receives a TLS alert. MySQL does not
advertise `CLIENT_SSL`; a client that requires SSL stops itself, and one that
sends an SSL request anyway has the connection closed before authentication
(`opensrv-mysql` offers no hook to send an ERR packet at that point).

## SQL and persistence

Oracle and MySQL sessions can address the same tables. Stored domains, constraints and definition context matter across dialects. Support varies by server version, statement and driver. See the [comparison inputs](crates/trixdb-difftest/CASES.md) and [qualification criteria](ROADMAP.md#compatibility). A corpus entry alone does not establish support.

- Oracle sessions default to read committed. A statement sees its snapshot plus private writes. An open cursor retains its own view. Snapshot transactions can exhibit write skew.
- Immediate durability is the default for persistent writes. Relaxed modes have different crash guarantees. In-memory databases are ephemeral.
- Treat an unknown commit outcome as unresolved. Stop using the affected session, recover and reconcile persisted state before retrying. A lost acknowledgement does not establish rollback.
- Keep backups. Catalog inspection, upgrades and recovery are under qualification. Use disposable copies when evaluating these paths.

### Persistent storage layouts and migration

New persistent stores default to a single redb file (`single.redb`, layout ID 2). Existing file-per-partition stores use `meta.redb` and `chunks`. The default remains provisional pending the [layout and backend comparison](STORAGE.md#layout-and-backend-decision).

Use `Database::builder().layout(StorageLayout::FilePerPartition)` or `StorageLayout::SingleFile` for an explicit layout. Grouped layouts are diagnostic experiments behind `grouped-layouts`. Keep backups and use disposable copies while open, migration and recovery are under qualification.

To exercise migration, stop writers and use an isolated copy with a fresh destination inside a dedicated temporary directory.

```rust
let report = trixdb::Database::migrate_layout(
    "legacy-db",
    "migrated-db",
    trixdb::StorageLayout::SingleFile,
)?;
```

**Migration is experimental.** The current path can publish the destination before engine catalog verification and attempt to remove that directory on failure. Keep other processes away from the destination and never use it for unrelated data. See the [required migration safeguards](STORAGE.md#inspection-and-migration). The original database cannot recover writes accepted only by the migrated copy.

## Development

Use the [verification guide](AGENTS.md#verification-cadence) for targeted checks. The [benchmark workspace](bench/README.md) isolates reference databases from the embedded engine. Compare only like-for-like builds, durability and workloads.

## Related repositories

- `../tnswire` — the standalone Oracle TNS/TTI wire-protocol server library.
  TrixDB is one consumer; its docs and support matrix live in that repo.
- `../sybil` — DbSaci, the Oracle-to-PostgreSQL/MariaDB translation proxy;
  the other tnswire consumer. Both consumers build against the same sibling
  revision during development.
