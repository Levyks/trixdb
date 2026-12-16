# Goal J: mutation, catalog and stored-definition gaps (source pass)

No Cargo, compiler, test or server command was run. Signatures were checked by
reading; the regression cases in `crates/trixdb/tests/g17_mutation_program.rs`
are unrun.

## G17.D referential actions: complete

- Path: `TableWriter::finish` -> `dml.rs::apply_referential_actions` ->
  `constraints::orphaned_rows` -> child `TableWriter::{delete, set_null}`.
- Previous: `constraints.rs::release_children` wrote through physical effects
  and fired no triggers. Removed.
- Behavior change: a parent key replaced by `UPDATE` used to run
  `ON DELETE CASCADE` and delete the children. It now fails with
  `ForeignKeyChildExists`.
- Witness: `referential_actions_fire_child_triggers`,
  `replacing_a_parent_key_does_not_run_on_delete_actions`.
- Commit: "Apply referential actions through the table writer".
- Limits: no mutating-table restriction (ORA-04091). Triggers fire on actions
  regardless of the deleting session's dialect.

## G17.D compiled mutation program: complete for UPDATE and DELETE

- Path: `session/execute.rs::execute_statement` -> `update_tracked` /
  `delete_tracked` -> `mutation_program.rs::ProgramSlot::resolve` (on
  `ParsedStatement`) -> `WriteProgram::instantiate`.
- Key: engine, catalog generation, `BindKey`. Parameters are slots filled by
  `planner::instantiate_expr`.
- Previous: binding, check and virtual-column compilation per execution.
- Witness: `a_prepared_update_reuses_its_program_with_new_parameters_and_cuts`.
- Commit: "Compile UPDATE and DELETE once per cut".
- Limits: statements reading the clock or session variables bind every time.
  INSERT and MERGE keep their per-statement programs. Scalar subqueries are
  still probed per execution.

## G17.B RETURNING: complete for PL/SQL only

- Path: `plsql.rs` `SqlDmlReturning` -> `PlsqlHost::execute_returning` ->
  `NestedState::returning` -> `WriteEnv::collector` -> `dml.rs::return_row`.
- Values are the stored image (old image for DELETE).
- Previous: rejected everywhere. Client SQL still rejects `RETURNING`: Oracle
  requires `INTO`, and wire OUT binds belong to the protocol and facade owners.
- Witness: `returning_into_sees_the_trigger_adjusted_row`.
- Limits: no `BULK COLLECT`, `EXECUTE IMMEDIATE ... RETURNING`, MERGE, upsert,
  view or `INSERT ... SELECT` forms. A multi-row result raises ORA-01422 without
  undoing the statement by itself; the block's rollback does when the error
  leaves the block.

## G12.B ActiveTxn: not built

The spec's struct is a sketch. The stated requirement (a transition table
tested as data and its behaviors) is met by `TxnState`. Moving `Transaction`
into it needs a storage type inside `trixdb-core` or moving the state machine
into `trixdb-sql` while another agent is editing the engine boundary.

## G11.B versions and dependencies: partial

- Added: `definition_version` on program units (TLV tag 5) and synonyms
  (NUL-separated trailer); views now advance on replace.
- Edges: a view records every base table reached through synonyms and views
  (`definitions.rs::query_tables`); a program unit records tables its text
  names (`unit_tables`, token based and therefore an over-approximation).
- Not done: statistics edges (statistics are memory-only and `ANALYZE` writes
  nothing, so there is no catalog write to carry one); versions for comments,
  grants and principals; edges are not updated when a dependency is created
  after its dependent or when an intermediate view is replaced; nothing reads
  the edges.
- Older binaries reject the new program unit tag and misread the synonym
  trailer.

## G13.B compiled definitions and INVALID: complete at parse level

- Path: views `planner/bind.rs` -> `definitions::view_statement`; defaults and
  generated columns `dml.rs` -> `column_expression`
  (`CatalogState::definitions`, replaced when tables or views change); unit
  bodies `plsql.rs::{parsed_subprogram, parsed_package}` on
  `ProgramUnitDef::compiled`.
- `USER_OBJECTS.STATUS` comes from `view_is_valid` / `unit_is_valid` on the
  statement's cut, so nothing is rejected permanently.
- Previous: reparsed per use; status always `VALID`.
- Witness: `a_view_is_invalid_only_while_its_table_is_missing`.
- Limits: bound forms are not cached. View column-shape drift and unit
  references to missing tables are not reported as INVALID. Check constraints
  are bound once per compiled program, not cached in the catalog.

## G13.C: complete with limits

- MySQL function calls: `routine.rs::lower_query` is no longer Oracle-only.
- MySQL `CALL`: `plsql.rs::mysql_call_as_block` ->
  `Session::execute_admitted_block`.
- Function `DBMS_OUTPUT`: `RightsContext::output` (`FunctionOutput`), drained
  by the session.
- `CURRVAL` in triggers: `SequenceCurrval::take_fresh` ->
  `TriggerDriver::observe_sequences`; `INSERT ... VALUES` now allocates row by
  row.
- Witness: `a_mysql_session_calls_stored_oracle_units`,
  `a_row_trigger_reads_the_currval_of_its_own_row`.
- Limits: CALL arguments are read as PL/SQL expressions (no MySQL backslash
  escapes, `?` placeholders, OUT parameters or result sets; text execution
  only, not `prepare`). A stored function named like a MySQL builtin takes
  precedence. DML expressions still cannot call stored functions in either
  dialect.

## Performance and cache fixes: complete

- Trigger lookup: `CatalogState::unit_index` holds `trigger.rs::TriggerIndex`,
  rebuilt only when a program unit changes. Previous: every DML walked all
  units.
- Parsed-statement cache: entries carry `ParseLanguage` (dialect and
  empty-string rule) in `session/prepared.rs::TextCache`.

## Risks for stabilization

- Nothing is type-checked.
- Parameterized UPDATE/DELETE now bind with `BindSlot` types (as query
  templates do). Type-directed binding decisions could differ from literal
  binding; temporal arithmetic with parameters is excluded from reuse.
- `planner/bind.rs`, `planner/mod.rs` (visibility of `instantiate_expr`) and
  `expr/bind.rs` have small edits that may conflict with the planner rewrite.
- View and routine DDL now rewrites referenced table records, which widens DDL
  write conflicts.
