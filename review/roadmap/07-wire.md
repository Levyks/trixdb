# tnswire as a standalone Oracle server library

[Queue](../../ROADMAP.md) · [Boundary review](../WIRE.md) · [Prepared SQL and cursors](06-performance.md#p2)

**Keep the factory → authenticated session → cursor architecture and one public crate.** Expand the reusable server mechanics and reduce backend-specific SQL policy. The standalone acceptance case is an external Rust package implementing a small in-memory answer service without either TrixDB or DbSaci. Read sibling repository instructions before editing them. Paths below are relative to the respective repository.

| Responsibility | Final owner |
|---|---|
| TNS, TCPS option, ANO, authentication proof, session lifecycle, TTC parse/execute/reexecute/fetch, capability negotiation, bind decoding, array framing, Oracle error framing | tnswire |
| Original statement, Oracle occurrence layout, dense Oracle rendering helper, batch and cursor abstractions, descriptor and encoder pairing, typed values, raw escape hatch | tnswire |
| AST and result kind, supported language, execution, implicit commits, affected rows, statement cancellation, identity mapping and permissions | Each consumer |
| PostgreSQL/MariaDB bind syntax, casts, translation, emulation, target error interpretation and position mapping | DbSaci |
| Backend selection, administration, signals, metrics export, logging, deployment and installer | Hosting application |

No shared dependency between TrixDB's neutral SQL contracts and DbSaci. They adapt independently to the same Oracle-facing API. Keep transport independent from any future MySQL frontend.

## W1

### 1. Listener ownership

Current `tnswire/src/server.rs::run_with_listener` waits on process signals and counts globally. `trixdb-server-tns/src/lib.rs::TnsHandle::stop` aborts only the accept task. The review connected an existing client and successfully ran a query after stop returned. Make this a permanent failing network test.

```rust
// Proposed public control surface in tnswire.
pub struct ServerHandle { /* address, shutdown requests, supervisor join */ }
// Server::start(self, listener: TcpListener) -> Result<ServerHandle> (async)
// handle.local_addr() -> SocketAddr
// handle.stop_accepting(&self) -> Result<()> (async, waits for accept-loop acknowledgement)
// handle.cancel_session(&self, id: u64) -> Result<()> (async)
// handle.shutdown(self, grace: Duration) -> Result<ShutdownReport> (async)
// report = accepted, drained, cancelled, timed_out, task_errors
```

1. Allocate per-instance semaphore, ID generator, session registry with cancellation senders, admission-close signal and owned `JoinSet`. Validate configuration and build TLS acceptor before reporting ready. Accept loop selects admission-close, reaping tasks and accept. Acquire a permit immediately after accept **before spawning**. On no permit reject/close according to current wire contract. Hold permit through handshake, login, cursor cleanup and final session release. No detached per-connection tasks. Back off transient accept errors while still observing shutdown.
2. `stop_accepting` drops the listening socket and acknowledges. Established sessions may continue. `shutdown` also requests drain, stops new statements, waits until grace deadline, signals remaining operations, closes transports, finishes cursors and rolls back uncommitted sessions. Abort remaining cancellable async tasks only after bounded cooperative cleanup. Join them. A running blocking job cannot be aborted by simply dropping its future. Track those jobs with their own completion signals. Return an explicit timeout report if any remain, keep the supervisor alive to reap them and never claim the store was released prematurely. Drop requests cancellation without blocking. Move signal handling to DbSaci CLI and examples. Let the host await its shutdown trigger and then call the handle.
3. TrixDB `TnsHandle` owns this handle. Expose an awaitable shutdown returning result/report. Remove `stop()` and use `shutdown(Duration::ZERO).await?` for immediate shutdown. Update all tests to check the report. `DbSaci` maps administrative kill requests to its own listener ID and keeps its policy outside the library. Cancel request targeting an old ID must never affect a replacement connection.
4. Add instance budgets for pending encoded bytes, outstanding cursors, cached descriptions, handshake and idle time. Initial documented examples use 64 cursors, 128 cached statements and 4 MiB pending output per session. Enforce before allocating large buffers. Over-limit fetches are segmented at valid row boundaries or return explicit resource errors. Preserve existing negotiated frame limits. Test two simultaneous listeners each with capacity one, concurrent handshakes, cap rejection, release on login error, abrupt disconnect, and A shutting down while B keeps querying. Drop all handles and immediately reopen the file on Windows.

### 2. Cancellation and transaction contract

Replace local partial-header state in `race_break` with a persistent per-connection decoder. One owner reads the socket. Buffer incomplete headers, payloads and subsequent messages across select cancellation. Dispatch complete packets in order. A break targets only the active request generation. Complete cleanup before acknowledging the next statement. Test split at every header byte, fragmented payload, completion before final fragment and ordinary next request already buffered.

Use a per-request cancellation token. Backend cancellation must not need the session mutex held by execute. Pass the token to P3 operators and a bounded compute pool. Check at least every 256 scanned entries, at operator/batch boundaries, waiting for queues and before commit admission. Use Q1 undo on cancellation. After C2 enqueue, allow commit finalization and report outcome accurately. Never turn an ambiguous commit into a successful rollback or automatically rerun the request.

| Event | Required behavior |
|---|---|
| Oracle clean logoff | Preserve deliberate clean-logoff commit behavior. Commit once, propagate failure when a reply is possible, finish resources and close. |
| Lost connection, forced stop or cancelled login | Roll back pending work, finish resources, no implicit success. |
| Explicit commit/rollback | Respect backend cursor-survival capability. Invalidate or retain according to that documented capability. Never leave a stale cursor ID. |
| Client requests autocommit | Apply once after successful statement or successful batch under chosen batch contract. No double commit between session and wire. |
| Statement failure | Correct vendor error and offset, undo failed statement, preserve valid prior work, report session loss when required. |
| Array failure | Default atomic TrixDB batch with failing row index. Reject unsupported partial-success flags explicitly. Preserve tested DbSaci modes. |
| Unknown outcome | C1 error, stop further work and require reconciliation. No silent success on logoff. |

Redact `LoginContext` and `Credentials` Debug output. Explicit `Debug` implementations must never print secrets or user-supplied SQL/bind contents. Give ordinary factories principal and negotiated profile only. Provide the verified secret to opt-in DbSaci session opening through a narrow credential capability. TrixDB needs only identity. Reject development fallback credentials when binding to a non-loopback local address, including wildcard binds. Tests use loopback. A schema mapping alone supplies no application authorization. Keep the existing tnswire no-password default denying login.

## W2

### 1. Replace the backend contract

Treat W2 and W3 as one coordinated change. Replace `OracleBackend` in `src/backend.rs` with one typed contract. Retain factory and cursor roles, reshaping traits as needed. Use async-trait for object safety. Update all real consumers before declaring the interface complete. No public legacy adapter. Example shapes leave codec details private.

```rust
pub struct Occurrence {
    pub bytes: std::ops::Range<usize>,  // original SQL, checked UTF-8 boundaries
    pub slot: usize,                    // resolved index in input/output layout
    pub direction: Direction,           // In, Out, InOut
}
pub struct Statement {
    pub sql: std::sync::Arc<str>,
    pub layout: BindLayout,             // occurrences, labels and typed slot metadata
}
pub struct Request<'a> {
    pub statement: &'a Statement,
    pub input: Input<'a>,               // one bind slice or an array of rows
    pub describe: DescribeCaps,
    pub cancel: CancelToken,
    pub auto_commit: bool,
}
pub enum Reply {
    Rows(Box<dyn OracleCursor>),
    Affected(u64),
    Returning { affected: u64, by_row: Vec<Vec<OutValue>> },
}
#[async_trait::async_trait]
pub trait BackendSession: Send + Sync {
    async fn execute(&self, request: Request<'_>) -> Result<Reply>;
    async fn commit(&self) -> Result<()>;
    async fn rollback(&self) -> Result<()>;
    // Add explicit capability methods for describe-only, prepare and close.
}
```

Keep `open_session` per authenticated connection, reuse connection-local descriptors and cursor state, implement unsupported optional methods as explicit errors. A describe-only operation must cause no DML, default or sequence evaluation. Add a typed prepared-kind path for clients needing metadata before execute. For ordinary execution encode exactly one backend result. Eliminate first-word SQL dispatch and WITH-substring heuristics from the new path. Remove the obsolete dispatch code. No attempt to “try as SELECT” after DML. Test leading comments, optimizer hints, whitespace, WITH containing a DML word in a string or comment, zero-row SELECT, result-producing DML, explicit session command and malformed input. Count backend invocations.

### 2. Bind layout

1. Extract Oracle discovery from `src/wire.rs` into `src/bind.rs`. Capture original SQL unchanged and spans, original labels, occurrence ordinals, logical slots, direction, datatype and batch mapping. Keep protocol semantics for repeated bind-by-name and bind-by-position, including PL/SQL differences already supported. Reuse statement metadata on reexecute. Validate changed array shape and slot count each time. An OUT-only value has a descriptor, no fictitious IN consumption.
2. Keep a checked `render_with` over occurrence ranges for downstream rendering. Validate monotonic, nonoverlapping UTF-8 byte ranges, slot bounds and complete input shapes. Append untouched slices between occurrences. Example policy for compacted slots `:4,:2,:4` is dense Oracle `:1,:2,:1` for shared labels. A positional driver that sends distinct values per occurrence keeps its own layout. D2 embedded raw numeric spelling remains independently defined. Expose structured layout directly to TrixDB. Use dense rendering only as a transitional option. No Oracle-to-backend SQL translation here.
3. Add fixtures reusable by both repos including `:1,:1`, `:x,:X`, numeric gaps, out-of-order labels, mixed names, Oracle alternative quoting, comments, quoted identifiers, colon in timestamp, doubled quotes, UTF-8 prefix, assignment operator, returning IN/OUT and a null first row followed by a populated array row. Assert original offsets, occurrence mapping, values and reply. Test real driver reexecute after changed NULL type. Never infer whole-batch type solely from the first value.
4. Remove PostgreSQL casts, `::bytea`, MariaDB CHAR casts, dialect bind strings and SQLSTATE guesses from the new API. Retain original RETURNING information for protocol framing. Backend owns target-specific clause removal and generated SQL. Preserve source position through adapters using an offset map.

### 3. Descriptors, cursors and standalone ergonomics

Introduce `EncodedRow`, `Batch`, a buffered cursor constructor and a typed row writer. Resolve the client profile and `DescribeCaps` **once** to a descriptor + encoder pair per result column. A typed writer checks arity, nullability and value compatibility. Provide exact decimal digits/sign/scale, binary float, bytes and temporal components including fractional precision and offset. Avoid formatting and reparsing SQL-style timestamps. Preserve a raw encoded-row cursor escape hatch for existing consumers. Exact decimal information stays intact to the adapter, which reports range limitations.

Buffered cursor `next_batch(n)` produces only requested rows and respects byte limits. Streaming cursor wraps P3 or a backend iterator. `finish` is idempotent across EOF, explicit close, cursor replacement, error, cancellation and session loss. Test descriptor plus payload fixtures for JDBC, ODP.NET, Python thin and oracle-rs across existing server personas. Cover negative exact numbers, scale, NULL, empty string, bytes, UTF-8, timestamps and unsupported precision. Keep existing byte fixtures unchanged unless a driver-backed correction is documented.

Expose a documented stable surface for factory, session, request, reply, cursor, errors, descriptors and codecs. Gate rustls, tokio-rustls and PEM dependencies and TLS code behind a `tcps` feature enabled by default initially. Reject TLS configuration when disabled. Keep raw TTC internals private where possible. Add optional event hooks for accept/login/execute/first batch/fetch/error/cancel/close with connection ID, statement ID, counts and durations. Never block request progress waiting on metrics. No required HTTP, metrics backend, translator or database dependency.

## W3

1. Migrate `examples/mock_server.rs` to the new contract. Add a standalone many-row example with two fetches, abandoned cursor and a subsequent successful query. Create a disposable downstream crate depending only on tnswire, Tokio and necessary trait utilities. Compile and run against its path without either sibling consumer present. Test minimal build and default TCPS build. Publish a README snippet exercised as a doctest, support matrix and resource-lifecycle notes. No crate publishing is part of this task.
2. In TrixDB `trixdb-server-tns/src/backend.rs` replace `normalize_pass_through_placeholders` with mapping of W2 layout to D2 parameters. Use original SQL plus occurrence metadata. Call P2 once. Map Rows to a P3 cursor, encode only requested chunks, use P2 mutation counts/outputs, ensure unsupported SET clauses fail. Replace `convert.rs` temporal roundtrips with typed conversions. No SQL rescanning or target rendering. Verify all four client integrations. Add the commented query, numeric gap binds and multi-fetch early close to permanent tests.
3. In DbSaci move PostgreSQL placeholder, type-cast and error rules to `src/backend.rs` or its modules. Move MariaDB renderers, duplicated positional values, types and error rules to `src/mariadb/mod.rs` and `types.rs`. Preserve PostgreSQL streaming, MariaDB fetch commands, current translation goldens, error position mapping, PL/SQL policy, RETURNING and backend-specific session emulation. Use hooks to shrink `src/server.rs::ObservedBackend` only after comparing metric counts. Keep CLI signals and administrator policy in DbSaci.
4. Confirm `../sybil/Cargo.toml` and TrixDB refer to same sibling during development. After an approved tnswire revision is available remotely, update `../sybil/Dockerfile` and `../sybil/.github/workflows/ci.yml` to that exact same SHA and review lockfiles. No invented SHA. If unpublished, leave a documented pin step open. Remove obsolete traits, backend-specific logic and duplicate scanners in the coordinated change. Document breaking changes and check both consumers against one revision.

```powershell
python -B review/roadmap/check.py wire 600 test --locked --all-targets
python -B review/roadmap/check.py wire 300 test --locked --doc
python -B review/roadmap/check.py wire 600 test --locked --no-default-features
python -B review/roadmap/check.py root 600 test --locked -p trixdb-server-tns
python -B review/roadmap/check.py root 900 test --locked -p trixdb --features tns -- --nocapture
python -B review/roadmap/check.py sybil 600 test --locked --lib
python -B review/roadmap/check.py sybil 600 test --locked --test translate_golden
```

Follow the sibling CI matrix with external job timeouts. Use `DBSACI_CORPUS_LEDGER=1` and the exact environment variables and testcontainer images in `ci.yml`. Run `python -B review/roadmap/check.py sybil 1800 test --locked --test corpus -- --test-threads=1` per environment. At the reviewed revision PostgreSQL uses 13/16/18 with orafce. MariaDB uses 11.8 with lctn=0 upper/lower, lctn=1 upper, and 12.3 with explicit collation. Run the client ledger jobs separately. No widening expected failures to make CI pass. Compare each failure identity and justify any removed failure. Mark unsupported environments unverified.

**Done** when two listeners stop independently, every accepted session and cursor is accounted for, no detached work survives successful shutdown, committed data is consistent after immediate reopen, leading comments can't change dispatch, every bind fixture passes, standalone example runs and both consumers show no new client failures.
