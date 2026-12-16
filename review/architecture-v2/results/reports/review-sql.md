# Independent review of `trixdb-sql`

Read-only review plus script checks (paths, names, struct literals, enum arms, orphan impls, cross-crate privacy). Nothing was compiled or run. The checks are heuristics: they do not check types, borrows or trait bounds, so more compile errors are likely.

## Fixed (all under `crates/trixdb-sql/src`)

| Where | Defect |
| --- | --- |
| `security.rs`: `impl CatalogState` | Inherent impl on a type owned by `trixdb-catalog`. Now the `CatalogPrivileges` trait, imported by its callers. |
| `prepared.rs`: `QueryCursor::into_rows` | Destructure missed the `registration` field. |
| `prepared.rs`: `CursorRegistration` | No `Debug`, but `QueryCursor` derives it. |
| `session/prepared.rs`: `TextCacheEntry::switch_language` | Assigned the removed field `logical_template`. |
| `session/mod.rs`: `Session::active_scope_id` | Called `TxnState::active_scope_id`, which does not exist. |
| `planner/program.rs`: `QueryProgram::open` | Return type was `Result<DbError>`. |
| `planner/program.rs`: `Frame::new` | `ctx` lifetime was not tied to the borrowed outer values. |
| `program_exec.rs`: module doc | Claimed prepared point reads run through `compile_and_execute_plan`. |

No double write, lost invalidation or dropped rights check was found. Parse cache entries are keyed by dialect and empty-string policy, plans by `BindKey` and catalog generation, and prepared handles are revalidated on the pinned cut.

## F1 trace

Prepared query:

1. `Session::prepare` (`session/prepared.rs`): `parse_statement_cached`, `plan_query` probe, `compile_simple_select`, `QueryProgram::compile`, then `Prepared::new` with a `Validity`.
2. `execute_prepared` → `execute_prepared_inner` → handle identity and generation checks → `execute_parsed_core_with` (rechecks `Validity` on each attempt's cut).
3. Point read: `execute_fast_snapshot` or `execute_fast_txn` → `try_execute_direct_point` → `trixdb_executor::execute_program` (`PkGet`) → `read_row_bytes_with` → transaction or snapshot.
4. Other shapes: `execute_statement` → `PreparedQuery::plan` → `QueryProgram::open` → `compiled::open_query` → `build_operators` → `trixdb-executor` operators.
5. Back: `QueryCursor::streaming(..).tracked(..).owned_by(..)`, or `from_parts`.

Constrained write (INSERT): `execute_statement` → `dml::insert_tracked` → `TableWriter::new` (binds `TableConstraints`, `TableTriggers`) → `before_statement` → `InsertProgram::prepare_row` → `before_insert` (BEFORE ROW, virtual columns, NOT NULL) → `TableWriter::insert` (partition, row lock, CHECK) → `trixdb_executor::publish_visible_row` → `trixdb_rowstore::mutate::write_row_and_indexes_visible` → AFTER ROW → `TableWriter::finish` (`verify_written`, referential actions) → `after_statement`. Back: `stat_churn_out`, `DoneOutput::Affected`, autocommit through `commit_outcome`.

UPDATE: `update_tracked` → `ProgramSlot::resolve(compile_update)` → lock and read current image → `TableWriter::update` → `rewrite_visible_payload`, or `remove_visible_row` then `publish_visible_row` → `finish`. Returns `DoneOutput::Write`.

Trigger bodies re-enter through `TriggerHost::run` → `execute_statement`.

## Sort elimination

`compiled::open_clauses` drops the `Sort` only when `elide.is_some() && held && single_partition`. A failed key guard or a multi-partition scan keeps it, and `open_scan` then ignores the reorder walk. Only a lookup join passes ordering through, so the runtime hash fallback of an indexed join cannot break it. The direct index range refuses partitioned tables. No change.

## Dead or duplicate code

- `program_exec::compile_and_execute_plan` has no SQL caller; only `trixdb-engine` and its tests use it.
- `ddl.rs`: `evaluate_virtual_columns` is `pub` with no callers (already so at `6e61bfe`).
- `INTEGRATION.md` section A still names `program_exec::execute_primary_key`, which does not exist, and lists `UniqueGet` without an interpreter. Not edited.

## Remaining

- `planner/bind.rs`: `bind_table_with_joins` and `build_using_predicate` normalize `USING` names with `LanguageState::oracle()` in MySQL sessions too (predates the refactor).
- `plsql.rs`: `exec_dml_returning` passes an empty column list to `assign_row_to_targets`, so `RETURNING ... INTO` a record with no declared fields would leave it empty.
- Cascaded child writes add no statistics churn (matches earlier behavior).
- The default `integration` test target includes suites that call `test-support`-only `Session` methods (`g15_g17_integration.rs`, `e4_unified_api.rs`) without a feature gate, so it builds only with `--features test-support`.
- Coverage: the changes since `6e61bfe` were read, parts of the `ddl.rs` diff only skimmed. Unchanged files got script checks only.
