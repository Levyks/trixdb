# Embedded & Network Architecture Decisions

This document records the architectural decisions made for **TrixDB** as both:
1. A reusable, multi-dialect open-source embedded + network database engine (`Oracle` + `MySQL`), and
2. A plug-and-play simulator backend where an embedded Rust application writes canonical tables in one fixed dialect and exposes read-only compatibility views over an Oracle (`tnswire`) or MySQL wire listener.

---

## 1. One Database, Multiple Dialect Views

* **Single canonical store & catalog:** Storage (`trixdb-storage`), canonical data types (`trixdb-core`), and the committed catalog (`CatalogState`) are dialect-neutral. There is no separate database or synchronization layer per dialect.
* **Live cross-dialect visibility:** Any row committed by an embedded session (whether Oracle or MySQL dialect) is immediately visible via standard MVCC snapshots to network sessions connecting over Oracle TNS (or the future MySQL wire server).
* **No 3rd "generic" dialect:** Dialect stays explicit (`Dialect::Oracle` | `Dialect::MySql`) and selectable per session (with configurable default on `Database`). A 3rd dialect would invent non-standard edge semantics (`''` vs `NULL`, `||`, date math, division) without existing user intuition or test oracles.

## 2. Simulator Topology (Company Use Case)

When simulating a dual-backend application (which runs against either Oracle or MySQL per client deployment):

* **Embedded application dialect = fixed `MySQL`:**
  * Rust strings map 1:1 without Oracle's `""` -> `NULL` coercion surprises.
  * Clean `LIMIT / OFFSET`, distinct `DATE` vs `DATETIME`/`TIMESTAMP`, no `FROM DUAL`.
  * Internal tables (`sim.*`) including interval partitioning and retention rules remain identical regardless of which protocol is exposed over the network.
* **Exposed network interface = per-mode compatibility views:**
  * **Oracle mode:** An Oracle session executes `views_oracle.sql` on startup over the shared `Database` (using exact `CAST(... AS NUMBER(p,s))`, `DATE`, `VARCHAR2`, and `NULLIF(col, '')` where legacy Oracle apps expect empty-is-NULL), and `trixdb-server-tns` listens in read-only mode.
  * **MySQL mode:** A MySQL session executes `views_mysql.sql` on startup over the same `sim.*` tables, and the future MySQL wire listener serves those views in read-only mode.

## 3. Non-Negotiable Cross-Dialect Invariants

1. **`ViewDef` preserves defining dialect (`ViewDef.creation`):** A view created in an Oracle session always re-parses and binds its query body under Oracle semantics (`NVL`, `TO_CHAR`, `'' == NULL`, etc.), even when queried by an embedded MySQL session — and vice versa.
2. **Consistent unquoted identifier resolution:** Unquoted names fold cleanly so a view created in an Oracle session cleanly resolves tables created by an embedded MySQL session (with dictionary views `USER_*`/`ALL_*`/`INFORMATION_SCHEMA` formatting metadata accurately for each client dialect).
3. **Empty string `''` -> `NULL` is an input-boundary rule:** Storage never mangles stored values across dialects; Oracle sessions coerce bound/literal `''` inputs at entry, while MySQL sessions preserve `""` cleanly.
4. **Driver metadata fidelity via views:** Exact `NUMBER(p, s)`, `DATE`, and `TIMESTAMP` types allow compatibility views over canonical tables to present indistinguishable describe metadata to JDBC, ODP.NET, and `python-oracledb`. (`ALL_TAB_COLUMNS` / `USER_TAB_COLUMNS` must include both tables and views.)

## 4. Network Read-Only Defense in Depth

* `TnsOptions::read_only: bool` (and future `MysqlOptions::read_only: bool`) enforces a listener-level read-only boundary rejecting DML, DDL, and account DDL while permitting `SELECT`, `COMMIT`, `ROLLBACK`, `ALTER SESSION`, and `EXPLAIN`.
* Layered on top of catalog privilege isolation (`APP`/`sim` user owns real tables; legacy wire user receives `CREATE SESSION` + `SELECT` only on the compatibility schema/views).

## 5. Docker-Style Bootstrap Admin Auth (No Plaintext Passwords)

* **Zero plaintext password persistence:** `CREATE USER ... IDENTIFIED BY ...` and `ALTER USER ... IDENTIFIED BY ...` derive and persist protocol verifiers (`PasswordVerifiers` containing Oracle 11g + 12c and MySQL `mysql_native_password` + `caching_sha2_password` verifiers).
* **`tnswire` verifier-native authentication:** `CredentialSource::secret_for(&user) -> Option<AuthSecret>` accepts either `AuthSecret::Password(String)` or `AuthSecret::Verifier(PasswordVerifier)` so TNS login verification runs O5LOGON (11g/12c) directly against stored verifiers with constant-time checks.
* **Docker-style bootstrap admin:** `bootstrap_admin: Option<(String, String)>` creates the initial superuser with stored verifiers **only if missing on a fresh database**. On reopen of an existing database, persisted catalog users and `ALTER USER` password rotations win (never overwritten).
* **Unified login path:** Every network client (bootstrap admin and post-created DB users) authenticates against stored verifiers and opens an `Engine::login_user` session subject to `CREATE SESSION` (`ORA-01045`) and object/system privileges. Explicit `Credentials` fallback remains an opt-in development/test convenience.
