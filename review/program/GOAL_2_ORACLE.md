# Goal 2 — Differential Testing, Exact Types, Oracle SQL/PLSQL & Embedded MySQL Proof

> **Prerequisite:** [GOAL_1_ARCHITECTURE.md](GOAL_1_ARCHITECTURE.md) complete (sync core, modular `LogicalPlan` IR, `RowBuf` executor, audit repairs green).
> **Authoritative requirements:** [FINISH.md](../oracle/FINISH.md) §§1, 3, and 4, plus Part 1 (Waves 2–4) and Part 2 (PostgreSQL roadmap) of [DIALECTS_TYPES_AND_FUNCTIONS.md](DIALECTS_TYPES_AND_FUNCTIONS.md) (Wave 1 type aliases & shared scalar functions land in Goal 1).

## Scope
1. **Independent differential test system (`FINISH.md` §1):**
   * Driver smoke suite (`ojdbc8`, `ojdbc11`, `python-oracledb`, ODP.NET, `oracle-rs`).
   * Neutral differential runner comparing disposable Oracle (XE 11 / 23.x), TrixDB memory, `redb`, and TNS.
   * Port `../sybil/tests/corpus` Oracle-facing cases + held-out randomized workloads.
2. **Exact types, catalog, sessions & lazy sysrels (`FINISH.md` §3):**
   * Exact Oracle `NUMBER` (fast small-value representation + full 38-digit precision/scale/exponent, room for MySQL unsigned & `DECIMAL`).
   * Distinct temporal types (`DATE`, `TIMESTAMP(p)`, `TIMESTAMPTZ`).
   * P3 persisted namespace/owner/principal/object identities, grants/roles, `USER`, `SYS_CONTEXT`, `ALTER SESSION`, Oracle `READ COMMITTED` statement snapshots + `FOR UPDATE` / `NOWAIT` / `SKIP LOCKED`.
   * Lazy snapshot-backed `sysrel` providers (no plan-time full dictionary materialization).
   * Embedded MySQL dialect proof (`INFORMATION_SCHEMA.*`, `SHOW TABLES/COLUMNS/CREATE TABLE`, MySQL temporal & NULL rules).
3. **General Oracle SQL, dictionary & PL/SQL (`FINISH.md` §4):**
   * `(+)` outer-join AST lowering cleanly implemented on the separated `LogicalPlan` pipeline.
   * `WITH` (CTEs), derived tables, correlated scopes, set operations, `ROWNUM`, `OFFSET/FETCH`, analytic `ROW_NUMBER`/`RANK`/`DENSE_RANK`, full Oracle scalar/date/conversion functions.
   * `CHECK` and foreign-key enforcement, named constraints, `ALTER TABLE`, synonyms, comments, `RAW`/LOB declarations.
   * Full `USER_`/`ALL_`/`DBA_` and `V$` views backed by real catalog/session state.
   * Staged PL/SQL (anonymous blocks, control flow, exceptions, `SELECT INTO`, `IN/OUT/IN OUT`, `SYS_REFCURSOR`, `RETURNING INTO`, `DBMS_OUTPUT`, `DBMS_METADATA.GET_DDL`, real `GATHER_TABLE_STATS`).

## Exit Criteria
* All `FINISH.md` §§1, 3, 4 rows verified in [ACCEPTANCE.md](../oracle/ACCEPTANCE.md) with independent differential evidence.
* Zero client-specific SQL hacks or fabricated metadata.
