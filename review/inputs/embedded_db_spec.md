# Embedded Auto-Partitioning OLTP Database — Low-Level Technical Specification

> **Audience:** Implementing engineers and coding agents.  
> **Companion doc:** [embedded_db_plan.md](file:///C:/Users/marcio.barbosa/.gemini/antigravity/brain/3903f73f-301b-44e8-a55f-83bbdb22303b/embedded_db_plan.md)  
> **Purpose:** Lock down every subjective architectural and data-structure decision—types, binary encodings, locking/MVCC, partition pruning, execution model, and protocol boundaries—so implementation is mechanical and unambiguous.

---

## 0. Hard Invariants (Do NOT Violate)

1. **Zero C/C++ storage dependencies.** Pure Rust only (`redb`, `sqlparser`, `rust_decimal`, `chrono`, `tokio`, `bytes`, `postcard`).
2. **Never hold `redb::WriteTransaction` across `.await` points or across multiple SQL statements.** Only the Commit Coordinator acquires `redb::WriteTransaction`, and only for the duration of flushing a commit batch.
3. **Never use `serde_json`, `bincode`, or `postcard` for KV *keys*.** All KV keys MUST use the order-preserving `key_codec` defined in Section 2 so byte order equals SQL sort order. (`postcard` is used ONLY for KV *values*.)
4. **Never translate SQL strings to another SQL dialect.** Parse directly to `sqlparser::ast::Statement`, bind to `LogicalPlan`, optimize to `PhysicalPlan`, and execute.
5. **Never panic on user input or malformed SQL.** Every fallible path returns `Result<T, DbError>`, which maps cleanly to both Oracle (`ORA-xxxxx`) and MySQL (`u16` errno) codes.
6. **Windows-safe file deletion:** Partition files MUST NOT be unlinked while any `redb::ReadTransaction` holds them open. Use `Arc<PartitionHandle>` with a `Drop`-time unlink flag (Section 4.4).

---

## 1. Core Type System & Error Model

### 1.1 Internal Types (`<db>-sql/src/types.rs`)

Use one canonical internal `DataType` and `Value` enum across the entire engine. Protocol adapters convert at the edge.

```rust
use rust_decimal::Decimal;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DataType {
    /// Exact decimal (Oracle NUMBER, MySQL DECIMAL). Optional (precision, scale).
    Decimal { precision: Option<u8>, scale: Option<i8> },
    /// 64-bit signed integer (fast path for INTEGER / BIGINT / NUMBER(18,0)).
    Int64,
    /// 64-bit IEEE-754 float (Oracle BINARY_DOUBLE, MySQL DOUBLE).
    Float64,
    /// UTF-8 string (Oracle VARCHAR2 / CHAR, MySQL VARCHAR / TEXT).
    Varchar { max_len: Option<u32> },
    /// Microseconds since Unix epoch (1970-01-01T00:00:00Z), UTC.
    /// Used for Oracle DATE, TIMESTAMP, and MySQL DATETIME/TIMESTAMP.
    Timestamp,
    /// Raw binary (Oracle RAW / BLOB, MySQL VARBINARY / BLOB).
    Bytes,
    /// Boolean (internal predicates + Oracle 23c / MySQL BOOL).
    Bool,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Value {
    Null,
    Bool(bool),
    Int64(i64),
    Float64(f64),
    Decimal(Decimal),
    Varchar(String),
    Timestamp(i64), // microseconds since Unix epoch (UTC)
    Bytes(Vec<u8>),
}
```

#### Subjective decisions locked in:
* **Why `rust_decimal::Decimal`:** 96-bit mantissa (28–29 significant digits), `Copy`, exact base-10 arithmetic, fast, and trivially convertible to Oracle `NUMBER` wire bytes and MySQL `DECIMAL` strings.
* **Oracle `'' IS NULL` rule:** Enforced **only** when `SessionConfig::empty_string_as_null == true` (default `true` for `Dialect::Oracle`, `false` for `Dialect::MySql`). Normalization happens in the Binder for string literals and at bind-parameter ingestion.
* **Comparison & `NULL` semantics:**
  * SQL three-valued logic (`NULL = NULL` → `Value::Null`, `IS NULL` → `Value::Bool(true)`).
  * For `ORDER BY` and index ordering, define a deterministic `Value::cmp_sort(&self, other: &Self, nulls_first: bool) -> Ordering`.
  * Cross-numeric comparison (`Int64` vs `Decimal` vs `Float64`): promote `Int64` → `Decimal` when comparing with `Decimal`; promote either to `Float64` when comparing with `Float64`.

### 1.2 Structured Errors (`<db>-sql/src/error.rs`)

```rust
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("syntax error: {0}")]
    Syntax(String),
    #[error("table or view does not exist: {0}")]
    TableNotFound(String),
    #[error("table already exists: {0}")]
    TableAlreadyExists(String),
    #[error("column not found: {0}")]
    ColumnNotFound(String),
    #[error("unique constraint violated: {0}")]
    UniqueViolation(String),
    #[error("cannot insert NULL into NOT NULL column: {0}")]
    NotNullViolation(String),
    #[error("type mismatch: {0}")]
    TypeMismatch(String),
    #[error("serialization conflict; retry transaction")]
    SerializationConflict,
    #[error("partition error: {0}")]
    Partition(String),
    #[error("storage I/O error: {0}")]
    Storage(String),
}

impl DbError {
    /// Oracle ORA-xxxxx error code.
    pub fn oracle_code(&self) -> u32 {
        match self {
            Self::Syntax(_) => 900,
            Self::TableNotFound(_) => 942,
            Self::TableAlreadyExists(_) => 955,
            Self::ColumnNotFound(_) => 904,
            Self::UniqueViolation(_) => 1,
            Self::NotNullViolation(_) => 1400,
            Self::TypeMismatch(_) => 932,
            Self::SerializationConflict => 8177,
            Self::Partition(_) => 14400,
            Self::Storage(_) => 600,
        }
    }

    /// MySQL error number (used by future `opensrv-mysql` adapter).
    pub fn mysql_code(&self) -> u16 {
        match self {
            Self::Syntax(_) => 1064,
            Self::TableNotFound(_) => 1146,
            Self::TableAlreadyExists(_) => 1050,
            Self::ColumnNotFound(_) => 1054,
            Self::UniqueViolation(_) => 1062,
            Self::NotNullViolation(_) => 1048,
            Self::TypeMismatch(_) => 1366,
            Self::SerializationConflict => 1213,
            Self::Partition(_) => 1526,
            Self::Storage(_) => 1105,
        }
    }
}
```

---

## 2. Binary Key & Value Encoding (`<db>-storage/src/key_codec.rs`)

### 2.1 Key Namespace Layout

Every key inside a partition `.redb` file starts with a fixed prefix:

```text
Table Row:       [table_id: u32 BE] [0x01] [encoded_pk_cols...]
Secondary Index: [table_id: u32 BE] [0x02] [index_id: u32 BE] [encoded_idx_cols...] [encoded_pk_cols...]
```

Inside `meta.redb`:
```text
Table Catalog:   [0x10] [table_id: u32 BE]             -> postcard(TableDef)
Name Index:      [0x11] [schema_utf8] [0x00] [name]    -> u32 BE (table_id)
Partition Meta:  [0x12] [table_id: u32 BE] [part_id: u64 BE] -> postcard(PartitionMeta)
Sequence State:  [0x13] [seq_id: u32 BE]               -> i64 BE (current_val)
2PC Commit WAL:  [0x14] [txn_id: u64 BE]               -> postcard(MultiPartCommitRecord)
```

> **Note:** If a table has no explicit `PRIMARY KEY`, synthesize a hidden `Int64` `_rowid` column populated from an atomic per-table counter persisted in `meta.redb`.

### 2.2 Order-Preserving Column Encoding Rules

Each column in a composite key is encoded sequentially into a `Vec<u8>` with a 1-byte null/tag prefix:

| Type | Tag | Byte Encoding (Preserves Total Order) |
| :--- | :---: | :--- |
| `Null` | `0x00` | No payload bytes (`NULL` sorts first in key order; `DESC` scans reverse). |
| `Bool(b)` | `0x01` | `0x00` for `false`, `0x01` for `true`. |
| `Int64(v)` | `0x01` | `((v as u64) ^ (1u64 << 63)).to_be_bytes()` (8 bytes). |
| `Timestamp(us)` | `0x01` | Same as `Int64(us)` (8 bytes). |
| `Float64(v)` | `0x01` | Canonicalize `-0.0` → `+0.0`. Let `bits = v.to_bits()`. If `(bits >> 63) == 1` (negative), store `(!bits).to_be_bytes()`; else store `(bits ^ (1u64 << 63)).to_be_bytes()`. |
| `Varchar(s)` / `Bytes(b)` | `0x01` | Escape every `0x00` byte as `[0x00, 0xFF]`, then append terminator `[0x00, 0x00]`. |
| `Decimal(d)` | `0x01` | Normalize `d` (`d.normalize()`). Convert to scientific form `(sign, exp10: i16, digits_base100)`: negative numbers invert all exponent & mantissa bytes; zero encodes as fixed sentinel `0x80`; positive numbers have sign byte `0xC0`, biased `exp10`, and base-100 digits terminated by `0x00`. *(Unit-test with 1,000 random pairs asserting `a.cmp(&b) == encode(a).cmp(&encode(b))`!)* |

**Descending index columns (`DESC`):** Encode normally, then bitwise-invert (`b = !b`) every byte of that column's encoding.

### 2.3 Row Value Encoding
Row values are encoded as:
```rust
const ROW_FORMAT_V1: u8 = 0x01;
// Wire bytes: [ROW_FORMAT_V1] + postcard::to_allocvec(&row.values)
```

---

## 3. Storage Trait, `RedbKv`, `InMemoryKv` & Group Commit (`<db>-storage`)

### 3.1 `OrderedKv` & Snapshot Traits

```rust
pub type PartitionId = u64; // 0 = meta/default unpartitioned store
pub type KvPair = (Vec<u8>, Vec<u8>);

pub enum WriteOp {
    Put(Vec<u8>),
    Delete,
}

pub trait KvSnapshot: Send + Sync {
    fn get(&self, partition: PartitionId, key: &[u8]) -> Result<Option<Vec<u8>>, DbError>;
    /// Returns keys in `[start, end)` in ascending byte order.
    fn scan(
        &self,
        partition: PartitionId,
        start: &[u8],
        end: &[u8],
    ) -> Result<Box<dyn Iterator<Item = Result<KvPair, DbError>> + Send>, DbError>;
}

pub trait OrderedKv: Send + Sync + 'static {
    fn snapshot(&self) -> Result<Arc<dyn KvSnapshot>, DbError>;

    /// Apply a batch atomically to one or more partitions.
    /// Called ONLY by the single CommitCoordinator.
    fn apply_batch(
        &self,
        writes: &[(PartitionId, Vec<(Vec<u8>, WriteOp)>)],
    ) -> Result<(), DbError>;

    fn ensure_partition(&self, partition: PartitionId) -> Result<(), DbError>;
    fn mark_partition_dropped(&self, partition: PartitionId) -> Result<(), DbError>;
}
```

### 3.2 `RedbKv` & Safe Windows File Unlink

Inside `RedbKv`, every open partition is wrapped in an `Arc<PartitionHandle>`:

```rust
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use redb::{Database, TableDefinition};

pub const KV_TABLE: TableDefinition<&[u8], &[u8]> = TableDefinition::new("kv");

pub struct PartitionHandle {
    pub id: PartitionId,
    pub path: PathBuf,
    pub db: Database,
    pub unlink_on_drop: AtomicBool,
}

impl Drop for PartitionHandle {
    fn drop(&mut self) {
        if self.unlink_on_drop.load(Ordering::Acquire) {
            // `self.db` is dropped after `Drop::drop` finishes; if on Windows,
            // wrap `db` in `Option<Database>` and `self.db.take()` BEFORE remove_file!
            let _ = std::fs::remove_file(&self.path);
        }
    }
}
```

> [!IMPORTANT]
> **Windows detail:** Store `db: Option<Database>` inside `PartitionHandle` so `Drop::drop` does `self.db.take();` (closing the OS file handle) **before** calling `std::fs::remove_file(&self.path)`. Active `KvSnapshot`s hold `Arc<PartitionHandle>`, so the file is automatically deleted the instant the last concurrent reader finishes!

### 3.3 `InMemoryKv` (for CI)

```rust
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

#[derive(Clone, Default)]
pub struct InMemoryKv {
    /// Outer map: PartitionId -> immutable snapshotable BTreeMap.
    /// Cloning an Arc<BTreeMap> for a snapshot is O(1); apply_batch uses Arc::make_mut.
    partitions: Arc<RwLock<BTreeMap<PartitionId, Arc<BTreeMap<Vec<u8>, Vec<u8>>>>>>,
}

impl InMemoryKv {
    /// Instant deep clone for CI: run migrations once, then `base_db.clone_in_memory()`
    /// per test case in microseconds.
    pub fn fork(&self) -> Self {
        let guard = self.partitions.read().unwrap();
        Self {
            partitions: Arc::new(RwLock::new(guard.clone())),
        }
    }
}
```

### 3.4 MVCC Read-Merge, Savepoints & Group Commit (`<db>-storage/src/txn.rs`)

#### Session Transaction State

```rust
pub struct TxnContext {
    pub snapshot_seq: u64,
    pub snapshot: Arc<dyn KvSnapshot>,
    /// Uncommitted writes for this session, keyed by (PartitionId, Key).
    pub write_buf: BTreeMap<(PartitionId, Vec<u8>), WriteOp>,
    /// Keys locked via `SELECT ... FOR UPDATE` or modified, checked at commit.
    pub conflict_keys: Vec<(PartitionId, Vec<u8>)>,
    /// Stack of savepoints: (name, undo log of prior write_buf entries).
    pub savepoints: Vec<(String, Vec<((PartitionId, Vec<u8>), Option<WriteOp>)>)>,
}
```

#### Mandatory 2-Way Merged Scan Iterator (`MergedScanIter`)
When scanning `[start, end)` inside an active transaction, **never** read only from `snapshot`—you MUST merge `write_buf` over `snapshot`:

1. Create `buf_iter` over `write_buf.range((part, start)..(part, end))`.
2. Create `snap_iter` over `snapshot.scan(part, start, end)`.
3. Peek both iterators:
   * If `buf_key < snap_key`: advance `buf_iter`. If `WriteOp::Put(v)`, yield `(buf_key, v)`; if `WriteOp::Delete`, skip and loop.
   * If `buf_key == snap_key`: advance **both** iterators (`write_buf` shadows `snapshot`). If `WriteOp::Put(v)`, yield `(buf_key, v)`; if `WriteOp::Delete`, skip (tombstone suppresses snapshot row) and loop.
   * If `snap_key < buf_key`: advance `snap_iter` and yield `(snap_key, snap_val)`.

#### Group Commit Coordinator

```rust
pub struct CommitRequest {
    pub snapshot_seq: u64,
    pub writes: Vec<(PartitionId, Vec<(Vec<u8>, WriteOp)>)>,
    pub conflict_keys: Vec<(PartitionId, Vec<u8>)>,
    pub reply: tokio::sync::oneshot::Sender<Result<u64, DbError>>,
}

/// Single background Tokio task owning physical commits.
pub async fn run_commit_coordinator(
    kv: Arc<dyn OrderedKv>,
    mut rx: tokio::sync::mpsc::Receiver<CommitRequest>,
    current_seq: Arc<AtomicU64>,
) {
    // Ring buffer of recent commits for OCC conflict validation: (commit_seq, written_keys)
    let mut recent_commits: VecDeque<(u64, HashSet<(PartitionId, Vec<u8>)>)> = VecDeque::new();

    while let Some(first) = rx.recv().await {
        // 1. Drain any other waiting commits up to MAX_BATCH (group commit!)
        let mut batch = vec![first];
        while batch.len() < 64 {
            match rx.try_recv() {
                Ok(req) => batch.push(req),
                Err(_) => break,
            }
        }

        // 2. Validate OCC conflicts sequentially across the batch
        let mut merged_writes: BTreeMap<PartitionId, Vec<(Vec<u8>, WriteOp)>> = BTreeMap::new();
        let mut accepted = Vec::new();
        let mut batch_written: HashSet<(PartitionId, Vec<u8>)> = HashSet::new();

        for req in batch {
            let conflicted = has_conflict(&recent_commits, &batch_written, req.snapshot_seq, &req.conflict_keys);
            if conflicted {
                let _ = req.reply.send(Err(DbError::SerializationConflict));
                continue;
            }
            for (pid, ops) in req.writes {
                for (k, _) in &ops {
                    batch_written.insert((pid, k.clone()));
                }
                merged_writes.entry(pid).or_default().extend(ops);
            }
            accepted.push(req.reply);
        }

        if accepted.is_empty() {
            continue;
        }

        // 3. Single physical flush (one redb::WriteTransaction + one fsync per touched partition)
        let write_vec: Vec<_> = merged_writes.into_iter().collect();
        let res = kv.apply_batch(&write_vec);

        match res {
            Ok(()) => {
                let new_seq = current_seq.fetch_add(1, Ordering::AcqRel) + 1;
                recent_commits.push_back((new_seq, batch_written));
                if recent_commits.len() > 4096 {
                    recent_commits.pop_front();
                }
                for reply in accepted {
                    let _ = reply.send(Ok(new_seq));
                }
            }
            Err(e) => {
                let msg = e.to_string();
                for reply in accepted {
                    let _ = reply.send(Err(DbError::Storage(msg.clone())));
                }
            }
        }
    }
}
```

---

## 4. Partition Manager & Retention Janitor (`<db>-sql/src/partition.rs`)

### 4.1 Metadata Structs

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum IntervalUnit {
    Hour,
    Day,
    Month,
    Year,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PartitionSpec {
    pub column_idx: usize,
    pub interval_unit: IntervalUnit,
    pub interval_count: u32,
    pub retention: Option<(IntervalUnit, u32)>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PartitionMeta {
    pub id: PartitionId,
    pub name: String,        // e.g. "P_2026_12"
    pub low_bound: i64,      // inclusive (UTC micros)
    pub high_bound: i64,     // exclusive (UTC micros)
}
```

### 4.2 Calendar-Aligned Bucket Calculation

When no explicit anchor partition is supplied in DDL, align buckets to UTC calendar boundaries:
* `Hour`: truncate to `YYYY-MM-DD HH:00:00Z`, step by `count` hours.
* `Day`: truncate to `YYYY-MM-DD 00:00:00Z`, step by `count` days.
* `Month`: truncate to `YYYY-MM-01 00:00:00Z`, step by `chrono::Months::new(count)`.
* `Year`: truncate to `YYYY-01-01 00:00:00Z`, step by `chrono::Months::new(12 * count)`.

```rust
pub fn bucket_bounds(ts_micros: i64, unit: IntervalUnit, count: u32) -> (i64, i64) { /* ... */ }
```

### 4.3 Partition Pruning Algorithm

Given a table's sorted `Vec<PartitionMeta>` and the query's `WHERE` expression:
1. Flatten top-level `AND` conjuncts into a list of predicates.
2. Initialize `min_incl: Option<i64> = None`, `max_excl: Option<i64> = None`.
3. For each conjunct referencing the partition column against a constant literal `c`:
   * `col = c` → tighten `min_incl = max(min_incl, c)` and `max_excl = min(max_excl, c + 1)`
   * `col >= c` → tighten `min_incl = max(min_incl, c)`
   * `col > c` → tighten `min_incl = max(min_incl, c + 1)`
   * `col < c` → tighten `max_excl = min(max_excl, c)`
   * `col <= c` → tighten `max_excl = min(max_excl, c + 1)`
   * `col BETWEEN a AND b` → treat as `col >= a AND col <= b`.
4. Keep every partition `p` where:
   * `min_incl.map_or(true, |lo| p.high_bound > lo)` AND
   * `max_excl.map_or(true, |hi| p.low_bound < hi)`.
5. Any `OR` or non-constant predicate on the partition column simply leaves bounds unconstrained (safe fallback: scan all partitions).

### 4.4 Background Retention Janitor

Spawned once inside `Engine::open`:
* Runs every `janitor_interval` (default: 60s; manually triggerable via `engine.run_retention_now()` for deterministic tests!).
* For each partitioned table with `retention: Some((unit, count))`:
  * Compute `cutoff_micros = subtract_interval(now_utc_micros(), unit, count)`.
  * For every partition where `p.high_bound <= cutoff_micros`:
    1. Remove `p` from the in-memory catalog and `meta.redb`.
    2. Call `kv.mark_partition_dropped(p.id)` (sets `unlink_on_drop = true` and removes from `RedbKv`'s active map; physical file deletes once the last active `KvSnapshot` drops).

---

## 5. Catalog, Dialect Binder, Optimizer & Volcano Executor (`<db>-sql`)

### 5.1 Dialect & Session Configuration

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    Oracle,
    MySql,
}

#[derive(Debug, Clone)]
pub struct SessionConfig {
    pub dialect: Dialect,
    pub schema: String,              // Default: "DEFAULT" or username
    pub empty_string_as_null: bool,  // Default: true for Oracle, false for MySql
    pub autocommit: bool,            // Default: false for Oracle, true for MySql
}
```

### 5.2 Virtual System Tables (No Shadow Tables!)

The Binder intercepts known system table names and emits `LogicalPlan::VirtualScan(VirtualTable)` backed directly by `CatalogSnapshot`:

| VirtualTable | Oracle Name | MySQL Name (Future) |
| :--- | :--- | :--- |
| `Dual` | `DUAL` | *(optional / 1-row dummy)* |
| `Tables` | `USER_TABLES`, `ALL_TABLES` | `INFORMATION_SCHEMA.TABLES` |
| `Columns` | `USER_TAB_COLUMNS`, `ALL_TAB_COLUMNS` | `INFORMATION_SCHEMA.COLUMNS` |
| `Indexes` | `USER_INDEXES`, `ALL_INDEXES` | `INFORMATION_SCHEMA.STATISTICS` |
| `Partitions` | `USER_TAB_PARTITIONS`, `ALL_TAB_PARTITIONS` | `INFORMATION_SCHEMA.PARTITIONS` |
| `Version` | `V$VERSION` | `SELECT VERSION()` |

### 5.3 Optimizer Rules (Keep v1 Strictly to These 4 Rules)

Do **not** build a cost-based Cascades optimizer in v1. Implement a deterministic 4-pass rule rewriter on `LogicalPlan`:
1. **Constant Folding:** Evaluate literal expressions (`1 + 2`, `TIMESTAMP '2026-01-01'`, `NUMTOYMINTERVAL(1, 'MONTH')`).
2. **Partition Pruning:** Run Section 4.3 on every `TableScan` of a partitioned table.
3. **Index / PK Access Path Selection:**
   * If `WHERE` has full PK equality → `PhysicalPlan::PkLookup`.
   * Else if `WHERE` has PK prefix range/equality → `PhysicalPlan::PkRangeScan`.
   * Else if `WHERE` matches a secondary index prefix → `PhysicalPlan::IndexRangeScan` (fetches PKs, then point-looks up rows in the same partition).
   * Else → `PhysicalPlan::SeqScan`.
4. **Limit / `ROWNUM` Pushdown:** Push `LIMIT N` / `ROWNUM <= N` into the lowest safe operator above base `WHERE` filters (and **below** `ORDER BY` for Oracle `ROWNUM`, **above** `ORDER BY` for SQL `FETCH FIRST N` / MySQL `LIMIT`).

### 5.4 Volcano Executor Trait

```rust
pub struct Row {
    pub values: Vec<Value>,
}

pub trait Executor: Send {
    fn schema(&self) -> &[ColumnMeta];
    fn next_row(&mut self) -> Result<Option<Row>, DbError>;
}
```

Required v1 operators:
* `PkLookupExec`, `RangeScanExec`, `IndexLookupExec`, `PartitionUnionExec`, `VirtualScanExec`
* `FilterExec`, `ProjectExec`, `SortExec`, `LimitExec`, `RownumExec`
* `NestedLoopJoinExec`, `HashJoinExec` (for equi-joins)
* `HashAggregateExec` (`COUNT`, `SUM`, `MIN`, `MAX`, `AVG`, `GROUP BY`)
* `InsertExec` (routes each row to its partition, checks `NOT NULL` + `UNIQUE`/PK, writes row + secondary index entries)
* `UpdateExec` (deletes old secondary index keys, writes updated row + new index keys; if partition key changed, moves row across partitions)
* `DeleteExec` (deletes row + all secondary index keys)

---

## 6. Protocol Boundaries: `tnswire` & Future MySQL (`opensrv-mysql`)

### 6.1 Extracting `tnswire` from DbSaci (Phase 0)

DbSaci **already** has a clean `OracleBackend` and `OracleCursor` trait in `src/backend.rs`!  
To extract `tnswire`:
1. Move these modules from DbSaci into `tnswire`:
   `auth.rs`, `buffer.rs`, `credentials.rs`, `error.rs`, `ops.rs`, `profile.rs`, `server.rs`, `tls.rs`, `tns.rs`, `ttc.rs`, `wire.rs`, and the `oci_*.bin` fixtures.
2. Move `OracleBackend`, `OracleCursor`, `DescribeCaps`, `BindValue`, and `ColumnMeta` into `tnswire::backend`.
3. **Remove** the Postgres-hardcoded default `translate()` method from `OracleBackend` (move SQL translation into DbSaci's Postgres/MariaDB adapter crate where it belongs).
4. In `<db>-server-tns`, implement `tnswire::OracleBackend` directly on top of `Engine::new_session(SessionConfig::oracle())`:
   * `open_cursor`: execute `SELECT`, wrap `Box<dyn Executor>` in a `LocalOracleCursor` that encodes `Value` → Oracle TTC wire bytes on `next_batch(n)` using `tnswire::wire::encode_oracle_number_*` / date codecs.
   * `execute_simple` / `execute_ddl`: execute statement and return affected row count.
   * `commit` / `rollback`: call `session.commit().await` / `session.rollback()`.
   * `cursors_survive_commit(&self) -> bool { true }` (our `redb::ReadTransaction` snapshot keeps open cursors valid across commits naturally!).

### 6.2 Future MySQL Adapter (`<db>-server-mysql`, Phase 5)

Because `Engine::new_session` is protocol-agnostic, adding port 3306 later only requires implementing `opensrv_mysql::AsyncMysqlShim`:

```rust
pub struct MysqlSessionShim {
    session: DbSession, // created with SessionConfig::mysql()
}

#[async_trait::async_trait]
impl<W: AsyncWrite + Send + Unpin> opensrv_mysql::AsyncMysqlShim<W> for MysqlSessionShim {
    type Error = DbError;

    async fn on_query<'a>(
        &'a mut self,
        query: &'a str,
        results: QueryResultWriter<'a, W>,
    ) -> Result<(), Self::Error> {
        match self.session.execute(query, &[]).await? {
            ExecResult::Rows(mut cursor) => {
                let cols = to_mysql_columns(cursor.schema());
                let mut rw = results.start(&cols).await?;
                while let Some(row) = cursor.next_row()? {
                    write_mysql_row(&mut rw, &row).await?;
                }
                rw.finish().await?;
            }
            ExecResult::Affected(n) => {
                results.completed(OkResponse { affected_rows: n, ..Default::default() }).await?;
            }
        }
        Ok(())
    }

    async fn on_prepare<'a>(&'a mut self, query: &'a str, info: StatementMetaWriter<'a, W>) -> Result<(), Self::Error> { /* ... */ }
    async fn on_execute<'a>(&'a mut self, id: u32, params: ParamParser<'a>, results: QueryResultWriter<'a, W>) -> Result<(), Self::Error> { /* ... */ }
    async fn on_close(&mut self, id: u32) { /* ... */ }
}
```

---

## 7. Embedded Rust API (`<db>/src/lib.rs`)

```rust
let db = Database::open("./data")?; // or Database::in_memory()

// 1. In-process usage (zero network overhead)
let mut sess = db.session(SessionConfig::oracle());
sess.execute("CREATE TABLE events (id NUMBER PRIMARY KEY, ts TIMESTAMP NOT NULL, msg VARCHAR2(200))
              PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))
              RETENTION (NUMTOYMINTERVAL(6, 'MONTH'))", &[]).await?;

// 2. Optional in-process Oracle TNS listener sharing the exact same Arc<Engine>
let tns_handle = db.serve_tns("127.0.0.1:1521").await?;

// 3. Future: optional MySQL listener on the exact same Arc<Engine>
// let mysql_handle = db.serve_mysql("127.0.0.1:3306").await?;
```

---

## 8. Mandatory Verification Matrix (Per Phase)

An implementing agent MUST add and pass these tests before advancing to the next phase:

1. **Key Codec Property Tests:** 1,000+ randomized pairs per type (`Int64`, `Float64`, `Decimal`, `Timestamp`, `Varchar`, composite keys with `NULL` and `DESC`) asserting `sql_order(a, b) == encode(a).cmp(&encode(b))`.
2. **Merged Scan & MVCC Tests:** Concurrent reader snapshot isolation, read-your-own-writes, tombstone shadowing of snapshot rows, `SAVEPOINT` + `ROLLBACK TO`, and OCC conflict rejection on concurrent updates to the same PK.
3. **Group Commit & Crash Recovery Tests:** 32 concurrent Tokio tasks committing into `RedbKv`; reopen directory after drop and verify all acknowledged commits survived.
4. **Partitioning & Retention Tests:** Insert rows spanning 4 months → verify 4 `.redb` files exist → verify `EXPLAIN` / query stats prune to 1 file for a 1-day range → trigger retention janitor while a read snapshot is open → verify reader succeeds AND file is unlinked on disk once reader drops (especially on Windows!).
5. **Wire Compatibility Tests:** Run `oracle-rs` and `python-oracledb` against `db.serve_tns(...)` (and later `mysql_async` against `db.serve_mysql(...)`).
