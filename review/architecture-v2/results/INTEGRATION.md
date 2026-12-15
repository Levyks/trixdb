# Production paths to inspect

Start at `6e61bfe`. The [current assignment](../THROUGH-G20.md) specifies the work. The [70-item record](THROUGH-G20.md) remains authoritative for scope. Use this page to keep the most important traces together across context resets. Replace each open observation with the final route, source revision, removed path and remaining risks as that group lands. Keep it brief.

## A. Prepared read and generic query

**Open.** `trixdb-engine/src/lib.rs` forwards the session to `trixdb-sql`. Its standalone `compile_and_execute_plan` is disconnected. Start in `session/execute.rs` and inspect `simple_plan_cached`, `execute_simple_select`, `plan_from_logical_template` and `build_query_executor`.

Trace a bound point lookup and a forced generic read. For each, identify where the plan is produced, how the saved program reaches execution, where the bind and current user are read, what touches storage and what supplies the first returned row. Explain why neither branch can bypass admission or use another session's state. Show how the same pipeline covers the old operator families.

## B. Constrained write and settlement

**Open.** `execute_unified_insert` and `execute_unified_delete` have no application callers. The real write paths still use `dml.rs`. The proposed lifecycle exists separately from session transaction state.

Trace a successful indexed write and a late unique failure in a prepared batch. Identify candidate ownership, guard/index maintenance, error row, rollback of the current statement, retained earlier work and eventual commit or uncertainty. Name the common effects path for UPDATE, DELETE, MERGE, INSERT ALL, triggers, cascades and views.

## C. Persistence and language context

**Open.** Catalog and rowstore moves are real. The proposed upgrade only handles partition zero. A declaration of `Invocation` does not establish a stored execution path.

Trace a partitioned table and index through copy and reopen. Explain why incomplete destinations cannot be published. Trace an Oracle definition consumed by MySQL from creation through codec, lookup, rights, nested execution and caller-facing result. Identify the production domain and comparison owners.

## D. Public API and both wire paths

**Open.** Inspect `TransactionGuard`, `Param::to_owned_value`, `params!`, `stream_outcome`, MySQL listener shutdown and `TypedCursor::next_batch`. A bounded queue alone cannot establish settlement.

Trace memory and relaxed commits to their receipts, a typed NULL to its descriptor, and a prepared request per protocol from verified identity to bytes. Follow a mid-fetch failure and a dropped connection until the actual worker exits. Identify where success is explicit and how resources and transaction state are settled.

## E. Tools and final reconciliation

**Open.** Trace a real CLI benchmark workload and its reported metric. Reconcile G07's original audit findings against the updated harness. Inspect remaining SQL package ownership and import direction from the facade and both servers. Record what still depends on transitional code. Revisit A–D on the final revision before recording F1–F4. Keep executable verification separate.
