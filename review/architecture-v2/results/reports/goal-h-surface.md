# goal-h-surface: merged-branch consistency, embedded API and wire gaps

Source inspection only. No Cargo command, compiler, test, server or benchmark
ran. Every test named below is unrun and nothing here is verified by
compilation.

Commits: `de497d9fafd2af3fb8278a828f807bc6be3ba5b2` (branch `goal-h-surface`) and
`98d81f4` in the sibling `tnswire` (branch `trixdb-v2`, not pushed). TrixDB at
this commit needs that sibling commit (`ServerConfig::write_timeout`).

"Embedded tests" are in `crates/trixdb/tests/goal_e_api.rs`.

## Cross-branch consistency: repaired

| Mismatch | Disposition |
|---|---|
| `trixdb-engine::OpenOptions` built and read `SessionConfig` fields the transaction branch removed, and duplicated it | `lifecycle.rs` deleted. `trixdb_sql::SessionConfig` is the one options type and now has `read_only` and `validate()`. The facade exports it; `SessionOptions` is gone |
| `validate_bound_params` used `Domain::from_data_type` as infallible | Propagates the error |
| `session_with` fallible, callers in `g10_domain_key.rs`, `g12_g17_mutation.rs` | Unwrapped |
| `use ..::prepared::Outcome` through the facade in three tests | `Outcome` |
| `execute_many` returned `generated_id: None` although the chunked path reads it | Returns the first generated id |

The servers use `Engine` directly and matched the merged session signatures.
Initial time zone, NLS formats, session parameters and package context are no
longer opening options: they existed only on the deleted type and are set with
`ALTER SESSION`/`SET`.

## G18.A lifecycle: done in source

- **Path:** `Database::session` -> `Engine::try_session` -> `ensure_open`.
- **Previous:** infallible `session()` returning an invalidated session.
  Replaced; in-tree facade callers migrated.
- **Witness:** `shutdown_refuses_every_way_of_opening_a_session`.
- **Limitations:** `Engine::session` (internal crate) stays infallible and still
  marks a session opened after shutdown invalidated. Running listeners are not
  stopped by `Database::shutdown`.

## G18.B compile-fail examples: done in source

- **Path:** crate documentation of `crates/trixdb/src/lib.rs`: exclusive guard
  borrow, consumed guard, no `DerefMut`, `Session` not `Clone`, lent row
  lifetime. Each pins an error code. Unrun doctests.

## G19.A typed binds: done in source, one limit

- **Declared types.** `execute_prepared_bound`, `execute_many_bound_stream` and
  direct-only raw SQL -> `admit_bound_params` / `declared_value`: the value is
  normalized by the declared domain, and a temporal value finer than its
  declared precision (or a DATE with a fraction) is refused. Previous: the type
  was checked, then discarded.
- **Inference.** `Session::prepare` -> `session/bind_types.rs::infer`: INSERT
  VALUES, UPDATE SET, and comparison/BETWEEN/IN against a column of a single
  base table. Previous: simple selects only.
- **Named binds.** `Description::order_named`.
- **Typed NULL.** `execute_prepared_typed` -> `execute_prepared_bound`;
  `TypedNullGuard` and its thread-local are deleted. `params!` accepts
  `Param::Null`.
- **MySQL.** The wire type sent with a NULL is no longer asserted as a domain
  (`param_value` returns `Value`). With wider inference it would have refused
  inserts MySQL accepts.
- **Witness:** `declared_bind_types_named_binds_and_typed_null_macro`,
  `g19_typed_null.rs`.
- **Limitations:** the evaluator still receives canonical `Value`s, and a bare
  bind projected by a query is still described as text: static bind types in the
  binder were not changed. Joins, subqueries, views, MERGE and expressions
  leave slots open. Typed embedded binds are now checked against more
  statements, so an implicit text-to-number bind carrying a declared type is
  refused where it previously ran.

## G19.D batch input: done in source

- **Path:** `execute_many_stream`. `BatchMode::Atomic { max_bytes }`
  (`BatchMode::atomic()` is 64 MiB); `BatchFailure::committed_rows`.
- **Previous:** unbounded buffering; no committed count. Chunk totals now also
  carry matched, changed and generated id.
- **Witness:** `streaming_batch_has_explicit_atomic_and_chunk_commit_modes`.
- **Limitations:** the ceiling counts value payload plus the row vector, not
  allocator overhead. `execute_many` over a caller's slice is unbounded by
  design.

## G20.A TNS write deadline and tokens: done in source

- **Path:** `TnsOptions::write_timeout` (default 30 s) -> `ServerConfig` ->
  `TnsStream::set_write_timeout`; every packet write and flush goes through
  `TnsStream::send`, which restarts the deadline whenever bytes are accepted.
- **Token:** `CancelToken::new()` is not cancelled; `cancel()` before `arm()`
  marks nothing. The backend's compensating `cancelled_before_start` (which
  re-armed the wire's token) is deleted.
- **Witness:** `a_peer_that_stops_reading_times_the_write_out`,
  `cancel_before_any_arm_is_a_noop_for_future_requests` (both in `tnswire`).

## G20.B: partly done

- **MySQL disconnect during execution.** `serve_with_listener` ->
  `relay_socket` owns the socket read half and feeds `opensrv` through a 64 KiB
  duplex; end of input -> `CancelClaims::disconnect`, which cancels the running
  claim and any later one. Previous: noticed at the first failed write.
  Witness: `end_of_client_input_is_relayed_and_cancels_the_connection`,
  `a_claim_after_disconnect_starts_cancelled`. Limits: one extra task and copy
  per connection; a client pipelining more than the buffer is noticed late; a
  client that half-closes while awaiting a reply is treated as gone.
- **COMMIT starvation.** `on_query` -> `settles_transaction`: COMMIT, ROLLBACK
  and a lone `SET autocommit` take no worker permit. Witness:
  `only_settlement_statements_skip_the_worker_bound`. DDL implicit commits
  still queue.
- **Matched/changed.** UPDATE and DELETE were already filled by the merged
  mutation branch; batch paths total them. INSERT and MERGE report `None`.
- **Warnings.** `INSERT IGNORE` skips are counted
  (`SequenceCurrval::warnings` -> `LanguageState::warning_count` -> status).
  Witness: `insert_ignore_counts_warnings`. No other engine condition raises a
  warning; `opensrv-mysql` 0.7 still writes zero in its OK packet field, so only
  the info string carries the count. There is no `SHOW WARNINGS` list.
- **Chunked LOB reads: not done.** `tnswire` refuses LOB locator RPCs
  (`ttc.rs`), so this needs locator describe, open, read and lifetime support in
  the sibling. The MySQL protocol has no result locators. LOB values travel
  inline under the row cap.

## Risks

- All uncompiled. Highest: the relay's `Send` bounds, `TnsStream::send` future
  `Send`, `bind_types.rs` against the `sqlparser` AST, the edited `BatchFailure`
  literals.
- Other branches editing `session` or `dml` must use `BatchFailure::new`,
  `BatchMode::atomic()` and fallible `Database::session()` on merge.
