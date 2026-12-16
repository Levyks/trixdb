# Goal C: session state, transactions, mutation pipeline

Source pass only. No Cargo, compiler, test, server or benchmark command ran.
Nothing below is verified at runtime, and the workspace has not been compiled.

Commits on `goal-c-txn` after the interrupted checkpoint `e29f9ef`:

| SHA | Content |
|---|---|
| `26c49a7` | Merge of v2 `9ae5095` |
| `938398f` | One table writer; candidate filtering fix |
| `eecf785` | Cursor accounting, reset restrictions, commit repair state |
| `59a5aff` | Batch matched and changed totals |
| `309d035` | Regression cases |
| `2015f0a` | Unused model types removed |
| `89f958a` | `CreationContextExt` imports and `capture` signature |
| `b7f9501` | Virtual columns after referential SET NULL |

## Merge decisions

- v2's binding-affecting setters now mutate `LanguageState` and call
  `Session::clear_plan_caches`. `SessionConfig` stays immutable.
- Stored-unit frame push and pop no longer clear caches. Every cached plan and
  template is keyed by `BindKey`, which includes the schema.

## Defects found in the checkpoint and repaired

- UPDATE and DELETE passed the predicate to `scan_table_rows` and did not
  evaluate it again. The scan uses it only to choose an access path, so rows
  failing the residual predicate were updated or deleted (`938398f`).
- The `TxnState` transition table omitted `CommitSettled` and
  `CommitRolledBack` for active states and kept the scope on `Rollback`, so its
  own test would have failed (fixed in `938398f`, `txn_state.rs`).
- Reset cleared a host-imposed `read_only` flag (`eecf785`).

## Per item

### G12.A: one owner per session field. Complete.

- Path: `Engine::session` builds `LanguageState::from_config`; `ALTER SESSION`,
  `SET`, `USE` and frame push/unwind mutate it; `ContextFingerprint::from_config`
  and `capture_runtime_frame` read it.
- Previous: mutable values on `SessionConfig`, stringly `session_params`, and a
  second unused `LanguageState`/`LastResult` in `trixdb-engine` (deleted).
- Errors: `unwind_frames` restores the schema; `execute_block` restores frames
  and `block_cancel` on both outcomes.
- Symbol: `config.rs::LanguageState` (`26c49a7`, `2015f0a`).
- Limits: `trixdb-engine::OpenOptions` remains as a facade convenience type
  (`Database::session_with_options`); it duplicates `SessionConfig` plus
  `read_only` and belongs to the G18 owner. `warning_count` and
  `routine_package` have no writer.

### G12.B: one transaction state model. Complete.

- Path: `session/txn.rs` and `session/execute.rs` call
  `TxnState::apply_event`; `repair_pending_statement` leaves `Committing` once a
  pending commit answers; `InDoubt`/`Invalidated` are refused at every entry.
- Previous: separate `invalidated` and scope flags; unused direct setters on
  `TxnState` (deleted).
- Witness: `txn_state.rs` test
  `transition_table_matches_event_machine_for_every_state_and_event`;
  `trixdb/tests/g12_savepoint_reset.rs`.
- Symbol: `trixdb_core::txn_state::TxnState::apply_event`.
- Limits: `ActiveCut` records the cut kind; the snapshot itself is still owned
  by `Transaction` and `pinned_catalog`. The planned `ActiveTxn` struct that
  would hold writes and cut inside the state was not built. The `serializable`
  setting is snapshot isolation and admits write skew.

### G12.D: pool reset. Complete.

- Path: `Session::reset` in `session/account.rs`: repair, fence check, refuse
  open streaming cursors, rollback, `TxnEvent::Reset`, rebuild language state,
  clear caches, currval, temp rows, output, stats, savepoints, isolation,
  cancel generation.
- Decision: outstanding streaming cursors make reset fail with `Unsupported`.
  Every session-opened streaming cursor is counted (`QueryCursor::tracked`).
  A host's `set_read_only` survives reset.
- Witness: `trixdb/tests/g12_g17_mutation.rs` reset cases.
- Limits: reset also refuses while a cursor still shares plan instrumentation.

### G17.A: candidate selection before effects. Complete.

- Path: `dml.rs::update_tracked`/`delete_tracked` scan a frozen view, dedupe
  `(partition, key)`, evaluate the full predicate once, order and limit, then
  apply. `TableWriter::current_image` re-reads a selected row only when the
  table has triggers, so a row a trigger moved or deleted is not applied from a
  stale image.
- Semantics: MySQL assigns left to right, Oracle from the old row.
- Witness: `update_and_delete_apply_the_residual_predicate`.

### G17.B: ordered effects. Complete except RETURNING.

- Order in `TableWriter`: statement-before, lock, assignments, row-before,
  virtual columns, NOT NULL, CHECK, unique guards and indexes, row-after,
  referential checks and actions, statement-after. A BEFORE INSERT edit is
  revalidated.
- RETURNING is rejected by INSERT, UPDATE and DELETE, as before this pass, so
  there is nothing to carry trigger-adjusted values into.
- Uniqueness is checked row by row, so a statement-wide key shift can fail
  where Oracle would accept it (unchanged).

### G17.C: restart, batch failure, counts. Complete.

- RC restart rolls back the statement frame (rows and locks), refreshes the cut
  and clears the generated id of the undone attempt. Sequence values stay
  consumed.
- Batch failure reports the first failing row and undoes the batch frame.
- `DmlCounts` separates matched and changed; MySQL reports changed, Oracle
  matched; batches sum both (`execute_batch`). INSERT, MERGE and INSERT ALL
  report affected only.
- Witness: `late_batch_failure_keeps_earlier_work_and_reports_the_row`,
  `batch_update_sums_matched_rows`.

### G17.D: one pipeline. Incomplete for referential actions.

- Path: text and per-row prepared INSERT/UPDATE/DELETE, MERGE, INSERT ALL,
  REPLACE/ON DUPLICATE KEY and trigger-body DML use `TableWriter`. The compiled
  batch INSERT driver calls `insert_row_effects_parts` and is taken only when
  the target has no triggers (`insert_target_triggered`). `INSTEAD OF INSERT`
  runs trigger bodies through the same statement path. Trigger lookup is
  `TriggerIndex::for_table`, cached per catalog generation.
- Removed: global `any_triggers` refusals, the MERGE and INSERT ALL trigger
  refusals, four callerless public DML wrappers, duplicate write sequences, the
  unused `MutationPlan`/`MutationCounts`/`ConflictPolicy` IR types.
- Gap: CASCADE and SET NULL in `constraints.rs::release_children` use the shared
  physical effects directly. They fire no child triggers (Oracle would) and take
  row locks only through the statement's `lock_new_writes` sweep. Routing them
  through `TableWriter` needs the trigger driver passed into
  `Statement::finish`.
- Gap: there is no compiled mutation program. UPDATE and DELETE bind per
  execution.
- Witness: `merge_and_insert_all_fire_row_triggers`,
  `upsert_update_recomputes_virtual_columns`.

## Risks for stabilization

- Nothing has been type-checked. The base already contained code that could not
  compile (missing `CreationContextExt` imports, a public re-export of the
  crate-private `CursorCancelGuard`), so further errors of that kind are likely.
- Behaviour changes to confirm against vendors: MERGE and INSERT ALL now fire
  triggers; MERGE UPDATE localizes values like UPDATE; DELETE errors now carry a
  row offset.
- `g16_program.rs` was adapted to `LanguageState` and is unrun.
