# TrixDB

A pure-Rust embedded OLTP SQL database with an Oracle-compatible TNS/TTI
listener. TrixDB parses and executes the Oracle SQL dialect directly — there
is no translation layer and no external database underneath. Storage is a
copy-on-write MVCC key-value engine with two backends: an in-memory tree for
disposable fixtures and redb for persistent files.

- `crates/trixdb-core` — canonical `Value`/`DataType`/`Row`/error types
- `crates/trixdb-storage` — order-preserving key codec, KV backends, MVCC
  transaction merge, savepoints, commit coordinators
- `crates/trixdb-sql` — catalog, Oracle/MySQL dialect parsing, binding,
  planning, execution, transactions, interval partitioning, retention
- `crates/trixdb-server-tns` — thin adapter to the sibling `tnswire` crate
- `crates/trixdb` — the embedded facade applications use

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

The `tns` feature is opt-in: a minimal embedded build carries no network
code at all. `cargo build -p trixdb` (no default features) is the minimal
configuration; `--features tns` adds the listener.

## Builder, transaction guards and typed results

```rust
use trixdb::{Database, DbError, SessionConfig, params, query_one, query_optional_scalar};

fn main() -> Result<(), DbError> {
    // `Database::builder().open(path)` configures a persistent database;
    // durability defaults to `Durability::Immediate`. No listener starts.
    let db = Database::builder().in_memory()?;
    let mut s = db.session_with(SessionConfig { schema: "APP".into(), ..SessionConfig::oracle() })?;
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

Test suites seed one database, freeze it, and fork independent children —
each child is a fully isolated database, cheaply:

```rust
let seed = Database::in_memory().unwrap();
// …create schema, insert fixture rows, commit…
let template = seed.memory_template().unwrap();   // frozen committed instant

