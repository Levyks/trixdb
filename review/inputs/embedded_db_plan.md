# Embedded Auto-Partitioning OLTP Database — Architecture & Plan

## 1. Vision & Goals

Build an **in-process, pure-Rust OLTP SQL database** that embeds directly into a Rust application (same OS process, single binary, zero C++ build dependencies) while optionally exposing network listeners over the same live engine instance.

### Core Objectives
* **Instant CI startup:** Sub-millisecond boot with an in-memory backend (no Docker, no external daemon, optional post-migration snapshot cloning per test).
* **Zero-ops deployment:** Embed directly into the application binary with a single data directory—no external DB server, cron jobs, or extensions.
* **Built-in auto-partitioning & retention:** Timescale-like automatic time-bucket creation and O(1) disk cleanup via file removal, with no `DELETE` bloat or vacuuming.
* **Real SQL execution:** Genuine parse → bind → optimize → execute pipeline (no SQL-to-SQL translation to SQLite).
* **Oracle-first, protocol-extensible:** Expose an Oracle-compatible TNS/TTI network port using the clean-room protocol crate extracted from DbSaci, with a clean boundary to add a **MySQL-compatible port** later without rewriting the engine.

---

## 2. High-Level Architecture

```mermaid
flowchart TD
    App["Host Rust Application (In-Process API)"]
    OraClients["Oracle Clients (JDBC, ODP.NET, python-oracledb, SQL*Plus)"]
    MysqlClients["MySQL Clients (Future: mysql-cli, JDBC, mysql_async)"]

    TnsSrv["tnswire Adapter (Port 1521)"]
    MysqlSrv["opensrv-mysql Adapter (Future, Port 3306)"]

    Session["Protocol-Agnostic Session API (Dialect::Oracle | Dialect::MySql)"]

    subgraph Engine ["Embedded SQL Engine (Arc&lt;Engine&gt;)"]
        Parser["Parser (sqlparser-rs + Dialect extensions)"]
        Binder["Binder &amp; Virtual Catalog (ALL_TABLES / INFORMATION_SCHEMA)"]
        Opt["Rule-Based Optimizer (Partition Pruning, Index Selection, Pushdown)"]
        Exec["Volcano Executor (Point Lookup, Index Scan, Hash/NL Join, ROWNUM/LIMIT)"]
        PartMgr["Partition Manager &amp; Retention Janitor"]
        TxnMgr["MVCC Snapshot + Write Buffer + Commit Coordinator (Group Commit)"]
    end

    subgraph Storage ["OrderedKv Storage Layer"]
        Mem["InMemoryKv (BTreeMap — CI / Tests)"]
        Redb["RedbKv (meta.redb + per-partition .redb files)"]
    end

    App --> Session
    OraClients --> TnsSrv --> Session
    MysqlClients -.-> MysqlSrv -.-> Session

    Session --> Parser --> Binder --> Opt --> Exec
    Exec --> PartMgr
    Exec --> TxnMgr
    TxnMgr --> Mem
    TxnMgr --> Redb
    PartMgr --> Redb
```

### Workspace Crate Layout

| Crate | Purpose |
| :--- | :--- |
| **`tnswire`** *(extracted from DbSaci)* | Clean-room TNS/TTI wire protocol server library. Shared by both DbSaci and this database via a `TnsSession` trait. |
| **`<db>-storage`** | `OrderedKv` trait, order-preserving key codec, `InMemoryKv` (`BTreeMap`), `RedbKv` (per-partition `redb` files), MVCC snapshots, and Group Commit coordinator. |
| **`<db>-sql`** | SQL parser (`sqlparser-rs`), multi-dialect binder, catalog + virtual system views, rule-based optimizer, Volcano execution engine, partition manager, and retention janitor. |
| **`<db>-server-tns`** | Bridges `tnswire` packets/binds/metadata to `<db>-sql`'s `Session` API (Oracle dialect). |
| **`<db>-server-mysql`** *(future)* | Bridges `opensrv-mysql`'s `AsyncMysqlShim` to `<db>-sql`'s `Session` API (MySQL dialect). |
| **`<db>`** *(facade crate)* | Embedded Rust API (`Database::open(...)`, `Database::in_memory()`) + optional feature flags (`tns`, `mysql`) to spawn background Tokio listeners on the same `Arc<Engine>`. |

---

## 3. Storage & Concurrency Design (`redb` + In-Memory)

### 3.1 `OrderedKv` Abstraction
A minimal ordered key-value trait (`get`, `put`, `delete`, `scan(range)`, `drop_partition`) supports two backends:
1. **`InMemoryKv` (`BTreeMap`):** Sub-millisecond startup for CI tests. Supports cheap state cloning after running migrations so each test starts from a clean migrated schema in microseconds.
2. **`RedbKv` (`redb`):** Pure-Rust, zero-C++ Copy-on-Write B-tree with built-in ACID and non-blocking MVCC read snapshots.

