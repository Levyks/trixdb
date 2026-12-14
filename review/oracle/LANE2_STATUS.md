# Lane 2 (SQL surface) status, 2026-12-14

Stopped at a checkpoint on request. Branch `goal2-surface`, nothing pushed, `master` not merged.

**No result in this file is verified against Oracle.** Expected values come from the ported
corpus and from Oracle documentation as I understand it.

## Done

### Planned work

| Item | State |
|---|---|
| Differential runner (`crates/trixdb-difftest`) | Targets: memory, memory-prepared, memory-unoptimized, redb, TNS, Oracle (written, never run). Exit 1 on mismatch, 2 on harness error. Expected-failure ledger. Seeded and held-out generators (determinism tested; the workloads themselves not run as a campaign). |
| Deliberate-failure proof | `crates/trixdb-difftest/tests/selftest.rs` |
| Corpus port (`review/oracle/tools/port_corpus.py`) | 729 source cases, 682 ported, 47 excluded with reasons (`corpus/PORTING.md`) |
| `WITH` | Non-recursive CTEs, inlined |
| `(+)` outer joins | Lowered to ANSI joins with the usual ORA errors |
| Derived tables | Column aliases added |
| Set operations, `ROWNUM`, `OFFSET/FETCH` | Existed already; `FETCH WITH TIES` and `PERCENT` still missing |
| Analytic functions | Ranking, `LAG`/`LEAD`, value and aggregate windows with `ROWS`/`RANGE` frames |
| Oracle functions | `TO_CHAR` date and number format models, `TRUNC`/`ROUND` date units, `MONTHS_BETWEEN`, `NEXT_DAY`, `TRANSLATE`, `REGEXP_LIKE/REPLACE/SUBSTR/INSTR/COUNT`, `BITAND`, `REMAINDER`, `NANVL`, `LNNVL`, `HEXTORAW`, `RAWTOHEX`, `CURRENT_DATE`, `LOCALTIMESTAMP`, `USER` |
| `CHECK` and foreign keys | Column and table level, `ON DELETE CASCADE` / `SET NULL`, statement-level checking, catalog persistence, `DROP`/`TRUNCATE` guards, race detection between child insert and parent delete |

### Extra, not in the plan

- `IN (subquery)` and `NOT IN (subquery)` in `WHERE` and select list.
- Fixed: scalar subquery columns were described as text, so TNS clients got garbage.
- Fixed: `ROWNUM` over an input that needs no columns raised ORA-00600.
- Fixed (server-tns): `BEGIN NULL; END;` with no placeholders broke the client response.
- Fixed (`../tnswire`): a `TIMESTAMP WITH TIME ZONE` bind lost the sign of offsets
  between -00:59 and -00:01 (reported by lane 1).
- Fixed: `truncate_rejects_open_writer` depended on a 5 ms sleep and failed under load.
- Storage: signal keys (`SIGNAL_PUBLISH` / `SIGNAL_CHECK`), commit `622db87`.

## Results at this checkpoint

The last complete corpus run: 682 cases, 468 passed, 214 failed, on memory, memory-prepared, memory-unoptimized, redb and TNS. The run after the ROWNUM, parenthesised-query and empty-block fixes was stopped before it finished.

Not verified on the committed code:

- Tests: the last full run (core, storage, sql, server-tns, facade, difftest) passed before the
  `IN` subquery, result-type, `ROWNUM`, empty-PL/SQL and query-detection changes.
- Clippy: the last run reported three findings in `constraints.rs`. They were fixed; clippy was
  not rerun.
- The new `IN` subquery, foreign key, `CHECK`, window and function behaviour has no unit tests of
  its own; coverage is the corpus.
- The Python driver test was not rerun after `oracledb` was installed.

The expected-failure ledger (`crates/trixdb-difftest/expected-failures.txt`) is from the run above
and has no hand-written reason per case.

## Missing from the plan

1. **Oracle verification.** `gvenzl/oracle-free:23-slim` and `gvenzl/oracle-xe:11-slim` became
   available near the end; no container was started. This is the first thing to do:
   FINISH §1 wants both, with the server version recorded per result and single-row fixture
   inserts for XE 11. The runner reads `TRIXDB_ORACLE`, `TRIXDB_ORACLE_ADMIN` and
   `TRIXDB_ORACLE_DISPOSABLE=1`, one server per run. It does not yet record the server
   version or rewrite fixtures for XE 11.
2. **Merge of `master` (`b7b4e78`, exact NUMBER and temporal types).** Not attempted.
   Expect conflicts: `rust_decimal` is removed there (my `expr/oracle.rs`, `window.rs` and
   format code use it), new `DataType`/`Value` variants need match arms, and `TableDef`
   gained two fields here. See `lane1-exact-types.md` in the shared notes.
3. **DDL items:** `ALTER TABLE` (add/modify/rename/drop column and constraint), CTAS,
   synonyms, comments, temporary tables, identity and virtual columns, `DEFAULT ON NULL`,
   function-based indexes, materialized views, physical storage clauses.
4. **Staged PL/SQL:** not started. Triggers, packages and stored procedures not started.
5. **Query and DML gaps:** recursive `WITH`, `MERGE`, multi-table `INSERT`, subqueries in
   `UPDATE`/`DELETE`, `PIVOT`/`UNPIVOT`, `CONNECT BY` extensions, `LATERAL`, `LISTAGG`,
   `MEDIAN`/`PERCENTILE_*`, `KEEP`, interval literals, `q'[...]'` quoting, `ROWID`, `UID`.
6. **Behaviour gaps in what was added:** analytic functions cannot share a query block with
   aggregation or scalar subqueries; multi-column `IN` subqueries are rejected; `IN`
   subquery results are not charged to the operator memory budget; foreign keys cannot
   reference partitioned tables and are not indexed on the child side (a parent delete scans
   the child); no deferrable or disabled constraints; `ALTER TABLE ... ADD CONSTRAINT` is
   missing; dictionary views do not list the new constraints (lane 1 owns them); `TO_CHAR`
   of a datetime without a format model is still rejected; `RN` and other rare format
   elements are rejected.
7. **Error codes** that differ from Oracle (division by zero, bad number/date conversion,
   value too large, ambiguous column and others).
8. **tnswire `CredentialSource` verifier API** requested by lane 1: not done.
9. **`COMPATIBILITY.md`:** not updated.

## Where the other expected failures belong

`data_dictionary` cases are lane 1's dictionary views; `transactions*` isolation and
`SELECT ... FOR UPDATE` cases are lane 1's locking work.

## Merge notes

- `TableDef` has new fields `checks` and `foreign_keys` (catalog tags 10 and 11).
- `BoundExpr::InSubquery`, `ScalarFunc::Oracle`, `LogicalPlan::Window`, `PhysicalPlan::Window`
  are new variants.
- `drop_object` takes a `cascade_constraints` argument.
- `trixdb-sql` now depends on `regex`.