let child_a = template.fork().unwrap();           // independent database
let child_b = template.fork().unwrap();           // sees the same seed only
```

Measured cost (release build, `bench` fixture binary): fork-write-drop is
4–8µs flat across 0/5k/50k-row seeds — versus 33ms for migrate-each-test at
50k rows; 1000 small forked tests complete in ~5ms total with zero dedicated
coordinator threads. A fork is sub-microsecond even at 1000 tables because
the catalog cut is captured atomically with the storage image (no re-decode).
File-backed databases are rejected as template sources — freezing is an
in-memory concept.

When a test needs no seeded state at all, a plain `Database::in_memory()`
is still cheaper than capturing a template; templates pay off when seeding
dominates test time.

## TNS listener lifecycle

```rust
let db = Database::in_memory().unwrap();
db.ensure_bootstrap_admin("admin", "choose-a-password").unwrap(); // catalog-only login
let listener = db.serve_tns("127.0.0.1:0").await.unwrap();
let port = listener.local_addr().port();
// …Oracle clients connect: oracle-rs, python-oracledb thin, JDBC thin, ODP.NET…
let report = listener.shutdown(std::time::Duration::from_secs(5)).await.unwrap();
```

The listener owns its socket and every session it accepts:
`shutdown(grace)` stops accepting, signals live sessions, waits for them,
and returns a `ShutdownReport` accounting every accepted connection
(`accepted/drained/cancelled/timed_out/task_errors`). Dropping the handle
shuts the listener down. Queries on pre-shutdown connections fail after
shutdown returns — this is pinned by regression tests. Signal handling is
the host application's business, not the library's.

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

## SQL surface

The checked-in support matrix with exact type limits, identifier policy and
per-dialect statement support is
[review/roadmap/support-matrix.md](review/roadmap/support-matrix.md).
Summary:

- Oracle dialect is the primary surface; a MySQL embedded subset shares the
  same catalog under one identifier policy (Oracle uppercase folding,
  quoted-exact, duplicates rejected).
- Types: INTEGER, NUMBER(p,s) within rust_decimal capacity, finite FLOAT/
  DOUBLE (NaN/Inf rejected at ingress), VARCHAR/CHAR binary-compared UTF-8,
  TIMESTAMP as UTC microseconds, RAW/BLOB, BOOLEAN, JSON, UUID, MySQL
  UNSIGNED and ENUM, TIMESTAMP WITH LOCAL TIME ZONE.
- Interval partitioning with retention, secondary indexes with typed key
  bytes, sequences, views, defaults evaluated per row, savepoints.
- Anything outside the matrix fails explicitly — nothing degrades silently.

## Isolation, durability, commit certainty, cancellation

- **Isolation**: Oracle sessions default to `READ COMMITTED` (a new snapshot
  per statement plus the transaction's own writes; an open cursor keeps its
  snapshot). Writers lock what they write, wait up to 5 seconds for a competing
  writer and restart the statement if it committed. `SERIALIZABLE`, `SET
  TRANSACTION READ ONLY` and the MySQL dialect read one snapshot per
  transaction, where the later of two conflicting commits fails. Catalog
  snapshots pin with the data snapshot.
- **Durability**: redb backends commit through the group commit coordinator
  with immediate-durability fsync by default; a relaxed `Durability` mode
  plus explicit `Database::sync()` is available for benchmark/disposable
  use. Committed data survives immediate close/reopen — proven by the
  persistence suites including interval partitions and constraints.
- **Commit certainty**: commits are fully synchronous through the
  coordinator — when `commit()` returns `Ok`, the outcome is final; there is
  no async completion that could leave the outcome unknown. WAL outcome
  fencing (C1) rejects uncertain states at recovery rather than guessing.
- **Cancellation**: per-statement generation tokens thread into every scan
  and blocking operator, polled at least every 256 examined rows. A cancel
  between statements is a no-op and never reaches a future statement.
  Measured: a cross join over 200k rows interrupted mid-scan in ~30ms.
  Blocking operators (sort, aggregate materialization) are byte-budgeted
  (1 GiB default, configurable) and fail with explicit `ResourceExceeded`
  (ORA-04030) rather than exhausting memory.

## Performance methodology and measured state

Benchmarks live in `bench/` with a harness that verifies result correctness
across engines (schema checksums, typed canonical rows) — a fast-but-wrong
engine fails the bench. Measurements are release builds, median-of-runs,
with the harness entry points in `bench/README.md`. Key measured facts
(revisioned in `review/roadmap/progress.md`):

| Measurement | Result | Notes |
|---|---|---|
| Memory-inline small commit | ~4µs wall | apply ~2.4µs dominates (tree mutation); validation ~0.4µs; publication ~32ns |
| redb small commit | ~4.5ms wall | 99% apply — immediate-durability fsync; group commit amortizes under concurrency |
| Template fork-write-drop | 4–8µs flat | independent of seed size (0/5k/50k rows); 1000 forked tests in ~5ms |
| Catalog-heavy fork | sub-microsecond at 1000 tables | was 4277µs before atomic catalog capture |
| ORDER BY pk LIMIT 1 | cost independent of table size | lazy scan + sort elimination; was ~37× degradation at 8× rows before P3 |
| Mid-scan cancellation | ~30ms on 200k-row cross join | atomic poll, no yield point needed |

## Failed experiments and documented rejections

These are recorded so they are not re-attempted:

- **P1.2 buffer-clone micro-optimization**: instrumentation proved payload
  cloning is one key copy per commit — not the bottleneck. Deliberately
  dropped with the measurement documented, not silently skipped.
- **Batch-txns-as-commits**: in sequential workloads grouping never engages;
  batching only pays under concurrency. Memory backends use the inline
  coordinator (no batching) because apply is memcpy-level and the thread hop
  dominates.
- **oracle-rs multi-fetch streaming**: oracle-rs's lenient end-of-call
  parser does not recover the more-rows flag (rowid region width mismatch —
  the wire writes 6 compact zeros where the client skips 10 bytes).
  Multi-fetch streaming is proven with python-oracledb thin; the oracle-rs
  lenient rowid-region alignment is an open wire-hardening item, not a
  regression — the encoding is byte-identical before and after the typed
  conversion.

## Open risks

- **EncodedRow typed row writer** (W2 spec item): the descriptor+encoder
  pairing per column is not yet implemented as a typed writer surface —
  current encoding is correct (byte-exact fixtures across four driver
  families) but column encoding is resolved per batch rather than once per
  cursor. Ergonomic/performance hardening, not a correctness gate.
- **M1 engine-level scaling gates** (4 disjoint writers, median loss):
  structural gates pass; the engine-level measurement needs a stock-series
  build that has not been run.
- **Describe-only client path**: the typed contract supports describe-only
  (default rejection); no driver in the current matrix exercises it, so it
  is verified structurally but not driver-backed.
- **Linux CI run**: this evidence pack was produced on Windows; the Linux
  CI leg is an explicitly unverified gate unless CI has run it.

## Reproduction commands

From the repository root (the watchdog wrapper kills process trees on
timeout):

```powershell
python -B review/roadmap/check.py root 600 test --locked --workspace
python -B review/roadmap/check.py root 600 clippy --locked --workspace --all-targets -- -D warnings
python -B review/roadmap/check.py root 900 test --locked -p trixdb --features tns
python -B review/roadmap/check.py wire 600 test --locked --all-targets
python -B review/roadmap/check.py wire 600 test --locked --no-default-features
python -B review/roadmap/check.py sybil 600 test --locked --lib
```

The acceptance narrative (schema freeze, sibling isolation, mid-fetch
disconnect, listener shutdown, redb reopen) is
`cargo test -p trixdb --features tns --test acceptance`.

## Related repositories

- `../tnswire` — the standalone Oracle TNS/TTI wire-protocol server library.
  TrixDB is one consumer; its docs and support matrix live in that repo.
- `../sybil` — DbSaci, the Oracle-to-PostgreSQL/MariaDB translation proxy;
  the other tnswire consumer. Both consumers build against the same sibling
  revision during development.
