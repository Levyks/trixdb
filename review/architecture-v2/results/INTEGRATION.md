# Production paths to inspect

Start at `6e61bfe`. The [current assignment](../THROUGH-G20.md) specifies the work. The [70-item record](THROUGH-G20.md) remains authoritative for scope. Use this page to keep the most important traces together across context resets. Replace each open observation with the final route, source revision, removed path and remaining risks as that group lands. Keep it brief.

## A. Prepared read and generic query

**Partial at `24d8a53`.** Both branches still enter through `Database::session_with` → `Session::prepare` → `execute_prepared_inner` → `execute_statement`. A direct point read calls `simple_plan::try_execute_direct_point` → `trixdb_executor::read_row_bytes_with` (partition 0) and the cursor is the statement result. `generic_only` skips that fast path and uses `plan_from_logical_template` or `plan_query` → `build_query_executor`. That function is the only production constructor of the moved operators: `SemiJoinExec`, `ConnectByExec`, `MergeJoinExec`, `IndexedNestedLoopExec` (probe setup is `SqlInlAccess`), `LookupJoinExec`, `HashJoinExec`, `JoinExec`, `UsingCoalesceExec`, `HashAggregateExec`, and `WindowExec`, each a type alias over `trixdb_executor::volcano`. The old `trixdb-sql` `agg`, `join`, `window`, and `connect_by` modules are gone. Filter, scan, sort, and distinct stay in `trixdb-sql` because they still name SQL row access. `StatementEvalGuard::install` pins binds and `RuntimeSlotFrame` for `BoundExpr::eval`, and `VolcanoExpr::eval_row` calls that inherent eval. `compile_and_execute_plan` is still not a caller. `simple_plan` is not retired.

## B. Constrained write and settlement

**Partial at `48bc187`.** `dml.rs`, `upsert.rs`, `constraints.rs`, `ddl.rs`, and the prepared batch in `session/execute.rs` publish and delete rows through `trixdb_executor::publish_visible_row`, `publish_visible_row_with_scratch`, and `remove_visible_row`. In-place UPDATE and the DDL payload rewrites that keep the same key call `rewrite_visible_payload`. Those wrappers call the existing rowstore functions. Triggers, constraints, statement undo, and affected-row counts stay in the `dml.rs` loops. `execute_unified_insert`, `execute_unified_delete`, and `execute_compiled_insert_row` are deleted; they had no caller and skipped that statement pipeline. `Session::commit_outcome` reports `ordinary_commits_durable()`; `TransactionGuard::commit` copies that flag and leaves an ordinary error unsettled so `Drop` rolls back. Unknown outcome and `RecoveryRequired` settle without claiming durability. Session state still lives in `trixdb-sql`, re-exported by the engine. `TxnState` in `trixdb-engine` is not the session's state machine.

## C. Persistence and language context

**Partial at `89d2d05`.** `upgrade_catalog_copy` reads `source.live_partition_ids()`, refuses a destination that already has keys, copies every live partition with `for_each_key` after `ensure_partition`, checks key counts and catalog object counts, and commits only then. A failure returns before `dst_txn.commit()`. The source transaction is read-only. `Domain::from_data_type` matches the current `DataType` enum, and `accepts_null_from` is what prepared execution uses for a typed NULL. Oracle-definition execution from a MySQL caller is not re-traced in this revision.

## D. Public API and both wire paths

**Partial at `89d2d05`.** `Param::to_owned_bind` and `params!` keep `OwnedBind.null_domain`. MySQL `on_execute` maps each `ParamValue` through `param_value` into `OwnedBind` and calls `Session::execute_prepared_typed`. Simple-plan comparisons fill `ParameterMeta.data_type`, and `check_typed_nulls` rejects a domain that `Domain::accepts_null_from` refuses. `to_owned_value` still drops the domain and is not the prepared path. MySQL `shutdown` stops admission, waits out `grace` before `abort_all`, then polls `active_workers` until the guards drop or a second grace expires. `outstanding_workers` is that remainder. TNS `shutdown` waits on the same counter after `tnswire` returns. A missing MySQL `StreamEvent::Eof` still finishes as an error, not a clean EOF.

## E. Tools and final reconciliation

**Open.** Trace a real CLI benchmark workload and its reported metric. Reconcile G07's original audit findings against the updated harness. Inspect remaining SQL package ownership and import direction from the facade and both servers. Record what still depends on transitional code. Revisit A–D on the final revision before recording F1–F4. Keep executable verification separate.
