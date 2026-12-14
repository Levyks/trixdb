# TrixDB — Missing Types, Functions & Future PostgreSQL Plan

> **Status:** Planning & design reference (read-only audit against `trixdb-core/src/types.rs` and `trixdb-sql/src/values.rs`).  
> **Structure:**  
> - **Part 1 (Urgent):** Missing **Oracle** and **MySQL** data types, functions, and everyday SQL idioms—with a concrete high-level implementation plan for TrixDB.  
> - **Part 2 (Later):** **PostgreSQL** support—types, functions, and the four architectural/syntax pillars required for real Postgres drivers and ORMs.

---

## Current TrixDB Baseline

* **Canonical `DataType`s (`trixdb-core/src/types.rs`):** `Decimal { precision, scale }`, `Int64`, `Float64`, `Varchar { max_len }`, `Timestamp` (UTC micros), `Date` (Oracle: seconds), `DateOnly` (MySQL: midnight-aligned micros), `Bytes`, `Bool`.
* **Current `ScalarFunc`s (`trixdb-sql/src/expr.rs`):** `NVL`, `COALESCE`, `UPPER`, `LOWER`, `LENGTH`, `TO_DATE`, `TO_CHAR`, `CONCAT`, `SUBSTR`, `DECODE`, `TRUNC`, plus `SYSDATE`/`SYSTIMESTAMP`/`NOW()`, `CAST`, `CASE`, and basic aggregates (`COUNT`, `SUM`, `MIN`, `MAX`, `AVG`).

**Core TrixDB Architectural Rule:** Keep the executor **dialect-free**. Every dialect quirk (identifier casing, empty-string-as-NULL, `CONCAT` NULL propagation, date truncation, function aliases) resolves at **bind time** into canonical `DataType`, `Value`, and `BoundExpr` / `ScalarFunc` variants.

---

# Part 1 — Urgent: Missing Oracle & MySQL Types and Functions

## 1.1 Missing Data Types (Oracle & MySQL)

### A. Zero-Storage-Change AST Aliases (`trixdb-sql/src/values.rs::convert_data_type`)
These map directly onto existing canonical `DataType`s—quick wins with high real-world schema impact:

| Dialect | SQL Type(s) | Maps To | Implementation Notes |
| :--- | :--- | :--- | :--- |
| **MySQL** | `TINYINT`, `MEDIUMINT` | `DataType::Int64` (or `Bool` hint for `TINYINT(1)` in describe/metadata) | Add `TinyInt(_)` / `MediumInt(_)` arms in `convert_data_type`; persist declared spelling/width for `SHOW CREATE TABLE` and `INFORMATION_SCHEMA`. |
| **MySQL** | `TINYTEXT`, `MEDIUMTEXT`, `LONGTEXT` | `DataType::Varchar { max_len: None }` | Add AST arms + declared-type metadata so `INFORMATION_SCHEMA.COLUMNS` reports the original spelling. |
| **MySQL** | `TINYBLOB`, `MEDIUMBLOB`, `LONGBLOB` | `DataType::Bytes` | Same as above. |
| **MySQL** | `YEAR` | `DataType::Int64` (validated `1901..=2155` or `0`) | Range check in assignment coercion (`coerce_value`). |
| **Oracle** | `NCHAR(n)`, `NCLOB`, `LONG` | `DataType::Varchar { max_len }` | Trivial aliases in `convert_data_type`; preserve declared spelling for `ALL_TAB_COLUMNS`. |

### B. New Canonical `DataType`s Required (`trixdb-core`, `key_codec`, `catalog_codec`)
Each new variant appends a new tag in `catalog_codec` (never renumbering existing tags) and gets an order-preserving encoder in `trixdb-storage/src/key_codec.rs`:

