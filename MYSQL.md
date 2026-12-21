# MySQL 8.4 as a primary application dialect

[Roadmap](ROADMAP.md#compatibility) Â· [Engine contract](ARCHITECTURE.md) Â· [Evidence rules](QUALIFICATION.md#inventory-and-evidence)

A MySQL application must be able to provision an empty database, run migrations, use a connection pool, write and query under load, inspect objects, recover after failures and upgrade without an Oracle dependency. Exercise embedded MySQL sessions and real MySQL protocol clients. Oracle compatibility cannot substitute for any part of this path.

## Reference and coverage

Pin an exact MySQL 8.4 build, image digest, client versions, InnoDB settings, platform, case policy, charset, collation, time zone data, isolation and SQL modes. Start with the unmodified reference defaults and then vary one setting at a time. Use the [8.4 manual](https://dev.mysql.com/doc/refman/8.4/en/) to enumerate syntax and features. Capture results from the real server. MariaDB-derived observations in old ledgers remain historical inputs only.

At `ca4e989` the [MySQL corpus](crates/trixdb-difftest/corpus/mysql) has 221 case markers across just seven groups. `select` (46), `functions` (43), `dml` (36), `ddl` (29), `datetime` (27), `meta` (22) and `types` (18) seed the inventory. They give no denominator for SQL modes, stored programs, locking, driver behavior or migrations.

The following family states are conservative source observations. **Partial** means a relevant path exists with open obligations. **Missing** identifies a specific absent path. **Unassessed** requires source tracing. Split each family into individual [inventory entries](QUALIFICATION.md#inventory-and-evidence) before granting stronger status. The probes below are mandatory examples, never an exhaustive feature list.

## Language and session state

| ID | State | Build and verify |
|---|---|---|
| MY01 | Partial | Lex backticks, doubled delimiters, introducers, escaped NUL, hex and bit literals, executable version comments, hints, qualified reserved words and `?` markers. Ignore markers inside strings and comments. Test byte offsets and error positions with multibyte input and multiple statements |
| MY02 | Partial | Implement each [SQL mode](https://dev.mysql.com/doc/refman/8.4/en/sql-mode.html) at its consumer. Cover ANSI_QUOTES, NO_BACKSLASH_ESCAPES, PIPES_AS_CONCAT, HIGH_NOT_PRECEDENCE, IGNORE_SPACE, ONLY_FULL_GROUP_BY, strict modes, date modes, unsigned subtraction and AUTO_INCREMENT zero handling. Test composites, invalid names, DEFAULT, stored definitions and prepared reuse |
| MY03 | Partial | Implement typed system and user variables, scope, privilege, defaults, case rules, multi-assignment order, session reset and global inheritance. Test `@@session`, `@@global`, `@x`, reads of unset values, read-only and unknown names, warning state and failed assignment |
| MY04 | Partial | Implement handshake charset, SET NAMES with COLLATE, SET CHARACTER SET, connection/result encodings, invalid byte handling and metadata IDs. Probe utf8mb4, latin1, binary, aliases, NULL result charset and incompatible pairs through text and binary clients |
| MY05 | Partial | Track USE, authenticated and effective user, connection ID, current database, time zone, statement clocks, ROW_COUNT, FOUND_ROWS, LAST_INSERT_ID, warnings and diagnostics. Verify state across failure, rollback, stored calls, reconnect and pool reset |
| MY06 | Partial | Return exact errno, SQLSTATE, diagnostic level, message fields, statement index and phase. Exercise syntax, ambiguity, unknown column, duplicate key, missing schema, FK, conversion, access denial, deadlock, timeout, disconnect and SHOW WARNINGS/ERRORS with LIMIT |

### Replace inert settings first

[mysql_stmt.rs](crates/trixdb-sql/src/session/mysql_stmt.rs) currently handles SET NAMES by writing utf8mb4 to three variables. Other assignments can enter a generic map in [config.rs](crates/trixdb-engine/src/config.rs). [variables.rs](crates/trixdb-sql/src/dialect/mysql/variables.rs) can read the assigned value back. That round trip cannot prove a behavioral change.

```rust
// The dialect validates spelling, scope and conversion. The engine applies effects.
enum SettingChange {
    Lexical(LexicalPolicy),
    Evaluation(EvaluationPolicy),
    Encoding { input: CharsetId, connection: CollationId, output: OutputEncoding },
    NextTransaction(TxnOptions),
    Autocommit(bool),
}
```

Give each accepted setting a typed owner, scope, default, validator, observable consumer and invalidation rule. Resolve changes under the old parsing context. Apply transition effects in reference order, including commit failure and partial assignment behavior. Derive reported values from effective state. Refuse unsupported settings before recording fictitious success. Separate session state from creation-time and prepare-time captures.

```sql
CREATE TABLE mode_probe (x INT);
INSERT INTO mode_probe VALUES (7);
SET SESSION sql_mode = '';
SELECT "x", 'a\nb' FROM mode_probe;
SET SESSION sql_mode = 'ANSI_QUOTES,NO_BACKSLASH_ESCAPES';
SELECT "x", 'a\nb' FROM mode_probe;
```

Capture bytes, type, label, warnings and value each time. Run a handle prepared before the change, a fresh prepare, text execution and a reset connection. Repeat with an invalid setting and compare the next statement. Apply the same pattern to every advertised behavior-changing variable.

## Domains, expressions and builtins

| ID | State | Build and verify |
|---|---|---|
| MY07 | Partial | Integer widths, BOOLEAN aliases, BIT, signed/unsigned extrema, DECIMAL precision/scale, FLOAT/DOUBLE, exponent literals, overflow, division, DIV, MOD, shifts, bitwise operations and implicit string conversion. Compare result types and warnings for SELECT, assignment, IGNORE and strict multi-row writes |
| MY08 | Partial | CHAR/VARCHAR, BINARY/VARBINARY, TEXT/BLOB families, ENUM and SET ordinal/name semantics. Probe byte and character limits, padding, embedded zeros, trailing spaces, invalid members, truncation and length descriptors on reopen |
| MY09 | Partial | Resolve connection, database, table, column, literal and explicit collations by coercibility. Implement versioned weights for utf8mb4_0900_ai_ci, utf8mb4_0900_as_cs, utf8mb4_0900_bin, general_ci, unicode_ci, utf8mb4_bin and binary. Inventory the remaining vendor sets, aliases and mixes. Check illegal combinations and LIKE separately |
| MY10 | Partial | DATE, YEAR, DATETIME, TIMESTAMP and signed TIME including fractional precision 0â€“6, rounding, zero/partial/invalid dates, leap boundaries, extended hours, DST gaps and folds. Compare text and binary binds, default/update clocks, interval units, WEEK modes, formatting and zone changes |
| MY11 | Partial | Three-valued logic, truth conversion, `<=>`, IS predicates, tuples, IN with NULL, BETWEEN, comparison coercions, CASE, IF, IFNULL, NULLIF, COALESCE, CAST and CONVERT. Probe branch laziness, hybrid types and collation propagation |
| MY12 | Partial | Enumerate each scalar function and overload including numeric, string, regex, encoding, hash, UUID, random, session and temporal families. Probe arity, NULL, invalid patterns, flags, multibyte offsets, determinism, limits and prepared metadata. Use properties for nondeterministic output |
| MY13 | Unassessed | Native JSON validation, normalization, duplicate keys, ordering, paths, missing versus JSON null versus SQL NULL, extraction and unquoting, constructors, search, mutation, merge, aggregation, JSON_TABLE, conversion errors, generated columns and indexes. Verify binary and string inputs separately |
| MY14 | Unassessed | Inventory spatial domains, SRIDs, constructors, binary geometry, predicates, spatial indexes, full-text indexes, MATCH modes and relevance ordering. Compare invalid inputs and access-path equivalence. Require explicit decisions on every unsupported operation |

### One collation implementation

[domain.rs](crates/trixdb-core/src/domain.rs) has binary and limited utf8mb4 comparison paths. Lowercasing and trimming cannot establish the advertised 0900 behavior. Bind a persisted collation ID, weight-data revision, padding rule and conversion policy. Use deterministic pure Rust tables with reviewed provenance. Separate original bytes from equality weights, ordering weights and physical duplicate suffixes. Define a bounded streaming comparator and a canonical key writer from the same weight iterator. Never truncate a key into false uniqueness. Retain a full residual where a range is lossy.

Generate pairs and triples from `a/A/Ã¡`, composed and decomposed accents, `aÃ§Ã£o`, `ÃŸ/ss`, dotted I, spaces, NUL, emoji and malformed bytes. For each collation compare equality, order, LIKE, LENGTH, CHAR_LENGTH, HASH join, DISTINCT, GROUP BY, ORDER BY, prefix indexes, UNIQUE, FK and range scans. Check transitivity and agreement with a forced scan. Rebuild under changed weights in private storage and report collisions before publication. Repeat via Oracle reads without changing the stored key domain.

## Catalog and query behavior

| ID | State | Build and verify |
|---|---|---|
| MY15 | Partial | Separate database identity from accounts. CREATE/ALTER/DROP DATABASE with charset defaults, USE, IF clauses, case policy, dependencies, active schema, permission failures and nonempty drop. Test two sessions, orphan prevention, recreate and reopen |
| MY16 | Partial | CREATE TABLE variants, LIKE, CTAS, temporary shadowing, inline/table constraints, comments, engine and row options. Compare copied indexes, defaults, generated expressions, identity counters, FK policy and temporary cleanup. Never claim an unavailable storage engine |
| MY17 | Partial | ALTER ADD/DROP/CHANGE/MODIFY/RENAME, FIRST/AFTER, multi-action alter, nullability, default expressions, generated virtual/stored columns, ON UPDATE, CHECK enforcement and backfill. Test bad historical rows, dependencies, lock options, cancellation and atomic failure |
| MY18 | Partial | Primary, unique, secondary, prefix, descending, expression and invisible indexes, index visibility, multi-RENAME TABLE, TRUNCATE, partition keys, RANGE/LIST/HASH/KEY, subpartitions, exchange, reorganize and prune. Race DDL against readers and check constraints after rebuild |
| MY19 | Partial | Views, ALGORITHM, DEFINER, SQL SECURITY, CHECK OPTION, updateability and invalidation. Test nested views, dropped owners, changed privileges, changed base shape and cross-database references |
| MY20 | Partial | SELECT scopes, aliases, ordinals, wildcards, derived tables, LATERAL, JOIN USING/NATURAL, STRAIGHT_JOIN, correlated scalar/EXISTS/quantified subqueries, row constructors, CTE recursion, UNION/INTERSECT/EXCEPT, parenthesized ordering and LIMIT with binds. Check duplicate labels and cardinality errors |
| MY21 | Partial | GROUP BY functional dependence, HAVING, ROLLUP, GROUPING, ordered GROUP_CONCAT with truncation, DISTINCT aggregates, windows, named frames, peers and empty frames. Vary ONLY_FULL_GROUP_BY and force sort/hash/spill alternatives |
| MY22 | Partial | SHOW CREATE, FULL TABLES/COLUMNS, INDEX, TABLE STATUS, VARIABLES, STATUS, GRANTS, WARNINGS, DESCRIBE and EXPLAIN. Inventory INFORMATION_SCHEMA, visible performance_schema and sys queries. Derive metadata from real state. Compare field order, labels, flags, filters and visibility under grants and revokes |

Use [session commands](crates/trixdb-sql/src/dialect/mysql/session.rs) and [dictionary](crates/trixdb-sql/src/dialect/mysql/dictionary.rs) as entry points. Replace the empty-only database drop path with dependency resolution and one validated catalog transition. Persist schema defaults independently of authentication. Run a schema dumper against original and migrated tables, apply its output to a fresh database, then compare catalog, default behavior and constraints. No fabricated SHOW rows to satisfy a specific tool.

Partition placement follows MySQL. A HASH scheme takes the non-negative MOD of the integer expression (NULL as LLONG_MIN) or its LINEAR mask. A KEY scheme over integer columns hashes each column's stored bytes, as wide as its domain, with MySQL's numeric-field hash. 1,560 placements captured from MySQL 8.4.13 are a regression in [partition.rs](crates/trixdb-core/src/partition.rs). KEY over other column types keeps TrixDB's stable hash; MySQL's comes from collation internals applications do not observe.

## Writes, authorization and isolation

| ID | State | Build and verify |
|---|---|---|
| MY23 | Partial | INSERT VALUES/SET/SELECT, DEFAULT, aliases, IGNORE, REPLACE and ON DUPLICATE KEY UPDATE. Test multiple unique conflicts, repeated keys within a batch, generated IDs, trigger sequence, warning order, affected counts and CLIENT_FOUND_ROWS |
| MY24 | Partial | Single and multi-table UPDATE/DELETE, join duplicates, assignment order, self-reference, ORDER BY/LIMIT, cascades and restrict actions. Check first error, intermediate visibility, matched versus changed rows and rollback after a late failure |
| MY25 | Partial | AUTO_INCREMENT explicit/implicit allocation, NULL/zero, offset and increment, multi-row gaps, failed and rolled-back writes, ALTER, TRUNCATE, concurrent sessions, reconnect and LAST_INSERT_ID(expr). Compare returned ID and next allocated value |
| MY26 | Partial | Autocommit transitions, START TRANSACTION options, consistent snapshot, read only, savepoints, chained completion, DDL implicit commits, temporary exceptions, LOCK TABLES and prepared statements across commits. Inventory XA client commands and classify distributed dependencies explicitly |
| MY27 | Partial | Implement observable [isolation-level behavior](https://dev.mysql.com/doc/refman/8.4/en/innodb-transaction-isolation-levels.html) for all four levels. Separate ordinary reads from locking/current reads and DML. Model record, gap, range, metadata and FK waits, deadlocks, NOWAIT, SKIP LOCKED, timeout and victim rollback |
| MY28 | Partial | User and host matching, login plugins, password/account changes, roles, default roles, grant options, object/column/routine privileges, effective definer, revoked access and connection reset. Compare SHOW GRANTS and actual allowed operations before and after reconnect |

### Concurrent read-modify-write

At the default REPEATABLE READ level, ordinary SELECT uses a snapshot. Two
transactions can read the same value and later overwrite each other's changes
when they send a value computed in the application. For a counter, issue
`UPDATE counters SET n = n + 1 WHERE id = ?` in one statement. For a decision
that needs the current value, start a transaction, read the row with
`SELECT n FROM counters WHERE id = ? FOR UPDATE`, perform the write and commit.
Keep the lock and write on the same connection. Handle lock timeouts and
deadlocks by rolling back and retrying the complete transaction as appropriate.
A plain SELECT does not acquire that lock.

READ UNCOMMITTED is accepted and reported but runs with READ COMMITTED guarantees, a conforming substitute: no dirty reads. MySQL SERIALIZABLE turns ordinary reads into shared locking reads in explicit transactions and when autocommit is disabled. A standalone autocommit SELECT remains a consistent read. Oracle SERIALIZABLE retains its transaction snapshot semantics.

At REPEATABLE READ, locking reads and UPDATE/DELETE protect the driving key range against inserts and index-key moves. Primary-key and single-column unique equality hits lock their records; a miss protects the surrounding gap. Gap locks coexist, and writers wait on conflicting records or gaps. The same writer locks apply to READ COMMITTED transactions. Lock bounds follow the chosen access path, so a full scan can lock broadly. These locks can be more conservative than InnoDB's, particularly for joins and residual predicates. Deadlocks and timeouts are observable and callers should retry the appropriate transaction. The reference histories in [locking_reference.py](review/mysql/locking_reference.py) exercise the official MySQL 8.4.13 image in an isolated disposable container.

Reporting REPEATABLE-READ over a snapshot implementation needs a behavioral proof. Use deterministic barriers. A reads a range, B inserts into it and commits, A repeats an ordinary read, a locking read and an UPDATE. Repeat with the locking read first and B attempting insertion while A holds it. Vary unique equality, missing key, nonunique range, full scan, NULL and index choice. Record blocking edges, rows, diagnostic, which scope rolled back and the next statement. Use the [storage history model](STORAGE.md#history-model) to check internal consistency as well as MySQL comparison.

### Transaction implementation order

1. Trace SET, transaction begin, statement admission, mutation and OK/EOF generation. Introduce one state transition for changing autocommit. Compare changing it with pending work, assigning the same value again, forcing commit failure and then reading status through the wire. Use two connections so visibility is independently observable.
2. Represent transaction defaults, next-transaction options, current isolation, read-view acquisition and lock intent separately. Route consistent and locking reads through explicit access modes in the physical plan. A committed-read shortcut must still see private writes.
3. Represent lock resources using stable object and index IDs plus encoded key bounds, including open endpoints and gaps. Validate interval conflicts against inserts, moves and deletes. Recheck predicates after a wait. Preserve lock ordering, victim selection evidence, deadlines and release scope. Compare against reference histories before specializing unique equality or skipping gaps.
4. Derive listener status, affected rows, generated IDs and warning counts from the same completed statement receipt. Check the legacy column EOF and final terminators in [mysqlwire](https://github.com/Levyks/mysqlwire). Deliver incomplete results as errors or connection closure.

## Stored programs and protocol

| ID | State | Build and verify |
|---|---|---|
| MY29 | Missing | Native stored-language path independent of PL/SQL. Implement procedure/function declarations, IN/OUT/INOUT, variables, labels, nested BEGIN, IF/CASE, loops, LEAVE/ITERATE, cursors, handlers, SQLSTATE, SIGNAL/RESIGNAL, GET DIAGNOSTICS, dynamic SQL and CALL result sets |
| MY30 | Unassessed | BEFORE/AFTER row triggers, OLD/NEW visibility and assignment, ordering, definer and captured modes. Probe REPLACE, upsert branches, cascades, recursive errors, cancellation and rollback. Inventory scheduled events, time zone, enablement, execution ownership and restart behavior |
| MY31 | Partial | Handshake, negotiated auth, SSL capability and transport restrictions, connection attributes, COM_INIT_DB, PING, QUIT, reset, change user, multi-statements and results. Compare capability masks, sequence numbers, error phase, disconnect and reuse |
| MY32 | Partial | COM_QUERY and COM_STMT prepare, execute, send-long-data, fetch, reset, close and reprepare. Test type reuse, NULL bitmaps, unsigned fields, temporal values, decimals, blobs, cursor flags, malformed counts, EOF and deprecated-EOF clients. Check status and warning count on every terminator |
| MY33 | Unassessed | Bulk LOAD DATA, LOCAL negotiation, escaping, encoding, rejected file access, streaming import/export and failure cleanup. Make filesystem access explicit and confined to authorized inputs. Exercise prepared and bulk paths on equivalent data |
| MY34 | Unassessed | Application qualification with MySQL CLI, Rust, Connector/J, PyMySQL, pools, JDBC metadata, DBeaver, DataGrip, schema migration tools and ORM-generated CRUD. Preserve actual SQL and metadata transcripts with secrets removed |

[script.rs](crates/trixdb-sql/src/dialect/mysql/script.rs) and [definitions.rs](crates/trixdb-sql/src/definitions.rs) are the starting points for removing Oracle parsing. Implement native statement boundaries, including compound bodies and labels. Keep client delimiter directives in script tooling. Lower control flow to scoped blocks and typed jumps with handler search, exit and resume targets. Reuse the engine invocation stack, rights, resource limits, diagnostic chain and statement undo. Persist creation modes. Reopen before CALL and execute functions inside each DML branch. Verify OUT values, multiple result sets and handler side effects after an error.

**Primary-dialect exit.** Provision with only MySQL credentials and syntax. Run a versioned migration, a transaction with a later conflict, a stored call, a paginated prepared query, schema introspection, pool reset, backup and reopen, then a second migration on existing data. Repeat on a real 8.4 instance. Compare rows, descriptors, diagnostics, state transitions, catalog and subsequent client behavior. Repeat with an Oracle reader active on TrixDB. Every inventory leaf and client must meet [qualification](QUALIFICATION.md). A clean corpus alone cannot close the dialect.


## Automatic time partitions

TrixDB extends MySQL's range-column syntax with an interval and optional
retention policy.

```sql
CREATE TABLE readings (
    id BIGINT NOT NULL,
    ts DATETIME NOT NULL,
    value DOUBLE,
    PRIMARY KEY (id, ts)
) PARTITION BY RANGE COLUMNS (ts)
  INTERVAL 1 MONTH RETENTION 6 MONTH;
```

Use one non-null DATE, DATETIME or TIMESTAMP column. Intervals and retention
accept positive integer counts in HOUR, DAY, MONTH or YEAR. DATE cannot use
an hourly interval. Omit RETENTION to keep partitions indefinitely. This is
a TrixDB extension, not MySQL 8.4 syntax.

Partitions are created on the first insert for a bucket, including gaps and
out-of-order data. Bounds are inclusive below and exclusive above. Hours and
days align to UTC epoch boundaries, and months and years to January 1970.
TIMESTAMP follows the session's existing conversion rules to UTC; DATETIME
is not timezone-converted. The partition clock uses UTC microseconds.

The retention janitor removes whole buckets whose upper bound is at or
before the current UTC time minus the retention interval. It does not
delete individual rows from a partially expired bucket. An insert into a
retired bucket can recreate it until the next retention pass. Every declared
primary or unique key must include the partition column, including for
automatic intervals. The global guards remain in place for
concurrent claims and retirement. Retired keys can be reused, including
before the background guard sweep.

`SHOW CREATE TABLE` preserves the interval policy, and
`INFORMATION_SCHEMA.PARTITIONS` lists the buckets that currently exist.
No future buckets are pre-created. A predicate on the time column can prune
the ordered partition directory; predicates without a usable time bound
may visit every partition. Creating or retiring a bucket publishes updated
catalog metadata, so workloads with very frequent bucket creation still
pay a cost proportional to directory size.


### UUIDv7 time partitions

A native `UUID` column can be the interval key. Only RFC 9562 version 7,
RFC-variant values are accepted for this key. The UUID's first 48 bits are
Unix milliseconds in network byte order. Ordinary binary and text columns
are not interpreted as UUIDs.

```sql
CREATE TABLE events (id UUID PRIMARY KEY, payload VARCHAR(100))
PARTITION BY RANGE COLUMNS (id) INTERVAL 1 DAY RETENTION 30 DAY;

SELECT * FROM events
WHERE id >= UUID_V7_MIN(TIMESTAMP '2025-03-01 00:00:00')
  AND id <  UUID_V7_MIN(TIMESTAMP '2025-03-02 00:00:00');
```

`UUID_V7_MIN(ts)` and `UUID_V7_MAX(ts)` produce the smallest and largest
valid UUIDv7 in the containing UTC millisecond. Sub-millisecond fractions
are floored for both functions. NULL produces NULL. Timestamps before the
Unix epoch or beyond the 48-bit millisecond range are rejected. Use MIN
for half-open time ranges. MAX is inclusive when used with `<=`.

The same functions work with Oracle sessions, whose interval syntax uses
`PARTITION BY RANGE (id) INTERVAL (NUMTODSINTERVAL(1, 'DAY'))` and optional
`RETENTION (NUMTODSINTERVAL(30, 'DAY'))`. These functions and UUID
partitioning are TrixDB extensions. Explicit initial partitions for UUID
intervals are unsupported. Bounds on the UUID column can prune partitions,
including prepared parameters. Predicates that do not supply a usable bound
may scan all partitions.
