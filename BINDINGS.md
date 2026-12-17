# Embedded JDBC and reusable fixtures

The bindings are integrated with the engine. [Campaign 1](ROADMAP.md#current-position) owns implementation and verification. This file describes the durable design and application acceptance criteria. Old ABI 1 results do not qualify ABI 2.

Use the public synchronous Rust facade. Keep the optional Flyway plugin separate from JDBC and reuse Flyway's MySQL and Oracle parsers. Provision Oracle accounts explicitly outside migrations. Never embed account credentials or infer identity by matching a sequence name. Preserve independent metadata, diagnostic and transaction checks.

For packaging use `bindings/java/scripts/build-native.ps1` and the platform qualification scripts. Check the Windows linker workaround against [BoltFFI #1116](https://github.com/boltffi/boltffi/issues/1116) before removing it. Historical captures under `bindings/requests/evidence` describe the previous implementation. Keep SQL migrations and memory template forks. Portable images and related build plugins are deferred.

## 1. Measure schema setup first

Distinguish three costs. SQL replay builds a database. A template amortizes that work across tests in one process. An image can save rebuilding it in a new process. Only the last requires a new durable format.

The [historical fixture probe](review/roadmap/fixture_probe.rs) measured a [median of 344.6 µs](review/roadmap/fixture-baseline.txt) for a new database, two tables, an index, a view, a sequence and one insert. A [different experiment](review/release/fixture.rs) reported [31.7 µs per test](review/release/fixture.txt) for fork, insert, commit, query and teardown with 5,000 seed rows. These used older Rust APIs. Neither measures current JDBC startup or a large schema.

1. Generate 1, 10, 100 and 1,000 tables with a fixed column count. Run a PK-only series, then add secondary indexes, FKs, defaults, views, sequences or identities and triggers. Include a real application migration history and an equivalent final-schema script. Separate empty, 5k and 50k seed rows.
2. Measure fresh engine creation, parsing, binding, DDL execution, catalog publication, commit, seed loading, template capture, fork, first read, first mutation and teardown. Record per-DDL latency by position, allocations, bytes copied and retained memory. Vary partition count independently of row count.
3. Inspect [CatalogDiff::apply](crates/trixdb-catalog/src/catalog.rs). Table updates scan for a stale name by ID and mutate a shared `Arc<BTreeMap>`. Count entries scanned and copied as the schema grows. Test for quadratic cumulative work. Compare an ID index, structural sharing and a private builder that publishes once. Preserve ordinary SQL visibility, implicit commits and error order.
4. Once JDBC exists, time a fresh JVM and a warm JVM separately. Split native loading, connection acquisition, Flyway discovery and execution, Hibernate bootstrap and validation, first query and test reset. Compare migrations per test, migrate once plus fork, image load plus fork and rollback-only tests where equivalent. Include 1/8/32 concurrent tests on independent children.

Use the [paired measurement rules](PERFORMANCE.md#decision-rules). Check schema, data and next generated IDs outside timing. Publish absolute savings and the share of total startup time. If Hibernate startup dominates, investigate application-context reuse before optimizing image decoding.

## 2. Bind the existing engine through BoltFFI

```text
Hibernate / Spring / JDBC application
    -> trixdb-jdbc         Java driver, DataSource, JDBC conversions
    -> trixdb-native       generated Java bindings and target-specific JNI library
    -> trixdb-ffi          Rust ownership, typed transport and diagnostics
    -> trixdb              existing synchronous facade, native dialect selection
    -> shared engine       memory or redb
```

Place the Rust bridge under `crates/trixdb-ffi` and Java modules under `bindings/java`. Pin [BoltFFI](https://github.com/boltffi/boltffi) runtime and generator versions together. Start with generated bindings for an owned database, session, statement and cursor. Prove the selected release can represent the necessary types and lifetimes. Keep JNI, code generation and optional Java tooling outside the embedded Rust and wasm dependency closures.

| Boundary | Proposed operations and invariants |
|---|---|
| Database | Open memory or file, connect with a profile, capture template, close. Share one database across connections. Give each physical JDBC connection its own session |
| Session | Prepare original SQL, execute, begin or finish a transaction, savepoint, reset, cancel. Serialize use of mutable session state. Allow cancellation without waiting behind a blocked execute |
| Statement | Expose parameter layout and result descriptors. Submit typed values or bounded batches. Return row counts, generated keys, warnings, status and result handles |
| Cursor | Use the existing bounded fetch contract with row, byte and oversized-value limits. Distinguish exhaustion, cancellation and late failure. Close promptly on early exit |
| Template | Hold an immutable committed cut. Fork an independent database. A child remains usable after the parent or template closes |

Keep engine borrows inside Rust calls. Use explicit close and Java `AutoCloseable`. Define parent-close behavior, reject stale handles and make repeated close harmless. Prevent a failed or uncertain transaction from returning to the pool as healthy. Contain native failures at the binding boundary and preserve structured error fields.

### Minimize crossings

Keep parameter setters and `addBatch()` local to Java. Submit a snapshot of each parameter set on execution. Return result metadata once. Refill a bounded Java-side batch when `ResultSet.next()` exhausts it. Decode requested columns locally. For 10,000 rows at 512 rows per full batch, expect 20 data-bearing fetches if the byte limit permits. Count calls and bytes, including final exhaustion and LOB reads.

Benchmark generated BoltFFI values first. Compare packed typed buffers only if profiling justifies the complexity. Vary 1/16/64/512/1024 rows, narrow and wide projections, NULL density, first-row latency and early close. Measure JNI calls, copies, allocation, JVM GC, native memory and complete drain. No per-cell JNI calls on ordinary scalar reads. Preserve decimal precision and scale, unsigned ranges, temporal precision, offsets, binary data and typed NULL. Stream large LOBs with explicit lifetime and limits.

## 3. JDBC and application integration

Exercise service registration of `java.sql.Driver` and the directly constructible `TrixDataSource`. Use this Spring configuration for a named memory database.

```properties
spring.datasource.url=jdbc:trixdb:mem:orders?dialect=mysql
spring.datasource.driver-class-name=io.trixdb.jdbc.TrixDriver
spring.jpa.database-platform=org.hibernate.dialect.MySQLDialect
```

Also exercise `jdbc:trixdb:mem:orders?dialect=oracle` with `org.hibernate.dialect.OracleDialect` and `jdbc:trixdb:file:./data/orders?dialect=mysql`. Resolve named memory databases within an explicit registry lifetime. Dialect belongs to the session. Two DataSources in the same registry can share one database across dialects. Reject conflicting open options and unintentional cross-test sharing. Define who keeps the database alive when a pool has zero connections.

1. **First vertical slice.** Open two connections. Create a table, prepare a parameterized lookup, bind two different keys, insert, verify visibility before and after commit, roll back a second write and reopen a file. Repeat for both profiles with listeners disabled. Use native bind handling throughout.
2. **JDBC contract.** Implement Statement, PreparedStatement, forward-only ResultSet, descriptors, typed getters, `wasNull`, update counts, batch failure position and generated keys. Map diagnostics to SQLException with SQLState, vendor code, cause and chained warnings. Reject unsupported operations explicitly. Add callable statements, OUT binds, multiple results and LOBs in separate tested slices.
3. **Transaction semantics.** Follow [JDBC Connection](https://docs.oracle.com/en/java/javase/21/docs/api/java.sql/java/sql/Connection.html) including initial autocommit, statement completion and mode transitions. Verify changing autocommit with pending writes, setting the same value twice, failed commit, cursor close, cancellation, isolation, read-only mode and savepoints. A flag assignment alone cannot implement these transitions.
4. **Metadata and Hibernate.** Derive tables, columns, keys, indexes, schemas, catalogs and supported capabilities from visible engine state. Report TrixDB's actual identity. Configure the existing Hibernate dialect explicitly. Pin supported combinations using the [Hibernate dialect matrix](https://docs.hibernate.org/orm/7.2/dialect/). Hibernate 7.2 lists Oracle 19 and MySQL 8.0 as minimums for those dialects. Qualify legacy Oracle separately.
5. **Application proof.** Run Spring Boot with HikariCP and Hibernate. Exercise schema creation and validation, identity and sequence generation, CRUD, relationships, pagination, optimistic locking, batched flushes, constraint failures and pool reuse after rollback. Compare the same mappings and generated SQL against both real vendor profiles. Separately run the [shared database scenarios](ARCHITECTURE.md#shared-database-contract).
6. **Flyway.** Keep migrations optional and preserve vendor-specific script semantics. Apply the [integration checks](#flyway-integration) before accepting B5.

### JDBC corrections

Use the [JDBC package](bindings/java/trixdb-jdbc/src/main/java/io/trixdb/jdbc) and existing B2 tests. Add a regression exposing each wrong result before accepting its fix. Check both profiles, including wrapped connections.

1. **Batch receipts.** `TrixPreparedStatement.executeBatch` infers one affected row per input when total affected equals batch size. Run two UPDATEs with counts `[0, 2]`, then `[2, 0]`. Neither can be inferred from a total of two. Return genuine per-command counts when available or [JDBC SUCCESS_NO_INFO](https://docs.oracle.com/en/java/javase/21/docs/api/java.sql/java/sql/Statement.html#executeBatch()) for successful commands of unknown count. Never invent ones in `TrixErrorMapper`. Test a late duplicate and inspect the failure index, actual executed counts, committed rows and visibility from another connection. Distinguish execution from durability under atomic rollback. Prove optimistic locking detects stale rows during Hibernate batched updates. If exact counts are required, select an accurate execution path or request a public receipt.
2. **Timeouts and cancellation.** `TrixStatement.setQueryTimeout` stores a value without applying a deadline. The cancellation test cancels an idle statement. Test a blocked call, timeout, explicit cancel from another thread, cancellation racing completion and a subsequent pooled query. Bind cancellation to the active execution so an idle or stale statement cannot cancel another statement on the same session. Exercise lazy fetch errors and invalidate poisoned connections. Reject unsupported options explicitly where permitted.
3. **Metadata integrity.** `TrixDatabaseMetaData` suppresses primary-key query errors, returns empty index and foreign-key results and advertises stored procedures while `prepareCall` throws. Implement the observable contract or report unsupported operations honestly. Check metadata columns and actual rows for composite PK, FK and index fixtures with two principals before and after GRANT/REVOKE. Include failure injection, non-default schemas, quoted names and names containing literal `_` and `%`. Honor the advertised [metadata pattern escape](https://docs.oracle.com/en/java/javase/21/docs/api/java.sql/java/sql/DatabaseMetaData.html#getSearchStringEscape()). Keep catalog and schema filtering consistent. Delimit identifiers safely in `setSchema` and `setCatalog`.
4. **Coverage review.** Audit the remaining no-op setters, unconditional capability claims, resource cleanup and transaction state on disconnect. Track callable statements, OUT binds, multiple results and LOB streaming as explicit obligations. Do not mark untested methods complete based on ORM startup.

### Flyway integration

The [plugin](bindings/java/trixdb-flyway) solves a real discovery problem. Keep the TrixDB product name and `jdbc:trixdb:` URL. The [Flyway registry](https://github.com/flyway/flyway/blob/flyway-10.20.1/flyway-core/src/main/java/org/flywaydb/core/internal/database/DatabaseTypeRegister.java) selects an implementation by URL or connection metadata. [MySQL](https://github.com/flyway/flyway/blob/flyway-10.20.1/flyway-database/flyway-mysql/src/main/java/org/flywaydb/database/mysql/MySQLDatabaseType.java) and [Oracle](https://github.com/flyway/flyway/blob/flyway-10.20.1/flyway-database/flyway-database-oracle/src/main/java/org/flywaydb/database/oracle/OracleDatabaseType.java) match their own vendor identities. The plugin POM declares 10.20.1. Check the effective Maven dependency tree in Spring and standalone consumers. Align core and vendor modules. Keep Flyway dependencies out of the JDBC driver.

**Reuse in this order.** Exercise each existing vendor implementation behind a thin discovery adapter. Capture the first incompatible operation for each profile. Reuse the vendor parser and compatible components even when the full implementation requires unavailable server behavior. Keep a narrow TrixDB database or connection override only for a demonstrated difference. Record the failing case and why each remaining override exists.

- Select the profile from the actual TrixDB connection through a public JDBC unwrap contract, including Hikari proxies. Match URL selection with the parsed URL where applicable. Carry the selection into parser construction through profile-specific database types or equivalent immutable context. Test simultaneous opposite profiles. Remove quote-character inference and the silent MySQL fallback on metadata failure.
- The current `TrixFlywayParser` subclasses the generic parser with no vendor grammar. Exercise Flyway's [MySQLParser](https://github.com/flyway/flyway/blob/flyway-10.20.1/flyway-database/flyway-mysql/src/main/java/org/flywaydb/database/mysql/MySQLParser.java) with DELIMITER changes and [OracleParser](https://github.com/flyway/flyway/blob/flyway-10.20.1/flyway-database/flyway-database-oracle/src/main/java/org/flywaydb/database/oracle/OracleParser.java) with a slash-terminated PL/SQL block. Include internal semicolons, comments, quoted delimiters and a following statement. Assert statement boundaries separately from engine support. Capture the final database effect where supported.
- Compare `TrixFlywayDatabase.getSelectStatement` and `getInsertStatement` with Flyway's [base Database](https://github.com/flyway/flyway/blob/flyway-10.20.1/flyway-core/src/main/java/org/flywaydb/core/internal/database/base/Database.java). They repeat the same SQL shape. Remove redundant overrides and verify history created before the change still validates and upgrades. Test baseline, repeatable checksum changes and partial DDL before failure and repair.
- **Protect schemas.** `TrixFlywaySchema.doExists` always returns true, `doCreate` does nothing, `doDrop` delegates to table cleanup and emptiness considers only tables. Implement accurate lifecycle operations or refuse unsupported ones before effects. Metadata patterns are not exact object names. Test `flyway_schema_history` alongside a wildcard lookalike, similar schema names, a view-only schema and restricted users. Check exact returned identifiers. Keep clean disabled by default. Test destructive operations only in dedicated disposable fixtures and verify sibling schemas survive intact.
- **Prove mutual exclusion.** `TrixFlywayTable.doLock` issues a row query with FOR UPDATE. This alone does not establish exclusion on a missing or empty history table or through implicit DDL commits. Run two independently configured migrators with deterministic barriers before history creation, with empty history and during a later migration. Require one committed side effect and one success entry per version, bounded waits and safe recovery after interruption. If the engine cannot supply a lock with sufficient scope, request one and leave this gate open. Never fake advisory lock success.
- Run the existing application tests plus two independent file-backed process launches against the same store in sequence. Verify persisted history, repeatable changes, upgrade after restart and failure recovery. Keep ordinary JDBC usable without Flyway on the classpath.

## 4. Migrate once and fork per test

Start with the [existing Rust implementation](crates/trixdb/src/lib.rs). The memory tree shares immutable roots and copies changed paths. The partition directory still has a cost. Measure the first write as well as fork latency.

```rust
let seed = Database::in_memory()?;
apply_migrations_and_commit_seed_data(&seed)?; // application helper
let template = seed.memory_template()?;
let test_a = template.fork()?;
let test_b = template.fork()?;
```

Expose the same lifecycle to Java. Complete all migrations and seed commits before capture. Keep the template at suite scope and route every connection of a test to its one child.

```java
// The helper returns a template that outlives the seed.
try (var seed = TrixEmbeddedDatabase.inMemory();
     var ds = seed.dataSource(SqlDialect.MY_SQL)) {
    Flyway.configure().dataSource(ds).load().migrate();
    return seed.template();
}
```

```java
try (var child = template.fork();
     var ds = child.dataSource(SqlDialect.MY_SQL)) {
    runOrderRepositoryTest(ds);
}
```

Close test sessions and pools before the child. Verify committed-only capture, sibling isolation, DDL, sequences, trigger state, seed changes, migration history, parent drop and parallel tests. For Spring context reuse, prove routing on worker threads and transaction callbacks. Prevent ORM second-level caches and pooled connections from carrying state between children.

## Release checks

Build the Java artifacts and platform-specific native libraries from pinned sources. Test on clean Windows and Linux hosts with supported JDKs, including a packaged Spring Boot application, missing or mismatched native libraries, class-loader reuse and explicit shutdown. Verify native resources settle after connection churn and abandoned results. Compare embedded JDBC with direct Rust and the network drivers under equivalent transactions and consumption. Run image exchange across hosts and compare restored state against SQL replay. Record evidence in [qualification](QUALIFICATION.md#integrated-release-checks).

Keep the common binding contract usable by future Python DB-API, .NET ADO.NET, Swift and Kotlin adapters. Defer those adapters until the JDBC path demonstrates the ownership and transport model.
