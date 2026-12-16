# Embedded JDBC, reusable fixtures and portable database images

[Roadmap](ROADMAP.md#parallel-execution) · [Engine contracts](ARCHITECTURE.md#application-and-transport-boundary) · [Measurement policy](PERFORMANCE.md#measurement-contract)

**Proposed design.** A Java application should be able to use Hibernate against an in-process TrixDB database, select MySQL or Oracle SQL per connection, and create isolated test databases cheaply. Keep SQL migrations as the source of truth. Run them once per process when possible. Measure cold startup separately before choosing how to package a prebuilt database.

The Rust [memory template and fork API](crates/trixdb/src/lib.rs) already exists. The BoltFFI bridge, Java artifacts, JDBC URLs, image APIs and build plugins below are proposed. Examples describe the intended interface.

## Delivery order

| When | Owner and deliverable | Evidence to proceed |
|---|---|---|
| Wave 1 | A reviews the public API for binding requirements. E adds a separate schema scaling experiment | Identify missing facade operations and measure where schema setup time goes. Preserve the frozen baseline. No Java implementation in this wave |
| Wave 2 | Bindings owner builds the BoltFFI bridge, JDBC and DataSource. Dialect owners fix SQL behavior in their frontends | Real Hibernate transactions with both dialects, embedded memory and file reopen, zero listener dependencies |
| Wave 2 | Bindings and application owners expose templates, add pooling and verify Flyway | Migrate once, fork per test, prove isolation and schema validation through JDBC |
| Wave 3 | Storage owner builds portable export/import. Bindings owner packages Rust and JVM resources | Round-trip correctness, stale-image rejection and measured cold-start comparison. Evaluate mapped images separately |
| Wave 4 | Qualification owner verifies published-artifact layout using local packages | External consumers, native platform matrix, resource limits and failure recovery before [endurance](QUALIFICATION.md#final-endurance-checks) |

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

Register a `java.sql.Driver` and provide a directly constructible `DataSource`. Proposed Spring configuration for the first integration test follows.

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
6. **Flyway.** Check URL and metadata recognition in the pinned [Flyway database discovery implementation](https://github.com/flyway/flyway/blob/main/flyway-core/src/main/java/org/flywaydb/core/internal/database/DatabaseTypeRegister.java). Add a TrixDB database plugin if needed. Verify migration history, checksums, locking, repeatable migrations, failed migration recovery and upgrade from the previous application version. Preserve vendor-specific script handling.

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
// Proposed API. The helper returns a template that outlives the seed.
try (var seed = TrixDatabase.inMemory()) {
    var ds = seed.dataSource(SqlDialect.MYSQL);
    Flyway.configure().dataSource(ds).load().migrate();
    return seed.template();
}
```

```java
try (var child = template.fork()) {
    var ds = child.dataSource(SqlDialect.MYSQL);
    runOrderRepositoryTest(ds);
}
```

Close test sessions and pools before the child. Verify committed-only capture, sibling isolation, DDL, sequences, trigger state, seed changes, migration history, parent drop and parallel tests. For Spring context reuse, prove routing on worker threads and transaction callbacks. Prevent ORM second-level caches and pooled connections from carrying state between children.

## 5. Portable images and build tooling

Implement a versioned logical image independent of physical redb layouts. Support schema-only and schema-with-data exports. Capture one consistent committed cut. Preserve object identities, dependencies, definitions and creation settings, domains, constraints, partition lifecycle, sequence and identity state. Exclude credentials by default. Require explicit owner mapping where definitions depend on principals. Never serialize live sessions, locks, caches, pointers or Rust memory layouts.

- Evaluate existing archive and serialization crates under the [reuse policy](AGENTS.md#reuse-before-building). Specify magic, format version, required features, codec and collation versions, ordered section directory, bounded lengths, checksums and optional compression. Produce identical bytes for identical normalized inputs.
- Fingerprint ordered migration contents, resolved configuration, dialect, seed inputs and format dependencies. Reject stale images during the build. Include migration history only when it accurately describes the restored state. In particular, a schema-only image must never mark omitted seed migrations as applied.
- Validate before exposing a database. Bound decompression, reject corrupt references and unknown required features, verify derived indexes or rebuild them, and detect key collisions. Apply the [storage validation rules](STORAGE.md#inspection-and-migration). Never overwrite a live database during application startup.
- Provide a host-side image builder usable from a Rust build script, Gradle and Maven. Keep the builder independent of the consuming application to avoid build cycles. Track all inputs for incremental builds and package generated files as resources.

```rust
// Proposed Rust import from a build-generated artifact.
static IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/orders.trix"));
let template = MemoryTemplate::from_image(IMAGE)?;
let db = template.fork()?;
```

```java
// Proposed JVM import for a small image packaged in a JAR.
try (var input = Objects.requireNonNull(
        Orders.class.getResourceAsStream("/database/orders.trix"));
     var template = TrixTemplate.fromBytes(input.readAllBytes());
     var db = template.fork()) {
    runOrderRepositoryTest(db.dataSource(SqlDialect.ORACLE));
}
```

Use [Java resource streams](https://docs.oracle.com/en/java/javase/21/docs/api/java.base/java/lang/Class.html#getResourceAsStream(java.lang.String)) for packaged images. Add bounded streaming for large inputs. Compare an external read-only mapped file with a writable copy-on-write overlay against eager import. Measure mapped pages, peak memory, first query, first mutation and repeated forks. Keep the mapped path only with reproducible benefit and verified file lifetime.

## Release checks

Build the Java artifacts and platform-specific native libraries from pinned sources. Test on clean Windows and Linux hosts with supported JDKs, including a packaged Spring Boot application, missing or mismatched native libraries, class-loader reuse and explicit shutdown. Verify native resources settle after connection churn and abandoned results. Compare embedded JDBC with direct Rust and the network drivers under equivalent transactions and consumption. Run image exchange across hosts and compare restored state against SQL replay. Record evidence in [qualification](QUALIFICATION.md#integrated-release-checks).

Keep the common binding contract usable by future Python DB-API, .NET ADO.NET, Swift and Kotlin adapters. Defer those adapters until the JDBC path demonstrates the ownership and transport model.
