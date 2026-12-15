# Oracle compatibility coverage matrix

Statuses: `verified-equivalent` `implemented-unverified` `partial` `unsupported` `incompatible` `infrastructure-blocked`

Every row needs: oracle reference behavior (server version), trixdb behavior,
test reference, next action. Rows are added as evidence accrues — this is the
initial seed from known problem statements and prior-program knowledge, NOT a
claim of coverage.

## DDL

| ID | feature | status | evidence/notes |
|---|---|---|---|
| DDL-NN-ENABLE | `NOT NULL ENABLE` / `ENABLE VALIDATE` constraint-state suffixes | implemented-unverified | trixdb 3fe207a: ENABLE/VALIDATE blanked position-preservingly in anchored DDL items, retry-parse; semantically exact (always-enforced). DISABLE/NOVALIDATE/DEFERRABLE/RELY fail honest unsupported. Driver-verified ojdbc8 ErrMatrix ddl-not-null-enable. Unit tests parser.rs; known limit: invalid-Oracle false-accept possible in anchored items (documented) |
| DDL-NAMED-CONS | named constraints all types | partial | declared PK/UNIQUE names now captured and persisted as object names (session 2); FK/CHECK rejected honest-unsupported at DDL; DISABLE/NOVALIDATE states unsupported |
| DDL-ALTERTABLE | ALTER TABLE variants | partial | |
| DDL-VIEW-REPLACE | CREATE OR REPLACE VIEW | implemented-unverified | |
| DDL-SEQUENCE | sequences | implemented-unverified | currval/nextval exist per prior program |
| DDL-SYNONYM | public/private synonyms | unsupported | |
| DDL-COMMENT | COMMENT ON TABLE/COLUMN | unsupported | |
| DDL-TYPES | Oracle type declarations (NUMBER(p,s), VARCHAR2 byte/char semantics, TIMESTAMP variants, CLOB/BLOB, RAW) | partial | rust_decimal domain narrower than NUMBER — audit required (goal §6) |

## Queries

| ID | feature | status | evidence/notes |
|---|---|---|---|
| Q-DERIVED | derived tables/inline views | implemented-unverified | |
| Q-SCALAR-SUB | scalar subqueries | unsupported-or-partial | known issue entry point from app acceptance |
| Q-CORRELATED | correlated subqueries | unsupported-or-partial | |
| Q-EXISTS | EXISTS/NOT EXISTS | implemented-unverified | |
| Q-IN-NULL | IN/NOT IN NULL semantics | implemented-unverified | Oracle NOT IN empty-set semantics |
| Q-CTE | common table expressions | implemented-unverified | |
| Q-SETOPS | UNION/UNION ALL/INTERSECT/MINUS | implemented-unverified | |
| Q-ROWNUM | Oracle ROWNUM semantics incl. nested pagination (Oracle10gDialect) | partial | ROWNUM infrastructure exists; nested pagination shapes unverified |
| Q-OFFSET-FETCH | OFFSET/FETCH | implemented-unverified | |
| Q-ANALYTIC | ROW_NUMBER/RANK/DENSE_RANK windows | partial | |
| Q-FUNCS | CASE/DECODE/NVL/NVL2/COALESCE/NULLIF | implemented-unverified | |
| Q-PLUSJOIN | legacy (+) outer joins | unsupported | |
| Q-HIERARCHICAL | CONNECT BY | verified equivalent (core semantics) | XE 11-verified semantics; driver-verified ODP.NET 20/20; PRIOR-in-projection/CONNECT_BY_ROOT/SYS_CONNECT_BY_PATH/ORDER SIBLINGS BY unsupported — honest errors |
| Q-DISTINCT-ORDER | DISTINCT alias resolution with qualified ORDER BY | partial | known issue entry point |

## Functions/values

| ID | feature | status | evidence/notes |
|---|---|---|---|
| F-TRUNC-DT | TRUNC(datetime) | partial-or-missing | known issue entry point |
| F-TO-X | TO_DATE/TO_CHAR/TO_TIMESTAMP/TO_NUMBER | partial | |
| F-SYSDATE | SYSDATE/SYSTIMESTAMP/CURRENT_* | implemented-unverified | |
| F-DATEARITH | Oracle date arithmetic (date + number) | implemented-unverified | |
| F-EMPTY-STR | empty-string-is-NULL semantics | implemented-unverified | prior program notes wire-conversion edge |
| F-NUMBER | exact Oracle NUMBER domain | partial | rust_decimal 28-29 digits vs Oracle 38-40 — extended decimal required (goal §6) |
| F-TEMPORAL | DATE time-of-day, TIMESTAMP precision, TZ | partial | audit required |
| F-JSON | `JSON` type, `JSON_VALUE`/`JSON_QUERY`/`JSON_EXISTS`; MySQL `JSON_EXTRACT`, `->`, `->>` | partial | dot, index and wildcard paths only; no `RETURNING`/`ON ERROR`/wrapper clauses, no filters; JSON columns cannot be keys; tests `dialect_types` |
| F-LTZ | `TIMESTAMP WITH LOCAL TIME ZONE` | partial | stored in UTC, shown in the session's fixed offset (no named zones); described to TNS clients as plain `TIMESTAMP` |
| F-MYSQL-TYPES | `UUID`, `UNSIGNED`, `ENUM` | partial | `UUID` is held as text; `ENUM` sorts by declaration in `ORDER BY` but compares by spelling |
| F-UPSERT | `ON DUPLICATE KEY UPDATE`, `REPLACE INTO`, `INSERT IGNORE`, `AUTO_INCREMENT`, `LAST_INSERT_ID` | partial | MySQL dialect only; `AUTO_INCREMENT` only in `CREATE TABLE`; `IGNORE` skips duplicates only |

