# Embedded JDBC, reusable fixtures and portable database images

[Roadmap](ROADMAP.md#parallel-execution) · [Engine contracts](ARCHITECTURE.md#application-and-transport-boundary) · [Measurement policy](PERFORMANCE.md#measurement-contract)

Use Hibernate against an in-process TrixDB database, select MySQL or Oracle SQL per connection and fork isolated test databases cheaply. Keep SQL migrations as the source of truth. Run them once per process when possible. Measure cold startup separately before choosing how to package a prebuilt database.

## Current position

**B1, B4 and B5 are closed; B2 has one open engine request, B3 two, B6/B8 have passing Windows+Linux integration evidence with remaining engine/upstream/macOS gates, and B7 independent tooling is closed while engine images remain open.** Implementation on `bindings` after `13e8430` (preserve the [Rust bridge](crates/trixdb-ffi), [Java modules](bindings/java), [Rust migration tooling](bindings/rust/trixdb-migrations), [request reproducers](bindings/requests) and tests). B2 JDBC corrections, metadata, cancellation, batches, materialized LOB views and unsupported-capability honesty are verified; chunked LOB streaming is open as engine request #5 with an executable reproducer and proposed public interface. B3 application coverage passes for explicit MySQL/Oracle dialects, Hibernate CRUD, sequences, locks, optimistic conflicts and pool reset, while genuine Spring Data bound pagination and Hibernate Oracle `GenerationType.IDENTITY` stay disabled as engine reproducers. B6 clean Windows packaging now works both through the optimized `build-native.ps1` and through unmodified `boltffi pack java --deny-skipped` using the local MSVC cl shim (`boltffi-pack-clean.ps1`) without `/FORCE:MULTIPLE`; upstream BoltFFI `/WHOLEARCHIVE` issue https://github.com/boltffi/boltffi/issues/1116 remains open, and unmodified pack succeeds directly on Linux with clang. B7 migration fingerprints, resource packaging and Rust/Maven/Gradle tooling are complete; engine portable-image consumption remains blocked on request 2. B8 passes integrated Windows and Linux x86_64 checks and real vendor MySQL 8.4.13 / Oracle 26ai Free JDBC comparisons; macOS and image exchange remain open, with evidence in [environment blockers](bindings/requests/environment-blockers.md) and [B8 evidence](bindings/requests/evidence/b8-linux-vendor-evidence.txt).

**Verification snapshot (2026-12-16, Windows NT 10.0.26300 and Linux x86_64 Docker, JDK 21.0.11/21.0.13 Temurin, Maven 3.9.16, rustc/cargo 1.98.0/1.100.1, BoltFFI 0.32.1, Spring Boot 3.4.3 / Hibernate 6.6.8.Final / Flyway 10.20.1).**

- **Java build and tests (Windows and Linux).** `mvn test -DfailIfNoTests=false` passes **85 tests, 0 failures, 0 errors, 3 skipped** (the three disabled B3 engine reproducers) on both Windows and Linux. Linux ran in a disposable Docker image from `eclipse-temurin:21-jdk-jammy` + `rust:1-bookworm` + clang 14.0.6 + Maven 3.9.16 with `BUILD SUCCESS`. Suites include B2 corrections/driver/metadata/obligations (14+12+7+3), B3 Spring/Hibernate (2 pass, 4 run with 3 skipped), B4 (4), B5 parser/rework/process/metadata (3+11+4+5), B6/B8 (4+2), B7 loader/Maven example (4+1), and B1 (5). `mvn package -DskipTests` builds `trixdb-native`, `trixdb-jdbc`, `trixdb-flyway`, packaged Spring Boot application, benchmarks and B7 tooling.
- **Rust tests and lint.** `cargo test --manifest-path crates/trixdb-ffi/Cargo.toml` passes the B1 bridge test (1) on Windows and Linux. In `bindings/rust/trixdb-migrations`: `cargo test --locked --workspace --manifest-path ...` passes 9 integration tests and 1 real `build.rs` consumer test on both hosts; `cargo clippy --locked --workspace --all-targets --manifest-path ... -- -D warnings` is clean.
- **B7 Maven/Gradle.** `mvn -o -pl trixdb-migrations,trixdb-migrations-example -am test` passes 4 loader tests and 1 Maven packaged-resource test (also passes Linux), and `gradle -p bindings/gradle/trixdb-migrations-example --offline --no-daemon clean build` (Gradle 8.14.3, JDK 21) passes `verifyMigrationResources` and reports the packaged fingerprint. On Linux, system Maven 3.8.7 fails only because `exec-maven-plugin:3.7.0` requires Maven >=3.9.0; Maven 3.9.16 resolves it.
- **Native build and loading.** `bindings/java/scripts/build-native.ps1` (add `-Release`) and `bindings/java/scripts/boltffi-pack-clean.ps1` both pass on Windows without `/FORCE:MULTIPLE`; the latter runs unmodified `boltffi pack java --deny-skipped` through `msvc-cl-shim.c` converting `/WHOLEARCHIVE:<lib>` to an ordinary archive input (`Done in 9.6s`, DLL 47,390,720 bytes debug). `build-native.ps1 -Release` uses `/OPT:REF /OPT:ICF`, omits `/DEBUG`/`/PDB`, and reduces the DLL to 48,265,728 bytes (from 61,863,424) and the packaged app JAR to 57,749,665 bytes (from 60,784,352). On Linux, unmodified `boltffi pack java --deny-skipped` succeeded directly (`Done in 386.5s`, clang 14.0.6 required, `libtrixdb_ffi_jni.so`). `bindings/java/scripts/qualify-b8.ps1` and `qualify-b8.sh` verify packaged loading, missing/mismatched native failures (`expected 1 but loaded 99`), external `DriverManager` JAR consumption (`external-jdbc=ok`), and the packaged Spring Boot app. Upstream defect is tracked at https://github.com/boltffi/boltffi/issues/1116 and reproduced by `bindings/requests/boltffi-wholearchive/reproduce.ps1`.
- **Packaged Spring Boot application (Windows and Linux).** `bindings/java/trixdb-qualification-app/target/trixdb-qualification-app-0.1.0-SNAPSHOT.jar` runs from a clean temporary working directory: Flyway applies classpath migrations, Hibernate validates the schema, repository reads/writes succeed, and it prints `qualification-app=ok rows=3` with exit 0 and no Hikari eviction warning. `qualify-b8.ps1` and `qualify-b8.sh` run two independent JVM launches against the same `jdbc:trixdb:file:...` store; both print `qualification-app=ok rows=3`, proving persisted migration history and application rows across restarts.
- **Real vendor MySQL/Oracle comparison.** Disposable `mysql:8.4` (MySQL 8.4.13 Community Server, `mysql` 8.4.13, Connector/J 8.4.0) and `gvenzl/oracle-free:23-slim-faststart` (Oracle AI Database 26ai Free 23.26.4.0.0, `sqlplus`, OJDBC 23.5.0.24.07) containers were compared through `VendorCompare.java` with the same JDBC workflow as embedded TrixDB. Typed rows, transaction rollback/commit and batch update counts matched on both profiles. Bound `LIMIT ?` / `FETCH FIRST ? ROWS ONLY` succeeded on vendor (`ok rows=1`) and failed in TrixDB with engine request #3 errors; MySQL `SELECT DATABASE()` returned `trixdb_compare` vs TrixDB `null`; vendor product identity differs as expected (`MySQL/8.4.13`, Oracle 26ai banner vs `TrixDB/0.1.0`). Disposable containers/network/volume were removed after evidence capture.
- **Request reproducers and blockers.** `bindings/requests/b2-chunked-lob/run.ps1` reproduces the 5 MiB LONGBLOB single-batch/SerialBlob materialization gap for engine request #5; `bindings/requests/boltffi-wholearchive/reproduce.ps1` reproduces the MSVC LNK2005 defect; raw evidence is in `bindings/requests/evidence/b6-boltffi-pack-clean.txt` and `b8-linux-vendor-evidence.txt`; remaining blockers (macOS host, engine requests #2–#5, upstream issue #1116 pending, TrixDB network-listener/vendor-wire matrix) are recorded in `bindings/requests/environment-blockers.md`.
- **B5 dependency alignment.** `mvn -pl trixdb-flyway,trixdb-spring-test dependency:tree -Dincludes=org.flywaydb` resolves `flyway-core`, `flyway-mysql` and `flyway-database-oracle` all at `10.20.1`; `trixdb-jdbc` has no Flyway dependency.
- **Rust bridge source.** `crates/trixdb-ffi` remains a standalone workspace consuming only the public `trixdb` facade. Direct Cargo checks use the repository watchdog/queue; do not run Cargo and Maven against the same output concurrently.

### Milestone status

| Milestone | Status | Evidence and remaining gate |
|---|---|---|
| B1 | Closed | Clean generation/package loading, both dialects, file reopen, typed NULL, bind handles, rollback/commit, close; `TrixNative.ensureLoaded` ABI check; 5 Java tests + 1 Rust test |
| B2 | Closed for implemented scope; chunked LOB streaming open (engine request 5) | Accurate per-row JDBC batch receipts and failure accounting (including late duplicates), per-execution cancel tokens + timeout scheduler + poisoned-connection fencing, metadata from visible dictionaries with pattern escaping/principals/keys/indexes/FKs, direct-only fallback, stale handle reprepare, bounded fetch/cursor lifecycle, materialized Blob/Clob/NClob views, honest unsupported capabilities. Callable statements/OUT binds/multiple results are explicitly rejected and tested; chunked native LOB streaming is filed as request #5 with reproducer and proposed interface |
| B3 | Partially closed (engine requests 3, 4) | Same mapped Spring Boot application runs with `MySQLDialect`/`OracleDialect`, Hibernate schema creation/validation, CRUD, relationships, sequences, optimistic conflict and pool reset. Literal pagination is not counted as compatibility; real `Pageable` and Oracle `GenerationType.IDENTITY` fail in `B3BlockedRequirementsTest` (disabled reproducers) and are tracked below |
| B4 | Closed | Memory template capture, parallel fork isolation, child writes/DDL, sequence independence, cleanup and Flyway-seeded forks in `B4MemoryTemplateTest` and `B5MetadataAndFlywayTest` |
| B5 | Closed | Vendor `MySQLParser`/`OracleParser` and `OracleSqlScriptExecutor` reused; base history SQL inherited; exact metadata schema/table lifecycle; dedicated-connection row lock serializes concurrent migrators before history/empty history/later migration; DELIMITER, PL/SQL, baseline, repeatable checksums, partial DDL repair, old-shape history upgrade, duplicate/view-only/lookalike names, restricted-user foreign-schema migration refusal before history creation, sibling survival and file-backed independent JVM restarts pass for both profiles |
| B6 | Closed on Windows and Linux x86_64; upstream BoltFFI issue #1116 pending | Clean MSVC linking without global suppression; unmodified `boltffi pack java --deny-skipped` succeeds on Windows through local cl shim and directly on Linux with clang; release optimization (`48.3 MB`, ~0.48 s native load), fair prepared-batch allocation parity, measurements below; bounded fetch/batch assertions; cold-start, missing/mismatched native and packaged JAR loading checks |
| B7 | Independent tooling closed; engine image contract open (request 2) | Deterministic migration/config/dialect/seed/format-dependency fingerprints, stale/tamper rejection, Rust `build.rs` helper/consumer, bounded JDK classpath loader, Maven `generate-resources` and Gradle `Exec` packaging examples. No second image format was invented; engine image round trips/SQL equivalence/cold-start image comparison remain blocked |
| B8 | Windows+Linux and real vendor MySQL/Oracle JDBC comparison passing; macOS/image/engine-wire gates open | Full suite on Windows and Linux, two-JVM packaged Spring Boot file-reopen workflow on both, external JAR consumer on both, classloader reload with file reopen, connection churn, native failure/ABI checks, direct Rust vs JDBC comparison, and real MySQL 8.4.13 / Oracle 26ai Free vendor client comparisons. macOS host, portable image exchange (request #2), engine requests #3–#5 and TrixDB network-listener/vendor-wire matrix remain open with exact blockers in `bindings/requests/environment-blockers.md` |

**B6 transport evidence and optimizations.** `TransportBenchmark` (generated BoltFFI vs JDBC, MySQL profile, 200 measured mode/scenario rows) shows matching engine batch bytes and JNI call counts, with no per-cell JNI calls. Representative 1024-row narrow projection, `fetchSize=512`: 3 fetches (1024+empty EOF), 9 JNI calls, 39,853 engine bytes, ~572 µs/op (FFI, 82,870 wire bytes, 320,008 B allocated/op) vs JDBC ~569 µs/op (361,232 B allocated/op; difference includes `getBigDecimal` conversion in the harness loop). Wide 21-column 1024 rows, `fetchSize=512`: 3 fetches, 393,853 engine bytes, ~4.26 ms/op FFI vs ~4.21 ms/op JDBC. 10,000 rows at `fetchSize=512` uses 20 fetches/26 instrumented data-path crossings and 198,894 engine bytes. Fair prepared `UPDATE` batch benchmark (both modes build parameter objects each iteration) for 1024 rows: 1 direct FFI crossing vs 3 JDBC crossings (execute + cancellation-token bookkeeping), 299,472 vs 299,648 B allocated/op (~0.1% overhead), ~8.15 ms vs ~8.03 ms/op; JDBC batch execution now passes the queued list without copying and clears it after synchronous encoding. Direct Rust public-facade example (`crates/trixdb-ffi/examples/direct_rust_bench.rs`) on the same 1024-row narrow workload: 3 fetches, 39,853 engine bytes, ~0.54–0.58 ms/op. Release linker optimization (`/OPT:REF /OPT:ICF`, no `/DEBUG`/`/PDB`) reduced the DLL to 48,265,728 bytes and fresh-JVM cold start to wall ~1.82–1.91 s, in-main native load ~0.482–0.490 s (down from ~0.73–0.94 s), open/connect ~6.3–7.3 ms, first query ~9.2–9.8 ms.

**B6/B8 JDBC LOB and lifecycle notes.** `TrixLobSupport` exposes materialized JDK `SerialBlob`/`SerialClob`/`SerialNClob` snapshots with `free()` and bounded reads; Hibernate's startup LOB probes (`createClob/createBlob/createNClob`) no longer cause Hikari to evict the connection. Chunked streaming across JNI is explicitly open as engine request #5; the 5 MiB LONGBLOB reproducer shows one 5,242,880-byte batch/`SerialBlob` even with a 4 KiB fetch budget (`bindings/requests/b2-chunked-lob/README.md`). `TrixTransportMetrics` is opt-in instrumentation for data-path native crossings/fetch bytes. Connection churn (100 cycles with unclosed result sets closed by connection cleanup) returns `activeSessions()` to 0. Classloader reload from packaged classes reopens a file-backed store with persisted data.

**B7 artifact and loader contract.** `bindings/rust/trixdb-migrations` is a standalone Cargo workspace (no engine/`tnswire` dependency) exposing `MigrationInputs`, canonical manifest JSON (schema `trixdb-migrations-manifest` v1), `fingerprint`, `package`, `verify`, and `build_script::package_for_build_script` with `cargo:rerun-if-changed`. Java `trixdb-migrations` validates manifest shape, digests/fingerprint, path/order rules, bounded resource sizes and per-resource SHA-256; the packaged JAR retains `trixdb/migrations/manifest.json` plus staged files. Limitations: the Java classpath loader validates all manifest-listed resources but cannot enumerate arbitrary unlisted classpath files (the Rust `verify --package-dir` rejects extras); Maven/Gradle examples require `cargo` on `PATH` because they invoke the locked Rust CLI. No image file is emitted or consumed until request 2 lands.

**B6 Windows / BoltFFI defect and local wrapper.** The previous `LINK=/FORCE:MULTIPLE` workaround is resolved. Root cause: `trixdb_ffi.lib` embeds two identical copies of raw-dylib import objects (archive members named `api-ms-win-core-synch-l1-2-0.dll` and `bcryptprimitives.dll`), one set from Rust `std` and one from cargo `windows-link 0.2.1` (pulled by `sqlparser -> recursive -> stacker -> windows-sys 0.61.2`). BoltFFI 0.32.1's MSVC JNI link emits `/WHOLEARCHIVE:<staticlib>`; MSVC then sees duplicate `__IMPORT_DESCRIPTOR_api-ms-win-core-synch-l1-2-0` definitions (`LNK2005`) and `LNK1169`. The defect was reported upstream with archive analysis and reproducer: https://github.com/boltffi/boltffi/issues/1116 (local record: `bindings/requests/boltffi-wholearchive/README.md`; repro script: `reproduce.ps1`). A local MSVC `cl.exe` shim (`bindings/java/scripts/msvc-cl-shim.c`, invoked by `boltffi-pack-clean.ps1`) replaces `/WHOLEARCHIVE:<lib>` with the ordinary archive input `<lib>`; unmodified `boltffi pack java --deny-skipped` now succeeds on Windows through that path (`Done in 9.6s`) without `/FORCE:MULTIPLE` (raw evidence `bindings/requests/evidence/b6-boltffi-pack-clean.txt`). `build-native.ps1` remains the optimized release packaging path, and Linux `boltffi pack java --deny-skipped` succeeds directly with clang. The shim can be retired when upstream issue #1116 is fixed.

**B3 literal/reproducer distinction.** `B3BlockedRequirementsTest` contains disabled executable reproducers for the two open engine requests below. The passing `B3SpringHibernateTest` covers actual Hibernate mapped application behavior and literal JDBC pagination syntax only; the `AuditLog` fixture uses a sequence explicitly, not a substitute claimed for Oracle identity. `B5FlywayProcessTest` launches independent file-backed JVM processes; its ~30–40 s runtime is expected from those launches.

### Flyway override justification (remaining overrides only)

Base `Database` history SELECT/INSERT/UPDATE/DELETE/baseline SQL is inherited; redundant overrides were removed. Parser construction delegates to vendor `MySQLParser`/`OracleParser`, Oracle execution to `OracleSqlScriptExecutor`. The remaining overrides exist only for demonstrated TrixDB differences: `TrixDatabaseType` (URL/product discovery, dialect context from unwrapped connection/URL, SQL script executor factory); `TrixFlywayDatabase` (profile-aware quoting, `supportsDdlTransactions=false` because DDL implicitly commits, `ensureSupported` waived for TrixDB's own engine version, `catalogIsSchema=false`, `useSingleConnection=true`, Oracle empty-description off because `''` maps to NULL, `getRawCreateScript` MySQL `DEFAULT NOW()` because the engine rejects scalar `CURRENT_TIMESTAMP` default, Oracle vendor shape with plain `DROP TABLE` because `CASCADE CONSTRAINTS PURGE` is rejected, dedicated lock connection); `TrixFlywayConnection` (`getSchema()` instead of MySQL `SELECT DATABASE()` which returns NULL, schema switching via `setSchema`, dedicated-connection row-lock override because Flyway's table row lock cannot cover missing/empty history or implicit DDL commit, 60 s lock retry budget); `TrixFlywaySchema` (exact metadata existence/emptiness/object enumeration, ORACLE create/drop via user DDL, dependency-ordered clean, avoiding unsupported vendor dictionary queries); `TrixFlywayTable` (exact schema/table match, plain `DROP TABLE`, `doLock`/`doUnlock` delegated to the connection lock).

### Open engine requests

Keep the public facade boundary. Supply minimal executable reproducers and review the engine response before closing each request. Continue independent binding work while waiting.

| Request | Required behavior and consumer proof |
|---|---|
| 1. Diagnostic rendering | Expose a supported profile-aware conversion from `DbError` or `Fault` to `Diagnostic` preserving phase and nested context. Replace the duplicate [FFI vendor mapping](crates/trixdb-ffi/src/error.rs). Compare duplicate-key, conversion and syntax errors through Rust and JDBC |
| 2. Portable images | Storage owns [image import, validation and export](#5-portable-images-and-build-tooling) on the public database/template API. B7 input fingerprints, resource packaging and Rust/Maven/Gradle tooling are ready. Keep engine-dependent image import/export/validation/round trips, schema-only vs seeded history semantics, SQL equivalence and cold-start/mapped-image comparisons open until the public contract lands |
| 3. Bound pagination | Prepare ordered SELECTs with `LIMIT ?` and `FETCH FIRST ? ROWS ONLY`. Current observed prepare failures: MySQL `type mismatch: LIMIT must be a non-negative integer`; Oracle `type mismatch: FETCH FIRST must be a non-negative integer`. Reproducers are `B3BlockedRequirementsTest.mysqlBoundPaginationThroughSpringData` / `oracleBoundPaginationThroughSpringData` (disabled). Require real Spring Data `Pageable` through both profiles, reused handles with changing bounds and invalid-value tests |
| 4. Oracle identity | Hibernate 6.6.8 `GenerationType.IDENTITY` with `OracleDialect` on `id NUMBER GENERATED BY DEFAULT AS IDENTITY` fails with `org.hibernate.HibernateException: The database returned no natively generated values` (`B3BlockedRequirementsTest.oracleIdentityGenerationThroughHibernate`, disabled). Direct JDBC generated-key probe returned key `1` for `BY DEFAULT AS IDENTITY`, while engine `MutationResult.generated_id` was reported `None`; reconcile key retrieval/generated-id behavior and verify without substituting a sequence. MySQL identity through Hibernate passes |
| 5. Chunked LOB streaming | Add an opt-in bounded chunked binary/text LOB reader to the public facade (cursor-scoped `LobHandle`, `LobChunk`, `LobLimits`, `read_lob(handle, offset, max_bytes)`, early release; no SQL locator/fake persistence) and an FFI/JDBC adapter with one bounded JNI transfer per chunk, explicit close/free invalidation and limits. Reproducer: `bindings/requests/b2-chunked-lob/ChunkedLobProbe.java` shows a 5,242,880-byte LONGBLOB returned/batch-allocated whole with `fetch(1, 4096)` and JDBC materializing a 5 MiB `SerialBlob`. Proposed interface, lifetime and error semantics are in `bindings/requests/b2-chunked-lob/README.md` |

Additional observations for engine owners (worked around in bindings, not silently hidden): MySQL `SELECT DATABASE()` returns NULL and MySQL `USE DEFAULT` after switching to a non-default schema fails with `user does not exist: DEFAULT`; MySQL/Oracle dictionary identity flags (`IDENTITY_COLUMN`/`EXTRA`) are not populated, so JDBC metadata derives identity from the `ISEQ$$_...NEXTVAL` default expression; Oracle `LOCK TABLE` does not block concurrent inserts, while a row `FOR UPDATE` wait is the engine lock used by Flyway migration exclusion (default wait 5 s, Flyway retries within 60 s); MySQL Flyway history creation needs `DEFAULT NOW()` rather than vendor scalar `CURRENT_TIMESTAMP` default; Oracle `DROP TABLE ... CASCADE CONSTRAINTS PURGE` is rejected.

### Open binding obligations and qualification gaps

- Chunked LOB streaming across JNI is not implemented: FFI returns complete row values, so JDBC exposes bounded materialized `Blob`/`Clob`/`NClob` snapshots; true lazy streaming requires an engine/FFI chunked-value contract and remains an explicit obligation filed as engine request #5 in `bindings/requests/b2-chunked-lob/README.md`. Callable statements, OUT binds and multiple result sets are explicitly unsupported/rejected (`prepareCall`, metadata flags, `getMoreResults`) and tested.
- Upstream BoltFFI `/WHOLEARCHIVE` defect (https://github.com/boltffi/boltffi/issues/1116) is pending; unmodified `boltffi pack java --deny-skipped` is verified on Windows via `boltffi-pack-clean.ps1`/`msvc-cl-shim.c` and directly on Linux. Replace/remove the local shim once BoltFFI publishes a fix; `build-native.ps1` remains the optimized release path.
- Windows and Linux x86_64 host qualification now pass, including full Maven/Rust suites and packaged external consumers. macOS host qualification was unavailable on this host and remains open; do not claim macOS from Windows/Linux evidence. The TrixDB network-listener/vendor-wire matrix (separate engine/server scope) was not rerun.
- Real vendor MySQL 8.4.13 and Oracle 26ai Free server/client comparisons ran in disposable containers and matched typed rows, transactions and batch counts; bound pagination succeeds on vendors and remains open as engine request #3. Engine request 2 blocks B7 image exchange; requests #4/#5 remain open.
- Maven/Gradle B7 examples require a local `cargo` executable; output artifacts are local only (no push, publish or merge to `v2`).

## Independent campaign

Develop B1–B8 on `bindings` while the engine advances on `v2`. Engine waves describe when the engine team supplies or qualifies shared prerequisites. They do not delay work on this branch. Finish each available path end to end. If one requires a missing engine capability, keep the affected exit open and continue the other paths. Never substitute a mock database for application acceptance.

### Ownership and integration

| Owner | Writes | Boundary |
|---|---|---|
| Bindings lead | `crates/trixdb-ffi/`, `bindings/`, bindings-specific tests, packaging and build configuration, this plan | Own the bridge ABI, generated artifacts, Java APIs and integration branch. Coordinate the minimal workspace member and lockfile changes with the engine manifest owner |
| Engine team | `crates/trixdb/`, compiler, execution, dialects, catalog, storage, engine dependency rules and CI | Expose missing database operations through reviewed public types and methods. Keep JDBC, JNI and application framework dependencies out of the engine |
| Storage team | Portable image format, validation, export/import and shared mapping lifetime | Bindings own resource packaging, Java import and build-tool integration over the public API. Never decode private storage bytes in Java |

1. Verify the checkout is on `bindings`. The starting workspace resolves `../tnswire` even when listeners are disabled. The clean commit `b17cff6c54f06025a0bb4ace2e47c4018aeb5d34` contains the exact historical patch over `b80b461`. Use it without reapplying the patch. On a new machine, fetch that revision from [tnswire](https://github.com/Levyks/tnswire) into a dedicated adjacent checkout. Once a newer engine baseline has an accepted pin, reproduce that pair instead. Do not adopt an unreviewed worker tip.
2. Use the public facade as a downstream Rust consumer. For a missing operation, record a minimal reproducer, expected result, proposed signature, ownership and lifetime, error semantics and affected milestone here. Give the engine supervisor the request through the normal handoff. Keep known failures reproducible, separate engine defects from bridge defects and remove resolved requests after verification.
3. At coherent integration points, inspect stable `v2` commits. Merge a reviewed passing revision into `bindings` when needed. Never merge unreviewed wave branches. Preserve local commits and generated-source provenance. Reconcile dependency pins and repeat the native smoke, affected Java tests and a clean consumer check before advancing the recorded base.
4. Keep fixtures, build outputs and ports isolated. Run focused checks per working slice and integration checks per milestone. Keep native builds in the [verification queue](AGENTS.md#verification-cadence). Coordinate exclusive timings with the engine team. Leave the release stress pass and soak to the engine release owner.

## Milestones

The sections below supply the implementation details. These are the acceptance gates. A milestone closes only on the integrated branch with the commands, dependency versions, fixtures and observable results recorded. A generated interface or an example that only compiles is insufficient.

| ID | Deliverable | Demonstrate before accepting |
|---|---|---|
| B1 | BoltFFI and native Java API | Pin generator and runtime. Build from clean inputs. A Java process opens real memory and file databases, binds two different keys on one prepared handle, observes a typed NULL and an error, rolls back, commits, reopens and closes. Exercise both profiles. Inspect the dependency closure for internal imports and listeners |
| B2 | JDBC driver and DataSource | Discover the driver from an external JAR. Use DriverManager and DataSource. Verify parameter metadata, types, batches, result lifetimes, generated keys, cancellation, savepoints, autocommit transitions, late errors and stable exception mapping. Test independent and shared databases |
| B3 | Hibernate, Spring Boot and pooling | Run the same mapped application with explicit MySQL and Oracle dialects. Check actual emitted SQL, schema validation, CRUD, paging, ID generation, rollback, locks, optimistic conflict and pool reset. Exercise the released JDBC surface without an ORM-specific SQL rewrite |
| B4 | JVM memory templates | Capture once after committed SQL setup. Prove parallel fork isolation, child writes and DDL, sequence independence, template lifetime and cleanup. Repeat with Flyway seeds after B5 |
| B5 | Metadata and migrations | Compare visible JDBC metadata to engine catalog behavior under multiple users. Exercise real Flyway migrate, validate, upgrade, failed migration recovery and repeated startup. Verify a second application instance sees the committed schema. Add an adapter only for a demonstrated discovery or behavior gap |
| B6 | Transport efficiency and distribution | Compare generated values and bounded batches, record JNI calls, bytes, allocations, cold start and end-to-end latency. Qualify native loading and ABI mismatch handling in clean Java and Spring applications. Package runtime and platform artifacts locally |
| B7 | Portable images and build tools | Consume the engine's public image contract. Generate from migrations with Rust, Gradle and Maven. Validate SQL equivalence, provenance, stale/corrupt image rejection, cold start and mapped alternatives. Until the contract lands, work on reproducible migration inputs and resource packaging without inventing a second format |
| B8 | Integrated qualification | Repeat the [release checks](#release-checks) on the chosen engine and binding revisions. Compare driver observations with the direct Rust facade and real vendor clients. Report supported configurations and unresolved gaps. Prepare reviewable local artifacts and an integration recommendation |

**Scheduling.** Begin with a small B1 path. After the first real Java lookup, keep one owner on native lifetime and errors, one on JDBC and one on independent application fixtures as capacity allows. B2 needs B1's callable API. B3 and B5 share B2's metadata and transaction behavior. B4 can start directly after B1. B6 measurement needs functioning consumers. B7 packaging can proceed independently of B3. B8 needs the integrated results. Keep one implementation for each contract.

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
