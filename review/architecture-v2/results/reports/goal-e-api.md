# G18.A/B and G19.A/C/D — embedded API

Source pass only. No Cargo command, compiler, test or server ran. Nothing below
is verified by compilation or execution.

Commits on `goal-e-api`: `fdc11b9` (checkpoint of the interrupted work), the
merge of `v2` at `9ae5095` (no textual conflicts), and `ec893c3` (review and
repairs). "Tests" are unrun, in `crates/trixdb/tests/goal_e_api.rs` unless
another file is named.

## G18.A — builder and lifecycle

- **Path:** `Database::builder` -> `DatabaseBuilder::{open,in_memory}` ->
  `Engine::{open,in_memory}_with_options`; `Database::{open,in_memory}` go
  through the builder. `Database::{sync,close,shutdown}` -> `Engine` of the
  same names (`trixdb-sql/src/session/mod.rs`, `EngineLifecycle`).
- **Previous:** builder without validation; `open`/`in_memory` bypassed it; no
  close or shutdown. Replaced in place.
- **Guarantees:** documented on `Database`. Immediate durability and no listener
  by default. The 60-second retention janitor stays on by default (the
  checkpoint had disabled it for persistent databases; restored). `shutdown`
  refuses `session_with`, `login`, `session_authenticated`, `session_verified`
  and the listener open paths (`Engine::ensure_open`). A streaming cursor holds
  the engine (`QueryCursor::owned_by`).
- **Tests:** `builder_validates_defaults_and_shortcuts_are_coherent`,
  `clone_shares_state_while_template_fork_is_independent`,
  `close_flushes_but_keeps_live_handles_and_shutdown_stops_new_sessions`,
  `shutdown_refuses_every_way_of_opening_a_session`,
  `streaming_cursor_outlives_its_session_and_database`.
- **Limitations:** `Database::session()` stays infallible, so after shutdown it
  returns an invalidated session whose error is `RecoveryRequired`.
  `prepare` and MySQL session commands on such a session are not all refused.
  `close` stops the janitor for every clone. Listeners already running are not
  stopped by `shutdown`; their new logins are refused. Dropping the last handle
  does not sync a relaxed durability mode beyond what the backend's own close
  does.

## G18.B — session authority

- **Path:** `Database::{session,session_with,login,authenticate,
  session_authenticated,session_verified}`; `Session::{transaction_status,
  transaction_state,active_scope_id,begin_explicit_transaction,cancellation}`.
- **Previous:** `open_session`, `session_with_options` and an infallible
  `session_with` removed; the guard's private scope counter replaced by the
  session's `TxnState` scope id.
- **Bounds:** const assertions in `trixdb/src/lib.rs` (`Database`,
  `MemoryTemplate`, `Prepared`, `Program`, `CancelHandle` Send+Sync; `Session`,
  `QueryCursor` Send).
- **Consumers:** tests, difftest, `bench/src/g07/fixture.rs`. The wire servers
  call `Engine` directly and needed no signature change.
- **Tests:** `session_options_and_authenticated_principal_api`,
  `database_programs_and_prepared_handles_are_send_sync`,
  `open_cursor_keeps_its_cut_across_later_statements_and_commit`,
  `transaction_guard_accepts_an_empty_bind_literal`.
- **Limitations:** no compile-fail consumer examples (the G18 exit asks for
  them).

## G19.A — typed binds

- **Path:** `Param`/`ValueRef` -> `BoundParam` ->
  `Session::{execute_prepared_bound,execute_statement_ref,query_statement_ref}`
  -> `validate_bound_params` -> `execute_prepared_typed`. `Session::prepare`
  fills `ParameterMeta` from `BindLayout`.
- **Previous:** `ValueRef` without date/time/interval/unsigned metadata;
  `ParameterMeta` with position and type only; `StatementRef` unused by any
  execution path (moved to `trixdb-sql`).
- **Tests:** `bind_metadata_preserves_exact_kinds_and_typed_null_domains`;
  `g19_typed_null.rs` (G19.B, preserved).
- **Limitations:** parameter types are inferred only for simple selects, so
  other statements check arity and value/declared-type agreement but not the
  column domain. The declared bind type is validated, then dropped: execution
  receives the canonical `Value`, so DATE/TIMESTAMP and precision distinctions
  do not reach the evaluator. Named binds are supplied by slot, not by name.
  Raw SQL with typed metadata prepares on each call. `params!` cannot express a
  typed NULL; use `Param::Null(..).to_bound_param()`.

## G19.C — result helpers

- **Path:** `typed::{query_one,query_optional,query_scalar,
  query_optional_scalar}` and the guard methods -> `query_statement_ref` ->
  `Session::query` / `query_prepared_bound` (row-only preflight). Owned
  iteration: `OwnedRowIter`; lending: `LendingCursor::next_ref`.
- **Previous:** two tuple-returning helpers in `lib.rs` and two scalar helpers;
  replaced. `g18_g20_round3.rs` migrated.
- **Tests:** `query_helpers_distinguish_cardinality_and_absent_from_null`;
  `prepared.rs` `owned_iterator_yields_owned_rows_and_stops_on_error`.
- **Limitations:** helpers are free functions, not `Session` methods, and
  `execute` keeps its `&[Value]` signature.

## G19.D — bounded fetch and batch input

- **Path:** `QueryCursor::fetch_bounded` (used by both wire servers);
  `Session::{execute_many_stream,execute_many_bound_stream}`.
- **Previous:** the fetch loop could discard a deferred row on a hard-cap
  failure (the checkpoint also popped oversized materialized rows); the row now
  stays queued. No streaming batch input existed.
- **Tests:** `streaming_batch_has_explicit_atomic_and_chunk_commit_modes`;
  `prepared.rs` deferred-row, late-error, hard-cap and materialized tests.
- **Limitations:** `Atomic` buffers the whole input in memory with no byte
  ceiling. A failed chunk rolls back the scope the batch opened; earlier chunks
  stay committed, and the failure does not report how many.
  `execute_many_bound_stream` drops bind metadata after validation.

## Other

- README updated; three `trixdb::prepared::Outcome` imports (never exported)
  fixed in bench and examples.
- `TypedNullGuard` is a pre-existing thread-local carrying typed-NULL domains
  (G19.B). This pass did not change it; it conflicts with the campaign's rule
  against ambient execution state.
