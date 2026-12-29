# TrixDB production plan

Build one embedded OLTP engine for applications using MySQL 8.4 or Oracle 11g and 23 Free. Both listeners and embedded sessions must share durable data under explicit cross-dialect rules. The four campaigns below are the execution order. The linked specifications define acceptance. Start with the requested campaign and stop at its boundary.

## Current position

**0.2.4 is on crates.io and Maven Central, and 0.2.3 on NuGet.** 0.2.4 is tested with `oracle-thin`, and lets Oracle clients read several results in turns and `LONG` columns. Since 0.2.0, `IN` lists cost time in proportion to their length, single-row locking reads take the direct path, MySQL SERIALIZABLE transactions reuse plans, and TrixDB runs in the browser on its [website](https://levyks.github.io/trixdb/). Composite range selection and partitioned
join probes use bound values and available statistics. Safe calendar and
case-folded predicates can reach scans, materialized membership uses bounded
indexes, and bounded MySQL text folding accelerates repeated search patterns.
MySQL AUTO_INCREMENT metadata preserves identity on replay. Opt-in scan and
storage diagnostics are documented in [Storage](STORAGE.md#inspecting-storage-usage).

Both frontends read SQL through [trixdb-syntax](crates/trixdb-syntax/src/lib.rs),
one lexer, tree and parser written for the two dialects. `sqlparser` and the
passes that respelled statements for it are gone. An embedded Windows x64 probe
at O3 went from 19,446,272 to 14,858,240 bytes, and compiling a three-table
ORM query allocates 54 times while parsing instead of 709. The Linux x64 JNI
with both listeners went from 20,390,216 bytes to 14,764,856. The merged wire restores JDBC cursors, LONG, LOB and OUT binds.
The frontend merge passed 2,047 Windows tests and the architecture checks.
The [Micronaut integration](bindings/java/trixdb-micronaut/README.md) shares JDBC URL handles and starts listeners after Flyway 12 migrations.

Queries, bulk writes and stores were then reworked together: compact rows and
keys, joins ordered by cost and able to change to hashing, filters before
decoding, prefix sorts, and release builds with link-time optimization and a
profile. [Measurements](PERFORMANCE.md#position-against-sqlite) show about half
the time and a quarter to a half of the disk space. Stores from earlier builds are
refused, as none was deployed. Every dependency is now at its latest release.
`redb` 5.0.1 is vendored with [three changes](vendor/redb/PATCHES.md) to page
splits, free page choice and range estimates, to be dropped once upstream has
them, and published as `trixdb-redb`. Files are 10 to 14% faster than on `redb` 2.6 and
[smaller](PERFORMANCE.md#redb-5-against-the-patched-redb-26), also after many
updates. [Bulk writes](PERFORMANCE.md#bulk-writes) remain far behind SQLite, though
inserting from a query takes about half the time it did. The MySQL server answers
`COM_RESET_CONNECTION` as MySQL 8.4 does.
2,091 Windows tests, the FFI tests, the Wasm check
and the architecture checks pass. The profiled Linux x64 JNI
passes the native, JDBC and Flyway tests on Java 21 and those and Micronaut's on
Java 25. It needs glibc 2.35. Linux arm64 and Windows x86 have not been rebuilt,
and no vendor comparison has been rerun.

## Campaign 1. Architecture and embedded applications

Complete. Execution ownership, prepared execution, receipts, locking, UUIDs, strict vendor sessions and the Java bindings. The specifications linked above hold the resulting contracts, and the suites `receipts`, `lock_table`, `work_counts`, `row_limits`, `long_statements` and `uuids` hold the behavior.

## Campaign 2. Native compatibility and interoperability

Refresh both capability inventories against the integrated tree. Capture real vendor behavior before setting expectations. Group failures by semantic cause, implement whole families, then run differential suites in batches. Compare embedded text, prepared, JDBC and wire paths including cross-listener transactions and reopen. Record intentional extensions separately from strict vendor equality. Cover every in-scope family in the [compatibility requirements](#compatibility). Missing reference access leaves an evidence gap.

Known gaps found by Campaign 1. An aggregate in `ORDER BY` that is not a select alias fails with an internal error (accept: `SELECT n, COUNT(*) FROM t GROUP BY n ORDER BY COUNT(*) DESC` in both dialects). Oracle has no `ALTER TRIGGER ... ENABLE|DISABLE`, and `FETCH` takes a number or a parameter but no expression.

## Campaign 3. Performance and storage

Use [P01 through P08](PERFORMANCE.md#experiments), including partitioned writes, prepared paths, numbers, batches, statistics, join search, operators, spill, publication, layout and wire costs. Rebaseline the integrated revision. For each bottleneck profile a representative workload, choose a hypothesis, implement, check correctness, remeasure under paired conditions and keep or discard the change. Compare latency distribution, throughput, memory, write amplification and durability. Repeat until decisions are supported. Compare SQL replay with memory template forks. Select the storage design from evidence and delete losing implementations. The historical baseline alone says nothing about the redb ceiling.

## Campaign 4. Qualification

Freeze the candidate. Execute [qualification](QUALIFICATION.md) across platforms, vendors, drivers, package installs, crash and recovery histories, fuzzing, concurrency, durability, benchmarks and release review. Repeat affected checks after fixes. Only once everything else is complete run the isolated one-hour stress test, then the 24-hour soak as the final remaining check. Never start either during implementation or while other gates are blocked.

## Wire dependency

Use a clean sibling `../mysqlwire` at `bf1b292c0999ff07e573782fee2cdb21b08c4ada` and `../tnswire` at `1911b12db6ada652879867bd5baaa4a7515f3edf`, including for embedded Cargo builds. CI checks these pins. This tnswire revision combines cached cursor prefetch with temporary LOB, LONG and output bind support. The matching registry dependency is tnswire 0.1.9. Preserve unrelated sibling work.

## Correctness

Prioritize silent corruption, unauthorized effects, ambiguous commits and false success. Some paths have regressions already. Inspect and extend them before writing replacements.

- [Storage safety](STORAGE.md#inspection-and-migration) comes first. Resolve existing-file initialization, verification after publication, source consistency and spill privacy. Prove crash and history outcomes on the current default before changing layouts.
- [Execution](ARCHITECTURE.md#semantic-invariants) must preserve nullable predicates, short-circuit errors, domain equality and index probes. Exercise forced full scans against optimized paths, including older persisted rows.
- [Session and wire](ARCHITECTURE.md#session-and-transaction-lifetime) must enforce effective rights, bounded caches, truthful transaction guards, fetch lifetimes, warnings, failure before EOF and one shutdown deadline. Keep regressions through the public callers.
- Establish negative cases for accepted settings that do nothing, fabricated metadata, parser fallback across dialects and comparison runs with no actual observations. A silent approximation is a correctness defect.

## Architecture

Follow [ARCHITECTURE.md](ARCHITECTURE.md) through the facade, both servers, compiler, storage and back. Finish ownership before expanding runtime policy. Move one working path at a time, remove its predecessor and update all consumers. Break unshipped APIs in place. Durable data has a separate compatibility contract.

## Compatibility

Use [MYSQL.md](MYSQL.md) and [ORACLE.md](ORACLE.md) as implementation requirements. Start each layer with MySQL to expose accidental Oracle assumptions, then prove the same engine contract against both Oracle profiles. Neither dialect may depend on the other's grammar. Keep [COMPATIBILITY.md](COMPATIBILITY.md) as the reader-facing claim index.

1. Establish native grammar, session state, type domains, conversion, collation, binds and diagnostics.
2. Complete names, DDL, metadata, rights, relational operators, builtins, writes, locks and transaction semantics.
3. Complete stored languages, triggers, protocol state machines and application workflows. Run [mixed-dialect scenarios](ARCHITECTURE.md#shared-database-contract) throughout.
4. Reconcile the inventories in both directions. Every supported native operation has reference evidence and every documented vendor surface has a disposition. Case counts and ledger lengths cannot establish parity.

The product includes application-facing SQL, stored programming, metadata, ordinary account administration, transactions and drivers on a single embedded database. Replication, distributed coordination, vendor server installation, physical file compatibility and vendor fleet administration are outside that product boundary. Record any client-visible effects and rejection behavior. MariaDB is excluded. Any further scope reduction requires an explicit owner decision. Difficulty, low usage and missing fixtures leave work open.

## Performance

Implement and measure every [performance experiment](PERFORMANCE.md). Establish the bottleneck at each layer, verify semantics and compare alternatives on representative loads. Retain the simplest path meeting the recorded targets. A measured rejection closes an experiment. It cannot close a missing product capability.

## Storage and recovery

[STORAGE.md](STORAGE.md) defines the safety contract for all phases. Compare publication strategies, file layouts and a second ordered backend under the same contract. Single-file redb remains provisional until durable tail latency, point CPU, retention, recovery and migration costs are measured together.

## Qualification

[QUALIFICATION.md](QUALIFICATION.md) owns evidence, platform, reference, release and [endurance gates](QUALIFICATION.md#final-endurance-checks). Finish the work and clear every blocker before starting the one-hour stress pass. The 24-hour soak is the last check in the entire plan. Publication requires separate authorization.









