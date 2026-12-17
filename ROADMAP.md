# TrixDB production plan

Build one embedded OLTP engine for applications using MySQL 8.4 or Oracle 11g and 23 Free. Both listeners and embedded sessions must share durable data under explicit cross-dialect rules. The four campaigns below are the execution order. The linked specifications define acceptance. Start with the requested campaign and stop at its boundary.

## Current position

**Campaign 1 is complete. Campaign 2 is next.** The engine owns execution and SQL is a compiler, as [ARCHITECTURE.md](ARCHITECTURE.md#where-the-work-runs) describes. Verified together on Windows: every Rust suite with no ignored test, strict lint, the dependency graph, the wasm memory build, the bridge and bench workspaces, the native library and the whole Maven reactor including the packaged Spring Boot application. Not covered: other platforms, live vendor comparisons and performance, which belong to the later campaigns.

TrixDB has never been deployed. Change formats in place; nothing has to migrate.

Portable database images, export/import and image build plugins are deferred beyond all four campaigns. Keep migration resources, SQL replay and in-process memory templates. No release gate depends on portable images.

## Campaign 1. Architecture and embedded applications

Complete. Execution ownership, prepared execution, receipts, locking, UUIDs, strict vendor sessions and the Java bindings. The specifications linked above hold the resulting contracts, and the suites `receipts`, `lock_table`, `work_counts`, `row_limits`, `long_statements` and `uuids` hold the behavior.

## Campaign 2. Native compatibility and interoperability

Refresh both capability inventories against the integrated tree. Capture real vendor behavior before setting expectations. Group failures by semantic cause, implement whole families, then run differential suites in batches. Compare embedded text, prepared, JDBC and wire paths including cross-listener transactions and reopen. Record intentional extensions separately from strict vendor equality. Cover every in-scope family in the [compatibility requirements](#compatibility). Missing reference access leaves an evidence gap.

Known gaps found by Campaign 1. An aggregate in `ORDER BY` that is not a select alias fails with an internal error (accept: `SELECT n, COUNT(*) FROM t GROUP BY n ORDER BY COUNT(*) DESC` in both dialects). MySQL has no trigger grammar. Oracle has no `ALTER TRIGGER ... ENABLE|DISABLE`, and `FETCH` takes a number or a parameter but no expression.

## Campaign 3. Performance and storage

Use [P01 through P08](PERFORMANCE.md#experiments), including partitioned writes, prepared paths, numbers, batches, statistics, join search, operators, spill, publication, layout and wire costs. Rebaseline the integrated revision. For each bottleneck profile a representative workload, choose a hypothesis, implement, check correctness, remeasure under paired conditions and keep or discard the change. Compare latency distribution, throughput, memory, write amplification and durability. Repeat until decisions are supported. Compare SQL replay with memory template forks. Select the storage design from evidence and delete losing implementations. The historical baseline alone says nothing about the redb ceiling.

## Campaign 4. Qualification

Freeze the candidate. Execute [qualification](QUALIFICATION.md) across platforms, vendors, drivers, package installs, crash and recovery histories, fuzzing, concurrency, durability, benchmarks and release review. Repeat affected checks after fixes. Only once everything else is complete run the isolated one-hour stress test, then the 24-hour soak as the final remaining check. Never start either during implementation or while other gates are blocked.

## Wire dependency

Use a clean sibling `../tnswire` at `166f3fdad39368161eda5b94521ee77e22ac4a3e`, including for embedded Cargo builds. CI uses this direct pin. Fix library defects in that repository and update the pin only after verification and authorized publication. Preserve unrelated sibling work. Use an isolated paired checkout where necessary.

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









