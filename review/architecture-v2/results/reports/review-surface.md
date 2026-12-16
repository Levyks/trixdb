# review-surface: facade, wire servers, difftest and bench

Source reading only. No Cargo command, compiler, test, server or benchmark ran.
Nothing below is verified by compilation or execution; the only executed checks
are `git apply --check` runs on the bench patches.

Scope: `crates/trixdb`, `trixdb-server-tns`, `trixdb-server-mysql`,
`trixdb-difftest`, `bench/`. Callees owned by other reviewers and `../tnswire`
were read, not edited. `difftest` and `bench` were read by two delegated agents;
`bench/src/engines.rs` was read only in part.

## Defects found and fixed

| Where | Defect |
|---|---|
| `crates/trixdb/tests/g17_mutation_program.rs` (all tests) | `Database::session` / `session_with` used as infallible; they return `Result` (compile error) |
| `bench/src/g07/layers.rs`: `PhysicalRead`, `physical_run`, `physical_read` | `ReadContext::config` is `&LanguageState`; the harness passed `&SessionConfig` (compile error) |
| `server-mysql/src/session.rs`: `on_execute`, `execute_current` | A prepared statement failed with `StaleStatement` for good after any catalog change. It is now prepared again once on `CatalogChanged`; `ContextChanged` is still reported. Test `wire.rs::a_prepared_statement_survives_a_catalog_change` (unrun) |
| `server-mysql/src/session.rs::run_worker`, `server-tns/src/session.rs::execute` | The cancellation token was checked before waiting for the session lock; now checked with the lock held, which narrows (does not close) the lost-break window below |
| `bench/g07_overlay.py`, `bench/patches/tools/pre-g08-api.patch` | G07: see below |
| `difftest/src/target.rs::seed_database` | Precaution, not a confirmed error: statement list collected before the `.await` loop |

No other compile error was found in the facade, both servers, `difftest` or
`bench` by reading.

## F3 trace

| Step | TNS | MySQL |
|---|---|---|
| Authentication | `TrixdbCredentialSource::resolve` -> `Engine::login_ticket` (one cut) -> O5LOGON in `tnswire` -> `TicketVerification::verify` -> `AuthProof` -> `TrixdbBackendFactory::open_typed` -> `Engine::open_session` | `TrixdbShim::authenticate` -> `login_ticket` -> `verify_mysql_native` -> identity stored; `session()` -> `open_session` on first command |
| Prepare | `describe_only` -> `Session::prepare` (raw text). Execute does not prepare; array DML uses `StatementCache` | `on_prepare` -> `run_worker` -> `Session::prepare`; bounded by `max_statements_per_conn` |
| Execute | `execute` -> binds rendered to `:N` -> claim + break watcher -> `Workers::admit` -> `spawn_blocking` -> `Session::execute` or `execute_batch_cached` -> autocommit | `on_query` / `on_execute` -> claim -> `run_worker` -> `Session::execute` / `execute_current` |
| Fetch | `tnswire` pull -> `TypedCursor::next_batch` -> one `fetch_bounded` in a worker; explicit `eof` | `stream_outcome` worker -> `CreditGate` + channel of 1 -> `send`; explicit `Eof` / `Failed`, a closed channel is an error |
| Encoding | `ColumnEncoder` per described column; `db_fault` / `batch_failure_error` | `RowEncoder`; `wire_error` / `wire_fault` |
| Cancellation | `BackendSession::cancel` / request token -> `CancelClaims` -> statement handle or cursor flag | No KILL; socket EOF (`relay_socket`), write failure, drop or forced shutdown -> `CancelClaims` |
| Worker end | `ActiveWorker` lives in the closure; `TnsHandle::shutdown` waits and reports the remainder | `ActiveWorkerGuard` likewise; `MysqlHandle::shutdown`; `CreditConsumer` drop wakes a waiting streamer |

## G07 on `b773fc0`

The differences are mechanical, so the overlay now adapts the copied tools
(`pre-g08-api.patch`, applied only when the target lacks `crates/trixdb-ir`,
hash recorded in `overlay.json`; tool files are copied with LF endings).

- No `trixdb-ir`, `-planner`, `-executor` crates (`bench/Cargo.toml`).
- `BinaryOp` is `sqlparser::ast::BinaryOperator`; `BoundExpr` lives in
  `trixdb_sql::expr` and `Column` has no `declared`.
- `RowBuf` is `trixdb_sql::executor::RowBuf`.
- `partitions_for_scan` / `scan_table_rows_projected` take the predicate, not
  access paths and bounds.
- `Dialect` and `Cancel` come from `trixdb_sql`.
- `ReadContext.config` is `&SessionConfig`, with no `rights` or `slots`.
- `Database::session_with` returns `Session`.

Both patches pass `git apply --check`. That the adapted tree builds is unproven.
It links today's `../tnswire`, not the one of that date. Editing a tool near a
patched line requires regenerating the patch.

## Remaining defects (not fixed)

- **Lost break.** `CancelHandle` has a signal only once the engine installs it
  inside the statement. A break between the worker's check and that install is
  lost, and can instead hit the signal of an older streaming cursor still in the
  slot. Needs an engine API that takes the caller's token (`trixdb-sql`).
- **MySQL refusal is late.** A user without `CREATE SESSION` passes the
  handshake and is refused at the first command.
- **MySQL initial database.** `on_init` opens the session with the requested
  name as its schema before `USE` validates it.
- **TNS describe** sends raw text to `prepare`, execute sends renumbered binds;
  sparse numeric labels (`:2`, `:4`) may describe differently than they run.
- **TNS worker bound.** A textual `COMMIT` / `ROLLBACK` queues for a permit
  (MySQL exempts it); matters only if `max_workers` is below the session cap.
- **TNS batch errors** carry the failing row in the text only (`tnswire` has no
  field).
- **difftest, unconfirmed:** `mysql_sandbox.rs` `admin(&self.endpoint(), ..)`
  relies on two-phase borrowing.
- As recorded by goal-f-wire / goal-h-surface: no LOB locators, MySQL warning
  count not carried on the wire, no `matched`/`changed` for INSERT and MERGE.