| Canonical Type | Used By | Internal `Value` Representation | `key_codec` Ordering | Implementation Plan |
| :--- | :--- | :--- | :--- | :--- |
| **`DataType::Json`** | MySQL 5.7/8 `JSON`, Oracle 21c/23ai `JSON` *(and future PG `JSON`/`JSONB`)* | `Value::Json(String)` (canonical validated JSON via `serde_json`, or compact binary later) | Not indexable directly as raw JSON in MySQL/Oracle (or lexicographical canonical text fallback for `ORDER BY`). | Validate JSON on `coerce_value`; implement JSON path extraction (`$.a.b[0]`) shared by MySQL `JSON_EXTRACT`/`->`/`->>` and Oracle `JSON_VALUE`/`JSON_QUERY`/`JSON_EXISTS`. |
| **`DataType::Uuid`** | MariaDB 10.7+ `UUID` *(and future PG `UUID`)* | `Value::Uuid([u8; 16])` | Raw 16 bytes (naturally order-preserving!). | Parse hyphenated/hex strings in `coerce_value`; format as canonical lowercase 36-char string on text display; enables fast `UUID_TO_BIN`/`BIN_TO_UUID` and future PG `UUID`. |
| **`DataType::TimestampTz`** | Oracle `TIMESTAMP WITH [LOCAL] TIME ZONE` *(and future PG `TIMESTAMPTZ`)* | `Value::TimestampTz { utc_micros: i64, offset_secs: i32 }` | Sort by `utc_micros` (sign-flipped BE `i64`), tie-break by `offset_secs` if needed. | Preserves Oracle's stored timezone offset for TNS wire type `181` (`TIMESTAMP WITH TIME ZONE`) and `AT TIME ZONE` / `SESSIONTIMEZONE` conversions. |
| **`DataType::Time`** | MySQL `TIME` *(and future PG `TIME`)* | `Value::Time(i64)` (microseconds; signed in MySQL to support `-838:59:59`..`838:59:59`, `0..86_400_000_000` in PG) | Sign-flipped BE `i64`. | Dedicated `TIME` parser/formatter in `datetime.rs` so `TIME` values don't collide with `Timestamp`. |
| **`DataType::IntervalYm` / `DataType::IntervalDs`** | Oracle `INTERVAL YEAR TO MONTH` / `INTERVAL DAY TO SECOND` | `Value::IntervalYm(i32)` (total months), `Value::IntervalDs(i64)` (total micros) | Sign-flipped BE `i32` / `i64`. | Unifies `NUMTOYMINTERVAL`, `NUMTODSINTERVAL`, `DATE`/`TIMESTAMP +/- INTERVAL`, and partition interval literals cleanly. |
| **`DataType::UInt64`** | MySQL `INT UNSIGNED`, `BIGINT UNSIGNED` | `Value::UInt64(u64)` | Raw BE `u64` (8 bytes). | Needed because `BIGINT UNSIGNED` exceeds `i64::MAX`; add `Numeric::Uint(u64)` arm in `Value::cmp_sql` / `numeric_binary` promoting to `Decimal` when mixed with signed/decimal. |
| **`DataType::Enum(Vec<String>)` / `DataType::Set(Vec<String>)`** | MySQL `ENUM(...)` / `SET(...)` | `Value::Int64(ordinal)` or `Value::Varchar` + bitmask `u64` for `SET` | Sort by 1-based ordinal (MySQL `ENUM` semantics!). | Persist allowed member list in `catalog_codec` column metadata; validate on `coerce_value`; render `ENUM(...)` in `SHOW CREATE TABLE`. |
| **Oracle `ROWID` pseudo-column** | Legacy Oracle / Hibernate | Derived from `(partition_id, pk_bytes)` encoded as base64/hex string | N/A (virtual column). | Expose as a hidden `ScopeColumn` (like `ROWNUM`) on base-table scans; `WHERE ROWID = :1` can even lower to a direct PK point lookup! |

---

## 1.2 Missing Functions & Everyday Idioms (Oracle & MySQL)

### A. Shared Core Functions (Bind once, share across dialects)
Add as `ScalarFunc` variants in `trixdb-sql/src/expr/` (keeping `eval` completely dialect-free):

* **Strings:**
  * `TRIM` / `LTRIM` / `RTRIM` (handle SQL `TRIM(BOTH/LEADING/TRAILING x FROM y)` AST node `Expr::Trim` + 2-arg Oracle/MySQL `LTRIM(s, chars)`).
  * `REPLACE(s, from, to)`, `LPAD(s, len, pad)`, `RPAD(s, len, pad)`, `LEFT(s, n)`, `RIGHT(s, n)`, `INITCAP(s)`, `CHR(n)` / `CHAR(n)`, `ASCII(s)`, `REVERSE(s)`.
  * `INSTR(haystack, needle [, pos [, occ]])` (Oracle 4-arg form + MySQL 2-arg form) and `POSITION(sub IN s)`.
  * `REGEXP_LIKE`, `REGEXP_REPLACE`, `REGEXP_SUBSTR`, `REGEXP_INSTR` — back with the pure-Rust `regex` crate (cache compiled `Regex` for literal patterns in `BoundExpr` at bind time so per-row eval never recompiles!).
