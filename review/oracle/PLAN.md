# Oracle compatibility program — dependency-ordered implementation plan

Authority: the `/goal` text of the Oracle-compatibility program. This plan is
the executable decomposition; PROGRESS.md is the resumable evidence ledger,
COMPATIBILITY.md the feature matrix, CLIENTS.md the real-client evidence,
PERFORMANCE.md the measurement record.

Reference target: Oracle 19c SQL and client behavior (11g-era applications
retained). Differential reference: real disposable Oracle (gvenzl/oracle-xe /
oracle-free containers); exact server version recorded per result.

## Architecture invariants (mandated 2026-06 session, binding on all phases)

TrixDB is a MULTI-DIALECT, MULTI-PROTOCOL embedded engine. Oracle is the
first comprehensive compatibility target; MySQL is a planned subsequent
target. Oracle compatibility must not turn the shared engine into an
inherently Oracle-specific database. Binding rules:

1. SYSTEM RELATION FRAMEWORK: dialect-neutral framework owns registration,
   resolution, typed column descriptors, projection/predicate pushdown,
   streaming row production, transaction-consistent snapshots, session
   context, visibility filtering, cancellation/budgets. Oracle USER_/ALL_/
   DBA_/SYS./V$ naming lives inside the Oracle provider only; equivalent
   extension point serves future MySQL INFORMATION_SCHEMA/performance_schema/
   SHOW. No Oracle dictionary names or SYS lookup logic in the generic
   planner. No SQL-string translation or interception.
2. ONE CANONICAL CATALOG: single dialect-neutral metadata store; dialect
   providers derive representations from it. No duplicated Oracle-shaped
   and MySQL-shaped metadata. Authentication identity, authorization
   principal, object ownership, namespace and current schema are separable
   concepts — Oracle's schema-equals-user is NOT universal. Identifiers
   preserve spelling/quoting information; Oracle uppercase folding must not
   be irreversibly baked into storage identity.
3. DIALECT ARCHITECTURE: dialect-specific — grammar extensions, name
   resolution, functions/overloads, implicit conversions, empty-string,
   NULL ordering, numeric/temporal semantics, identifier folding, DDL
   syntax/rendering, session settings/NLS, dictionary providers, procedural
   frontend, transaction defaults/policies, error mappings. Shared —
   canonical types, catalog, logical/physical operators, optimizer,
   expression execution, system relation framework, storage, MVCC, index
   maintenance, constraint machinery, transaction coordination,
   cancellation/budgets. Dialect behavior resolves at parse/bind/plan time
   into typed semantic configuration and bound operators; no per-row
   dynamic dialect dispatch; no two execution engines. Cohesive modules
   first, crate extraction only where dependency direction justifies it.
4. TYPES/TRANSACTIONS: extended numeric representation accommodates MySQL
   DECIMAL/unsigned as well as Oracle NUMBER with efficient small-value
   representation. Canonical temporal representations preserve the differing
   precision/timezone/calendar semantics of Oracle DATE/TIMESTAMP vs MySQL
   DATE/DATETIME/TIMESTAMP — never permanently equated. Isolation levels are
   explicit engine capabilities + dialect policies; Oracle READ COMMITTED
   must not globally replace existing snapshot isolation. Prepared-plan
   cache fingerprints include every semantic setting affecting compilation
   or execution.
5. MYSQL ARCHITECTURAL PROOF (no MySQL networking): real embedded MySQL
   metadata provider on the shared framework — information_schema.SCHEMATA/
   TABLES/COLUMNS/STATISTICS/TABLE_CONSTRAINTS/KEY_COLUMN_USAGE/VIEWS plus
   SHOW TABLES/COLUMNS/CREATE TABLE — with cross-dialect visibility tests.
   This exists to prove reusability while refactoring remains inexpensive;
   it is not the start of a full MySQL program.
