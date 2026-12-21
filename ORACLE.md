# Oracle application compatibility

[Roadmap](ROADMAP.md#compatibility) · [Engine contract](ARCHITECTURE.md) · [Evidence rules](QUALIFICATION.md#inventory-and-evidence)

Qualify Oracle 11g and Oracle 23 Free independently. Pin exact server banners, version and patch, edition, compatibility setting, container or service, character sets, time-zone files, NLS settings, privileges, driver builds and image digests. Record feature availability for each version. An expected rejection on one version may be required success on the other.

## Reference and coverage

Start with the [11g Release 2 SQL reference](https://docs.oracle.com/cd/E11882_01/server.112/e41084/toc.htm), [SQL reference](https://docs.oracle.com/en/database/oracle/oracle-database/23/sqlrf/) and [PL/SQL reference](https://docs.oracle.com/en/database/oracle/oracle-database/23/lnpls/). Capture edition-specific manuals alongside the test manifest. Online documentation can redirect to a newer release. The [23 ledger](crates/trixdb-difftest/expected-failures.oracle-23.txt) identifies a 26ai Free build. Preserve that attribution. Distinguish it from the exact target when collecting new evidence. Maintain the [11g ledger](crates/trixdb-difftest/expected-failures.oracle-11.txt) independently. Validate both against live servers.

At `ca4e989` the top-level [corpus](crates/trixdb-difftest/corpus) contains 749 case markers. Counted inputs include ported cases with historical provenance. Classify by observed behavior on the target. The [case index](crates/trixdb-difftest/CASES.md) identifies a comparison subset. Neither count describes coverage of the vendor language.

States below describe source availability only. **Partial** means related paths exist and obligations remain. **Unassessed** keeps uncovered surfaces visible. Track evidence for each leaf and version under the [inventory rules](QUALIFICATION.md#inventory-and-evidence). The required probes are starting points.

## Parsing, names and session policy

| ID | State | Build and verify |
|---|---|---|
| OR01 | Partial | Distinguish quoted and folded identifiers, schema qualification, alternative quoting, national literals, comments and hints, statement versus block terminators and client script separators. Check reserved words, byte length, multibyte diagnostics and original spelling across versions |
| OR02 | Partial | Bind positional and named markers, repeated names in SQL and blocks, quoted names, positional return binds, IN/OUT/IN OUT, typed NULL, arrays and mixed types. Compare parse, describe, bind, execute and fetch phases. Reject missing, extra and incompatible binds before effects |
| OR03 | Partial | Set CURRENT_SCHEMA, NLS date/timestamp/number formats, language, territory, length semantics, sort, comparison, calendar and time zone. Capture statement time, SYSDATE, SYSTIMESTAMP, CURRENT_DATE, SESSIONTIMEZONE, DBTIMEZONE, SYS_CONTEXT and USER independently |
| OR04 | Partial | Resolve private/public synonyms, current schema, owner, nested references, roles, direct grants, definer/invoker rights, CREATE SESSION and EXECUTE. Test ORA-01045, grant/revoke, disabled roles, dropped identities, same-name recreation and pooled reset |
| OR05 | Partial | Map neutral faults to Oracle diagnostics with code, source span, object spelling, nested causes, line and failure phase. Probe invalid identifier, duplicate column, uniqueness, missing privilege, too many rows, invalid number/date, conversion, cursor and compilation errors |

Bind heading logic to the original parse and semantic projection. Use [headings.rs](crates/trixdb-dialect-oracle/src/headings.rs) and [binds.rs](crates/trixdb-dialect-oracle/src/binds.rs). Preserve aliases separately from names for lookup. Capture the reference descriptor for repeated CTEs, inline views, DBMS_LOB.SUBSTR, KEEP DENSE_RANK, quoted aliases, DATE binds and parenthesized UNION. Check zero rows, describe-only and fetch. Optimizer inlining cannot accidentally rename a projection.

## Values and expression semantics

| ID | State | Build and verify |
|---|---|---|
| OR06 | Partial | NUMBER with unconstrained and declared precision/scale including negative scale, integer literals, exponent boundaries, rounding and arithmetic intermediates. Probe exact encodings, division and the extra significant digits observed in MONTHS_BETWEEN. Compare values before display conversion |
| OR07 | Partial | BINARY_FLOAT and BINARY_DOUBLE, signed zero, infinities, NaN, NANVL, numeric precedence, conversion, equality, sorting and grouping. Exercise text literals and bound bit patterns, indexes and network round trips |
| OR08 | Partial | CHAR, NCHAR, VARCHAR2, NVARCHAR2, RAW, LONG and LOB domains. Verify byte/character limits, blank padding, empty strings, concatenation, trailing blanks, national characters, zero-length binary and empty LOB locators. Separate assignment from expression conversion |
| OR09 | Partial | DATE with time, TIMESTAMP variants and local/session zones. Preserve typed DATE binds through describe. Exercise fractional precision, DST gaps/folds, leap days, BC dates, end of month, interval year/month and day/second, negative fields, overflow and wire round trips |
| OR10 | Partial | NULL predicates, DECODE, NVL, NVL2, COALESCE, NULLIF, CASE, implicit conversions, row comparisons, IN/NOT IN with NULL and scalar subqueries. Verify return domains, short circuit and exact error timing using throwing branches |
| OR11 | Partial | Inventory numeric, conversion, string, regex, date, interval, timezone, formatting and environment builtins. Exercise format models, NLS overrides, regex flags and occurrence, character versus byte offsets, malformed input, arity, overload resolution and deterministic versus session-sensitive results |
| OR12 | Partial | SQL/JSON VALUE, QUERY, EXISTS, TABLE, constructors, aggregates and native JSON types by release. Model paths, strict/lax, RETURNING, wrapper, quote policy, PASSING, empty/error/default clauses and nested columns. Distinguish absent, JSON null, SQL NULL, malformed, multiple matches and conversion failure |
| OR13 | Unassessed | Inventory object and collection types, REF, nested tables, VARRAY, XML, spatial and specialized SQL domains. Probe constructor, element and member access, binds, table expansion, ordering and storage. Record exact edition restrictions and disposition for each |

For SQL/JSON, extend [json_clause.rs](crates/trixdb-dialect-oracle/src/json_clause.rs) to lower explicit clause enums and typed default expressions. Check mutually exclusive clauses at the reference phase. Preserve lazy default evaluation. Repeat the same path with scalar, array, empty and defective input in projections, predicates, generated expressions and DML. Require actual release-specific rejections where syntax is unavailable.

## Relational and catalog behavior

| ID | State | Build and verify |
|---|---|---|
| OR14 | Partial | SELECT, DUAL, wildcard expansion, aliases, correlated and lateral views, ANSI and legacy (+) joins, quantified subqueries, parenthesized set operations, CTE reuse, recursive WITH, SEARCH/CYCLE, CONNECT BY, PRIOR, LEVEL and sibling order. Test cycle, duplicate and NULL cases |
| OR15 | Partial | ORDER BY and NULL placement, ROWNUM, OFFSET/FETCH, percentage and ties, analytic windows and peer frames, ordered aggregates, LISTAGG overflow, KEEP, grouping sets, ROLLUP, CUBE, PIVOT/UNPIVOT. Inventory MODEL and pattern matching. Compare order-sensitive fetches across plans |
| OR16 | Partial | Tables, CTAS, global/private temporary data, ALTER backfill, virtual columns, invisible columns, defaults, identity, sequences, TRUNCATE, comments, synonyms, views and materialized views. Probe invalidation, dependencies, transaction boundaries and reopen |
| OR17 | Partial | PK, UNIQUE, FK, CHECK, NOT NULL, deferrability, initially deferred, RELY, ENABLE/DISABLE, VALIDATE/NOVALIDATE and backing index ownership. Exercise bad historical data, revalidation, NULL and referenced keys through dictionary and actual writes |
| OR18 | Partial | Function-based, composite, descending, unique and invisible indexes, rebuilds, partition/subpartition keys, range/list/hash/interval, local/global index effects, exchange, split, drop and retention. Check partition routing and pruned results against full scans |
| OR19 | Partial | ROWID, UROWID, row movement and key-preserved views. Probe self-joins, ambiguous references, projected identity, index-only scans, DML RETURNING, disabled keys, row relocation, delete/reinsert, partition moves, stale values and reopen |
| OR20 | Partial | USER/ALL/DBA objects, tables, columns, comments, views, indexes, partitions, sequences, synonyms, constraints, trigger parts, source, dependencies, arguments, errors, roles and privileges. Include session and version views. Compare filtering, NULL versus NO, order, types and direct-query visibility |

### Keep identity independent of enforcement

Start with [rowid.rs](crates/trixdb-dialect-oracle/src/rowid.rs). Carry identity per source relation through joins and projections. Propagate it through a view only with a proved legal mapping. Compare a stable hidden identifier with a versioned physical locator under key updates, duplicate rows, moves and rebuilds. Persist generation so a stale locator cannot target an unrelated replacement. Verify reference invalidation behavior separately from internal stable IDs.

Model enforcement, validation, deferral, trust and backing index state separately. For each legal transition seed clean and violating historical rows, apply new good and bad writes, try a concurrent write during validation, inspect ALL_CONSTRAINTS and reopen. Failed transitions must leave a coherent earlier state with correct implicit transaction effects. Test disabling a primary key without losing the ability to identify individual rows.

## Writes, transactions and stored execution

| ID | State | Build and verify |
|---|---|---|
| OR21 | Partial | INSERT VALUES/SELECT, INSERT ALL/FIRST, MERGE matched/unmatched/update/delete, multi-source conflicts, UPDATE, DELETE, view writes, RETURNING INTO and array DML. Compare trigger order, sequence calls, row counts, returned binds and late failures |
| OR22 | Partial | Read committed statement views, serializable conflicts, read-only transactions, savepoints, DDL boundaries, transaction control in stored code and distributed syntax disposition. Reproduce ORA-01466 around DDL history. Check failures before and after an implicit commit |
| OR23 | Partial | Row and table lock modes, SELECT FOR UPDATE OF, NOWAIT, WAIT N, SKIP LOCKED, cancellation, deadlock victim and timeout. Vary index order, joined targets, cursor fetch size, savepoint rollback and disconnect. Track lock acquisition and release at each observed phase |
| OR24 | Partial | Anonymous blocks, procedures, functions, packages and initialization, overloads, named/default arguments, types anchored to rows and columns, records, collections, scope, recursion, AUTHID, package invalidation and recompilation. Test per-session package state and reset |
| OR25 | Partial | Loops, labels, explicit/implicit cursors, attributes, ref cursors, bulk collect, FORALL, dynamic SQL, exceptions, nested error stacks, output and transaction options. Run functions inside SELECT and every applicable DML expression including defaults, predicates, MERGE and RETURNING |
| OR26 | Partial | BEFORE/AFTER statement and row, compound, INSTEAD OF INSERT/UPDATE/DELETE, WHEN, UPDATE OF, ordering, enabled state, mutating-table checks, OLD/NEW, nested DML and DBMS_OUTPUT. Cover cascades, MERGE, INSERT ALL, replacement, failures and recursion |
| OR27 | Partial | Inventory callable built-in packages and overloads. Include DBMS_LOB, DBMS_OUTPUT, DBMS_SQL and application-used UTL functions. Verify LOB lifetime, temporary values, multibyte offsets, substr/read/write/append/trim, invalid locators, rollback and resource limits |

Compile PL/SQL via [plsql.rs](crates/trixdb-dialect-oracle/src/plsql.rs) and [routine.rs](crates/trixdb-dialect-oracle/src/routine.rs). Share lower-level invocation and resource management with MySQL. Capture a stack of effective identities, source positions, local variables, handlers and output. Invalidate by object identity and compilation environment. Lower nested SQL through the declared frontend. Check callable signatures and privileges at the reference phase.

Index trigger programs by table, event, timing and update column mask. Pin applicable programs for an invocation. Use a per-statement mutating-table set and a distinct compound-trigger frame. Observe actual timing with a fixture logging statement number, event, part, OLD, NEW, identity and sequence. On failure compare transactional log rows, nontransactional effects, nested diagnostics and subsequent usability. Verify ALL_TRIGGERS timing flags from the same definitions.

## TNS, clients and qualification

Implement protocol fixes and packet regressions directly in [tnswire](ROADMAP.md#wire-dependency). Keep engine value conversion, session policy and adapter integration tests in TrixDB. When an observation crosses both repositories, record both revisions and reproduce it with the clean pinned dependency. Use one designated wire owner per wave.

| ID | State | Build and verify |
|---|---|---|
| OR28 | Partial | Connect, negotiation, auth, parse, describe, bind, execute, array iteration, fetch, error, close, break and reconnect. Probe NUMBER, DATE, timezone, intervals, national text, RAW, LONG, LOB, OUT binds and reference cursors. Compare thin and OCI behavior |
| OR29 | Partial | Replay sanitized real exchanges across Tokio and smol. Verify packet splitting, character boundaries, prefetch, round trips, early close, cancellation and disconnect. Reject hostile counts before allocation. Bound temporary LOBs, handles and queued rows/bytes |
| OR30 | Unassessed | Run oracle-rs, python-oracledb, JDBC Thin with both ojdbc8 and ojdbc11, ODP.NET, OCI, DBeaver, DataGrip, Java, simulator and ORM workflows. Exercise metadata browsing, migration, package calls, LOB streaming, transactions and pool reset |

ojdbc thin reads CLOB, NCLOB and BLOB through locators framed from a live Oracle 23 capture: a describe-only reply, the define with LOB prefetch, prefetch cells with UTF-16 character data and Oracle's locator flags, then function 0x60 for the rest. [LobProbe](crates/trixdb/tests/java_jdbc/LobProbe.java) passes against Oracle 23 and TrixDB, with prefetch and without. Temporary and piecewise LOB writes, and locators for OCI and ODP.NET, remain refused. HASH partitions keep TrixDB's stable placement; Oracle's comes from an internal hash applications do not observe.

Capture a known good and failing exchange per protocol family with credentials removed. Pair each with the exact driver version, flags, SQL, bind types and API observations. For INTERVAL and parenthesized UNION, distinguish server encoding from client decoder limitations by replay and a second client. Keep inaccessible clients open. Report TrixDB's actual identity in version views. Record a deliberate identity difference explicitly. Never forge a vendor banner.

**Exit.** Run the same application fixture before and after reopen, grants, schema changes, backup and migration. Execute the [shared database matrix](ARCHITECTURE.md#shared-database-contract). A real reference must judge every in-scope native observation for its version. Keep unsupported edition features, harness limitations, intended identity differences and engine bugs separate in the [claim index](COMPATIBILITY.md).


## UUIDv7 interval partitions

TrixDB supports automatic time buckets on native UUIDv7 keys. For example

```sql
CREATE TABLE events (id UUID PRIMARY KEY, payload VARCHAR2(100))
PARTITION BY RANGE (id)
INTERVAL (NUMTODSINTERVAL(1, 'DAY'))
RETENTION (NUMTODSINTERVAL(30, 'DAY'));

SELECT * FROM events
WHERE id >= UUID_V7_MIN(TIMESTAMP '2025-03-01 00:00:00')
  AND id <  UUID_V7_MIN(TIMESTAMP '2025-03-02 00:00:00');
```

The UTC millisecond, validation, retention and boundary rules are
documented in the [MySQL guide](MYSQL.md#uuidv7-time-partitions). Native
UUIDv7 keys are required. Initial explicit partitions are unsupported.


### Shared interval partition syntax

TrixDB also accepts `PARTITION BY RANGE COLUMNS (tv) INTERVAL 1 MONTH` in the
Oracle dialect for schemas shared with the MySQL dialect. The optional
`RETENTION 2 MONTH` uses the same retention policy as native Oracle interval
partitioning. This syntax is a TrixDB extension. Native Oracle
`PARTITION BY RANGE (tv) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))` remains supported.
