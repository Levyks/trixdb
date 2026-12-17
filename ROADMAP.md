# TrixDB production plan

Build one embedded OLTP engine for applications using MySQL 8.4 or Oracle 11g and 23 Free. Both listeners and embedded sessions must share durable data under explicit cross-dialect rules. The four campaigns below are the execution order. The linked specifications define acceptance. Start with the requested campaign and stop at its boundary.

## Current position

**Campaign 1 in progress. Integrated source checkpoint `9d869ca` on local `v2`. No combined build or test pass.** Start with the remaining architecture work below. Read the actual diff from `30a16df` (merge of `cb83d1e` and `654eaf0`). All three worker branches are already included. Do not repeat their merges. The earlier green engine and Java results predate this integration. A partial UUID branch check found a missing TO_CHAR arm. Its correction has not been rechecked.

Portable database images, export/import and image build plugins are deferred beyond all four campaigns. Keep migration resources, SQL replay and in-process memory templates. No release gate depends on portable images.

## Campaign 1. Architecture and embedded applications

**Source already integrated, still to verify**

| Revision | Changes to review |
|---|---|
| `18164b0` | Inherent Session methods replace SessionExt. Engine owns procedural savepoint and cancellation handling, atomic batch control and retry, typed dispatch for ordinary INSERT, UPDATE, DELETE, MERGE and RENAME TABLE. |
| `8681a5d` | Runtime page operands, identity key receipts and catalog flags, shared diagnostic rendering, batch counts, table write intent, cursor LOB handles and ABI 2 bridge. FFI atomic batches use engine transaction handling. |
| `481f541` | Native UUID value, row and index codecs, v4/v7 functions, strict vendor setting and Rust tests. |
| `f4efab6` | Java UUID and LOB integration, metadata from dictionaries, Oracle schemas provisioned outside Flyway, vendor comparison assertions and reenabled Hibernate reproducers. |
| `9d869ca` | Combined all paths. Resolved overlaps in the facade and SQL batch driver. Review the result across crates, including the standalone FFI workspace. |

**Implementation remaining, in dependency order**

1. Finish [execution ownership](ARCHITECTURE.md). Trace text, prepared, stream, trigger and routine callers from the facade through `trixdb-sql/src/session/ext.rs` and `ddl.rs`. Move schema effects for CREATE/DROP/ALTER, indexes, views, triggers, special writes including INSERT ALL and INSTEAD OF, statement admission, procedural invocation and remaining prepared mutation orchestration together. SQL parses, resolves and compiles typed payloads. Engine owns authorization timing, locks, effects, retries, undo, commit, cancellation and receipts. Inspect callbacks for execution still hiding in SQL. Delete replaced dispatch and redundant hooks. Keep graph enforcement meaningful.
2. Finish prepared execution. Replace recursive child copying and per-open folding in `frontend_compiler/program.rs` with compiled slot access. Preserve type conversion, short circuiting and diagnostic phase. Count actual parse, bind, lower, fold and copy work on 10,000 hits, skewed expressions, overlapping cursors and invalidations. Check changing LIMIT/OFFSET/FETCH values against sorted, direct, nested and prepared paths including null, negative, zero and overflow. Describe must never freeze a placeholder as zero.
3. Reconcile receipts and metadata. Check mixed batch counts, failure prefix versus committed rows, retries, cancellation, nested transactions and generated keys for explicit, default, trigger and multi-row writes. Check key width and sign. Ensure vendor diagnostics preserve phase, origin and retry state. Verify both dictionaries and JDBC metadata. Address MySQL DATABASE()/USE DEFAULT with selected versus unselected schema, CURRENT_TIMESTAMP defaults, Oracle DROP TABLE CASCADE CONSTRAINTS PURGE and LOCK TABLE against concurrent writes including empty tables, rollback and upgrades. Review lock cost and savepoint behavior.
4. Finish UUID integration. Keep extensions explicit and strict vendor behavior independently selectable. Check strictness in nested compilation, cache keys, JDBC and listeners. Exercise binary ordering, uniqueness, joins, foreign keys, binds, v4/v7, malformed inputs, native Java UUID and vendor BINARY(16)/RAW(16) mappings. Preserve vendor generator semantics.
5. Complete [bindings](BINDINGS.md). Regenerate BoltFFI output for ABI 2. Check signatures and native packaging. Bound handles, cancellation and expiry across fetch/close, split UTF-8 and early release. Current chunking limits JNI transfers but still materializes a stored cell in Rust. Measure and close that memory gap. Verify schema provisioning, migration lock exclusion, both Hibernate dialects, Pageable and Oracle IDENTITY with enabled assertions. Remove residual duplication and temporary workarounds when their underlying defects are fixed.
6. Converge once the broad changes are in place. Follow [verification cadence](AGENTS.md#verification-cadence). Review all lockfiles, graph and public exports, format changed code, run combined Rust suites, strict lint, wasm, FFI, native packaging, Maven and packaged app checks. Run targeted regressions for the new paths. Check successful reopen, malformed storage, migration and fault boundaries. Record exact revision and outstanding failures. A clean compiler alone cannot close this campaign.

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