### 3.2 Per-Partition Physical Layout
* `meta.redb` — Schema catalog, table/index metadata, sequences, partition registry, and retention policies.
* `chunks/<table>_<bucket>.redb` — One `redb` file per time partition (e.g., `chunks/events_2026_12.redb`).
* **Retention cleanup:** Dropping an expired partition closes its `redb::Database` handle, removes it from `meta.redb`, and calls `std::fs::remove_file()` — O(1), instant disk reclamation, zero vacuuming.
* **Key encoding (order-preserving / memcomparable bytes):**
  * Table row: `[table_id][0x01][encoded_pk] -> encoded_row`
  * Secondary index: `[table_id][0x02][index_id][encoded_idx_cols][encoded_pk] -> []`
  * Ensures range predicates (`>=`, `<`, `BETWEEN`, `ORDER BY`) map directly to single KV `scan(start..end)` calls.

### 3.3 Handling Single-Writer Concurrency (In-Process + Network)
Because the host app and network listeners share one `Arc<Engine>` in the same OS process, there is no multi-process file-lock contention. To prevent slow network clients from blocking writers:

1. **Never hold `redb::WriteTransaction` across SQL statements or network round-trips.**
2. **Transaction execution:** Each session holds a non-blocking `redb::ReadTransaction` snapshot plus an in-memory write buffer (`BTreeMap<Key, WriteOp>`). Reads merge buffer + snapshot (read-your-own-writes, non-blocking concurrent readers).
3. **`SAVEPOINT` / `ROLLBACK TO`:** Maintained as a lightweight stack of write buffers/undo entries in memory.
4. **Commit Coordinator + Group Commit:** At `COMMIT`, the session submits its write buffer to a single coordinator task that validates write-write conflicts (OCC, plus an optional in-memory row-lock map for `SELECT ... FOR UPDATE`), batches concurrent non-conflicting commits into **one `redb::WriteTransaction` + one `fsync`**, and acknowledges all waiters.

> [!NOTE]
> Cross-partition transactions (writing to two different `.redb` partition files in one `COMMIT`) can start with a small coordinator WAL record in `meta.redb` to guarantee crash atomicity if a crash occurs between flushing partition A and partition B.

---

## 4. SQL Engine, Partitioning & Multi-Dialect Strategy

### 4.1 Execution Pipeline
* **Parser:** `sqlparser-rs` configured with `OracleDialect` (and `MySqlDialect` later), plus thin custom parsing for interval/retention clauses.
* **Binder:** Resolves identifiers (respecting dialect casing/quoting rules), coerces types into a unified internal type system (`Number`/`Decimal`, `Int64`, `Float64`, `Varchar`, `Timestamp`, `Date`, `Blob`, `Bool`), and resolves virtual tables (`DUAL`, catalog views).
* **Rule-Based Optimizer (v1):**
  1. Constant folding & predicate normalization.
  2. **Partition pruning:** Intersect `WHERE` predicates on the partition key with each partition's `[low_bound, high_bound)` to skip irrelevant `.redb` files completely.
  3. **Access-path selection:** Choose PK point lookup, PK range scan, secondary index scan, or full scan.
  4. Projection & `ROWNUM`/`LIMIT` pushdown.
* **Executor (Volcano Iterator):** Pull-based `next() -> Result<Option<Row>>`. Ideal for OLTP cursors, `ROWNUM`, `FETCH FIRST N`, and `SELECT FOR UPDATE`.

### 4.2 Auto-Partitioning & Retention Syntax
Support Oracle's standard `INTERVAL` partitioning syntax, while making the anchor partition optional (defaulting to calendar boundaries when omitted) and adding a `RETENTION` clause:

```sql
CREATE TABLE events (
    id NUMBER PRIMARY KEY,
    ts TIMESTAMP NOT NULL,
    payload VARCHAR2(4000)
)
PARTITION BY RANGE (ts)
INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))
RETENTION (NUMTOYMINTERVAL(6, 'MONTH'));
```

* **Auto-creation:** On `INSERT`, compute the calendar bucket for `ts` (e.g., `2026-12-01`..`2027-01-01`). If the partition does not exist, atomically register it in `meta.redb` and open its `.redb` file on demand.
* **Auto-cleanup:** A background Tokio janitor task periodically checks `high_bound < now() - retention` and drops expired partitions.

### 4.3 Leaving Room for a MySQL Port Later
Designing the boundary cleanly upfront makes adding MySQL a thin adapter rather than a rewrite:

