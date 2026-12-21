# TrixDB production plan

Build one embedded OLTP engine for applications using MySQL 8.4 or Oracle 11g and 23 Free. Both listeners and embedded sessions must share durable data under explicit cross-dialect rules. The four campaigns below are the execution order. The linked specifications define acceptance. Start with the requested campaign and stop at its boundary.

## Current position

**Campaign 2 has reached its minimal usable product; Campaigns 3 and 4 remain.** An ordinary MySQL or Oracle application can run on TrixDB for common CRUD: durable persistence, transactions, views, stored programs and triggers, RANGE/LIST/HASH/KEY and interval partitioning in both dialects with MySQL's own HASH and KEY placement, and JDBC including CLOB, NCLOB and BLOB. Verified together on Windows on 2026-12-18: every Rust suite with no ignored test, strict lint and formatting in every workspace, the wasm memory build, the bench and FFI workspaces, the network suites with ojdbc 11, oracle-rs and the MySQL wire, the native library and the whole Maven reactor. Live comparisons on that tree: MySQL 8.4 1,079/1,097, Oracle 23 997/1,020 and Oracle 11g 943/1,020. Of those failures, 4 on Oracle 23 and 40 on 11g fail only against the reference, every TrixDB target matching the corpus. The rest are the gaps below; on 11g they add error codes for window syntax 11g lacks, partition DDL its XE edition refuses, and identity columns TrixDB accepts in 11g mode.

Known gaps, each refused or failing explicitly rather than approximated: MySQL `SERIALIZABLE` (plain reads take no shared locks), `EXPLAIN`, `OPTIMIZE`/`CHECK`/`REPAIR TABLE`, `SHOW STATUS`/`TABLE STATUS`/`EVENTS`, `JSON_TABLE` and `LOAD DATA` character sets; Oracle `INITIALLY DEFERRED` constraints, `XMLTABLE`, `BULK COLLECT`/`FORALL` and `DBMS_METADATA.GET_DDL`; temporary and piecewise LOB writes, and LOB locators for OCI and ODP.NET; a few Oracle text descriptors still CHAR where Oracle says VARCHAR2 (bare string and DATE binds over TNS, UNPIVOT labels, a constant-folded TO_CHAR); the ojdbc fetch of a `LONG` partition boundary. Oracle HASH and MySQL KEY over non-integer columns use TrixDB's stable placement. Oracle 11g XE cannot run partitioning (ORA-00439), so 11g partition evidence is missing. MySQL's semijoin answer to a `LEFT JOIN` over `EXISTS` and the native UUID column type are recorded divergences.

Next, in priority order, before the rest of Campaign 2:

1. Large LOB writes from JDBC. Values above ojdbc's bind limit (about 32 KB), `setClob`, character and binary streams and `createClob` go through temporary LOBs and LOB writes, which are refused with ORA-22275 and untested. A JPA `@Lob` upload hits this. Capture ojdbc against Oracle 23 as for reads, implement temporary LOB create, write and trim in `tnswire`, and extend [LobProbe](crates/trixdb/tests/java_jdbc/LobProbe.java) to 100 KB and 1 MB, streams and in-place updates.
2. LOBs for ODP.NET and OCI clients, which still see CLOB and BLOB as `VARCHAR2(4000)` and `RAW(2000)`; then in-place LOB updates and `DBMS_LOB` writes.
3. MySQL tooling statements, about a day and 10 of the 18 MySQL failures: `OPTIMIZE`/`CHECK`/`REPAIR TABLE` as honest no-ops with MySQL's result set, `EXPLAIN tbl` as `DESCRIBE`, `EXPLAIN` text, JSON, ANALYZE and UPDATE in MySQL's shapes from the TrixDB plan, and the `SHOW STATUS`/`SHOW EVENTS` values. `SHOW TABLE STATUS` statistics stay approximate.
4. Oracle descriptors still CHAR where Oracle says VARCHAR2, and 11g strictness (identity columns, window error codes).
5. MySQL `JSON_TABLE` (unfinished work on branch `c2-mysql-json`) and the `LOAD DATA` character-set clause.
6. MySQL `SERIALIZABLE`: accept it with REPEATABLE READ and documented weaker locking, or implement shared read locks.
7. Niche: Oracle `INITIALLY DEFERRED`, `BULK COLLECT`/`FORALL`, `GET_DDL`, `XMLTABLE`, exact Oracle HASH placement, the ojdbc `LONG` partition boundary. Oracle 11g partitioning needs a full-edition reference.

Campaign 3 has a measured [baseline](review/evidence/campaign3/baseline-2026-12-18/README.md) of 26 query shapes in both dialects and one round of fixes, [round 1](review/evidence/campaign3/round1-2026-12-18/README.md), which closed its algorithmic leads: MySQL plans cached per bind types, `IN` lists as point reads, outer joins through the indexed loop when a key drives them, correlated MySQL subqueries through their key, keyed `MERGE`, a janitor sweep that no longer copies the database every minute, and Oracle direct reads without per-execution typing. Point reads are 3-5 us (SQLite 0.6 us), key-filtered joins and subqueries are 10-1500x faster. [Round 2](review/evidence/campaign3/round2-2026-12-19/README.md) cut per-statement and per-row allocations (GROUP BY 1.7-2x, joins with grouping 1.45x) and installs mimalloc in the packaged native library (median 1.28x). [Round 3](review/evidence/campaign3/round3-2026-12-19/README.md) measured whole requests through the TNS listener and removed per-row and most per-statement allocations from `tnswire` to storage: a prepared point read over TNS takes 33 server allocations (888 before), a 100-row fetch 101, an insert and commit 89; embedded, a point read takes 9 in both dialects, an insert and commit 38, a join with grouping 12k (342k in round 2), and every one of the 104 patterns allocates less than in round 2 (median 0.54x). Next: rewrite expressions at execution without a separate arena per child (MERGE sources, correlated subquery reopens), hash-join build rows without one allocation each, MySQL statements planned by bind types without re-binding through the frontend, Oracle `NUMBER` filters on encoded bytes, a quiet-host timing pass, and a TrixDB-owned `mysqlwire` built against this baseline. Open correctness findings from that work: an Oracle `CHAR` key compared with a VARCHAR2 bind is blank-padded by the compiled program but not by the generic plan (Oracle compares it unpadded), and `MERGE` with a CHAR literal source does not match a blank-padded `CHAR` target.

Earlier unfinished work and stashes are kept on `archive/*` branches.

TrixDB has never been deployed. Change formats in place; nothing has to migrate.

Portable database images, export/import and image build plugins are deferred beyond all four campaigns. Keep migration resources, SQL replay and in-process memory templates. No release gate depends on portable images.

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

Use a clean sibling `../mysqlwire` at `bf1b292c0999ff07e573782fee2cdb21b08c4ada` and `../tnswire` at `4ec411c2e53f840b3caa36dd949d8ea02e515e62`, including for embedded Cargo builds. CI checks this pin. The JDBC LOB acceptance requires the paired wire implementation at this revision. Fix library defects in that repository and update the pin after verification and authorized publication. Preserve unrelated sibling work. Use an isolated paired checkout where necessary.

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









