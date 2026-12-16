# goal-f-wire: G20.A, G20.B, G07 harness defects

Source inspection only. No Cargo command, compiler, test, server or benchmark ran. Every test named below is unrun. Implementation commit: `de856508370693c78db6739ff9a76a7795018515` (on top of checkpoint `6554d50` merged with `v2` at `9ae5095`).

## G20.A connection ownership and limits: incomplete (TNS write deadline)

- **Path.** MySQL: `serve_with_listener` → `TrixdbShim` (owns session, `prepared`, `CancelClaims`) → `run_worker` / `stream_outcome` (permit, `ActiveWorkerGuard`, `spawn_blocking`). Limits: `max_sessions`, `max_statements_per_conn`, `max_workers`, `fetch_rows`, `max_batch_bytes`, `max_inbound_bytes` (`inbound::InboundMeter` in `ReadDeadline`), `handshake_timeout`, `read_timeout`, `WriteDeadline`.
- TNS: `TrixdbBackendFactory::open_typed` → `TrixdbBackend` (owns session, `StatementCache`, `CancelClaims`) → `workers::Workers::admit` → `spawn_blocking`. Limits: `TnsOptions::{max_sessions, max_cursors_per_session, max_cached_statements, max_pending_output_bytes, max_fetch_rows, max_single_row_bytes, max_workers, handshake_timeout, idle_timeout}`.
- **Previous.** One `blocking` helper with no worker bound; unbounded finished-task set in the MySQL `JoinSet` (now reaped); checkpoint `execute_cached` removed.
- **Witness.** `inbound::tests::*`, `workers::tests::permits_are_bounded_first_come_and_survive_an_abandoned_waiter`. No session mutex is taken outside a blocking closure.
- **Gap.** TNS has no socket write deadline: a client that stops reading holds its connection, cursor snapshot and session slot until listener shutdown. It needs a `tnswire` change (`ServerConfig::write_timeout: Option<Duration>` applied around `io_write_all` in `TnsStream::write_packet_flags`). Wrapping the stream from TrixDB needs `futures-io` as a direct dependency, which changes `Cargo.lock`.

## G20.B credit, encoders, cancellation: incomplete (LOB chunks, matched count)

- **Path.** MySQL: `stream_outcome` → `CreditGate` (2 credits) + channel of 1 → `send` releases after `end_row` of the whole batch; `StreamEvent::{Batch,Eof,Failed}`; `RowEncoder` / `ColumnEncoder` from descriptors; rows kept strictly below `U24_MAX`. TNS: `tnswire` pulls on client Fetch → `TypedCursor::next_batch` → one `fetch_bounded` batch; write completes before the next pull; `convert::ColumnEncoder`.
- Cancellation: per-connection generation claims; disconnect, task abort and dropped fetch cancel only their own generation (`QueryCursor::cancel_generation` + `CancelFlag::cancel` on TNS).
- **Previous.** Per-row `cell` / `encode_value` without a compiled encoder, channel depth 2 without credit.
- **Defects repaired from the checkpoint.** `WriteDeadline::poll_write` type error. TNS routed every single execution through `prepare`, which rejects DDL, PL/SQL and transaction control (now `Session::execute`; the cache serves array DML only, with one re-prepare on `StaleStatement`). Unarmed `CancelToken` rejected every request (`cancelled_before_start`). Encoders rejected neighbouring value types that schema inference produces. Vectored writes are forwarded.
- **Witness.** `wire.rs::small_batches_stream_every_row_and_an_oversized_row_is_an_error`, `backend.rs::direct_only_statements_run_and_stale_batches_are_prepared_again`, `session::tests::{claims_cancel_only_the_claimed_generation, credit_gate_has_one_queued_and_one_writing_permit, ok_response_reports_status_and_counters_independently, an_unarmed_token_is_not_a_break_and_an_armed_cancel_is}`, the `convert` byte fixtures in both crates.
- **Gaps and limits.**
  - No LOB locators or chunked LOB reads: LOB values travel inline under the row cap.
  - `matched` / `changed` are never filled by the engine (`execution_of`, `execute_prepared_inner`). MySQL `affected_rows` is the changed count from `dml::update`; `CLIENT_FOUND_ROWS` is not exposed by `opensrv-mysql`.
  - `warning_count` is always 0 from the engine. `opensrv-mysql` 0.7 writes a zero warning field and default status flags on the result terminator.
  - MySQL does not notice a disconnect while a statement is still computing its first batch; it is cancelled at the first failed write or at shutdown.
  - A break that lands between the worker's token check and the engine installing its signal does not stop that statement.
  - A MySQL worker limit below the session cap can queue `COMMIT` behind statements waiting on row locks (TNS commit/rollback calls are exempt).
  - `tnswire` defect found: `CancelToken::new()` reports cancelled until armed, contrary to its doc (`contract.rs`).

## G20.C

Kept. `outstanding_workers` still counts guards held by the blocking closures.

## G07 harness findings

| Finding | Disposition |
|---|---|
| Build identity, lock hash, rerun-if-changed | Already in `bench/build.rs`; unchanged |
| Backend isolation | Write layers already in memory; raw read redb now in memory (`export_raw_redb`) |
| Fold cost, two-sided write check | Already in source |
| `insert_single_read_committed` name | Present and re-asserted in `sqlite_vs_trixdb.rs`; no change |
| Instrumentation A/B, `--pace 0`, `catch_unwind` | Already in source |
| Allocator slot lifetime, `Role::Client` | `retire_worker_slots` called and covers clients; wire workers tagged; harness buffers sized before the scope |
| Role pooling, slow-reader contract, alias points, 1M rows | Already in source |
| Order alternation, revision difference, release/quick, throughput, truncated histograms | Already in source; truncation now checked for every histogram; `path.clone()` type errors in `load_report` fixed |
| Overlay patch second hunk | Present. It applies to `b773fc0` as committed but failed on a CRLF checkout; `g07_overlay.py` now normalizes it and checks out LF |

**G07.A incomplete.** The overlay patch applies (checked with `git apply --cached --check` against `b773fc0`), but the current harness cannot build on `b773fc0`: that tree has no `trixdb-ir` crate (`bench/Cargo.toml`, `points.rs::BoundCmp`), its `BoundExpr::Column` has no `declared` field and `Binary` uses the parser's operator. Other API differences were not enumerated. A pre-G08 baseline needs a revision-specific adaptation of the harness or a later baseline revision.

**G07.A-D stay unmeasured.** Nothing was run; no result is claimed.

## Risks

All of the above is uncompiled. Highest-risk spots: async `Send` bounds in `session.rs` of both servers, `Poll` plumbing in the MySQL `lib.rs`, and harness files that no compiler has seen since `c8f0a86`. New option fields (`MysqlOptions::{max_inbound_bytes, handshake_timeout}`, `TnsOptions::max_workers`, `TrixdbLimits::max_workers`) break exhaustive struct literals; the in-tree ones use `..`.