## Session/identity

| ID | feature | status | evidence/notes |
|---|---|---|---|
| S-USER | USER identity expression | unsupported-or-partial | |
| S-SYSCTX | SYS_CONTEXT('USERENV',...) | unsupported | |
| S-CURSCHEMA | ALTER SESSION SET CURRENT_SCHEMA | unsupported | |
| S-NLS | NLS session parameters | unsupported | |
| S-TXN | Oracle READ COMMITTED statement consistency | partial | default for Oracle sessions; row, key and unique-value locks with a fixed 5 s wait (Oracle waits without limit) |
| S-FORUPDATE | SELECT FOR UPDATE / NOWAIT / SKIP LOCKED | unsupported | |

## Dictionary

| ID | feature | status | evidence/notes |
|---|---|---|---|
| DICT-USERS | ALL_USERS / USER_USERS | partial | trixdb session-2: users derive from schemas owning objects + session user (implicit-schema model, documented); sorted-ordinal user ids; ACCOUNT_STATUS=OPEN real for connected user; CREATED/tablespaces NULL (no infra). DRIVER-VERIFIED: ojdbc8 getSchemas passes end-to-end. tests/dictionary.rs |
| DICT-OBJECTS | ALL_OBJECTS / USER_OBJECTS | partial | real objects: tables/indexes/views/sequences with tagged composite OBJECT_ID (documented encoding: type<<48|scoped bits — storage counters are per-type); STATUS=VALID real; CREATED/LAST_DDL_TIME/TIMESTAMP NULL pending catalog extension. 11g-core column subset only |
| DICT-SEQUENCES | ALL_SEQUENCES / USER_SEQUENCES | partial | real increment/min/max/cycle; CACHE_SIZE=0/ORDER_FLAG=N honest; LAST_NUMBER NULL — needs runtime sequence store wiring (next action) |
| DICT-IND-COLUMNS | ALL_IND_COLUMNS / USER_IND_COLUMNS | partial | real positions/columns/ASC-DESC/CHAR_LENGTH; tested |
| DICT-RESOLUTION | dictionary name resolution | implemented-unverified | public-synonym semantics: unqualified resolves from any schema, SYS.xxx qualified resolves, other-schema does not; user objects shadow |
| DICT-CONSTRAINTS | ALL_CONSTRAINTS / ALL_CONS_COLUMNS (+USER_) | partial | real PK/unique rows, DRIVER-VERIFIED getPrimaryKeys green. Declared-name capture fixed (wrapper-level). Partials: unique-index-vs-constraint indistinction, no FK/CHECK (engine rejects them at DDL), SEARCH_CONDITION/R_* NULL |
| DICT-TAB-COLUMNS-FULL | full reference column set for ALL_TAB_COLUMNS (DATA_PRECISION/SCALE, DATA_DEFAULT, CHAR semantics) | partial | 7-column subset exists; expansion needed for IDE introspection |
| DICT-TABLES-FULL | full reference column set for ALL_TABLES (~50 cols) | partial | 3-column subset exists; SELECT-column references from IDEs will fail on missing columns |
| D-CORE | USER_/ALL_ TABLES,COLUMNS,OBJECTS,INDEXES,CONSTRAINTS,SEQUENCES,VIEWS | partial | virtual tables exist, small set; relational provider required (goal §5) |
| D-V$ | V$VERSION/V$DATABASE/V$INSTANCE/V$SESSION/V$PARAMETER | unsupported | |
| D-MISC | DUAL, DICT, CAT, PRODUCT_COMPONENT_VERSION, NLS_*, GLOBAL_NAME, SESSION_PRIVS/ROLES | partial | DUAL exists |
| D-GETDDL | DBMS_METADATA.GET_DDL | unsupported | |

## Wire/drivers

