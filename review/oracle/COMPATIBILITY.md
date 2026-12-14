# Oracle compatibility coverage matrix

Statuses: `verified-equivalent` `implemented-unverified` `partial` `unsupported` `incompatible` `infrastructure-blocked`

Every row needs: oracle reference behavior (server version), trixdb behavior,
test reference, next action. Rows are added as evidence accrues — this is the
initial seed from known problem statements and prior-program knowledge, NOT a
claim of coverage.

## DDL

| ID | feature | status | evidence/notes |
|---|---|---|---|
| DDL-NN-ENABLE | `NOT NULL ENABLE` constraint syntax | partial | accepted in some forms per prior work; exact Oracle constraint state syntax (ENABLE/DISABLE VALIDATE/NOVALIDATE) unimplemented — verify |
| DDL-NAMED-CONS | named constraints all types | implemented-unverified | |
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
| Q-HIERARCHICAL | CONNECT BY | unsupported | documented gap candidate |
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

## Session/identity

| ID | feature | status | evidence/notes |
|---|---|---|---|
| S-USER | USER identity expression | unsupported-or-partial | |
| S-SYSCTX | SYS_CONTEXT('USERENV',...) | unsupported | |
| S-CURSCHEMA | ALTER SESSION SET CURRENT_SCHEMA | unsupported | |
| S-NLS | NLS session parameters | unsupported | |
| S-TXN | Oracle READ COMMITTED statement consistency | incompatible-or-partial | snapshot model audit required (goal §4) |
| S-FORUPDATE | SELECT FOR UPDATE / NOWAIT / SKIP LOCKED | unsupported | |

## Dictionary

| ID | feature | status | evidence/notes |
|---|---|---|---|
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