6. PERFORMANCE OBLIGATIONS PRESERVED (tracked individually below, never
   merely "queued" as a group): dialect abstraction, catalog providers,
   extended types and transaction policies must be measured for overhead.
   The default embedded engine stays lightweight — no paying for Oracle
   dictionary/procedural infrastructure when unused.

## Phase ordering and dependencies

```
P0 harness foundations ──────────────────────────────────────────────┐
  P0.1 oracle/ ledger artifacts (this file set)                      │
  P0.2 real-driver probe harness (Java thin drivers, python, dotnet) │
  P0.3 differential SQL harness skeleton (TrixDB mem/file first,     │
       Oracle/DbSaci lanes as containers allow)                      │
         │                                                          │
P1 wire correctness (goal §3) ◄── depends on P0.2                   │
  P1.1 reproduce ojdbc error-decode hang with real driver            │
  P1.2 req_seq echo + error-framing repair, per-driver matrix        │
  P1.3 error-then-reuse matrix across all available drivers          │
  P1.4 E6 remainder: real-client cancellation, EOF, memory, shutdown │
         │                                                          │
P2 SQL compatibility core (goal §6) ◄── mostly independent of P1     │
  P2.1 NOT NULL ENABLE + Oracle constraint DDL syntax acceptance     │
  P2.2 scalar subqueries / derived tables / nested scopes            │
  P2.3 TRUNC(datetime), temporal functions, Oracle date arithmetic   │
  P2.4 ROWNUM + nested pagination (Oracle10gDialect shapes)          │
  P2.5 DISTINCT/ORDER BY alias resolution, set ops, IN/EXISTS NULLs  │
  P2.6 analytic ROW_NUMBER/RANK/DENSE_RANK                           │
         │                                                          │
P3 session model (goal §4) ◄── independent                           │
  P3.1 identity separation: authenticated/session/current schema     │
  P3.2 USER, SYS_CONTEXT('USERENV',...), ALTER SESSION               │
  P3.3 NLS session settings, format behavior                         │
  P3.4 transaction semantics audit vs Oracle READ COMMITTED          │
         │                                                          │
A0 dialect/system-relation architecture — mandated NOW, before the
  Oracle dictionary grows further:
  A0.1 dialect-neutral system relation framework module (registration,
       resolution, pushdown, streaming, snapshots, budgets)
  A0.2 Oracle dictionary provider moved behind the framework; the planner
       loses all Oracle-name/SYS-specific lookup logic
  A0.3 MySQL proof provider: information_schema 7 relations + SHOW
       TABLES/COLUMNS/CREATE TABLE (no networking)
  A0.4 cross-dialect tests: object identity visibility, name leakage both
       directions, DDL propagation, fork/reopen metadata, prepared-plan
       fingerprint dialect isolation
  A0.5 canonical catalog audit: identifier spelling/quoting preservation,
       identity/ownership/namespace separation, numeric/temporal
       representation review vs invariant 4 — gaps become tracked items

P4 data dictionary (goal §5) ◄── depends on P3.1 (ownership),        │
                                 feeds everything below              │
  P4.1 dictionary provider architecture (relational, binder-visible) │
  P4.2 USER_/ALL_/DBA_ core families (TABLES/COLUMNS/OBJECTS/        │
       INDEXES/CONSTRAINTS/SEQUENCES/VIEWS/SYNONYMS/COMMENTS)        │
  P4.3 V$/NLS/PRODUCT_COMPONENT_VERSION/GLOBAL_NAME relations        │
  P4.4 catalog persistence extensions (declared types, defaults,     │
       comments, timestamps, stable object ids)                      │
  P4.5 DBMS_METADATA.GET_DDL + round-trip validation                 │
         │                                                          │
P5 JDBC metadata acceptance (goal §8 harness side) ◄── needs P1+P4   │
  P5.1 DatabaseMetaData suite (getSchemas/getTables/getColumns/      │
       getPrimaryKeys/getImportedKeys/getIndexInfo/getTypeInfo...)   │
  P5.2 IDE introspection capture + general regression extraction     │
  P5.3 DataGrip acceptance (GUI gate; unverified if license absent)  │
  P5.4 DBeaver acceptance                                           │
         │                                                          │
P6 application acceptance (goal §9) ◄── needs P1+P2+P4+P5            │
  P6.1 Oracle baseline of abstraction.mdc (32 tests, 4 classes)      │
  P6.2 TrixDB run with only connection-bootstrap redirection         │
  P6.3 incompatibility triage -> general feature work (never         │
       application-specific)                                        │
  P6.4 holdout validation on unrelated generated workloads           │
         │                                                          │
P7 PL/SQL staged (goal §7) ◄── after P6.2 triage reveals priorities  │
  P7.1 anonymous blocks + variables + control flow + exceptions      │
  P7.2 SELECT INTO, procedure invocation, OUT params, CallableStmt   │
  P7.3 SYS_REFCURSOR, RETURNING INTO, DBMS_OUTPUT, DBMS_METADATA     │
         │                                                          │
P7 wire slices reordered ahead: P7a engine DONE (d191779). The
  driver-critical path is P7b contract -> P7c wire encode/fetch ->
  P7d MetaProbe verification, then P5 metadata acceptance.

P8 performance obligations — continuous, parallel; each item individually
  tracked, none dropped or merely queued by compatibility work:
  P8.1  per-statement overhead decomposition + optimization (85-90% inside
        execute_statement — measured, see PERFORMANCE.md)
  P8.2  E9c borrowed decoding
  P8.3  file-backed join probe decomposition
  P8.4  J3 key-streaming ordered merge
  P8.5  cost-based join selection
  P8.6  full J4 acceptance sweeps
  P8.7  remaining bulk-write optimization
  P8.8  multi-writer scaling
  P8.9  pinned-reader and retained-memory measurements
  P8.10 commit pipeline and GC tail latency
  P8.11 remaining previous release verification gates
  P8.12 final independent SQLite comparison + subsequent hotspot profiling
  P8.13 metadata-heavy session performance (IDE introspection cost)
  P8.14 dialect-abstraction/provider/type/transaction-policy overhead
        measurement (mandated with A0) plus dedicated optimization phase
        after major compatibility work; the goal is NOT complete with any
        of these merely queued or described.
```