| ID | feature | status | evidence/notes |
|---|---|---|---|
| W-ERRFRAME | error frame decode by real drivers | incompatible-suspected | ojdbc8 21.1 hang reported; reproduction pending |
| W-CANCEL | client cancellation CPU-bound and mid-fetch | partial | in-process proven; real-driver evidence missing |
| W-EOF | end-of-fetch protocol exactness | implemented-unverified | exact EOF protocol landed in prior program |


## MySQL proof-provider matrix (A0.3 — architectural proof, not a compat program)

| feature | state | evidence |
|---|---|---|
| information_schema.SCHEMATA | core columns, derived from canonical namespaces | sysrel_cross |
| information_schema.TABLES | BASE TABLE/VIEW, ENGINE=TrixDB, declared spellings | sysrel_cross |
| information_schema.COLUMNS | ordinals, YES/NO, PRI/UNI keys, mysql type names | sysrel_cross |
| information_schema.STATISTICS | PRIMARY naming, seq-in-index, A/D collation, BTREE | sysrel_cross |
| information_schema.TABLE_CONSTRAINTS | PRIMARY KEY/UNIQUE from unique indexes | sysrel_cross |
| information_schema.KEY_COLUMN_USAGE | ordinal positions per constraint | sysrel_cross |
| information_schema.VIEWS | definition text, NONE/YES | sysrel_cross |
| SHOW TABLES [FULL] [LIKE] | incl. views, case-insensitive LIKE | sysrel_cross |
| SHOW COLUMNS FROM t | Field/Type/Null/Key/Default/Extra | sysrel_cross |
| SHOW CREATE TABLE t | backtick rendering, PK inline, ENGINE=TrixDB | sysrel_cross |
| SHOW filters WHERE/EXTENDED/etc | honest unsupported errors | — |

## Lane 1 — exact NUMBER and temporal types

All rows are `implemented-unverified`: nothing here was compared with a real Oracle.

| ID | feature | status | evidence/notes |
|---|---|---|---|
| L1-NUMBER | `NUMBER`, `NUMBER(p,s)`, `INTEGER`/`SMALLINT` as `NUMBER(38,0)` | implemented-unverified | exact to 38 significant digits, magnitude 1E-130..1E126, half away from zero. Oracle can keep up to 40 digits; trixdb stops at 38. `NUMBER(p,-s)` and `NUMBER(*,s)` do not parse (use `DECIMAL(p,-s)`) |
| L1-TIMESTAMP | `TIMESTAMP(p)` | partial | p 0..9 declares, but values hold 6 fraction digits; a nonzero 7th digit is rejected |
| L1-TSTZ | `TIMESTAMP WITH TIME ZONE` | partial | fixed offsets only, no region names; keys and comparisons use the instant; rejected in PRIMARY KEY/UNIQUE and as partition column |
| L1-LTZ | `TIMESTAMP WITH LOCAL TIME ZONE` | unsupported | does not parse |
| L1-INTERVAL | `INTERVAL YEAR TO MONTH`, `INTERVAL DAY TO SECOND` | partial | columns, literals, storage, keys, wire types 182/183; no date/interval arithmetic |
| L1-SESSION-ZONE | session time zone | partial | fixed at UTC; `SYSTIMESTAMP` still returns a zone-less TIMESTAMP |

## Lane 1 — accounts and session context

| ID | feature | status | evidence/notes |
|---|---|---|---|
| L1-USERS | `CREATE`/`DROP USER`, `CREATE`/`DROP ROLE` | implemented-unverified | `DROP USER` needs `CASCADE` when it owns objects |
| L1-GRANTS | `GRANT`/`REVOKE` on tables, views, sequences; system privileges; `DBA`, `CONNECT`, `RESOURCE` | partial | no column privileges, no schema-level grants, only the system privileges the engine checks |
| L1-ALTERSESSION | `ALTER SESSION SET` | partial | current schema, two NLS formats, fixed-offset time zone |
| L1-LOGIN-ERR | missing `CREATE SESSION` | incompatible | raises ORA-01031; Oracle raises ORA-01045 |

## Oracle lane notes (2026-12-15)
- L1-LOGIN-ERR is stale: a user without `CREATE SESSION` maps to ORA-01045 (`DbError::CreateSessionDenied`).
- 23ai reports an expired `WAIT n` as ORA-00054; TrixDB follows 23ai.
- 23ai accepts `OR` over outer-join `(+)` predicates when every operand has `(+)`, else ORA-25556.
- Open: NaN/Infinity in BINARY_DOUBLE; DATE-typed binds; constraint DISABLE/NOVALIDATE; `LOCK TABLE`; ROWID beyond single-table reads; stored functions in DML; triggers on MERGE/INSERT ALL/cascades, INSTEAD OF UPDATE/DELETE, mutating-table check.
