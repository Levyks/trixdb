# Oracle compatibility program — dependency-ordered implementation plan

Authority: the `/goal` text of the Oracle-compatibility program. This plan is
the executable decomposition; PROGRESS.md is the resumable evidence ledger,
COMPATIBILITY.md the feature matrix, CLIENTS.md the real-client evidence,
PERFORMANCE.md the measurement record.

Reference target: Oracle 19c SQL and client behavior (11g-era applications
retained). Differential reference: real disposable Oracle (gvenzl/oracle-xe /
oracle-free containers); exact server version recorded per result.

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
P8 performance obligations (goal §11) ◄── continuous, parallel        │
  P8.1 per-statement overhead: 85-90% inside execute_statement       │
       (measured — see PERFORMANCE.md); continue decomposition       │
  P8.2 E9c borrowed decoding; file join probe; J3 key-streaming      │
  P8.3 metadata-heavy session performance (IDE introspection cost)   │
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