* **Math:**
  * `ROUND(x [, d])`, `FLOOR(x)`, `CEIL(x)` / `CEILING(x)`, `ABS(x)`, `MOD(a, b)`, `POWER(a, b)` / `POW(a, b)`, `SQRT(x)`, `SIGN(x)`.
  * `GREATEST(a, b, ...)` and `LEAST(a, b, ...)` — note dialect NULL rule (Oracle & MySQL both return `NULL` if *any* arg is `NULL`; bind with a `NullMode` flag so future PG's ignore-NULL behavior fits cleanly).
* **Nulls & Conditionals:**
  * `NULLIF(a, b)` (desugars at bind time to `CASE WHEN a = b THEN NULL ELSE a END`, evaluating `a` once).
  * `NVL2(expr, if_not_null, if_null)` (Oracle — desugars to `CASE WHEN expr IS NOT NULL THEN if_not_null ELSE if_null END`).
  * `IFNULL(a, b)` (MySQL — binds to existing `ScalarFunc::Nvl`).
  * `IF(cond, then_expr, else_expr)` (MySQL — desugars to `CASE WHEN cond THEN then_expr ELSE else_expr END`).

### B. Aggregates & Window Functions
* **`COUNT(DISTINCT expr)` / `SUM(DISTINCT expr)` / `AVG(DISTINCT expr)`:**
  * `AggregateSpec` already has `distinct: bool`; wire per-group `HashSet<HashableValue>` (charged against `operator_budget_bytes`) inside `HashAggregateExec`.
* **String aggregation (`LISTAGG` in Oracle / `GROUP_CONCAT` in MySQL):**
  * Add `AggregateFunc::StringAgg { delimiter, order_by, distinct }`.
  * Handle Oracle's `LISTAGG(col, ',') WITHIN GROUP (ORDER BY ...)` and MySQL's `GROUP_CONCAT([DISTINCT] col [ORDER BY ...] [SEPARATOR ','])` in the binder, lowering both to the same accumulator.
* **Window Functions (`OVER (PARTITION BY ... ORDER BY ...)`):**
  * Add `LogicalPlan::Window` + `WindowExec` (runs after `Filter`/`Aggregate`, before final `Project`/`Sort`/`Limit`).
  * Partition input rows by `PARTITION BY` keys, sort each partition by `ORDER BY` keys (budgeted against `operator_budget_bytes`), and evaluate:
    * Ranking: `ROW_NUMBER()`, `RANK()`, `DENSE_RANK()`
    * Offset: `LAG(expr, offset, default)`, `LEAD(expr, offset, default)`, `FIRST_VALUE`, `LAST_VALUE`
    * Running aggregates: `SUM(...) OVER (...)`, `COUNT(...) OVER (...)`, `MIN`/`MAX`/`AVG` `OVER (...)`.

### C. Oracle-Specific Everyday Staples
* **Conversions & Dates:**
  * `TO_NUMBER(s [, fmt])`, `TO_TIMESTAMP(s, fmt)` (reuse `datetime.rs` format-model parser).
  * `ADD_MONTHS(d, n)` (Oracle end-of-month clamping rules!), `MONTHS_BETWEEN(d1, d2)`, `LAST_DAY(d)`, `NEXT_DAY(d, weekday)`, `EXTRACT(field FROM d)`.
  * **Date + Number arithmetic:** In `Dialect::Oracle`, `DATE + N` / `DATE - N` adds/subtracts `N * 86_400_000_000` microseconds, and `DATE - DATE` yields fractional days (`Decimal`/`Float64`). Bind this into explicit `BoundExpr::DateAddDays` / `DateDiffDays` so the executor stays dialect-free.
* **Identifiers, Binary & Session:**
  * `SYS_GUID()` (returns 16-byte `Value::Bytes` using `rand` / UUIDv4 bytes), `RAWTOHEX(b)`, `HEXTORAW(s)`.
  * `USER`, `UID`, `SYS_CONTEXT('USERENV', ...)` (resolved against pinned `SessionContext` principal/schema).
* **Oracle JSON Functions (12c–23ai):**
  * `JSON_VALUE(doc, path [RETURNING type])`, `JSON_QUERY(doc, path)`, `JSON_EXISTS(doc, path)`, `JSON_OBJECT(...)`, `JSON_ARRAY(...)`.
  * Later: `JSON_TABLE` as a table-valued `Executor` (similar to `VirtualScanExec`).
* **Oracle Upsert (`MERGE INTO`):**
  * Lower `MERGE INTO target USING source ON (...) WHEN MATCHED THEN UPDATE/DELETE WHEN NOT MATCHED THEN INSERT` into a dedicated `MergeExec` in `dml.rs` reusing `InsertExec`/`UpdateExec`/`DeleteExec` row+index maintenance helpers.

### D. MySQL-Specific Everyday Staples
* **Date & Time:**
  * `DATE_ADD(d, INTERVAL n unit)` / `DATE_SUB(d, INTERVAL n unit)`, `DATEDIFF(d1, d2)` (whole days), `TIMESTAMPDIFF(unit, d1, d2)`.
  * `DATE_FORMAT(d, fmt)` / `STR_TO_DATE(s, fmt)` (MySQL `%Y-%m-%d %H:%i:%s` format tokens, separate parser in `datetime.rs`).
  * `UNIX_TIMESTAMP([d])`, `FROM_UNIXTIME(secs)`, `CURDATE()`, `CURTIME()`, `UTC_TIMESTAMP()`.
* **UUID & Identity:**
  * `UUID()` (returns 36-char hyphenated string), `UUID_TO_BIN(s [, swap_flag])`, `BIN_TO_UUID(b [, swap_flag])`.
  * `LAST_INSERT_ID()` (read from per-session `last_insert_id: Option<i64>` updated by `AUTO_INCREMENT` inserts).
* **MySQL JSON:**
  * `->` (desugars to `JSON_EXTRACT(doc, path)`) and `->>` (desugars to `JSON_UNQUOTE(JSON_EXTRACT(doc, path))`).
  * `JSON_EXTRACT`, `JSON_UNQUOTE`, `JSON_OBJECT`, `JSON_ARRAY`, `JSON_SET`, `JSON_REMOVE`, `JSON_CONTAINS`, `JSON_LENGTH`, `JSON_TYPE`.
* **MySQL Upsert:**
  * `INSERT ... ON DUPLICATE KEY UPDATE ...` and `REPLACE INTO ...`: hook into the **same** unique-conflict resolution path in `dml.rs` that will later power PostgreSQL `ON CONFLICT`!

## 1.3 Recommended Urgent Implementation Order (Oracle & MySQL)

1. **Wave 1 (Fast, zero storage-format risk):** MySQL/Oracle type aliases (`TINYINT`, `MEDIUMINT`, `*TEXT`, `*BLOB`, `NCHAR`, `NCLOB`) + shared string/math/null scalar functions (`TRIM`, `REPLACE`, `INSTR`, `ROUND`, `FLOOR`, `CEIL`, `ABS`, `MOD`, `NULLIF`, `NVL2`, `IFNULL`, `IF`, `GREATEST`, `LEAST`, `REGEXP_*`) + Oracle date arithmetic (`DATE + N`, `ADD_MONTHS`, `EXTRACT`, `TO_NUMBER`, `TO_TIMESTAMP`).
2. **Wave 2 (Query power):** `COUNT(DISTINCT)`, `LISTAGG` / `GROUP_CONCAT`, and `WindowExec` (`ROW_NUMBER`, `RANK`, `DENSE_RANK`, `LAG`, `LEAD`, `SUM`/`COUNT` `OVER`).
3. **Wave 3 (New canonical types):** `DataType::Json` + JSON path functions (`->`/`->>`/`JSON_EXTRACT`/`JSON_VALUE`/`JSON_QUERY`/`JSON_EXISTS`), `DataType::Uuid` + `SYS_GUID()`/`UUID()`, `DataType::TimestampTz`, `DataType::Time`, `DataType::IntervalYm`/`IntervalDs`, `DataType::UInt64`, `DataType::Enum`.
4. **Wave 4 (Upserts):** Unified conflict-handling DML path for Oracle `MERGE INTO` and MySQL `ON DUPLICATE KEY UPDATE` / `REPLACE INTO`.

---

# Part 2 — Later: PostgreSQL Support (Types, Functions & Architecture)

PostgreSQL should be implemented **only after** Oracle & MySQL core semantics are solid and the modular `LogicalPlan` IR (Goal 1) is in place. Adding `Dialect::Postgres` cleanly reuses the same sync engine, storage, and `sysrel` framework—with four major Postgres-specific pillars to plan for.

## 2.1 PostgreSQL Data Types

| PG Type | Maps To / Strategy | Notes |
| :--- | :--- | :--- |
| `UUID` | `DataType::Uuid` *(built in Part 1!)* | 16 bytes; PG wire OID `2950`. |
| `JSON`, `JSONB` | `DataType::Json` *(built in Part 1!)* | `JSONB` stores normalized key-sorted/deduped JSON; PG wire OIDs `114` / `3802`. |
| `TIMESTAMPTZ`, `TIME`, `INTERVAL` | `TimestampTz`, `Time`, `Interval*` *(built in Part 1!)* | PG wire OIDs `1184`, `1083`, `1186`. |
| `BYTEA`, `TEXT`, `BOOL`, `INT2/4/8`, `FLOAT4/8`, `NUMERIC` | Existing canonical types | `BYTEA` already mapped in `values.rs`. |
| `SERIAL`, `BIGSERIAL`, `SMALLSERIAL` | `Int64` + auto-created owned sequence + `DEFAULT nextval(...)` | Pure DDL sugar in `ddl.rs` (matches real Postgres behavior). |
| **`T[]` (1D Arrays, e.g., `INT[]`, `TEXT[]`, `UUID[]`)** | **New `DataType::Array(Box<DataType>)` + `Value::Array(Vec<Value>)`** | Essential for real PG apps/drivers. Encode element-by-element in `key_codec` with length/terminator framing. |
| `INET` / `CIDR`, `MONEY` | Optional later (`Varchar` or dedicated 16+1 byte `Inet`) | Only add if target apps need them. |
| **Explicitly out of scope (v1):** | PostGIS, `ltree`, `hstore`, `tsvector`, arbitrary `CREATE DOMAIN` / user C extensions | Reject explicitly with `DbError::Unsupported`. |

## 2.2 PostgreSQL Functions & Operators

* **Core functions:** `gen_random_uuid()`, `DATE_TRUNC(field, ts)`, `AGE(ts1, ts2)`, `STRING_AGG(expr, delim [ORDER BY ...])`, `ARRAY_AGG(expr [ORDER BY ...])`, `UNNEST(arr)` (table-valued), `GENERATE_SERIES(start, stop [, step])` (table-valued), `STRPOS`, `SPLIT_PART`, `REGEXP_MATCH`, `REGEXP_REPLACE`, `TO_CHAR` / `TO_TIMESTAMP` (PG format rules).
* **`JSONB` operators & functions:** `->`, `->>`, `#>`, `#>>`, `@>` (containment), `<@`, `?` (key exists), `?|`, `?&`, `||` (merge), `-` (delete key), `jsonb_build_object`, `jsonb_build_array`, `jsonb_set`, `jsonb_agg`, `jsonb_array_elements`.
* **`GREATEST` / `LEAST`:** In `Dialect::Postgres`, ignore `NULL` arguments unless *all* arguments are `NULL` (handled via the `NullMode` flag bound in Part 1).

## 2.3 The 4 Core PostgreSQL Architectural & Syntax Pillars

These four items—more than any individual type—determine whether real Postgres drivers (`pgjdbc`, `psycopg`, `tokio-postgres`, `pgx`, `sqlx`, Hibernate) actually work:

### Pillar 1 — 1D Arrays & `= ANY($1)` / `= ALL($1)`
* **Why critical:** Modern Postgres drivers and ORMs rarely generate `IN ($1, $2, ..., $100)`; they bind a single array parameter and emit `WHERE id = ANY($1)`.
* **Implementation plan:**
  * Parse PG array literals (`ARRAY[1, 2, 3]` and typed string literals `'{1,2,3}'::int[]`).
  * In the optimizer (`planner/optimize.rs`), recognize `col = ANY(array_literal_or_bind)` and lower it to a **multi-probe index/PK lookup** (same access path as `IN (...)`!) so `WHERE id = ANY($1)` uses indexes instead of full-table scans.
  * Support `UNNEST(arr)` and `GENERATE_SERIES(...)` as table-valued `TableFactor::Function` operators producing rows via a streaming `Executor`.

### Pillar 2 — Upsert (`INSERT ... ON CONFLICT`) & `RETURNING *`
* **Why critical:** Nearly every modern Postgres OLTP app uses `INSERT ... ON CONFLICT (pk_or_unique) DO UPDATE SET ... EXCLUDED.col` and `INSERT/UPDATE/DELETE ... RETURNING *`.
* **Implementation plan:**
  * Reuse the unified unique-conflict hook built in Part 1 Wave 4 (`dml.rs`): when an `INSERT` hits a PK/unique guard conflict matching the `ON CONFLICT` target, either skip (`DO NOTHING`) or bind `EXCLUDED.*` against the attempted row and execute the `DO UPDATE` assignments in-place.
  * Extend `dml.rs` `RETURNING` support to handle `*`, qualified `table.*`, and arbitrary expressions (returning rows through the standard `Outcome::Rows` cursor).

### Pillar 3 — PostgreSQL Syntax Sugar & Transaction Semantics
* **`::type` casts:** `sqlparser`'s `PostgreSqlDialect` already parses `expr::type` as `Expr::Cast`—automatically works through existing `BoundExpr::Cast`!
* **`ILIKE` & regex operators (`~`, `~*`, `!~`, `!~*`):** `BoundExpr::Like` already has `case_insensitive: bool`; add regex binary operator binding using the `regex` crate.
* **`DISTINCT ON (expr, ...)`:** Add `DistinctOnExec` (sort/group by the `ON` keys + `ORDER BY` keys, emit first row per `ON`-key group).
* **Identifiers, binds & NULLs:**
  * `Dialect::Postgres`: unquoted identifiers fold to **lowercase** (`ident::fold_unquoted`), `empty_string_as_null = false`, `autocommit = true`, `$1`/`$2` positional binds, `ASC` defaults to `NULLS LAST` / `DESC` defaults to `NULLS FIRST`, `||` propagates `NULL`.
* **Postgres Aborted-Transaction State (`25P02`):**
  * Unlike Oracle (which rolls back only the failed statement), in PostgreSQL **any error inside an explicit `BEGIN ... COMMIT` block puts the transaction into an aborted state** where all subsequent statements fail with `SQLSTATE 25P02` until `ROLLBACK` or `ROLLBACK TO SAVEPOINT`.
  * Model this as a `TxnErrorPolicy::{StatementRollback, TransactionAbort}` field on `DialectSemantics`—clean, ~20 lines in `session/txn.rs`, zero impact on Oracle/MySQL.

### Pillar 4 — `pg_catalog`, Stable Type OIDs & Wire Protocol (`pgwire`)
* **Why critical:** `pgjdbc`, `psycopg`, `tokio-postgres`, DataGrip, and Hibernate run heavy introspection queries against `pg_catalog` and decode binary/text wire frames strictly by PostgreSQL **type OIDs**.
* **Implementation plan:**
  1. **Virtual `sysrel/postgres.rs`:** Implement lazy snapshot-backed virtual relations over TrixDB's existing `CatalogState` for:
     * `pg_catalog.pg_namespace`, `pg_class`, `pg_attribute`, `pg_type`, `pg_index`, `pg_constraint`, `pg_attrdef`, `pg_description`, `pg_proc`, `pg_roles`, `pg_settings`, `pg_database`, plus `information_schema.*`.
     * Assign deterministic OIDs (standard built-in Postgres type OIDs `16`/`20`/`23`/`25`/`114`/`701`/`1043`/`1082`/`1114`/`1184`/`1700`/`2950`/`3802`/etc. + deterministic user-object OIDs offset above `16384` from TrixDB's persisted `table_id`/`view_id`/`seq_id`).
  2. **Wire adapter crate (`crates/trixdb-server-pg`):**
     * Use the **`pgwire`** Rust crate (handles PostgreSQL v3 startup, MD5/SCRAM-SHA-256 auth, simple & extended query protocols, `Parse`/`Bind`/`Describe`/`Execute`/`Sync`, COPY, and cancellation).
     * Bridge `pgwire`'s async handlers to TrixDB's **synchronous** `Engine`/`Session` via `spawn_blocking`, mirroring `trixdb-server-tns`.
     * Feature-flag behind `pg = ["dep:trixdb-server-pg"]` in the `trixdb` facade (`db.serve_pg("127.0.0.1:5432")`).