| Layer | Oracle Mode (Phase 1) | MySQL Mode (Future) |
| :--- | :--- | :--- |
| **Wire Protocol** | `tnswire` (extracted from DbSaci) on port 1521 | **`opensrv-mysql`** (`AsyncMysqlShim`) on port 3306 — no from-scratch protocol code needed |
| **SQL Parser** | `sqlparser::dialect::OracleDialect` | `sqlparser::dialect::MySqlDialect` (built into `sqlparser-rs`) |
| **Identifier Rules** | Unquoted → UPPERCASE, `"quoted"` | Unquoted → case-insensitive, `` `backtick` `` |
| **Dialect Quirks** | `ROWNUM`, `NVL`, `SYSDATE`, `DUAL`, `'' IS NULL` (configurable) | `LIMIT/OFFSET`, `IFNULL`, `NOW()`, `AUTO_INCREMENT`, `'' != NULL` |
| **System Catalog** | Virtual `ALL_TABLES`, `USER_TAB_COLUMNS`, `V$VERSION` | Virtual `INFORMATION_SCHEMA.TABLES`, `COLUMNS`, `SHOW TABLES` — backed by the **exact same** catalog struct |
| **Type Mapping** | Internal types → TNS descriptors (`NUMBER`, `VARCHAR2`, `DATE`) | Internal types → MySQL column types (`DECIMAL`, `VARCHAR`, `DATETIME`) |

All of this is driven by a `SessionConfig { dialect: Dialect, ... }` passed into the shared `Engine::new_session(config)` API.

---

## 5. Phased Implementation Roadmap

### Phase 0 — Extract `tnswire` from DbSaci
* Define a clean `TnsBackend` / `TnsSession` trait (auth, execute, prepare, bind, fetch cursor, commit/rollback, describe metadata).
* Move DbSaci's TNS/TTI framing, O5L auth, NUMBER/DATE codecs, and wire state machine into `tnswire`.
* Verify DbSaci passes all existing corpus and client tests (`python-oracledb`, JDBC, ODP.NET) against `tnswire`.

### Phase 1 — Storage, Key Codec & Transactions
* Implement `OrderedKv` trait + `InMemoryKv` + `RedbKv`.
* Implement order-preserving binary key encoding (`Number`, `i64`, `Timestamp`, `String`, composite keys).
* Implement MVCC read snapshots, per-session write buffers, `SAVEPOINT`, and the Group Commit coordinator.

### Phase 2 — Core OLTP SQL Engine
* Wire up `sqlparser-rs` (`OracleDialect`), binder, and catalog stored in `meta.redb`.
* Implement DDL (`CREATE/DROP TABLE`, `CREATE/DROP INDEX`, `CREATE SEQUENCE`).
* Implement DML (`INSERT`, `UPDATE`, `DELETE`) and `SELECT` (PK lookup, secondary index scan, filter, projection, sort, `ROWNUM` / `FETCH FIRST`, nested-loop & hash joins, basic `GROUP BY` / aggregates).
* Expose the embedded Rust API (`Database::open`, `Database::in_memory`, `Session::execute`).

### Phase 3 — Auto-Partitioning & Retention Cleanup
* Parse `PARTITION BY RANGE (...) INTERVAL (...)` + `RETENTION (...)`.
* Route `INSERT`s to per-bucket `.redb` files with lazy partition creation.
* Add partition pruning to the optimizer and multi-partition merge/union to the executor.
* Implement the background retention janitor (plus manual `ALTER TABLE ... DROP PARTITION` / `TRUNCATE PARTITION`).

### Phase 4 — Oracle Network Port (`tnswire` Integration)
* Implement `<db>-server-tns` bridging `tnswire` to `Engine::new_session(Dialect::Oracle)`.
* Implement virtual Oracle data dictionary views (`USER_TABLES`, `ALL_TABLES`, `ALL_TAB_COLUMNS`, `DUAL`, `V$VERSION`).
* Validate end-to-end with `oracle-rs`, `python-oracledb`, JDBC Thin, and ODP.NET, plus DbSaci's relevant corpus cases.

### Phase 5 (Future) — MySQL Network Port
* Implement `<db>-server-mysql` using `opensrv-mysql`'s `AsyncMysqlShim`.
* Enable `Dialect::MySql` in the parser/binder (`LIMIT`, backticks, `AUTO_INCREMENT`, `SHOW` commands).
* Add virtual `INFORMATION_SCHEMA` tables over the existing catalog.
* Validate with `mysql` CLI, `mysql_async`, and JDBC Connector/J.

---

## 6. Legal & Naming Checklist

* **Clean-room hygiene:** Keep `tnswire` strictly clean-room (referencing open-source clients like `oracle-rs` / `python-oracledb` thin mode; never bundling Oracle drivers or copying Oracle docs/error message catalogs verbatim).
* **Trademark hygiene:** Never use "Oracle" or "MySQL" as part of the product brand name; use nominative descriptions (*"compatible with Oracle Database clients via the TNS/TTI wire protocol"* + standard non-affiliation disclaimer).
* **Name candidates:**
  * Protocol crate: **`tnswire`** (or `orawire` / `dbsaci-tns`)
  * Database: **`StrataDB`**, **`IaraDB`**, **`Jatoba`**, **`ShedDB`**, or **`CapyDB`**