## Hard-rule operationalization

- No application-specific or IDE-specific SQL interception, ever.
  Incompatibilities become *general* grammar/binder/executor features.
- No fake dictionary rows: implemented relation = real schema + real
  semantics; unimplemented object families are documented gaps, and an empty
  relation is only legitimate when the underlying category is genuinely empty.
- ALTER SESSION settings are acknowledged only when their effects are
  implemented or documented as harmless protocol no-ops.
- Every cargo invocation through `python -B review/roadmap/check.py`.
- Real-driver evidence required before marking any wire item complete.

## First concrete actions (this session)

1. Commit this artifact set.
2. P0.2: verify locally available drivers — `sybil/clients/java/lib/ojdbc11.jar`
   exists; temurin JDKs installed; locate/download ojdbc8 21.1.0.0 (the exact
   version of the hanging application) — check whether network/maven is
   available; python oracledb and ODP.NET probe lineage exist in sybil.
3. P1.1: build the error-path reproduction: TrixDB TNS listener + real ojdbc
   thin driver + deliberately invalid SQL, bounded by external timeout.
   Capture whether the driver hangs decoding the error.
4. P1.2 hypothesis already recorded in wire.rs comments: `req_seq` documented
   as "must echo the request's TTC seq" but `build_error_response_at` passes 0
   for both req_seq and cursor_id on the JDBC path — server.rs::write_error_response
   receives req_seq yet drops it on the non-OCI path. Treat as hypothesis;
   verify against real driver behavior before/after repair.
