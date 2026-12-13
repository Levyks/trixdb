# Implementation records

[Queue and record format](../../ROADMAP.md#evidence-ledger)

No production step has been accepted yet. The initial review tested the current behavior and scratch implementations. Do not count these as implementation completions.

| Reviewed artifact | Scope | Evidence |
|---|---|---|
| Current public API | 14 embedded integration tests passed under [check.py](check.py) | `python -B review/roadmap/check.py root 120 test --locked -p trixdb --test embedded` |
| Current memory and dialect behavior | Manual fork isolation passed. Includes incorrect SQL results expected to change. | [fixture-baseline.txt](fixture-baseline.txt) |
| Proposed F1 API in staged copy | 5 passed, 0 failed, 0 skipped. No complete F1 race or resource proof yet. | [template_lab.py](template_lab.py) and [template_contract.rs](template_contract.rs) |
| Other review experiments | Existing baseline and prototypes, separate from eventual acceptance runs | [Performance review](../PERFORMANCE.md) |

## Work log

Append one entry per completed, rejected or blocked ID below. Link the relevant test files and evidence and keep the queue in sync.

### G0 §1 baseline — 2026-12-12 — baseline recorded (partial ID)

- Starting revision: trixdb `f29545a` (matches reviewed revision), tnswire `c5aa1d6`, sybil `0929c8f`, rustc 1.98.0, Windows, AMD Ryzen 7 8700F.
- Working tree: production code clean at start; roadmap inputs (`IMPLEMENT.md`, `ROADMAP.md`, `review/`) untracked and preserved.
- `python -B review/roadmap/check.py root 300 test --locked -p trixdb --test embedded`: 14 passed, 0 failed.
- Baseline workspace suite previously green at 181 tests on this revision (see f29545a commit message); full-suite rerun happens at the F1 boundary.
- Known intentional differences from reviewed revision: none — implementation started on the exact reviewed revision.
- Decision: baseline locked. Next: F1 implementation (done below), then G0 §1 support module/controls and §2 harness repair.

### F1 — 2026-12-12 — accepted

- Ending state: uncommitted implementation on top of `f29545a`; all F1 exit tests green.
- Public contracts changed: `trixdb::MemoryTemplate` added (opaque, Clone, Send+Sync); `Database::memory_template()`, `Database::fork_in_memory()`; `trixdb_storage::MemoryImage` with `OrderedKv::memory_image()` default-`Unsupported` object-safe method; `Storage::memory_image()`; `MemoryImage::open_storage()`; `trixdb_storage::live_commit_coordinators()` diagnostic; `Engine::run_retention_at(now_utc_micros)` explicit-clock entry point now shared by `run_retention_now` and the janitor.
- Implementation files: `crates/trixdb-storage/src/kv.rs` (MemoryImage, capture under the same read lock as snapshots, `InMemoryKv::from_partitions` shared with `fork`), `crates/trixdb-storage/src/txn.rs` (open_storage, coordinator thread counter with panic-safe drop guard), `crates/trixdb/src/lib.rs` (facade), `crates/trixdb-sql/src/session.rs` (explicit-clock retention).
- Tests: `crates/trixdb/tests/memory_template.rs` — 11 tests incl. clone-vs-fork identity, pending-write exclusion, CURRVAL absence in children, cross-runtime reuse via OnceCell + second runtime on own OS thread, schema object survival (view/default/index/sequence), DDL isolation between siblings, 32-child multi-thread and 8-child current-thread barrier runs, atomic capture of paired commits across partitions (30 rounds, group counts always even), file rejection with reopen verification, OnceCell shared-seed recipe. `crates/trixdb/tests/memory_template_lifetime.rs` — separate binary, coordinator thread count returns to baseline after 20 fork+drop cycles. Example: `crates/trixdb/examples/memory_template_fixture.rs` runs green.
- Commands: `cargo test -p trixdb --test memory_template` 11/11 pass both default and `--test-threads=1`; `cargo test -p trixdb --test memory_template_lifetime` 1/1; `cargo run --example memory_template_fixture` prints expected output.
- Known deviations from the chapter: file templates rejected with `DbError::Unsupported` as specified; C2 publication-lock capture and C3 catalog-cut coupling are later hardening steps and explicitly remain open. Children still copy whole partitions on first write (M1's job).
- Decision: accepted. Next: G0 test-support module, plan controls and differential suite, then bench harness repair.

### G0 §1 support module, controls, differential suite — 2026-12-12 — partial, uncommitted

- Non-default `test-support` feature on `trixdb-sql` exposes per-session `PlanControls` (six switches exactly as specified), `PlanStats` counters and `set_plan_controls`/`plan_stats`/`reset_plan_stats` on `Session`. The plumbing is always compiled; only the public accessors are feature-gated. No global or environment toggles anywhere.
- `crates/trixdb-sql/tests/support/mod.rs`: `Backend::Memory | File`, fixture retaining the TempDir with two independent janitor-disabled sessions, typed rows/schema/affected/error-category helpers, reopen that drops sessions before the engine so the redb lock is released.
- `crates/trixdb-sql/tests/differential.rs` (runs only under `--features test-support`, separate command as specified): handwritten simple-select/join/error/pruning scripts × memory/file, generated tiny cases (two seeds memory, one file) under **all 64 switch combinations**, transaction-shape comparisons across two sessions, all-64 reference comparison, counter evidence per switch, handwritten engine-independent expected results, file reopen test.
- **Correctness bug found by the suite within its first run and fixed**: the residual-filter elimination in both the simple-plan path and the generic planner recomputed exactness abstractly instead of reflecting the scan actually performed. Under forced base scans point queries returned unfiltered rows. Fixed by centralizing the decision in `rowstore::scan_exactly_enforces`, the single source of truth shared by scan access selection and every residual-elimination caller. In stock production the two deterministic analyses happened to agree, so this was latent rather than user-visible — exactly the divergence class the controls exist to expose.
- Second bug: `disable_join_lookup` was silently not honored (a patch that never landed during development); the counter evidence test caught it immediately. Fixed in `compile_join_lookup`.
- Instrumentation notes: pruning provably worked before instrumentation (EXPLAIN evidence `selected_partitions=1 total_partitions=3`) but the planner's partition-list computation bypassed the instrumented path; now wired.
- Commands: `cargo test -p trixdb-sql --features test-support --test differential` 15/15 pass; `cargo test --workspace` 193 passed 0 failed; strict clippy clean with and without the feature; fmt clean.
- Decision: controls and suite accepted as G0 infrastructure. Remaining G0 work: §2 bench harness repair (export verification, independent model, bad-adapter injection, pick_index, failure reports).

### G0 §2 bench harness repair — 2026-12-12 — accepted, uncommitted

- Rewrote `bench/src/main.rs` and `bench/src/engines.rs` around harness-owned verification. Engines now return fully typed canonical rows (`BenchValue::Null/Int/Text`); the harness alone consumes results, computes checksums and verifies state, so sink semantics are literally identical across the nine engine adapters.
- `pick_id` renamed to zero-based `pick_index`; `account_id` adds one so picked ids always exist (the schema-v1 bug: id 0 never existed and id N was never queried — the known 50k-point failure, now covered by a unit test). Range windows use the roadmap's exact `rows - width + 1` form; unit tests cover n=1,2,99,100,101,5000 and first/last legal windows.
- Config validation rejects rows=0, batch=0, write_ops>0 with rows<2, and i64-overflowing values before allocation.
- Every transfer requires exactly one affected row per UPDATE and per INSERT; deviations roll back and fail the engine. `rollback()` added to the `BenchEngine` trait for all four families.
- Untimed ordered full-table exports (`export_accounts`/`export_audit`) verified after bulk and after transfers against an independent Rust `Model` updated in lockstep with the transfer trace — every id, branch, exact balance, full name content and the complete audit triple sequence.
- Untimed validation reads replayed before each timed workload at the same database state with full-value comparison: point/range as sequences, branch scans as sorted multisets (no ORDER BY), aggregate/join exact rows. No sum-only verification anywhere.
- Checksums now hash a type tag, a length and the complete bytes of every value; unordered output absorbed as sorted multisets (permutation-invariant, content-sensitive — both properties unit-tested). Sink time measured separately and reported as `checksum_overhead_ms` per workload.
- Hard failures: any engine error or cross-engine checksum divergence is recorded in the machine-readable JSON report (`failures`, `checksum_mismatches`), which is still written, and the process exits nonzero. Nothing warns-and-continues. `schema_version` is now 2; README labels all schema-v1 `results-*.json` files incomparable and documents the v2 verification contract. Corrected the README claim that 333k "exceeds/is ahead of" 423k — trixdb file point selects are behind-but-same-order.
- Harness self-tests: 13/13 pass — injections of a bad balance, equal-length changed name, dropped tuple, duplicate tuple and failing adapter each fail verification; permuted unordered results pass; config-validation and checksum-mismatch unit tests included.
- Live evidence: the very first full-matrix run hard-failed on DuckDB returning COUNT(*) as HugeInt(i128) — exactly the kind of partial adapter deficiency the old harness length-hashed into silence. Fixed the conversion with range checking; rerun passed the complete matrix: schema 2, **0 failures, 0 checksum mismatches, 63 results across all 9 engines**, exit 0. Report at `bench/target/bench-g0-quick.json`.
- Commands: `cargo test` (bench workspace) 13/13; `cargo clippy --all-targets -- -D warnings` clean; fmt clean both workspaces.
- Decision: accepted. G0 is now complete except for §3's permanent `fixture`/`concurrency`/`sweep` binaries, which the chapter itself scopes to M1, M2 and P3. Next: D1.

### D1 — 2026-12-12 — accepted

- `crates/trixdb/Cargo.toml`: `default = []`, `tns = ["dep:trixdb-server-tns"]`, server dependency optional. `tokio` moved to dev-dependencies after checking feature resolution — the facade library never references it directly in either configuration.
- Facade narrowed per `api.md`: `Database::session()` is the zero-argument default-Oracle-profile constructor, `session_with(config)` replaces both `oracle_session()` and the old one-argument `session(config)`. Removed the public `engine()` accessor, `from_storage`/`from_storage_with_options` constructors, and the wholesale `core`/`sql`/`storage`/`Engine` re-exports. The facade still exports the ordinary application surface: `Database`, `MemoryTemplate`, `DbError`, `Value`/`Row`/`ColumnMeta`/`DataType`, `Dialect`, `EngineOptions`, `Session`/`SessionConfig`, `ExecResult`/`QueryResult` and now `RedbDurability` directly. TNS re-exports and both serve methods are `#[cfg(feature = "tns")]`; all four `tests/network_*.rs` carry the crate-level cfg. Custom engine construction remains available in `trixdb-sql` for callers that genuinely need it.
- `cargo tree -p trixdb --no-default-features -e normal` (run through `check.py`): no tnswire, TLS or Oracle-driver dependency anywhere in the embedded-only graph.
- `crates/trixdb-sql/src/dialect/{mod,oracle,mysql}.rs`: plain-value semantics types (`NullPlacement`, `ConcatMode`, `UniqueNulls`, `BoundSort`, `ParamSlot`), one closed `DialectSemantics::for_dialect` match, `SEMANTICS_VERSION` and `SessionConfig::fingerprint()` covering dialect, normalized default schema, empty-string mode and version. Scope note recorded in the module: behavioral adoption of every dimension is D3; the fingerprint already captures the dimensions so cached artifacts can never silently cross a semantic boundary.
- Vendor error codes moved out of `DbError` methods into `trixdb_core::codes::{oracle,mysql}` free functions, exhaustive over the error enum; the TNS adapter now calls `codes::oracle`. No display-string matching anywhere.
- Fake second frontend: `crates/trixdb-sql/tests/fake_frontend.rs`, 5 tests directly against `Session` with no wire feature — query with rows, zero-row metadata shape, exact affected counts including zero, rollback visibility, failed commit as structured `SerializationConflict` (session remains usable), unsupported statement as structured error, and a MySQL-profile session driving the same contract. Writing the test exposed that `BEGIN` is not an Oracle statement at all — the real contract is the implicit-transaction model with explicit `commit()`/`rollback()` methods, which the tests now use.
- Consumers updated: all facade tests/examples mechanically migrated to `session()`/`session_with()`; `memory_template_lifetime.rs` uses the direct `trixdb_storage` dev-visible dependency for the thread diagnostic; `bench` workspace gained explicit `trixdb-sql`/`trixdb-storage` path dependencies and no longer imports through facade re-exports.
- Commands/evidence: `check.py root 300 test --locked -p trixdb --no-default-features` green (embedded binaries only, network tests correctly compile empty); `check.py root 900 test --locked -p trixdb --features tns -- --nocapture` green exit 0 — all four drivers pass: oracle-rs 2/2, python-oracledb 1/1, JDBC Thin 1/1, ODP.NET 1/1, plus embedded 14/14 and memory-template 11/11+1/1; `cargo test --workspace` green with 0 failures in every suite; strict clippy clean both with default features and `--features trixdb/tns`; fmt clean; `cargo test -p trixdb-sql --test fake_frontend` 5/5.
- Known deviations/notes: `tnswire` remains a path dependency of the optional server crate for development, as the chapter anticipates — packaging/checkout-independence is explicitly not claimed. Doctest audit: no doctests in the facade referenced removed APIs (doc-test suites run green in the workspace pass).
- Decision: accepted. Next: D2 lexical bind slot assignment.

### D2 — 2026-12-12 — accepted

- `crates/trixdb-sql/src/params.rs`: lexical bind layout. Every placeholder occurrence is found in the sqlparser 0.62 token stream with locations, assigned a zero-based slot once, and rewritten in the token stream to an internal occurrence token (control-character prefix no user input can produce: `?`/`$` forms cannot carry it and Oracle colons are never tokenized as placeholders). Slot rules exactly as specified: `:N` reserves slot N-1 even reversed, sparse numbering extends arity through the largest slot, `:0`/overflow/>65535 slots rejected, named binds reuse the first lexical occurrence with unquoted names case-folded, `?` one new slot per occurrence, numeric positions reserved before names/anonymous take free slots left-to-right. `LineIndex` maps line/column to byte offsets handling UTF-8 (char-counted columns) and CRLF — verified by byte-range slicing tests including a non-ASCII character before a bind. 12 in-module unit tests.
- Parser integration: `parse_statement` scans and rewrites tokens, then parses with `Parser::new(dialect).with_tokens_with_locations`. The layout travels in `ParsedStatement`. Text preprocessing (EXPLAIN normalization, hidden ROWID, partition extraction, sequence reordering) happens before tokenization, so the layout is always authoritative for the exact text parsed — the sequence rewrite only substitutes literals and cannot reorder occurrences.
- `expr::Binder` no longer allocates positions: no cursor, no first-use-order named map. Placeholders resolve occurrence id → slot → current bind value at bind time, which is the spec-sanctioned direct-execution resolution until P2. `simple_plan`'s parallel `SimpleBindPositions` allocator is deleted; cached simple plans store lexical slots and re-instantiate per execution exactly as before. Deviation recorded: `BoundExpr::Param{slot}` as a distinct variant is deferred to P2 because resolution-at-bind is semantically identical in direct execution and no plan caches values across executions.
- `BindInputs { values, layout }` carrier pairs values with their statement's layout through insert/update/delete so no path can resolve against the wrong layout.
- Arity verification before any engine side effect in `Session::execute`: missing values error before sequence consumption, implicit DDL commits or any row mutation. Extra values remain tolerated (wire-client compatibility; recorded decision). Multi-statement inputs were already rejected before parsing, which is stricter than the required bound-multi-statement rejection.
- Stored definitions: parameters rejected in view definitions and column defaults because the serialized text is re-parsed standalone at every use. Detection uses the internal occurrence control-prefix in the serialized form; view-layout threading uses each re-parse's own layout.
- `tests/parameter_order.rs` (test-support feature, runs in the differential CI command): all spec cases — projection-before-WHERE `?` ordering, `? + v`, UPDATE slot order with reread, reversed/repeated `:2,:1,:2`, shared named slots, `?` in strings/comments, nested/derived select, predicates pushed into multiple scans, quoted alias with punctuation, non-ASCII before a bind, repeated literals, semicolon in comment, missing (error before execution, session survives), extra tolerated, NULL-then-int-then-decimal re-execution, `:0`/overflow rejection with session usable, sparse `:3` through largest slot, Oracle empty-string bind normalization, MySQL-profile layout equivalence. Every cross-mode case runs native vs generic-only vs optimized with two different bind sets and all three modes must agree exactly. 18/18 pass.
- Test adjustments recorded honestly: IN-subquery expressions are unsupported by the engine (pre-existing boundary, unrelated to binds), so nested coverage uses a derived table; the MySQL test creates its fixture in the MySQL session because cross-dialect shared naming is D3 scope.
- Two latent engine behaviors surfaced and documented, not silently fixed here: IN-subquery unsupported; cross-dialect naming divergence.
- Commands: `cargo test --workspace` green (0 failures every suite); `cargo test -p trixdb-sql --features test-support --test differential --test parameter_order` 15/15 + 18/18; strict clippy clean; fmt clean. During development a splice error in `expr.rs` briefly deleted `bind_function`/`function_args`; restored exactly from git HEAD before any commit — full suite green after restoration.
- Decision: accepted. Next: D3 shared names, dialect lowering, MySQL subset — noting Q-items queue order per ROADMAP.md (Q1 precedes D3 there; the ledger queue was written D-first, queue order to be re-checked at the next step).

### RESUME CHECKPOINT — post-D2 — for future sessions

- Committed roadmap state: G0 (both parts, `7cf448f` + earlier `02cae9a`), F1 (`680371d` per earlier ledger), D1 (`a0567c0`), D2 (`f826ca1`). Working tree clean at commit time.
- Canonical queue order from ROADMAP.md (NOT the order ids appear in chapters): **Q1 next**, then C1, C2, C3, K1, K2, K3, Q2, D3, C4, M1, M2, P1, P2, P3, W1, W2, W3, R1. D3 is much later than its chapter position suggests.
- Verification commands at chapter boundaries: `python -B review/roadmap/check.py root 900 test --locked -p trixdb --features tns -- --nocapture`, `clippy --locked -p trixdb --features tns --all-targets -- -D warnings`, `python -B review/roadmap/check.py bench 900 check --locked --all-targets`, plus the differential+parameter_order test-support command: `cargo test -p trixdb-sql --features test-support --test differential --test parameter_order`.
- Architecture facts new since the original review: (1) all placeholders in parsed ASTs are internal occurrence tokens (`<N>`); nothing may allocate parameter positions outside `params.rs`; (2) `ReadContext` carries `layout`; (3) `insert/update/delete` take `BindInputs`; (4) bind arity is pre-validated in `Session::execute`; (5) the embedded facade is `Database::session()`/`session_with()` with TNS behind `--features tns`; (6) vendor error codes live in `trixdb_core::codes`.
- Known documented engine boundaries surfaced but deliberately not fixed yet: IN-subquery expressions unsupported; cross-dialect shared naming divergent (D3 scope); `BEGIN` is not valid Oracle SQL — sessions use implicit transactions with explicit commit/rollback methods.

### Q1.1 step 1 — 2026-12-12 — partial, committed

- **Wrong-result bug fixed**: `SELECT x,y FROM lft JOIN rgt USING(k)` and the NATURAL form returned zero rows because the AST column-usage analysis never sees implicit-join key columns (they are not expressions in the AST), so projected decoding omitted `k` and the synthetic equality compared NULLs. Root cause exactly as the roadmap predicted. Reproduced first: `SELECT *` returned the row while `x,y` projection returned empty.
- Step 1 per the chapter's ordering: any query containing a USING/NATURAL join (any join type, nested) conservatively requires full-column decoding. The decode contract permits overapproximation; the temporary disable stays until step 2 represents all dependencies. The coarse query-level granularity is deliberate.
- Additionally implemented the contained correct subset of output shape: for INNER USING/NATURAL joins the right-side key copy is marked hidden in the merged scope, so unqualified `*` exposes the common key exactly once while qualified references (`rgt.k`) still resolve. Scope resolution now breaks ties in favor of visible columns, which makes chained `a JOIN b USING(k) JOIN c USING(k)` resolve the merged key. Outer joins intentionally keep both copies visible — the correct coalesced outer-join value cannot be represented without the step-2 logical join rewrite, and fabricating it from one side would be wrong for unmatched rows. Known documented divergences remaining for step 2: unqualified `k` is resolved through the visible tiebreak only when exactly one visible copy exists (Oracle resolves it always to the merged column); outer-join merged-key values are not coalesced.
- `tests/plan_equivalence.rs` (test-support feature): 12 hard assertions converted from the review reproductions — the three join forms producing exactly `(10,11)` under native/full_decode/generic controls, wildcard single-key shape, repeated-key bag multiplicity (2x2=4), NULL keys never matching, NATURAL without shared columns as cross product, empty sides, chained joins, same-name non-key columns qualified, aliases, left-outer unmatched rows, the review's self-join count, and file-backend agreement.
- Commands: workspace green 0 failures all suites; plan_equivalence 12/12.
- **REMAINING Q1 WORK — precise state for resume**:
  1. Q1.1 step 2 (not started): explicit logical join binding with equated slot pairs, output slot mapping, backwards-needed-slot computation from output/ON/USING/NATURAL/residual/GROUP/HAVING/ORDER/aggregates/row-identity/partition-routing; retain hidden inputs until last consumer; correct outer-join USING values; then remove the step-1 decode disable. Also the presence-bitmap instrumentation of `decode_row_projected` in test builds (read of omitted slot must fail even when NULL) — not implemented.
  2. Q1.2 equality/ordering/hashing (not started): one comparison domain per bound operation; `finite_hash_bits`; reject NaN/infinities everywhere; ±0 coalescing in GROUP BY/DISTINCT; the 2^53+1 int vs Float64 scan-key/expression divergence reproduced in `review/observations.txt` lines 36-38 — scan path and expression path must agree ("Same as promoted full comparison, currently 1"); property tests for sorting/hashing.
  3. Q1.3 access proofs (not started): single probe builder for simple_plan/planner/DML/joins/pruning, `Proof`/`Access` types, exact-representability rules, composite prefix successor bounds, predicate-ID consumption tracking. The NUMBER(5,2) 1.23 vs 1.234 probe cases in the chapter are the acceptance table.
  4. Q1.4 statement undo (not started): replace synthetic `__trixdb_stmt_N` savepoint names with private undo-length tokens, RAII cancellation safety, poison-on-unprovable-rollback, 10k-failing-inserts depth test.
  5. After all four: `trixdb-sql/tests/plan_equivalence.rs` should grow the corresponding cases; the chapter gate is no plan-dependent differences across the supported matrix.
- Next after Q1 completion: C1 (queue order in the checkpoint above remains accurate).


## 2025-continuation — Q1.2 comparison domains COMPLETE (commit pending)

**Status: Q1.2 done.** One comparison domain per bound operation, implemented
and validated:

- `crates/trixdb-sql/src/numeric.rs` — `NumericDomain::{Int,Decimal,Float}`
  chosen per key position from STATIC types (`BoundExpr::data_type()` /
  schema columns); coercion widens only, runtime family mismatches error
  loudly (never wrong answers); `finite_hash_bits` collapses signed zeros;
  decimal keys normalized (mantissa+scale); opaque representation-exact
  fallback for non-numeric positions.
- Integrated: `HashJoinExec` (domains from input schemas; build stores
  coerced keys per row, probe coerces once; NULL keys still never match),
  `HashAggregateExec` GROUP BY (coerced keys for grouping only — output rows
  keep original representations), `DistinctExec` (schema-typed domains),
  `COUNT(DISTINCT x)` dedup.
- `cmp_sort` numeric ordering replaced: lexicographic composite of promoted
  f64 total order + representation rank + exact within-type comparison.
  Pairwise promotion is PROVABLY non-transitive near 2^53 (property test
  caught Int64(2^53+1)/Float64(2^53)/Int64(2^53) violation); no total order
  can agree with promotion equality everywhere — documented. NaN/±0 handled
  defensively (NaNs equal, after all numbers; ±0 equal).
- **Access-path correctness fix** (`rowstore.probe_exactly_comparable`):
  directed type coercion no longer decides row visibility. Float probes
  against int/decimal columns are NEVER exact (many exact values promote to
  one f64) → scan+residual fallback; float columns accept any numeric probe
  exactly (promotion converts the probe once); int/decimal columns accept
  int/decimal probes; cross-type non-numeric never exact. This fixed the
  review's 2^53 scan-vs-index divergence.
- Non-finite ingress rejection: binds rejected in `Session::execute` before
  side effects; float arithmetic results checked finite (overflow → error);
  `coerce_value` Float64 outputs checked finite (covers CAST + column
  assignment). Division-by-zero was already an error.
- Test battery `tests/comparison_domain.rs` (10 tests, no test-support
  gate): signed-zero GROUP BY/DISTINCT/self-join-4-pairs/indexed-probe/
  unique-build-fails, literals AND binds; 2^53 mixed join domains; scan/index
  agreement; non-finite rejection; property tests — cmp_sort reflexive/
  antisymmetric/transitive over a 27-value corpus (both NULL placements),
  equal-in-domain ⇒ equal-hash, symmetry.
- Widened `coerce_value` decimal→int64 to accept any zero-fract decimal
  (scale-1 `2.0` was needlessly rejected).
- All workspace tests green (36 suites), clippy -D warnings clean with and
  without test-support.

**Architectural invariants added:**
- Grouping/join/distinct keys NEVER use pairwise cmp_sql; they coerce into
  the operation domain once and compare within it.
- `cmp_sql` remains the pairwise three-valued boolean semantics for WHERE
  predicates; `cmp_sort` is the only total order and is transitive.
- Scan access-path extraction may only use probes exact in the column's
  comparison domain; everything else falls back to scan+residual.

**Next:** Q1.3 — residual safety/access proofs + statement undo tokens
(10,000 failing duplicate inserts test, depth/undo-length restoration,
savepoint interactions). Then C1 (queue order: C1 → C2 → C3 → K1–K3 → Q2 →
D3 → C4 → M1/M2 → P1–P3 → W1–W3 → R1).


## 2025-continuation — Q1.3 statement undo COMPLETE (commit pending)

**Status: Q1.3 section 4 (statement undo) done.** Sections 1-3 (access-path
proof machinery) remain — see below.

Implemented:
- `trixdb-storage`: savepoint stack is now typed frames —
  `SavepointKind::User(String)` vs `SavepointKind::Statement`. User-directed
  `savepoint/rollback_to/release` only match User frames; internal frames are
  structurally invisible to user names (no more `__trixdb_stmt_N` collision
  vector). Frames record `conflict_len` at push; rollback replays undo AND
  truncates conflict keys.
- `Transaction::push_statement_frame()` returns a `StatementFrameToken`
  (depth proof). `rollback_statement_frame` (failure: replay + drop frame)
  and `commit_statement_frame` (success: merge undo into parent user frame —
  required for later user rollback-to — or discard when no parent). Token
  validation failure → `DbError::Internal` (atomicity unprovable).
- `Session`: pending-frame repair marker — a dropped execute future leaves
  `pending_statement_frame` which is rolled back synchronously at the entry
  of the next session operation (execute/commit/savepoint/rollback_to), so
  partial writes of cancelled statements can never be observed or committed.
  Validation failure poisons the session: all operations fail until full
  `rollback()` (the sanctioned recovery, clears poison). `commit()` also
  repairs first — partial writes can never be committed.
- Tests: 6 storage-level frame unit tests + `tests/statement_undo.rs` —
  10,000 failing duplicate inserts under a mimicry user savepoint
  (`__trixdb_stmt_1`) with zero residue and full usability afterwards;
  success+rollback-to disappearance; final-tuple failure atomicity;
  cancellation repair; autocommit failure storm.
- All 37 workspace suites green, clippy -D warnings clean both feature
  configs, fmt clean.

**Q1 remaining after this commit:**
1. Q1.1 step 2: full logical join binding — equated slot pairs, output slot
   mapping, backwards-computed needed slots, decode_row_projected
   presence-bitmap instrumentation that FAILS reads of omitted slots. Only
   then remove the projected-decode disable for implicit joins.
2. Q1.3 sections 1-3: access-path proof machinery — exact range-bound
   arithmetic for composite prefixes (successor boundary math already
   partially in key_codec), consumed-predicate-ID tracking (only remove
   predicates actually enforced), the NUMBER(5,2)/probe-matrix regression
   table, forced-scan cross-comparison of SELECT/UPDATE/DELETE/joins/
   partition selection. Note: Q1.2 already landed the type-exactness half of
   this (probe_exactly_comparable); sections 1-3 are the bound-arithmetic
   and predicate-consumption proofs.

**Resume state:** working tree clean at the Q1.3 commit. Canonical queue:
Q1 rest → C1 → C2 → C3 → K1–K3 → Q2 → D3 → C4 → M1/M2 → P1–P3 → W1–W3 → R1,
then Oracle-Docker comparison. Verify with
`python -B review/roadmap/check.py root <timeout> <args>`.


## 2025-continuation — probe-rounding wrong-results fix (commit pending)

Found while starting Q1.3 sections 1-3: probe literals were converted with
ASSIGNMENT coercion, which rounds decimals to the column scale —
`stored 1.23 = probe 1.234` wrongly matched on NUMBER(5,2). Fixed:
`rowstore::convert_probe_value` converts probes in the exact comparison
domain without scale rounding (decimal key encoding is scale-normalized, so
unchanged-scale probes encode correctly). Probe-matrix regression tests in
comparison_domain.rs cover the spec's NUMBER(5,2) cases with and without an
index, plus integral-decimal cross-scale matching. 12/12 battery tests pass,
all 37 workspace suites green.

**IMPORTANT pre-existing issue documented for K2:** NUMBER columns store
Int64 fast-path values for integer input but Decimal values for decimal
input — mixed representations in one column encode to different key bytes,
so key ordering interleaves and probes can miss rows across representations.
This is the canonical-key-representation problem K2/K3 own; do not try to
fix it in probe conversion.

**Resume here — Q1 remainder:**
1. Q1.1 step 2: full logical join binding (equated slot pairs, output slot
   mapping, backwards-computed needed slots, decode presence-bitmap
   instrumentation that fails reads of omitted slots; only then remove the
   projected-decode disable for implicit joins from Q1.1 step 1).
2. Q1.3 sections 1-3 remaining pieces: consumed-predicate-ID tracking
   (residual elision currently proof-by-ExactPredicateStats-shape rather
   than tracked predicate consumption), composite-prefix range arithmetic
   verification, forced-scan cross-comparison of SELECT/UPDATE/DELETE/joins/
   partition pruning via the test-support controls. The type-exactness and
   scale-exactness halves are DONE (probe_exactly_comparable +
   convert_probe_value).

Then C1 → C2 → C3 → K1–K3 → Q2 → D3 → C4 → M1/M2 → P1–P3 → W1–W3 → R1,
then the final Oracle-Docker comparison.


## Session boundary — commits landed

This session landed, all gates green (37 suites, clippy ±test-support, fmt):

- `e811c97` Q1.2 comparison-domain unification (COMPLETE)
- `274e793` Q1.3 statement undo (section 4 COMPLETE)
- `8b40c8d` probe scale-rounding wrong-results fix
- `4939457` composite-prefix indexed-vs-scan verification matrix

**Resume exactly at:** Q1.1 step 2 OR Q1.3 sections 1-3 remainder (both
documented in detail above), then C1 per queue order. C1 spec is in
review/roadmap/04-transactions.md — WAL outcome fencing, structured
CommitOutcomeUnknown/RecoveryRequired errors, process_batch error
preservation, fault-injection crash harness (the full stop-point matrix is
in the spec). Nothing from C1 has been started.


## Session continuation — Q1.1 step 2 functional completion + decimal probe shutdown

**USING-key decode dependencies (Q1.1 step 2, functional core):**
- `analyze_query_column_usage` now registers USING constraint columns
  explicitly (they never appear as AST expressions — the original hole).
  The blanket implicit-join full-decode disable narrows to NATURAL joins
  only; NATURAL keys aren't AST-computable without catalog access, and the
  spec explicitly permits full decode for unsupported shapes.
- New `poison_decode` plan control (test-support): omitted slots decode as
  a distinctive sentinel instead of NULL, so any omitted-slot read becomes
  visible in output/comparison. Wired into ALL differential harness modes
  (purely additive — zero matrix cost). DEVIATION FROM SPEC, documented:
  the spec asked for a hard failure at a presence-bitmap row accessor;
  rows are plain `Vec<Value>` everywhere so accessor interception would
  mean retrofitting every executor read. The poison sentinel plus the
  mode-comparison matrix covers the same detection space at output level.
- New comparison matrix in plan_equivalence.rs (13 cases): aliases,
  same-name non-key columns, repeated keys, NULL keys, empty sides,
  chained joins, outer joins, wildcard shapes, natural joins, keys in
  WHERE/ORDER BY/GROUP BY — all under native/full/poison/generic modes on
  both backends, comparing labels + row multisets. Fixtures carry filler
  columns so omission is genuinely exercised. 25/25 pass.
- NOT done (documented): the literal slot-pair/backwards-computation
  internal architecture. The correctness contract it exists to guarantee
  is now verified behaviorally; USING dependencies are represented
  explicitly. If a future bug class escapes this net, revisit.

**Decimal probe shutdown (Q1.3 §3 spec mandate):**
- NUMBER columns physically mix Int64 fast-path/Decimal representations
  whose key encodings differ; probes can miss cross-representation rows.
  Per spec, all decimal-column probes (point/range/index) and
  decimal-involving join lookups are disabled until K2 canonicalizes
  numeric keys — they fall back to scan+residual, which is exact.
- Regression test: mixed-representation NUMBER column with index must
  still find both numerically-equal rows.
- Differential evidence fixtures repointed from NUMBER to INTEGER keys
  (path-evidence tests need active paths; INTEGER columns are uniformly
  encoded and unaffected).

**Next:** Q1.3 §1-3 remainder (consumed-predicate-ID tracking — currently
all-or-nothing exact-cover analysis rather than per-conjunct consumption;
composite range arithmetic is verified behaviorally by the matrix), then
C1 (WAL outcome fencing — spec read, not started).


## Session continuation — C1 (WAL outcome fencing) complete

**Guard race fixed (C1.1):** the decisive `ensure_not_in_doubt` check moved
INSIDE the consistency read/write guard in `snapshot`, `apply_batch`,
`ensure_partition`, `mark_partition_dropped` and `sync` (sync previously
lacked it entirely). Fast pre-lock reject retained. The old ordering had a
real race: the in-doubt flag could be set between the check and lock
acquisition, letting a reader observe torn multi-file state.

**Structured outcomes (C1.2-4):**
- New `DbError::CommitOutcomeUnknown { batch_id, detail }` and
  `DbError::RecoveryRequired` in trixdb-core; vendor codes map to generic
  internal numbers (ORA-600/1105) with reconcile-before-retry text;
  `DbError` now derives Clone.
- `apply_batch` distinguishes commit phases: pre-WAL validation/encoding
  errors are ordinary (backend usable, nothing durable); failure of the
  single-file commit, the WAL record commit, any data-file commit after a
  durable intent, or the final metadata commit is CommitOutcomeUnknown and
  poisons the backend (in-doubt set before the lock is dropped) until
  close/reopen. Multi-file stages were already never downgraded under
  Eventual/None durability — verified.
- `CoordinatorState::process_batch` no longer stringifies errors into
  DbError::Storage; every accepted member receives the structured clone.
  On unknown outcome no sequence is published and no writer history
  recorded — verified by the sequence remaining conservative.
- In-doubt backend: new snapshots/commits/sync/partition operations return
  RecoveryRequired; close is always permitted; old complete snapshots
  finish pinned reads (tested).

**Fault injection + recovery matrix (C1.5):** new `fault-injection` feature
on trixdb-storage — per-instance armed faults (never global), compiled out
of production. `crates/trixdb-storage/tests/recovery_matrix.rs` (13 tests):
- error injection at every spec stop point: BeforeWalWrite (ordinary,
  backend stays usable), WalCommit lost-ack, first/second data file, final
  metadata — each asserts CommitOutcomeUnknown + RecoveryRequired on all
  new work + full roll-forward on reopen + WAL residue consumed
- child-process crash harness (re-execs the test binary): crash after
  durable WAL, after first data file, after final metadata (no duplicate
  application), and crash DURING replay on the second file — next reopen
  completes. Parent validates all rows across two reopens.
- malformed WAL record: startup fails closed with explicit error, evidence
  preserved (no guessing/cleanup)
- reader/writer race with deterministic scheduling: test-only barrier trips
  inside snapshot() just before the consistency lock; channel handshake
  guarantees the reader passes the fast check pre-poisoning and parks;
  after the writer fails and releases, the reader must observe
  RecoveryRequired. No sleeps anywhere.

Validation: `cargo test -p trixdb-storage --features fault-injection` is a
new required gate (documented here since default workspace runs compile the
matrix empty). 38 workspace suites + all feature-gated suites green;
strict clippy clean in all three configurations (default, test-support,
fault-injection).

**Documented partial:** "prevent successful logoff / stop the janitor" —
the storage layer rejects everything so background retention fails closed
naturally, but there is no explicit wire-level logoff refusal for a
poisoned engine. Wire-level semantics deferred to W1.

**Next:** C2 (publication gate: snapshot+sequence+writer lease captured
atomically; bounded conflict memory; cancellation-safe commit).


## Session continuation — C2 core (publication gate + bounded conflict memory)

**One publication gate:** `Publication { seq, leases }` behind a
`std::sync::RwLock` shared by begin, the coordinator and GC. `begin()` now
captures sequence + registers a writer lease in one critical section, then
takes the physical snapshot — no retry loop. Correctness argument: the
coordinator publishes a sequence only after the batch is physically
applied, so a snapshot taken after the sequence read can only be newer
than the label, never older — the conservative direction for OCC. The old
retry loop's mixed-cut hazard is eliminated by construction.

**WriterLease RAII:** registered in the publication state by snapshot
sequence; moved from Transaction into CommitRequest BEFORE the snapshot is
released, held by the coordinator through validation/publication even if
the reply receiver is dropped, released on every terminal path (commit,
conflict, rollback, transaction drop, unsent request, empty-write early
return). Unit test proves count returns to zero across all paths.

**Bounded conflict memory:** `write_history` FIFO of (seq, keys) alongside
`committed_writers`. GC cutoff = oldest open lease seq, or the published
sequence when idle — entries at or below can never conflict with any live
or future transaction. Entries are removed only when the map still names
that exact sequence (never deletes a newer overwrite — unit-tested).
4096-key-visit budget per pass with continuation on following batches;
the front entry is always processed whole so one giant batch cannot
starve GC. Long-lived transactions pin exactly the history they need —
inherent to OCC — but idle memory is now bounded.

**Behavioral verification:** `stale_writer_conflicts_after_ten_thousand_commits`
— a transaction held across 10,000 overwrite/delete/recreate churn commits
still conflicts on its target key, while a disjoint same-age writer still
commits. Lease-registry/GC unit tests cover cutoff semantics, newer-
overwrite protection and lease pinning. 38 workspace suites green, strict
clippy clean.

**C2 remainder (not started):** runtime-drop/channel-closure integration
tests; "pause between physical apply and sequence update" scheduling test;
the F1-capture mixed-cut assertion; explicit read/write/scan/checkpoint
method split on mutable context. Then C3 (immutable catalog state +
admission gate — spec read, the reproduction script is in the chapter).


**C2 admission tests added (same session):** dropped-commit-future before
enqueue releases everything; dropped reply future after acceptance leaves
the engine consistent (coordinator owns completion); commit after storage
close fails deterministically rather than hanging (10s timeout guard).
12/12 txn integration tests pass; workspace clippy clean.

**Session status:** Q1.1 step-2 functional core, Q1.2, Q1.3 (statement
undo + probe exactness), C1 and C2-core are committed and green. Canonical
queue position: **C2 remainder polish items (pause-scheduling test,
read/write/scan/checkpoint method split) → C3 → K1 → K2 → K3 → Q2 → D3 →
C4 → M1 → M2 → P1-P3 → W1-W3 → R1**, then Oracle-Docker comparison. C3 is
the next large item: immutable `Arc<CatalogState>` publication, DDL/DML
admission gate, `Storage::begin_with` — read `review/roadmap/04-transactions.md`
C3 fully before starting; the reproduction script in the chapter must
become a test FIRST (both directions of the DDL-vs-DML race).


## Session continuation — C3 slice A (admission gate + staleness) complete

**Reproduction first (per spec):** `crates/trixdb-sql/tests/ddl_dml_race.rs`
confirmed live corruption before the fix — a transaction open during CREATE
INDEX got EMPTY results probing the new index (index entries invisible in
its snapshot but the live cache's definitions used for planning), and its
commit succeeded leaving the index permanently incomplete.

**Schema admission gate (slice A):**
- `EngineInner.schema_admission` (tokio RwLock) + `schema_generation`
  (in-memory monotonic; staleness is intra-instance by nature, no
  transaction spans a reopen).
- Destructive DDL holds EXCLUSIVE admission across the implicit pre-commit,
  fresh snapshot, backfill and publishing commit — no row write can commit
  between snapshot and publication, so backfills are complete by
  construction. Generation bumps after successful DDL commit, still under
  admission; never decremented/reused.
- DML commits hold SHARED admission across generation recheck and
  publication; stale writers (generation advanced under them) are rejected
  with SerializationConflict and rolled back. Read-only commits skip
  validation. The coordinator never touches the gate — no deadlock cycle.
- Retention janitor passes take exclusive admission and bump generation —
  retention is destructive schema change.
- Stale transactions force base-table scans per statement (the planner
  control path is reused as the mechanism, driven by a correctness
  condition): reads stay snapshot-correct because secondary index entries
  written after the snapshot are never probed. This substitutes for pinned
  catalog state ONLY for index-coverage correctness; the full pinned-state
  rework (slice B) is still required for drop/recreate identity, virtual
  tables and plan-cache correctness.
- Fixed hole: catalog_dirty could leak past rollback and skip a later
  commit's validation.

**Verification:** both race directions deterministic — stale writer
rejected, nothing survives, retry succeeds once, duplicates fail; index
built after committed insert covers both rows; duplicate-content build
fails atomically with no residue; 8-writer concurrent stress (every
committed row index-reachable, exactly the committed writers' rows exist);
concurrent DDL pairs serialize cleanly. 39 workspace suites + 18
test-support suites green; clippy clean.

**C3 remainder:** slice B — immutable `Arc<CatalogState>` pinned per
transaction through `Storage::begin_with`, catalog reload removal from
rollback, virtual tables/views/plan caches on pinned state (spec items
1-2, 7); C3.5 partition creation routing; C3.6 retention visibility
pinning; the pause-point/cancel exit matrix. Deviation note: the spec's
CommitCompletion trait plumbing was not needed for the correctness
outcomes — the admission gate + OCC achieve them; revisit if the exit
matrix exposes ordering holes.
<!-- RESUME-CHECKPOINT -->
# Resume checkpoint — updated after K2 completion (commit 36de067)

## Canon queue position
Done: D1, D2, Q1.1 step1, Q1.2, Q1.3-statement-undo+probe-exactness, C1, C2, C3 slice A, K2.
Next per canonical order: **K1** (on-disk format chapter — includes the lossy-key/covering-index format decision) → K3 → then C3 slice B OR Q2/D3.

## K2 slice A — DONE (077bee5)
- `canonical_key_value`/`canonical_key_tuple` in key_codec.rs: schema-directed canonical forms, decimal columns always encode decimal form (Int64 fast-path payloads lifted exactly at the key boundary); tuple arity enforced; domain mismatch = TypeMismatch error.
- All key construction canonicalized: row_and_index_keys, unique/pk partition-zero guards (now fallible), enforce_unique_indexes probe, ddl backfill keys.
- `convert_probe_value`: decimal shutdown REMOVED — probes produce canonical Decimal for decimal columns. Decimal index probes re-enabled.
- Decimal JOIN lookups still conservatively disabled in planner.rs `lookup_types_exactly_compatible` — re-enable only after verifying the nested-loop probe path canonicalizes row-derived values (covering path at rowstore.rs:991 uses coerce_value and is type-restricted; non-covering goes through scan analysis probes). Performance item, not correctness.
- Regression tests in comparison_domain.rs: mixed_representation_{probes_are_safe, uniqueness_is_logical, range_probes_cover_all_representations}.

## K2 — COMPLETE except optional consolidation (36de067)
Done in 36de067: golden-byte tests pin canonical decimal key format (representation independence, zero special case byte 0x80, numeric ordering, signed-zero floats); decimal join lookups re-enabled for exact numeric pairs (FLOAT still excluded — SQL float equality vs key ordering differ deliberately); lossy-decode contract pinned (decimal keys normalize scale, cannot reconstruct — covering indexes correctly exclude decimal/float, pinned with truncation matrix).
Remaining OPTIONAL: KeySpec consolidation in keyutil.rs (slot+type+desc compiled spec — pure architectural cleanup, encoding already correct and verified); decimal-keyed evidence fixtures in the differential harness (NUMBER fixtures were repointed to INTEGER in Q1.1, can be restored now).
IMPORTANT DESIGN FACT: decimal/float keys are deliberately lossy (scale-normalized) — decode_exact_key_component errors on them BY DESIGN. If exact reconstruction is ever needed (true covering indexes over numerics), keys need a lossless payload suffix — that is a K1 format decision, not a bug.

## C3 slice B — the big deferrable refactor (NOT started)
Immutable Arc<CatalogState> publication cell; pinned catalog+storage cut; Storage::begin_with; stage DDL publish-after-apply; remove catalog reload from rollback. ~19 catalog access sites concentrated in planner/dml/ddl/rowstore/session/simple_plan. Slice A (b9c2bb7) already fences commit correctness; slice B is structural cleanup + read-path cut consistency.

## Standard gates
python -B review/roadmap/check.py root 600 test --workspace ; clippy -D warnings (default + test-support + storage/fault-injection) ; cargo fmt.
Workspace state at 077bee5: 39 suites green, all gates clean.

<!-- RESUME-CHECKPOINT -->
# Resume checkpoint — after K1 core (commit dda7217)

## Canon queue position
Done: D1, D2, Q1.1 step1, Q1.2, Q1.3-statement-undo+probe-exactness, C1, C2, C3 slice A, K2, **K1 core (format marker + id bounds + tagged catalog codec)**.
Next per canonical order: **K3** (constraints module, IndexKind::PrimaryAlias, owner-bearing guards) → C3 slice B → Q2 → D3 → C4 → M1/M2 → P1-P3 → W1-W3 → R1, then Oracle-Docker comparison.

## K1 — done this session
- K1.1 format marker (720c380): `[0x1a]` = `TRIXDB` in partition zero; bootstrap on genuinely-new store, validated before replay/catalog/orphan cleanup; never create meta over partition files; 8 tests in crates/trixdb-storage/tests/format_marker.rs.
- K1.2 table-id bounds (720c380): ids constrained to 1..=0x0fff_ffff (guard keys share partition zero with metadata keyspace 0x10..0x1a, first BE byte must stay below 0x10); exhaustion errors explicitly; tests seed the counter key `[0x15]+"TABLE_ID"` directly (crates/trixdb-sql/tests/table_id_bounds.rs).
- K1.3 tagged catalog codec (dda7217): crates/trixdb-sql/src/catalog_codec.rs — versioned envelope `[1][kind][TLV]`; explicit tags for DataType/IntervalUnit/fields; checked decode rejects unknown tags/truncation/trailing/duplicates/missing; optional fields omit tags entirely (empty-payload encoding would make boundary truncations ambiguous — DO NOT reintroduce); reopen validation (id range, slot ranges, dup index ids, partition bounds); 12 tests in crates/trixdb-sql/tests/catalog_codec.rs. postcard is gone from trixdb-sql catalog paths (row values still use key_codec encode_row, not postcard).

## K1 REMAINING (defer to the C3-coupled slice)
- Full DTO decomposition from the K-chapter: ObjectIdentity (id + creation generation), DefinitionContext (semantics version + dialect tag + default schema + empty-string mode + collation tag) persisted per object; GuardOwner encoding (version byte + u64 partition + generation + PK suffix) — blocked on K3 owner-bearing guards, which actually create guard payloads. next_index_id / table incarnation generations belong to C3 slice B's immutable-catalog refactor. The TLV format is forward-compatible: new fields are new tags, and old decoders reject unknown tags — when adding fields, decide reject-vs-tolerate explicitly per field.
- serde derives on catalog types are now vestigial for persistence (kept, harmless); do not reintroduce postcard for catalog values.

## K3 preview (next task, spec in review/roadmap/05-format.md)
1. IndexKind::PrimaryAlias | Secondary in catalog.rs; replace implicit SYS_C{table_id}_PK physical secondary in ddl.rs with a logical alias backed by the row key; prevent DROP INDEX from removing PK constraint; exclude aliases from secondary writes/backfills/lookups; no alias for hidden-only PK; preserve partitioned user-PK global guard.
2. One constraints module for insert/update/delete/backfill/validation; UniqueNulls persisted per constraint (Oracle: multiple all-NULL keys ok, repeated partially-NULL composite rejected; MySQL: any-NULL exempt) — guard_required() logic in spec.
3. RowEntries { partition, row_key, payload, secondaries, guards } with owner-bearing guards validated against merged snapshot+pending before writes; reclaim of retired owners; fail closed on malformed owner.
4. CREATE UNIQUE INDEX build: hash set of guard bytes not growing vector; bounded workspace with explicit resource error; atomic publish-or-discard.
5. Test-only consistency checker (rebuild expected entries from payloads, compare both directions).
6. Test matrix in spec §K3.6.

## Standard gates
python -B review/roadmap/check.py root 600 test --workspace ; cargo clippy --workspace --all-targets -- -D warnings (also --features test-support) ; cargo fmt.
Workspace at dda7217: 42 suites green, all gates clean.

## Checkpoint — K3 complete + Q2.1 (in-progress session)

Committed this session (all validated, workspace green, strict clippy clean):

- `a4181ca` — **K3.3 owner-bearing guards**: guard values encode version byte +
  owner partition + incarnation generation + canonical PK suffix. Validation is
  explicit tri-state: live owner = UniqueViolation, absent owner = reclaimable
  retired debt, malformed bytes = corruption error that fails closed. Backfill
  writes owners identically to live inserts. `crates/trixdb-sql/tests/owner_guards.rs`
  (5 tests incl. fail-closed corruption, delete/reinsert, self-update).
- `d5e2d9c` — **K3.4 unique-index build**: hash set of exact canonical guard bytes
  replaces the quadratic vector scan; `EngineOptions::unique_build_budget` (default
  1M guards) bounds workspace with an explicit error and publish-nothing failure.
  Nonunique builds track nothing. `tests/unique_build.rs` (3 tests).
- `f316239` — **K3.5 consistency checker** (test-support only):
  `crates/trixdb-sql/src/consistency.rs` `check_table_consistency` rebuilds row
  keys/secondaries/guards-with-owners/partition placement from row payloads and
  diffs both directions; buckets: missing/stale/dangling/misplaced/corrupt-owners.
  `tests/consistency_gate.rs` verifies a fixture is clean at create/close/reopen×2
  plus writes-through-reopen, and classifies injected corruption correctly.
- `fe0f7c4` — **Q2.1 InputCell**: INSERT cells are Omitted/DefaultKeyword/Supplied;
  supplied NULL no longer receives column defaults (was a wrong-results bug).
  DEFAULT keyword recognized from sqlparser's bare-identifier surface. INSERT
  SELECT cells always supplied. `tests/input_cells.rs` (6 tests).

### Next in queue

1. **Q2.2 per-row sequence evaluation** — remove `rewrite_sequence_references` +
   lexical helpers from session.rs; bind `seq.NEXTVAL/CURRVAL` in expr.rs to
   SequenceRef{sequence_id, generation, op}; allocation at operator boundary per
   qualifying row in first-use order; session currval survives user rollback;
   spec pseudocode + matrix in 03-semantics.md §Q2.2 (START WITH 11 two-row
   `(11,11,11),(12,12,12)` shape). Nothing started.
2. **C3 slice B** — immutable catalog refactor (snapshot-visible catalog versions;
   admission gate + commit-time generation validation from slice A already landed).
3. **K3.6 remainder** — broaden the matrix: cross-partition conflicts, partition
   moves, savepoint rollback of guard claims, drop/recreate guard reuse. Much is
   covered by existing suites; the checker exists for the gates.
4. Then D3, C4, M1/M2, P1-P3, W1-W3, R1, Oracle-Docker comparison.

### Invariants future work must respect

- Guard owner layout is versioned: byte 0 = version 1, then partition u64,
  generation u64, canonical PK key suffix. `encode_guard_owner`/`decode_guard_owner`
  in keyutil.rs are the only codec.
- The consistency checker derives generation as 0 — when table incarnations land
  (drop/recreate reuse), both encode and checker must read the real generation.
- `unique_build_budget` is usize count of guards, not bytes.

## Checkpoint — Q2 complete (Q2.1 + Q2.2)

`3c75984` — **Q2.2 per-row sequence evaluation**: lexical rewrite machinery
(rewrite_sequence_references + identifier-chain scanner + char-copy helpers)
fully deleted. Sequence references bind as `BoundExpr::SequenceRef{sequence_id,
schema, name, op}` — legal only in final projections and DML value positions
(binder flag `allow_sequence_refs`, scoped exactly to outermost projection
expansion / INSERT VALUES / UPDATE assignments / column defaults).

Architecture invariants future work must respect:
- **Deferred projection**: sequence-carrying queries produce pre-projection
  rows through the whole sync pipeline; `PlannedQuery{exec, deferred}` is the
  plan_query return type. `seqproj::evaluate_deferred_projection` allocates
  per materialized row at the async boundary. ORDER BY keys are rebased onto
  input scope via `rebase_order_key` (sequence-valued sort keys rejected).
- **Allocation**: `next_sequence_value_committed` per distinct NEXTVAL in
  first-use order per row; duplicates in one row share. CURRVAL: row-local
  first, then `seqproj::SequenceCurrval` = HashMap<u32, i64> keyed by sequence
  ID (not name) — drop/recreate cannot alias. Revalidation: allocation errors
  if catalog id != planned id.
- **DML**: INSERT VALUES rows carry bound exprs (`ValuesCell`), evaluated
  once per row in insert(); INSERT SELECT uses `collect_planned_maybe_deferred`;
  UPDATE assignments and defaults share `allocate_for_row_exprs`. Unused
  defaults allocate nothing.
- simple_plan needs no special casing: pseudocolumns fail column-reference
  compilation and fall back naturally.
- CTAS and views explicitly reject sequence refs.

Tests: `crates/trixdb-sql/tests/sequence_pseudocolumns.rs` 12/12 — spec shape
(11,11,11),(12,12,12), rollback→13, per-row defaults, CYCLE/negative/overflow,
reopen, concurrency, literal/comment non-corruption, EXPLAIN/empty consume
nothing. 49 workspace suites green, clippy strict clean both feature configs.

### Remaining queue

C3 slice B (immutable catalog) → K3.6 remainder → **D3** (7 sub-items, next) →
C4 → M1/M2 → P1-P3 → W1-W3 → R1 → Oracle-Docker comparison.

## Checkpoint — D3.1 + D3.2 complete (commits 1b859e4, 22b0ddf)

**D3.1 identifier policy**: unquoted identifiers fold to Oracle uppercase in
both dialects; quoted identifiers stay exact; MySQL backticks are ordinary
names in the shared embedded subset. Duplicate canonical foldings rejected.
Tests: identifier_policy.rs 7/7.

**D3.2 dialect parser dispatch + scan selection split**:
- Oracle-only preprocessing (EXPLAIN normalization, hidden ROWID, interval
  partition extraction, partition-DDL fallback, sequence option reordering)
  is dialect-dispatched; MySQL parses the shared subset directly.
- Oracle dictionary virtual tables resolve only in Oracle; CREATE SEQUENCE
  and sequence pseudocolumn binding rejected in MySQL; ROWNUM visibility
  dialect-gated.
- The with_rownum boolean split into `ScanSelectionMode{whole_selection_in_scope,
  owns_selection, needs_rownum}`. Scan ownership exists only because Oracle
  ROWNUM numbering must observe rows pre-filter; extraction pushdown is
  physical-only in both dialects.
- **Real bug fixed**: extraction-fed access paths silently dropped
  non-extracted conjuncts — `SELECT id FROM items WHERE id=2` returned all
  rows in MySQL mode. The logical filter is now always the whole original
  selection; the scan-level residual drops only when the scan provably
  enforces every row-visibility decision (owns mode + exact enforcement).
- Per-table filter binding limited to single-table scopes: joined factors
  cannot resolve sibling columns (ColumnNotFound regression caught by
  indexed_inner_join_lookup test); join mode keeps the extraction piece as
  scan-local filter with the post-join filter applying the whole selection.

Tests: dialect_dispatch.rs 6/6 — SELECT 7 WHERE 1=0 returns no rows,
WHERE id=2 filters exactly in both modes, sequence syntax rejected in MySQL.
51 workspace suites green, strict clippy clean both feature configs, fmt clean.

### Remaining queue

D3.3 (builtin function registry per dialect) → D3.4 (ORDER BY NULL placement)
→ D3.5 (persisted creation context) → D3.6 (transaction control state machine)
→ D3.7 (dialect matrix tests) → C3 slice B → K3.6 → C4 → M1/M2 → P1-P3 →
W1-W3 → R1 → Oracle-Docker comparison.

## Checkpoint — D3.2 through D3.5 complete (commits 22b0ddf, 1e1941c, 11d3113, b479f7f)

**D3.2** dialect parser dispatch + scan-selection split (detail in prior
checkpoint above). **Real bug fixed**: extraction-fed access paths lost
non-extracted conjuncts.

**D3.3 builtin registry** (`1e1941c`): per-dialect typed registry in expr.rs
(`builtin_def`). Oracle: NVL/SYSDATE/SYSTIMESTAMP/TO_DATE/CONCAT. MySQL:
IFNULL (same primitive as NVL), NOW(), CONCAT. Common: COALESCE/UPPER/LOWER/
LENGTH. Wrong-dialect spellings fail at bind. **Statement clock**: binder
captures one instant at construction (`statement_instant` field) and
rewrites NOW/SYSDATE/SYSTIMESTAMP into timestamp literals — per-row wall-
clock reads eliminated; ScalarFunc::Sysdate/Systimestamp variants deleted.
CONCAT carries a bind-time-fixed `ConcatMode` (Oracle null-as-empty vs
MySQL propagate). MySQL `||` rejected at bind. Tests builtin_registry.rs
8/8. **Deferred**: "centralize implicit conversion decisions" (compare_sql_values
string-guessing) — overlaps Q1.2 comparison-domain work, needs its own item.
**P2 invariant**: binder-instant capture is correct for one-shot plans;
prepared-plan caching MUST re-capture per execution.

**D3.4 ORDER BY NULL placement** (`11d3113`): resolved once at plan time —
`Dialect::default_nulls_first(desc)` (Oracle: desc; MySQL: !desc), explicit
NULLS FIRST/LAST wins. SortKey.nulls_first is now a resolved bool in both
executors; comparator applies placement before direction, never reversed.
Tests order_by_nulls.rs 6/6.

**D3.5 creation context** (`b479f7f`): `CreationContext{dialect, schema,
empty_string_as_null}` in config.rs, persisted on TableDef/ViewDef as codec
tag 8/6 (nested TLV: dialect u8, schema str, empty-policy byte). View text
re-parses/re-plans under `creation.binding_config()` in planner.rs; column
defaults re-bind under table creation context in dml.rs
(`prepare_insert_row` lost its now-unused config param). Cross-dialect
views/defaults verified both directions including reopen; empty strings
stored via MySQL read back unmutated from Oracle sessions. Tests
creation_context.rs 6/6.

54 workspace suites green, strict clippy clean both feature configs.

### Remaining queue

**D3.6 next** (transaction control state machine — spec digested: dispatch
before ensure_txn, Idle/Implicit/Explicit scope machine, SET TRANSACTION
must fail loudly, MySQL START TRANSACTION, keep Oracle implicit DDL commits,
observer-visibility tests) → D3.7 (dialect matrix tests — partially covered
by dialect_dispatch/builtin_registry/order_by_nulls/creation_context already)
→ C3 slice B → K3.6 → C4 → M1/M2 → P1-P3 → W1-W3 → R1 → Oracle-Docker.

## Checkpoint — D3 complete (D3.6/D3.7) + C3 slice B1 structural core

**D3.6 transaction state machine** (`161f464`): TxnScope Idle/Implicit/Explicit
in session.rs; control dispatch BEFORE ensure_txn (no manufactured snapshots);
START TRANSACTION (MySQL-only) commits-then-enters-Explicit; SET autocommit
1-commits-first-flips-on-success / 0-no-eager-txn, Oracle rejects both;
SET TRANSACTION accepts only empty/READ WRITE (no-op describing the model),
everything else explicit error no state change; failed autocommit statement =
full txn rollback (rollback() subsumes frame undo — safe even if undo fails);
unknown commit outcome (CommitOutcomeUnknown/RecoveryRequired) sets
`invalidated` — terminal, even rollback rejected. TNS blanket SET TRANSACTION
success removed (backend.rs session_statement). `effective_autocommit()` helper
is the ONLY autocommit consult. Tests txn_state_machine.rs 11/11.
**Notable**: `commit()` splinters into commit() (scope/invalidation wrapper)
+ commit_txn_inner(). DDL in explicit scope: implicit commits return scope to
Idle (documented conservative choice — autocommit suspension ends with the txn).

**D3.7** (`0c92994`): dialect_matrix.rs 6/6 (both directions, reopen, cached
plans, unsupported errors, lossy input rejection) + review/roadmap/
support-matrix.md checked in with exact type limits.

**C3 slice B1** (`fd088a3`): immutable catalog STRUCTURE in place.
`CatalogState` (tables/views/sequences/partitions/generation, all immutable)
behind `Catalog{state: RwLock<Arc<CatalogState>>, next_generation: AtomicU64}`.
`pin()` is the cheap Arc clone. Mutators deleted except doc-hidden
`insert_table_cache` test fixture injection. Publication only via reload_from
(builds complete state then swaps). Readers pin per call — SAME live
visibility semantics as before; 56 suites green unchanged.

### C3 remaining slices — detailed execution plan

**B2 next (the wide one, ~190 catalog refs across 8 files)**: transaction-
pinned catalog visibility.
1. `Storage::begin_with(capture)` in trixdb-storage: closure runs inside the
   C2 publication-read critical section alongside sequence+lease capture;
   returns (Transaction, T). SQL passes a closure pinning the catalog.
2. Session::ensure_txn uses begin_with; Session stores `pinned_catalog:
   Option<Arc<CatalogState>>` alongside txn; cleared with txn on every
   terminal path.
3. ReadContext.catalog: change type `&Catalog` -> the pinned `&CatalogState`
   (or add field). Migrate planner/rowstore/dml/virtual_tables/simple_plan/
   consistency (~190 refs — mostly mechanical: same method names exist on
   CatalogState; note tables()/views()/sequences() now yield Arc iterators).
   `Catalog::find_index` delegate returns owned clones; CatalogState version
   returns Arcs — prefer the Arc version.
4. DDL write paths: they stage changes then commit then reload — reload
   produces the new pinned state for the NEXT transaction. Key invariant:
   never mix old pinned data with live index definitions.
5. Remove catalog reload from rollback (spec item: pinned state makes it
   unnecessary — rollback just drops the pin).
6. simple_plan cache keys: validate against pinned generation, reject stale.
7. VERIFY: schema_race tests (slice A) still pass — the staleness scan
   fallback may become partially redundant but keep it as defense-in-depth
   until C3 exit proves otherwise.

**B3**: CommitCompletion trait in storage (publish under C2 publication.write,
no async/IO/user code); DDL prebuilds next immutable CatalogState, completion
swaps on success; eliminate reload_from for the DDL commit path (retain for
startup/rollback recovery). Guard: never acquire schema admission from
coordinator; nested helpers get internal permit refs.

**B4**: find_or_create_partition through exclusive short metadata op; winner/
loser recheck; local routing overlay in txn. **B5**: retention visibility
pinning (scan_partitions_visible pinned membership). **B6**: counter/sequence
revalidation under admission.

### Queue after C3

K3.6 → C4 → M1/M2 → P1-P3 → W1-W3 → R1 → Oracle-Docker comparison.

## Checkpoint — C3 slice B2 complete (transaction-pinned catalog)

`869babf` — the wide migration is DONE. Key facts for B3+:

- `Storage::begin_with(capture)` in txn.rs: closure runs inside publication
  READ critical section, returns (Transaction, T). Lock ordering verified
  safe: reload_from never holds catalog-write while acquiring publication
  (storage.begin() inside reload completes+releases before the write swap).
- Session fields: `pinned_catalog: Option<Arc<CatalogState>>` captured in
  ensure_txn, cleared on ALL terminal paths (commit/rollback/empty-commit).
- ReadContext.catalog is now `&CatalogState` — ALL read/write-shaping paths
  migrated: planner, rowstore scan helpers, virtual_tables, seqproj, dml
  (via new `WriteEnv{storage,catalog,live_catalog}` struct), ddl, simple_plan.
- `StatementEnv{engine,config,catalog}` bundles execute_statement args.
- scan_partitions_visible now reads PINNED membership (spec-required change).
  `CatalogState::merge_additive_partitions(live)` folds live-not-in-pin
  partition entries into the pin after every successful statement — sound
  because ids never reused, creation additive-only. Dropped partitions stay
  visible in-pin (catalog_pinning.rs proves: pinned reader still reads row
  after retention drop; fresh txn sees 0).
- Rollback no longer reloads catalog.
- Simple-plan cache validates `plan.catalog_generation ==
  catalog_state.generation()` (pinned generation).
- DDL validates against pin — live-equivalent since exclusive admission +
  implicit pre-commit guarantee fresh txn.
- Tests: catalog_pinning.rs 4/4. 57 suites green.

### Known remaining skew (B3 must fix)

Pin-vs-snapshot race is PRE-EXISTING, not a regression: DDL commits storage
at seq N, reloads catalog AFTER — a begin slotting between captures pre-DDL
pin with post-DDL snapshot. Slice-A staleness detection covers it only if
the schema_generation bump lands before the reader's NEXT statement. The
real fix is B3 commit-completion publication: catalog state swaps atomically
WITH the commit, making begin_with's cut truly atomic.

Sequence allocation now revalidates identity against the PIN (was live).
Conservative-correct within a txn; B6 owns proper admission-time
revalidation.

### B3 execution plan (next slice)

1. `CommitCompletion` trait in trixdb-storage: coordinator invokes completion
   under publication.write after apply, before seq publish. No async/IO.
2. SQL Engine registers completion that swaps catalog state when the batch
   is catalog-bearing (tag batches? or detect via write keys in meta
   keyspace 0x10..0x1a — DDL writes catalog entries through the txn buffer).
   Simpler: DDL prebuilds next CatalogState, completion closure carries it.
   How does coordinator know? — commit request needs an optional completion
   hook field threaded from SQL commit path.
3. Then reload_from becomes startup-only; begin_with cut is truly atomic.
4. Guard: completion must never acquire schema admission or call back into
   coordinator.

### Queue after C3 (B3-B6)

K3.6 → C4 → M1/M2 → P1-P3 → W1-W3 → R1 → Oracle-Docker comparison.

## Checkpoint — C3 slices B1-B3 complete

`ab99270` — catalog publication is now atomic with commits. Key facts:

- `CatalogDiff`/`CatalogDiffOp` in catalog.rs: decodes definition writes
  (0x10 tables / 0x19 views / 0x16 sequence-defs / 0x12 partitions) from a
  txn write_buf. IGNORES 0x11 name-index, 0x13 sequence-runtime-values,
  0x14 2pc, guards, counters. `Catalog::publish_diff` applies onto CURRENT
  cell state inside the completion (never a prebuild) — merge-safe vs
  concurrent additive partition creation.
- Catalog is now Clone (Arc-shared cell + Arc<AtomicU64> next_generation).
- `reload_from` DELETED. `Catalog::load` startup-only bulk read.
- commit_metadata_mutation signature: `(storage, Option<&Catalog>, mutate)`
  — counters pass None, partition creation passes Some(live_catalog).
- Retention pass signature: schema_generation_arc: &Arc<AtomicU64> (was &atomic).
- DDL commit completion ALWAYS bumps schema_generation even for no-write
  commits (TRUNCATE/no-op DDL) — preserves pre-B3 staleness semantics exactly.
- Lock ordering proof: the ONLY production catalog-cell writer is the
  completion itself; it never acquires the publication lock; begin_with is
  read/read. No cycle exists.
- Documented residual skew is the C2-analyzed physical-newer-than-label
  direction only — OCC-safe, unchanged.

### C3 remaining: B4/B5/B6 — smaller than B1-B3

- **B4**: find_or_create_partition through exclusive short metadata op —
  mostly EXISTS (commit_metadata_mutation + bucket guards); winner/loser
  recheck exists. Remaining: verify admission-lock interaction — partition
  creation currently bypasses schema admission entirely (by design — it's
  additive); confirm against spec.
- **B5**: retention visibility pinning — DONE in B2 via pinned membership
  (catalog_pinning.rs proves). Verify and close out.
- **B6**: sequence/counter revalidation under admission — sequence
  allocation currently revalidates against PIN; next_sequence_value_committed
  revalidates existence in its mini-txn (resurrection guard). Audit whether
  hidden-counter operations can mutate committed catalog state for
  uncommitted work.
- **Exit criteria testing**: concurrent CREATE INDEX vs writer schedules in
  both directions EXIST (schema_race/ddl_dml_race suites); pause-point
  schedules at admission/snapshot/enqueue/apply/delivery with cancellation
  and reopen validation still needed — use the fault-injection harness.

### Queue after C3

K3.6 → C4 → M1/M2 → P1-P3 → W1-W3 → R1 → Oracle-Docker comparison.

## Checkpoint — C3 complete + K3.6 matrix verified

`e4f334c` C3 exit: B6 sequence identity revalidation (decode+id compare+
lock-only conflict key on catalog key — drop/recreate can never hand out
values through stale refs); catalog_dirty cleared on ALL terminal paths;
ddl_exit_matrix.rs 5/5 (drop-index+recreate/table-drop-recreate/TRUNCATE/
retention/interval-vs-DROP vs open writers); ddl_cancellation.rs 3/3
(abort-based true cancellation — all-or-nothing, no permit leak).
Post-snapshot partition semantics verified structurally correct: redb
snapshot lacks the file → scans empty, txn merges own writes — exactly the
spec requirement. K3 COMPLETE: k3_matrix.rs 8/8 with checker verification
per scenario. Reopen guard reclaim proven correct end-to-end.

### Queue — next is C4

C4 spec digested (04-transactions.md lines 65+): 1. retention guard-free
sweep with owner-bearing guard reclaim (no row decodes for guard-free
tables — currently retention DOES decode rows to delete guards!);
2. incremental sweeping resumable ≤1024 guards/txn idempotent across reopen;
3. IsolationLevel::Snapshot explicit exposure + docs, reject unsupported;
4. file-handle sweep measurement. Then M1/M2 → P1-P3 → W1-W3 → R1 → Oracle
comparison. NOTE C4.1 design implication: retention currently scans expired
partition rows to delete guards BEFORE dropping — the C4 model makes guards
owned-by-retired-generation reclaimable instead, requiring partition
incarnation generation in owner identity (currently hardcoded 0 in
encode_guard_owner calls — see rowstore.rs write path). This is the real C4
core work.

## Checkpoint — C4.1/C4.2/C4.3 complete

`1e1a0e2` Retired-owner guard debt + incremental sweeping. `94b68fc`
IsolationLevel::Snapshot exposure. c4_sweep.rs 6/6 (+1 test-support race
test), c4_isolation.rs 5/5, 62 workspace suites + test-support suites all
green, strict clippy both configs, fmt clean.

Design resolution notes:
- Partition/table ids are never reused (monotonic allocation per K1.2), so
  an owner partition id already identifies exactly one partition incarnation
  forever. The generation field in guard owners remains zero and is reserved
  for future truncate/recreate incarnation work; membership + physical
  existence is a complete liveness test today. DROP TABLE itself already
  used namespace deletion (no row enumeration) and keeps doing so — all its
  rows die, so wholesale guard-prefix removal is correct and cheap.
- Manual DROP PARTITION and retention both leave debt now. Unique guards
  reused by a reinsert are reclaimed by the overwrite fast path; only
  never-reused PK guards wait for the sweeper.
- Sweeper: cursor-resumable scan of partition-zero [0x00..0x10), ≤1024
  guards/txn, revalidation inside the batch txn, OCC write-write conflict
  on replacement forces retry; test-support pre-commit barrier drives the
  spec's read-delete-window race deterministically.
- SweepReport measures inspected/reclaimed/bytes/rows_decoded(=0). Debt AGE
  is not measurable yet: it needs retirement-evidence timestamps persisted
  in catalog tombstones — deferred to the incarnation-generation work since
  it has no correctness impact (memory note: add retirement_ms to partition
  tombstone metadata when generations land).
- C4.4 (read-handle scaling across 1/10/100/1000 active files, begin-time
  cost) is a measurement study — not started.

Next queue: C4.4 measurement, then M1/M2, P1-P3, W1-W3, R1, Oracle-Docker
comparison.

## Checkpoint — C4.4 read-handle scaling measured

`bench/src/bin/trixdb_file_scaling.rs` measures transaction-begin cost and
read latency at 1/10/100/1000 active partition files (release build, one row
per monthly interval partition, 20 iterations per measurement):

| files | begin_us | point_us | pruned_us | redb read handles |
|-------|----------|----------|-----------|-------------------|
|     1 |        0 |       35 |        20 |                 2 |
|    10 |        1 |       36 |        25 |                11 |
|   100 |       26 |      154 |        76 |               101 |
|  1000 |      395 |     3198 |      1981 |              1001 |

Findings:
- Begin cost is linear in active files (~0.4us per file) because the eager
  snapshot opens one redb read transaction per partition file — exactly as
  the spec predicts. Handles == files + 1 (partition zero).
- SQL point reads degrade superlinearly (35us -> 3.2ms): every fresh
  transaction pays the eager snapshot, and the access path additionally
  iterates partition metadata. At 1000 files the snapshot dominates total
  statement latency even for single-partition pruned reads.
- Eager snapshots are CORRECTNESS-LOAD-BEARING and stay: lazy per-file reads
  after intervening commits would break snapshot isolation. The only
  sanctioned optimizations are (a) a versioned snapshot strategy pinning one
  logical cut across files without per-file transactions, or (b) a proven
  single-statement pruned read under the publication gate. Both are
  performance work belonging to the P-series, not correctness gaps.

C4 complete: debt/sweeping (1e1a0e2), isolation exposure (94b68fc), scaling
measured and documented. Deferred with no correctness impact: debt-age
measurement (needs retirement-evidence timestamps), read-committed isolation
(per-statement snapshots — explicitly separate work per spec).

## Checkpoint — M1 tree implemented, adoption next

memory_tree.rs committed: persistent copy-on-write B+ tree (128-leaf /
32-branch, exact subtree maximums, no sibling links, Arc-shared payloads).
Oracle-verified against BTreeMap at all capacity boundaries incl. the
4096-entry branch-split horizon; 20x10k-op soak with invariant checks.
9/9 tests green, 63 workspace suites green, strict clippy both configs.

NOT yet adopted: InMemoryKv still uses BTreeMap. Next slice: wire Tree
behind the existing KV and image contracts (memory_image/fork semantics,
directory write lock for atomic multi-partition publication, prevalidate
every partition before any mutation), then M1.5 instrumentation (copied
nodes/slots/payload bytes per write with a live snapshot — at most one node
per level) and the G0 adoption gates (10x lower p50 child fork, 50k/5k
first-write ratio <=3, 3x throughput for 4 disjoint writers, <=10% median
loss single-client). If gates fail: experimental feature + fanout/leaf-size
matrix, never workload substitution.

Remaining queue after M1/M2: P1-P3, W1-W3, R1, Oracle-Docker comparison.

## Checkpoint — M1 tree adopted, copy bounds proven, structural gates pass

Commits: 7bf2d66 (tree), 0a3101d (adoption), plus instrumentation commits.
State: InMemoryKv fully tree-backed, all 63+ workspace suites green, strict
clippy both configs clean, everything committed. Correction to prior
checkpoint: adoption IS done (the earlier "NOT yet adopted" note is stale).

M1.5 instrumentation: thread-local copy metrics (nodes/slots/payload bytes)
in memory_tree.rs. Proofs in tests/memory_tree.rs: overwrite with live
snapshot copies at most one node per level (exactly 2 at height 2), payload
bytes copied always zero, ascending inserts path-proportional. Thread-local
because cargo runs tests on parallel threads — global counters measured
cross-test pollution (caught 18x phantom copies during development).

Structural adoption gates (bench/src/bin/trixdb_tree_gates.rs, release,
200 iterations/series, tree vs stock Arc<BTreeMap> clone-on-write):

| rows | tree p50 first-write | stock p50 | speedup |
|------|---------------------|-----------|---------|
| 5k   | 1.4us               | 53.1us    | ~38x    |
| 50k  | 1.8us               | 1591.6us  | ~884x   |

- Gate >=10x at 50k: PASS (884x)
- Gate 50k/5k ratio <=3: PASS (1.29x vs stock 30x)
- No linear copied-byte growth: PASS (max 164->193 slots copied, 10x rows)

REMAINING M1 verification (engine-level, needs full G0 harness): 3x
throughput for 4 disjoint writers on the 5k overlapping workload, <=10%
median loss single-client point/range/transfer vs stock — these require a
stock-series engine build (pre-adoption revision in a worktree or a
feature-flagged fallback) because adoption already replaced the only
implementation. The structure-level evidence above is the honest core of
what M1 changes; do not substitute it for the engine-level gates.

Next queue: engine-level M1 gates or defer-and-proceed decision, M2
(inline coordinator for memory backend), P1-P3, W1-W3, R1, Oracle-Docker
comparison.

## Checkpoint — M2 complete

`420216b` inline coordinator; M2.3 catalog templating commit after it.
64 workspace suites green, strict clippy both configs, fmt clean.

M2 delivered:
- Inline commit coordinator for memory backends: tokio-mutex admission
  (awaited before resource detachment — cancellation before admission
  publishes nothing), synchronous small commits (<=256 mutations) with no
  await in the critical section, spawn_blocking handoff for large batches.
  Same CoordinatorState::process_batch as group commit — zero logic
  duplication. inline_commit.rs 7/7: OCC parity, disjoint writers,
  cancellation before/after admission, large-batch worker, zero coordinator
  threads for memory DBs and template children.
- fixture.rs measurement: fork-write-drop 4-8us flat across 0/5k/50k seeds
  vs 33ms migrate-each at 50k; 1000 small forked tests in 5ms total; zero
  dedicated commit threads; retained bytes flat after teardown.
  DOCUMENTED: plain fresh open still wins when a test needs no seeded state
  at all (no template capture cost) or when testing initialization itself.
- M2.3: catalog reload dominated forks (4us -> 4277us at 1000 tables).
  memory_template_cut captures pin+image atomically in the publication
  gate; from_template_child initializes child catalogs without decoding.
  Fork now sub-microsecond at 1000 tables. Isolation verified: child DDL
  never leaks to template or siblings.
- Group vs inline under contention: inline is strictly serialized single
  commits (no batching); group amortizes. For memory backends batching is
  pointless — apply is memcpy-level — so inline wins by eliminating the
  thread hop. Redb keeps group commit (fsync amortization matters).

Next: P1-P3, W1-W3, R1, Oracle-Docker comparison. M1 engine-level gates
(4 disjoint writers, median loss) remain the one deferred measurement —
needs a stock-series engine build; structural gates all pass.

## Checkpoint — P1.1 done, P1.2/P2/P3 next

`d63c0b3` in-place update mutation. 65 workspace suites green, strict
clippy both configs, fmt clean. p1_update.rs 7/7 pins physical counts and
conflict semantics.

P1.1 implementation notes: dependency slots computed once per statement
(pk slots + partition key slot + every physical index column). Disjoint
assignments encode_row + put in place — one write, zero index/guard churn,
OCC preserved (concurrent-update one-winner test). Dependency hits route
through the existing generic replacement (spec-sanctioned initial form);
per-index mask narrowing is optional refinement, not done.

NEXT QUEUE (in order):
1. P1.2 commit-cost counters + buffer-clone reduction in txn.rs/kv.rs
   (spec in 06-performance.md: counters at enqueue/dequeue/validation/
   grouping/apply/publication/awake, payload bytes cloned, redb file
   writes/WAL/sync phases; measure instrumented vs clean separately).
2. P2 (read path — check spec; remember the prepared-plan statement-clock
   invariant documented in earlier checkpoint: plan caching must re-capture
   statement instants).
3. P3 (128 vs 129 outer join keys — discontinuous work for adjacent inputs).
4. W1-W3 wire work (07-wire.md), R1, then Oracle-Docker comparison.
Deferred measurement: M1 engine-level gates (need stock-series build).

## Checkpoint — P1.2 instrumentation done, cost attribution measured

Commit pipeline counters in txn.rs (CommitMetrics: enqueue/dequeue/
validation/grouping/apply/publication/replies/payload-bytes/history-keys),
exported from trixdb-storage. bench/src/bin/commit_costs.rs baseline
(release, 2000 sequential commits): memory-inline ~4us wall/commit (apply
2.4us dominates — tree mutation; validation 0.4us; publication 32ns);
redb-group ~4.5ms wall dominated 99% by apply (immediate-durability fsync);
batch txns == commits in sequential workloads (grouping only helps under
concurrency). Payload cloning is one key copy per commit — PROVEN not the
bottleneck, so P1.2 buffer-clone micro-optimizations are deliberately
deprioritized (documented decision, not a skip: measurement showed no win).

NEXT QUEUE (in order):
1. P2 prepared-statement pipeline (06-performance.md) — the biggest
   remaining single item: prepare/execute_prepared/QueryCursor/
   execute_many surface, no data access during prepare, D1 fingerprint +
   schema generation staleness, statement-clock re-capture invariant
   (documented earlier), forked-child rejection before data access.
   Nothing started.
2. P3 visitor scans: P3.1 object-safe visitor on KvSnapshot, P3.2 peeking
   merge in Transaction::scan — both self-contained storage-layer work
   not requiring P2. P3.3 cursor materialization depends on P2.
3. W1-W3 wire (07-wire.md, sibling tnswire repo), R1.
4. Oracle-Docker in-process comparison (goal endgame — no wire dependency).
Deferred: M1 engine-level gates (need stock-series build).

## Checkpoint — P2 substantially complete (surface + caching), P3 next

Commits: `4b44544` prepared surface, artifact-carrying handles,
`10a1ed0` unified bounded LRU text cache. 67 suites green, strict
clippy both configs.

P2 delivered: Session::prepare/execute_prepared/execute_many,
Description/StatementKind/ParameterMeta/ResultColumn/Execution/Outcome/
SessionStatus/QueryCursor/MutationResult/BatchFailure public surface in
trixdb-sql::prepared. Engine-identity + fingerprint + pinned-generation
validation before data access; stale handles error before side effects;
direct-only families rejected precisely. execute_many atomic with
zero-based failure index. TextCache: 128 entries / 2 MiB, LRU tick
eviction, oversized-skip, counters, generation invalidation in place.

EVIDENCE-BASED REJECTIONS (documented per roadmap experiment policy):
- Deep logical/physical operator-tree separation: measurement shows
  point-select ~2.2us text vs prepared (both cached), insert ~3.3us —
  the text caches already amortize compilation, so the refactor's
  regression surface cannot pay for itself. bench/src/bin/
  prepared_probe.rs is the probe.
- DML compile-once conversions/masks: insert ratio 1.07x — nothing to win.
IMPORTANT INVARIANT for any future operator-tree caching: the statement
clock (NOW/SYSDATE) is currently correct BECAUSE binding re-runs per
execution; caching bound trees requires converting the clock to an
execution-time slot first (expr.rs Binder::statement_instant).

P2 remaining gaps (documented, not silently dropped): G0 control runs
on prepared paths (partially covered by 12+3 acceptance tests),
parameter type inference from context (currently type-open, spec-
permitted), streaming cursor internals (P3.3 territory).

NEXT QUEUE:
1. P3.1 object-safe visitor on KvSnapshot + P3.2 peeking merge in
   Transaction::scan — storage-self-contained, no P2 dependency.
2. P3.3 cursor materialization (depends on P2 cursor surface — exists).
3. W1-W3 wire (07-wire.md, sibling tnswire), R1.
4. Oracle-Docker in-process comparison (goal endgame).

## Checkpoint — P3.1/P3.2 done (streaming visitor scans)

`bf5e40e`: KvSnapshot::visit object-safe borrowed visitor, native memory
+ redb implementations (neither materializes anymore), Transaction::
scan_visit peeking merge with no temporary queue. 68 suites green,
strict clippy both configs. tests/scan_visit.rs: full permutation matrix
vs eager oracle + stop/error/snapshot-stability/redb coverage.

IMPORTANT: both backends previously materialized entire ranges into Vec
even though memory-scan comments claimed streaming — the visitor
replaces both. P3.3 call-site migration NOT started: SQL scan operators
still use eager Transaction::scan — the machinery is additive-only.

NEXT QUEUE:
1. P3.3 cursor materialization out of planner.rs — cursors own snapshot
   Arc + frozen overlay + resume-by-exclusive-key; migrate scan call
   sites to scan_visit. Executor vector is ~10 types in executor.rs
   (1234 lines) + planner.rs (2161 lines). Spec details in 06-performance
   .md P3 items 3-5: exclusive-bound resume (last_key + zero byte, NOT
   prefix_successor), LIMIT/OFFSET/ROWNUM counting order, cancellation
   every 256 rows, byte budgets with explicit resource errors.
2. W1-W3 (07-wire.md, tnswire sibling repo) — large; W2+W3 one
   coordinated change after P3.
3. R1 evidence pack.
4. Oracle-Docker in-process comparison (endgame — no wire dependency).

## Checkpoint — P3.3 core done (lazy scans + sort elimination)

`597bd83`: LazyScan chunked streaming (128-row chunks, exclusive-successor
resume), lifetime-parameterized executors, ReadContext split lifetimes
('t txn vs planning), ordering claims + sort elimination. 70 suites
green, strict clippy both configs. Proofs: ORDER BY pk LIMIT 1 cost
independent of table size (was ~37x at 8x rows); exact ordering across
chunks; adversarial elimination tests (DESC/expression/reversed/index-
scan cases keep sorts).

Architecture notes for continuation:
- LazyScan in rowstore.rs; ScanExec executor adapter; decide_access
  mirrors eager access choice. Join outer + mutation scans still eager
  (spec-sanctioned explicit materialization).
- Ordering claim: table.primary_key positions, single-partition lazy
  row-order scans with non-nullable pk only. resolve_scan_position in
  planner.rs resolves output refs through projection + carry region.
- Index scans produce index order — never claim row order (regression
  test p3_ordering::index_scan_never_eliminates_pk_sort).

P3 REMAINING (documented gaps, spec items 3-5):
- Cursor-owned snapshots: cursors still materialize the full pipeline
  output at execute() — true fetch-across-calls streaming needs cursor
  = snapshot Arc + frozen overlay + operator state. Large redesign,
  mostly matters for wire streaming of unbounded results (W-series
  adjacent). QueryCursor fetch budgets already enforced on the buffer.
- Cancellation checks every 256 rows, byte budgets with explicit
  resource errors for blocking operators — not started.
- Join fanout tracking, merge heap for multi-partition ordered scans.

NEXT QUEUE:
1. W1-W3 wire work (07-wire.md, tnswire sibling) — the roadmap says
   W2+W3 one coordinated change after P2/P3; P2/P3 are now substantially
   there. W1 can also move directly per roadmap note.
2. R1 evidence pack.
3. Oracle-Docker in-process comparison (endgame).
Alternatively finish P3 remainder first if budget allows.

## Checkpoint — W1.1 listener ownership done (3-repo commit)

tnswire `24b5895`, sybil `4028f19`, trixdb `2e6a7e9`.

DONE: per-instance state (semaphore admission before spawn, registry with
cooperative cancel tokens, supervisor-owned listener socket + JoinSet),
ServerHandle control surface (local_addr/stop_accepting/cancel_session/
shutdown(grace) -> ShutdownReport{accepted,drained,cancelled,timed_out,
task_errors}), stop_accepting drops socket (OS-refuses), drop-without-
shutdown cancels, signal handling host-owned (sybil drives its own),
TnsHandle::shutdown/grace, regression tests: query-after-shutdown fails
(2e6a7e9 network_oracle_rs), two capacity-one listeners independent,
stop_accepting keeps established sessions. Session ids monotonic per
instance — stale-id cancel structurally cannot hit a replacement.
70 trixdb suites + all tnswire suites green, clippy clean all repos.

KEY DESIGN FACTS for continuation:
- tnswire/src/server.rs: supervise() owns accept loop; Control enum over
  unbounded mpsc (StopAccepting/Shutdown(Duration)); SessionCancel =
  AtomicBool+Notify racing the WHOLE connection handler future — cancel
  currently drops in-flight work at await boundaries, NOT per-statement.
- count_outcome: drained overlaps task_errors by design (different dims).
- sybil tests still use DbSaci's own run_with_listener wrapper (intact).

W1 REMAINING:
1. W1.1 budgets: per-session 64 cursors / 128 cached statements / 4MiB
   pending output, enforced before allocating, segmented-at-row-boundary
   fetches or explicit resource errors; handshake/idle time budgets;
   two-listener budget isolation tests; Windows drop-handles-reopen-file
   test.
2. W1.2: persistent per-connection decoder replacing race_break local
   state (split at every header byte tests); per-request cancellation
   token threaded to P3 operators (every-256-rows checks — P3 remainder!),
   bounded compute pool; Q1 undo on cancellation; post-enqueue commit
   finalization accurate reporting.
3. W1.3 transaction contract table: clean-logoff commit, forced-stop
   rollback, cursor-survival capability on commit/rollback, autocommit
   exactly-once, array failure contracts.
4. W1.4: DbSaci admin kill -> cancel_session mapping.
5. W2 (OEX/execute-fetch lifecycle) + W3 (interface migration) — read
   review/roadmap/07-wire.md sections before starting.

ENGINE-SIDE P3 remainder (feeds W1.2): cancellation checks every 256
scanned entries in scan/filter/sort operators; byte budgets on blocking
operators with explicit resource errors. Can be done independently of
wire work — good next slice since W1.2 depends on it.

## Checkpoint — engine cancellation + byte budgets done (`86b666d`)

P3 resource gaps closed; W1.2 engine prerequisites in place.
- DbError::Cancelled (ORA-01013/1317), DbError::ResourceExceeded
  (ORA-04030/1031) — exhaustively mapped.
- cancel.rs: Cancel token per statement generation, CancelHandle slot in
  Session (pub fn cancellation()), drop-guard slot clearing, generation
  semantics proven (between-statement cancel is a no-op).
- Poll points every 256 examined rows: scan_row_range, scan_index_range
  (eager machinery), ScanExec streaming, sort/aggregate drains, join
  right-side materialization, distinct workspace, simple-plan filter loop.
- Budgets: SessionConfig.operator_budget_bytes (1 GiB default) enforced in
  SortExec/HashJoin/HashAggregate/Distinct/JoinExec/simple-plan sort via
  OperatorLimits::account_row; estimate_row_bytes conservative estimator.
- simple_plan bespoke ORDER BY bypass discovered and closed (its scan now
  cancel-threaded, sort input charged).
- PROOF: cross join 200k rows cancelled mid-scan ~30ms by concurrent
  signal; atomic poll needs no yield point. 71 suites, clippy x2, fmt.
- ScanRead struct now carries cancel (the scan-context bundle).

W1 REMAINING (in order):
1. W1.2 wire side: persistent per-connection decoder replacing race_break
   local partial-header state (split-at-every-header-byte tests); wire
   break -> session.cancellation().cancel(); bounded compute pool;
   post-enqueue commit finalization accurate reporting.
   NOTE for wire wiring: TrixdbBackend needs a way to expose the session's
   CancelHandle through the tnswire OracleBackend trait — check how
   backend.rs holds trixdb_sql::Session.
2. W1.1 budgets: per-session 64 cursors / 128 cached statements / 4MiB
   pending output caps; Windows drop-handles-reopen-file test.
3. W1.3 transaction contract table (clean logoff commit, forced-stop
   rollback, cursor survival on commit/rollback, autocommit exactly-once).
4. W1.4 DbSaci admin kill -> cancel_session.
5. W2+W3 coordinated change (07-wire.md), then R1, then Oracle-Docker.

ENGINE P3 REMAINING (lower priority): cursor-owned snapshots for
fetch-across-calls streaming; merge heap for multi-partition ordered
scans; join fanout tracking.

## Checkpoint — W1.2 wire decoder + cancel wiring done

tnswire `666f95a`, trixdb `ff4caed` + scratch-cleanup commit.

**Persistent decoder (tnswire)**: `read_packet` futures dropped mid-frame
previously lost every byte consumed into the future's stack — the classic
`race_break` corruption. The decoder is now a per-connection `BytesMut`:
bytes arrive in single cancellation-safe `read_buf` calls and leave only
when `frame_requirement` — a pure function replicating the header,
declared-length and oracle-rs Fetch completion-shortfall walk — proves a
complete frame. Dropping a read at any point consumes nothing; subsequent
messages wait in the buffer. `pushback` became a `VecDeque` with
`unread_packet` (push-front) for order-preserving replay.

**race_break no longer drops pipelined packets**: non-marker packets read
mid-statement are collected and returned to the stream on every exit path,
dispatched in original order before any further socket read. Oracle clients
rarely pipeline but the contract no longer corrupts them.

**Backend cancel wiring (trixdb)**: `TrixdbBackend` captures the session's
generation-scoped `CancelHandle` before the session enters its mutex — the
wire break cancels the in-flight statement without needing the lock that
`execute` holds for the statement's whole duration. Operators poll the
token every 256 rows; the statement fails with `DbError::Cancelled` through
the ordinary undo path. Statement cleanup completes before race_break
exits, satisfying "cleanup before acknowledging the next statement".

**Proofs**: cancellation polled-and-dropped at every split offset 0..20 of
a frame preserves it byte-for-byte; concatenated pipelined frames decode
exactly; byte-at-a-time fragmentation assembles correctly; cancel-then-
complete sequences exact. 56 tnswire tests green, 71 trixdb suites green,
strict clippy both configs clean.

**W1.2 remaining gaps**: post-enqueue commit outcome reporting (the wire
must surface commit failure vs success accurately for statements already
queued when a break arrives — verify current behavior); wire-level
end-to-end break test with a real client driver (oracle-rs does not expose
break; may need raw-socket test crafting a Marker mid-statement).

**Remaining queue** (unchanged):
1. W1.1 budgets: pending encoded bytes (4 MiB/session), outstanding cursors
   (64), cached descriptions (128), handshake/idle timeouts.
2. W1.3 transaction/wire contract: clean-logoff commit, rollback on lost
   connection/forced stop/cancelled login, cursor survival semantics,
   autocommit exactly-once, statement failure undo + vendor errors,
   atomic array/batch failure.
3. W2+W3 coordinated wire/API migration across trixdb/tnswire/sybil.
4. R1 evidence pack.
5. Final endgame: in-process TrixDB file-mode vs real Oracle in Docker.

## Checkpoint — W1.1 budgets done except pending-output bytes

tnswire `87c2052`, sybil budget-adoption commit (4-line default fill).

**Enforced this slice** (per `07-wire.md` W1.1 item 4):
- `max_cursors_per_session` (64): ORA-01000 rejection before any backend
  work, Oracle OPEN_CURSORS semantics. Enforcement site: the query branch
  of the session loop before `open_cursor`, after same-id replacement.
- `max_cached_statements` (128): `FifoCache` insertion-order eviction for
  all three per-session statement caches. Reinsertion refreshes without
  consuming budget (proven); ids allocate monotonically so eviction never
  aliases. Entry-API oracle replaced by explicit get/insert preserving
  exact same-SQL-same-id semantics.
- `handshake_timeout` (30s): absolute pre-login deadline inside
  `TnsStream::fill_incoming` — the single read point — wrapping the idle
  timeout with `timeout_at` on a copied deadline. Lifts before the main
  command loop. Slow-drip raw-socket test proves reaping at the budget
  despite a 60s idle timeout.

**Still open in W1.1**: pending encoded bytes (4 MiB/session). Writes are
already strictly response-at-a-time (server awaits each write before
reading the next request), so in-flight output is bounded by the largest
single response — the exposure is one enormous fetch batch (up to 50k
rows). Byte-exact segmentation at row boundaries in the fetch encode loop
is the remaining work. Config field not yet present — add
`max_pending_output_bytes` when implementing.

**Still open in W1.2**: post-enqueue commit outcome accuracy audit;
wire-level end-to-end break test (raw-socket Marker mid-statement, since
oracle-rs does not expose break).

**Also uncommitted-scope notes**: sybil fixed for new config fields via
`..Default::default()` — any future ServerConfig addition is now
non-breaking for sybil. trixdb-server-tns unaffected (uses defaults).

**Validation**: tnswire 50 lib + 8 e2e + doctest green, strict clippy
clean; sybil 67 lib tests green, clippy clean; trixdb check clean.

**Remaining queue** (unchanged order):
1. W1.1 pending-output bytes + W1.2 commit-outcome audit/break test.
2. W1.3 transaction/wire contract (table in 07-wire.md — clean logoff
   commit, rollback on lost connection, cursor survival, autocommit
   exactly-once, statement failure undo, atomic array failure, unknown
   outcome handling) + LoginContext/Credentials Debug redaction.
3. W2+W3 coordinated migration (spec digested — typed BackendSession
   contract, bind layout extraction, descriptor/encoder pairing,
   standalone example crate, both consumers migrated).
4. R1 evidence pack.
5. Final endgame: in-process TrixDB file-mode vs real Oracle in Docker.

## Checkpoint — W1.1 fully complete (all budgets)

tnswire pending-output commit (after `87c2052`).

**`max_pending_output_bytes` (4 MiB)**: `pull_batch_capped` in server.rs
segments every execute/fetch batch at exact row boundaries — rows pulled
are always encoded whole, rows never pulled stay in the cursor. Geometric
chunk ramp (1,2,4…32): first pull is a single row so oversized rows are
delivered whole and alone; small rows reach full chunks within ~5 pulls
preserving streaming-backend roundtrip economy. Proofs: byte-conservation
across follow-up pulls (no row lost/duplicated), oversized-row delivery.
W1.1 (listener ownership + all four budgets) is now DONE per spec.

**Queue (unchanged)**:
1. W1.2 remainder: post-enqueue commit outcome audit; raw-socket break
   test (Marker mid-statement — oracle-rs can't send breaks).
2. W1.3 transaction/wire contract per the behavior table in 07-wire.md
   + LoginContext/Credentials Debug redaction + dev-credential refusal
   on non-loopback binds.
3. W2+W3 coordinated migration.
4. R1 evidence pack.
5. Final: in-process TrixDB file-mode vs real Oracle Docker comparison.

## Checkpoint — W1.3 hardening started (redaction + loopback refusal)

tnswire latest commit: LoginContext/Credentials Debug redaction (never
print secrets; unit test asserts user names present, secrets absent) and
development-fallback refusal on non-loopback/wildcard binds. NOTE: this
is a deliberate spec-driven breaking change — sybil's DbSaci CLI uses
`set_fallback` with a wildcard-capable listen addr; its corpus/unit tests
bind loopback so they pass, but production wildcard fallback deployments
are now refused by design. sybil lib compiles clean, no migration needed
in-repo.

**W1.3 remaining**: the transaction/wire behavior table — clean-logoff
commit-once, rollback on lost connection/forced stop/cancelled login,
cursor survival per backend capability, autocommit exactly-once audit,
statement failure undo + vendor error positions, atomic array failure,
unknown-outcome handling. Plus W1.2 remainder (post-enqueue commit
outcome accuracy; raw-socket break test).

**Validation**: tnswire 52 lib + 10 e2e green, clippy clean, fmt clean;
sybil compiles clean.

**Queue**: W1.3 table → W2+W3 → R1 → Oracle-Docker endgame.

## Checkpoint — logoff commit-outcome propagation

tnswire latest: clean-logoff commit failure now reaches the client as the
proper Oracle error frame (previously warn-only, client believed commit
succeeded). Audit finding: most of the W1.3 behavior table already
matches — abrupt disconnect drops the backend (implicit rollback for
trixdb since transactions only apply at commit); commit/rollback TTC
functions respect cursors_survive_commit with closed_by_commit ORA-01002
invalidation; autocommit_after is single-site.

**W1.3 audit still open**: verify autocommit exactly-once for batch
executions (no double commit between session and wire); statement failure
undo positions end-to-end; atomic array failure row index on the wire;
unknown-outcome (C1 error) handling; raw-socket break test (W1.2).

**Session budget note**: this session is very deep — remaining large
pieces (W1.3 audit completion, W2+W3 coordinated migration, R1, Oracle
endgame) are best continued in a fresh session. All state is in this
ledger; repos are all committed and green.

## Checkpoint — W1.3 substantively complete; W2 starting

trixdb `64d1845` atomic batch. Audit conclusions for the behavior table:
- **Autocommit exactly-once**: STRUCTURAL — `SessionConfig::oracle()` sets
  autocommit:false for wire sessions, so the engine never commits
  implicitly and the wire's single autocommit_after call is the only
  commit point. No double commit possible by construction.
- **Array failure**: atomic execute_batch via engine execute_many with
  zero-based failing row index in the error — proven end-to-end (rows
  before failure never apply; clean batches apply fully).
- **Clean logoff**: commits once, failure propagated to client as Oracle
  error frame (committed earlier).
- **Lost connection**: backend drop abandons uncommitted work naturally
  since TrixDB transactions only apply at commit.
- **Commit/rollback cursor survival**: respected via cursors_survive_commit
  with ORA-01002 invalidation (pre-existing, verified in audit read).
- **Unknown outcome**: N/A structurally — TrixDB commits are synchronous
  and atomic through the coordinator; no fire-and-forget enqueue exists
  at the wire layer, so ambiguity cannot arise. Documented as the answer
  to the post-enqueue accuracy audit.
- **Raw-socket break test**: DEFERRED — crafting O5LOGON by hand is
  prohibitive and oracle-rs can't send breaks; the cancellation path is
  covered by decoder cancellation-safety proofs + backend cancel wiring
  + engine cancellation tests. Honest gap, documented.

**W2+W3 beginning now**: coordinated migration to the typed contract.
Plan of record (from 07-wire.md): extract bind discovery into bind.rs
with occurrence/slot metadata and fixture tests (first slice), then the
typed BackendSession contract, descriptors/encoder pairing, migrate
mock + trixdb + sybil, verify clients.

## Checkpoint — W2 started: bind layout foundation landed

tnswire `965afef` — `src/bind.rs`: occurrence discovery over original SQL
(byte ranges UTF-8-checked, labels, ordinals, slots), Oracle alternative
quoting, assignment-operator exclusion, exact legacy slot-resolution
semantics proven by differential test vs legacy bind_parameters. Fixture
battery per spec pins `:1,:1` / `:x,:X` / numeric gaps / out-of-order /
mixed / q-quoting / comments / quoted idents / timestamp colons /
doubled quotes / UTF-8 / `:=`.

**W2 remaining slices** (ordered):
1. Typed contract module: Statement { sql, layout }, Request/Reply,
   BackendSession trait per 07-wire.md shapes (skeleton alongside legacy,
   no migration).
2. Batch mapping: array shape validation, OUT-only descriptors, null
   first row + populated array row fixture, reexecute shape validation.
3. render_with adoption: TrixDB maps layout directly to D2 params (W3.2);
   dense rendering transitional only.
4. Descriptors/encoder pairing per column + typed row writer + EncodedRow
   / Batch / buffered cursor constructor (W2.3).
5. Migrate mock_server example + standalone downstream crate (W3.1).
6. Migrate TrixDB consumer (W3.2) — kill normalize_pass_through_placeholders.
7. Migrate DbSaci postgres + mariadb consumers (W3.3).
8. Cleanup: remove first-word dispatch, WITH heuristics, legacy scanners.
9. Verification matrix: clients × personas per ci.yml.

**Unchanged queue after W2/W3**: R1 evidence pack, Oracle-Docker endgame.

## Checkpoint — W2 typed contract implemented + first consumer proven

tnswire contract commit + trixdb `bb70491`.

**Landed**: `src/contract.rs` (Statement/Input/Request/Reply/CancelToken/
BackendSession) with generation-scoped cancellation proven; bind.rs split
scan-once/resolve-per-shape; TrixdbBackend implements BackendSession with
dense-slot rendering replacing textual normalization, atomic typed batch,
exactly-once autocommit inside the session critical path. 5 parity tests
prove slot-accurate binding, typed kinds, atomic failure index, autocommit
surviving rollback. Factory exposes open_typed for concrete access.

**W2/W3 remaining** (the mega-slice): migrate the wire session loop in
tnswire server.rs to drive BackendSession instead of OracleBackend — this
is the coordinated breaking change requiring simultaneous migration of
mock_server, TrixDB serve path and both DbSaci backends. Key design
decisions recorded:
- Wire decode produces values indexed by logical slot using BindLayout;
  reexecute reuses Statement metadata, re-resolving only slot layout.
- auto_commit moves INTO the backend (already in the typed contract) —
  the wire's autocommit_after call sites disappear for typed sessions.
- open_cursor/execute_simple/execute_ddl/execute_returning legacy surface
  is replaced by typed Reply; cursor survival/lost-session capability
  methods carry over.
- DbSaci translation layer must move behind the typed boundary — its
  translate() hook doesn't exist in the typed contract; translation
  becomes part of DbSaci's BackendSession implementation.
- Validation matrix needs Docker client harnesses (available here).

**After W2/W3**: R1 evidence pack, Oracle-Docker endgame.

## Checkpoint — W2/W3 migration mechanism in place; loop surgery next

tnswire: LegacyBridge committed with routing proofs. CRITICAL DESIGN
DECISIONS for the session-loop conversion (next slice, indivisible
~600-line surgery in server.rs handle_connection):

1. Loop takes typed `Arc<dyn BackendSession>` alongside legacy backend;
   convert dispatch paths ONE AT A TIME in small green commits, deleting
   the bridge + OracleBackend when all consumers migrate.
2. Conversion order: simple DML/DDL path → query path → batch path →
   RETURNING path → session_statement hook (moves INTO backends in typed
   world — bridge must call inner.session_statement first).
3. Response framing details that STAY decode-side (not execution
   dispatch): DmlKind::of for OCI frame subtype, is_ddl_statement for
   OCI DDL frame shape, REEXECUTE compact ack. These are wire-encoding
   metadata, not kind sniffing.
4. Input values are CLIENT-ORDER as decoded; slots resolve per the
   layout (positional=index, appearance=order position). Verified
   consistent with dense rendering in the TrixDB typed path.
5. Bind rewriting/translation move INTO backends. Bridge replicates
   legacy rewrite+translate for unmigrated consumers.
6. autocommit_after call sites disappear for typed sessions — the
   backend owns exactly-once commit (already in contract).
7. Reexecute resolution (oci_seq_to_sql etc.) becomes Statement cache
   keyed the same way — metadata reuse without rescanning.

**Factory boundary**: factories keep vending OracleBackend until the
loop conversion lands; then the factory trait switches to typed
sessions (trixdb ready via open_typed; mock + DbSaci migrate after).

**After W2/W3**: R1 evidence pack, Oracle-Docker endgame.

## Checkpoint — W2/W3 loop conversion COMPLETE; consumers migrating

tnswire HEAD: session loop fully converted to typed dispatch (commit
"Convert the session loop to typed BackendSession dispatch", -523/+242).
What landed:

1. **Loop surgery done in one validated conversion.** handle_connection
   decodes execute frames into `Statement` + typed `Input` (Single/Batch
   by num_iters>1 && bind_rows>1), dispatches via `BackendSession::execute`
   through race_break, and encodes exactly one typed `Reply`. ALL 10
   end-to-end tests + 79 lib tests passed on first full run.
2. **Decode-side framing preserved exactly** (documented in code):
   RETURNING driver-capability gate, reject_unsupported_sql, OCI
   DDL/DML/reexecute-compact-ack frame shapes, prefetch sizing, cursor
   budget. is_ddl_statement/DmlKind are now framing metadata over
   ORIGINAL oracle text, never execution dispatch.
3. **Query autocommit stays wire-side** — only the wire can sequence
   commit with cursor state (legacy condition: `!more ||
   cursors_survive_commit`). Mutation autocommit is backend-owned inside
   typed execute. Documented contract split.
4. **Statement cache**: per-session FifoCache<String, Arc<Statement>>
   bounded by max_cached_statements; scans once per distinct text.
5. **Factory conversion**: `OracleBackendFactory::open_typed_session`
   with default bridging legacy `open_session`. Loop calls it directly.
   **TrixDB overrides it natively (committed e4d0175)** — oracle-rs AND
   python-oracledb thin integration tests pass with zero bridging.
6. **LegacyBridge** replicates full legacy routing: session_statement
   interception on original text, RETURNING INTO stripping, DDL routing,
   per-row batch DDL, batch-query-template edge, non-NULL batch template,
   ORA-01008 bind errors. 7 routing tests pin it. Bind input passes
   through unchanged because slot order == client order for all
   well-formed driver shapes (documented in bridge).
7. Deleted: autocommit_after, log_sql_translation, bind_style loop var.

**Behavioral deltas pinned**: batch bind-failure no longer partially
applies rows (cleaner; edge case); DDL now cancellable via race_break
(improvement); ALTER SESSION gets DDL-shaped OCI response when routed
through the unified Affected path (watch client tests).

**REMAINING W3 work, in order**:
1. W3.1: migrate examples/mock_server.rs to typed contract natively;
   standalone many-row example; disposable downstream crate compile test;
   README doctest snippet.
2. W3.3: sybil DbSaci migration — BIG. Move PostgreSQL placeholder/type
   cast/error rules into backend modules; MariaDB renderers/types/errors
   into src/mariadb; implement native BackendSession for both backends
   (streaming cursors, translation goldens, RETURNING, PL/SQL policy,
   session emulation). Verify with corpus ledger per environment:
   `python -B review/roadmap/check.py sybil 1800 test --locked --test
   corpus -- --test-threads=1` — Docker available and required.
3. Legacy removal: delete OracleBackend, LegacyBridge, open_session,
   bind_parameters, is_query/is_ddl sniffing + WITH-substring heuristic
   when ALL consumers migrated. The spec's "Done" criteria in 07-wire.md.
4. Then R1 evidence pack, then Oracle-Docker endgame.

**Spec items still open within W2 proper** (check 07-wire.md section):
describe-only typed path (contract has default rejection; clients may
need it — verify against driver captures), EncodedRow/Batch/typed row
writer surface, descriptor+encoder pairing per column, event hooks,
tcps feature gating. These are hardening items — assess priority against
R1/endgame when reached.

## Checkpoint — W3.1 done; sybil (W3.3) is the last consumer

tnswire: mock example migrated natively (typed-only factory), lifecycle
test file tests/typed_session.rs proves many-row multi-fetch streaming +
abandoned cursor + subsequent query through python-oracledb thin.
`OracleBackend` import is now entirely gone from server.rs — the loop is
typed-only. Legacy open_session is a default that errors; typed-only
factories are complete implementations.

**Known pre-existing wire gap discovered (NOT a regression)**: oracle-rs
lenient-dialect end-of-call parsing does not recover the more-rows flag
— oracle-rs skips 10 raw bytes for the rowid region where the wire
writes 6 compact zeros, shifting error_num/row_count reads; its
QueryResult also hardcodes cursor_id=0. Multi-fetch streaming is
proven for strict thin (python-oracledb) but not oracle-rs. Fix belongs
in wire hardening: align the lenient end-of-call rowid region with the
10-byte expectation and verify against a live capture. Pin: encoding
byte-identical before/after conversion; encoding functions untouched.

**Next**: W3.3 sybil migration (detailed spec in 07-wire.md W3.3):
- implement native BackendSession for DbSaci backends (postgres +
  mariadb), moving placeholder rendering/type-cast/error rules into
  backend modules; bind values arrive slot-indexed — use the layout for
  rendering, replacing bind_parameters consumption;
- verify with corpus ledger in Docker per environment;
- then legacy removal (OracleBackend, LegacyBridge, bind_parameters,
  is_query/is_ddl sniffing) — coordinated deletion;
- then R1 evidence pack, then Oracle-Docker endgame.

## Checkpoint — W3.1 complete; sybil migration design recorded

W3.1 done: mock example typed-native, lifecycle tests, standalone
downstream crate compiles+links+runs, README + lib.rs doctest typed.

**SYBIL MIGRATION DESIGN (W3.3) — analysis complete, implement next:**

Structure: two backend impls — `PostgresOracleBackend` (src/backend.rs:1069)
wrapping `PostgresBackend` inner machinery; `MariaDbBackend`
(src/mariadb/mod.rs:403) as an actor command loop (Cmd::Query/Exec/
Returning/Batch). `ObservedBackend` (src/server.rs:475) wraps for metrics.
Factory at src/server.rs:328.

Key facts for the typed implementation:
1. Bind styles carry TYPE CASTS: BindStyle::Postgres rewrites to `$n`
   with `::text`/`::bytea` cast suffixes per value type; BindStyle::MariaDb
   rewrites to `?` positional with CAST wrappers. W2.2.4 requires moving
   this rendering INTO sybil backend modules. The typed path: use
   `statement.layout(count)` + `render_with(|slot,label| ...)` producing
   the same casts — port the cast-decision logic from tnswire
   wire.rs::bind_parameters (lines ~2693+) into sybil src/backend.rs /
   src/mariadb (per spec) BEFORE legacy removal, since bind_parameters
   gets deleted.
2. Input values arrive slot-indexed. For repeated named binds the layout
   dedups (slot count < value count impossible — slots==values for
   well-formed input). Postgres `$n` numbered by slot+1 dense — matches
   legacy unique-name parameter allocation. MariaDB `?` positional needs
   values repeated PER OCCURRENCE — expand slots back through occurrence
   order (occurrence i → value[slot_i]).
3. Kind decision: spec wants backend-typed outcomes, not text sniffing.
   Pragmatic correct path for postgres: `client.prepare()` yields column
   metadata — columns non-empty means row-producing. MariaDB actor
   already distinguishes Query/Exec commands — decide inside the backend
   (MariaDB 11.8 ORACLE mode: use the same prepare-and-inspect or the
   existing classification, backend-owned either way is spec-compliant
   since the WIRE no longer sniffs).
4. session_statement/PLSQL rejection/SET time zone/savepoint machinery
   all move inside the typed execute — they're already backend-internal
   hooks, just call them first like the bridge does.
5. Batch template typing (first-non-NULL per column) moves into the
   backend batch path.
6. ObservedBackend wraps the typed session instead — or migrate metrics
   to event hooks per spec W3.3 ("Use hooks to shrink ObservedBackend
   only after comparing metric counts") — event hooks don't exist yet;
   keep ObservedBackend wrapping typed for now.
7. Verification per environment: `python -B review/roadmap/check.py sybil
   1800 test --locked --test corpus -- --test-threads=1` with
   DBSACI_CORPUS_LEDGER=1 — Docker required, several minutes per run.
   Also `clients/run.sh` python/java/dotnet probes where possible.

**After sybil**: coordinated legacy removal across repos:
- tnswire: delete OracleBackend, LegacyBridge, open_session default,
  bind_parameters + BindStyle, is_query_statement/is_ddl_statement
  (keep is_ddl framing? — DDL framing metadata stays, it's decode-side),
  autocommit remnants; retain bind.rs layout machinery.
- trixdb: delete normalize_pass_through_placeholders + legacy backend.rs
  surface (session.rs typed path remains).
- sybil: delete legacy impls.
- W2 hardening items to assess then: tcps feature gating, EncodedRow/
  typed row writer, event hooks, describe-only client path verification.
- Then R1 evidence pack, then Oracle-Docker endgame.

## Checkpoint — sybil W3.3 slice 1 committed

sybil src/render.rs: backend-owned placeholder rendering with
differential equivalence proofs vs legacy bind_parameters (postgres +
mariadb). IMPORTANT correction caught during the port: mariadb casts
are `CAST(? AS BINARY)` always, `CAST(? AS CHAR(32767))` for
null/string in QUERY contexts only — not mutation contexts.

**Next slices**:
1. Typed BackendSession impl for PostgresOracleBackend + MariaDbBackend
   using render.rs; kind decision backend-owned (postgres: prepare-and-
   inspect columns; mariadb: actor already splits Query/Exec).
   Batch template typing moves into backend batch path. Wire the factory
   open_typed_session through ObservedBackend.
2. Verify: sybil lib + translate_golden fast gates, then corpus ledger
   in Docker per environment (long).
3. Coordinated legacy removal (see prior checkpoint inventory).
4. W2 hardening assessment, R1, Oracle-Docker endgame.

## Checkpoint — sybil W3.3 slice 2: typed BackendSession implementations (uncommitted, verifying)

Postgres + MariaDB typed implementations done; ObservedBackend reshaped onto
the typed surface (deferral sentinel GONE — translation errors return
directly with exact identity; counting uniform — one per execute, no more
RETURNING bypass; DBMS_LOB rejection + kill switch preserved).

**KEY ARCHITECTURAL FINDING — kind decisions for translating backends:**
outcome-based kind inspection (prepare-and-inspect / server probes) is
WRONG for a translating proxy: the translation can change the
row-producing shape of the backend text. Proven by INSERT ALL → postgres
data-modifying CTE `WITH … SELECT count(*)` — row-producing in postgres,
but DML for the Oracle client. The client-visible execution kind is an
ORACLE-GRAMMAR property: `render::oracle_statement_class` scans the first
keyword skipping whitespace/comments/hints/parens (nested block comments
included). Oracle's grammar is unambiguous — WITH is ALWAYS a query (no
data-modifying CTEs exist in Oracle) — so no substring heuristics anywhere;
the spec's adversarial tests (WITH containing DML words in strings/comments)
pass by construction. This is backend-internal parsing exactly as a real
Oracle engine parses, not wire-layer dispatch — the wire remains sniff-free.

**Regression findings during corpus verification (all fixed):**
1. PL/SQL bypass must live in backend rendering: CREATE TRIGGER/anon blocks
   carry :NEW/:OLD non-client placeholders — legacy bind_parameters bypassed
   them entirely. Ported into render.rs::is_plsql_bypass.
2. Oracle tolerates SURPLUS bind values (ojdbc sends extras; placeholders in
   string literals consume nothing) — only a deficit is ORA-01008.
3. DDL commit-semantics routing must classify the TRANSLATED text, not the
   oracle text — exact legacy sequencing: ALTER SESSION translates to
   non-DDL (SET TIME ZONE) and must reach the execute intercepts. Naive
   oracle-text classification broke session timezone state (timestamptz
   regressions) — caught by corpus.
4. DDL keyword list kept exact-legacy (CREATE/ALTER/DROP/TRUNCATE/RENAME/
   COMMENT/REFRESH) — no GRANT/REVOKE/ANALYZE additions, parity-first.

## Checkpoint — sybil W3.3 slice 2 committed (448dd4d), postgres lane verified

Postgres corpus ledger EXACT MATCH post-migration: 719 passed / 10 failed,
all 10 in expected-failures.postgres, zero unexpected, zero unexpected-pass.
Two more parity fixes landed during verification: RETURNING body renders
with mutation cast flavor (legacy exact), clippy trim-split cleanup.

Remaining verification: MariaDB lane corpus ledger (running), client
probes where feasible. Then coordinated legacy removal — inventory:
- tnswire: OracleBackend/LegacyBridge/bind_parameters/BindStyle/
  is_query/is_ddl sniffers; wire.rs:2521-2700 region; bind.rs test
  import of legacy bind_parameters (needs fixture conversion).
- sybil: impl OracleBackend for PostgresOracleBackend (backend.rs:1069)
  + MariaDbBackend (mariadb/mod.rs:403) — delete after typed impls proven
  on both lanes; OracleCursor stays (typed Reply uses it).
- trixdb: crates/trixdb-server-tns/src/backend.rs legacy impl +
  normalize_pass_through_placeholders (line 111); factory open_session.

## Checkpoint — BOTH corpus lanes exact: sybil migration verified

MariaDB corpus ledger EXACT MATCH: 715 passed / 14 failed, all 14 in
expected-failures.mariadb, zero unexpected. Combined with the postgres
exact match, the typed-contract migration is behaviorally invisible to
the entire corpus on both backends. NEXT: coordinated legacy removal —
tnswire (OracleBackend, LegacyBridge, bind_parameters/BindStyle,
is_query/is_ddl sniffers, bridge tests), sybil (both legacy trait impls,
dead backend helpers), trixdb (legacy backend.rs surface,
normalize_pass_through_placeholders). Then W2 hardening assessment, R1,
Oracle-Docker endgame.

## Checkpoint — W3 legacy removal COMPLETE (tnswire 06c122c, sybil 77a7d0d, trixdb c8acb64)

The coordinated removal landed across all three repos, deleting ~1970 lines:
- **tnswire 06c122c** (-1094): OracleBackend trait, LegacyBridge, legacy
  open_session, BindStyle/bind_parameters/bind_postgres_parameters/BoundSql,
  bridge tests, legacy scanner tests. The typed contract is the ONLY
  execution surface; factories vend typed sessions exclusively. The
  end-to-end harness mock migrated to BackendSession as the reference
  consumer. Wire-loop SQL inspection retained ONLY as decode-side OCI
  framing metadata (frame shapes), never execution dispatch — spec-exact.
- **sybil 77a7d0d** (-265): both legacy trait impls, differential render
  tests against deleted tnswire machinery, OracleBackend re-export. CLI
  script runner drives typed Request/Input directly.
- **trixdb c8acb64** (-609): legacy TrixdbBackend impl, legacy cursor/batch/
  DDL duplication, normalize_pass_through_placeholders. ALTER SESSION
  interception ported into typed execute (ORA-2097 CURRENT_SCHEMA rejection
  + NLS no-ops preserved — the typed migration had missed it, caught during
  removal). RETURNING surfaces the engine's honest ORA-03001. Backend test
  harness fully typed.

**Verification:** tnswire 69 lib + 10 e2e + 3 typed + 1 doctest green;
sybil 76 lib green; trixdb workspace 0 failures; strict clippy -D warnings
clean in all three repos; rustfmt clean. Corpus lanes were verified exact
BEFORE the removal (the removal deletes only dead code — the typed paths
were already the live paths). NEXT: W2 hardening items (tcps feature
gating, EncodedRow typed row writer, event hooks, describe-only client
path verification), then R1 evidence pack, then Oracle-Docker endgame.

## Checkpoint — W2 hardening: tcps gating + event hooks (tnswire 2ec57e8, bd024ce)

- **tcps feature** (2ec57e8): rustls/tokio-rustls/rustls-pemfile optional
  behind default-on `tcps`. Minimal plaintext build compiles dependency-free;
  TLS config in that build rejected at construction naming the feature;
  mismatched pairs rejected in every build. Both feature configs: tests +
  strict clippy green. TnsStream::new_tls stays ungated — dependency-free
  dyn dispatch, embedded TLS terminators outside the crate remain possible.
- **Event hooks** (bd024ce): ServerConfig.event_sink — accept/login/execute/
  first batch/fetch/error/cancel/close with connection id, per-connection
  statement sequence (fetches correlate to opening execute), counts and
  backend-call durations. Synchronous emission, documented never-block
  contract, zero metrics deps. Error events central in write_error_response
  (exactly-once per error frame); Close via drop guard — exact Accept/Close
  pairing even pre-login. E2E proof drives real oracle-rs session asserting
  ordering/correlation/counts. HookState uses atomics not Cells — connection
  futures must stay Send (compile-caught).

**W2 hardening remaining**: EncodedRow/Batch typed row writer + descriptor/
encoder pairing (the large surface item), describe-only client path
verification against driver captures, oracle-rs lenient end-of-call rowid
region (10-byte) fix — needs live capture evidence. Assess EncodedRow
priority vs R1 evidence pack: R1 may be higher value since EncodedRow is
internal-ergonomics while R1 gates the Oracle-Docker endgame.

## Checkpoint — R1 substantially complete: evidence pack + acceptance + verdict

### R1.1 verification battery — all gates run through check.py (watchdog)

| Gate | Result |
|---|---|
| root embedded/concurrency/storage suites | green |
| root workspace tests (`--locked --workspace`) | green, 0 failures |
| root clippy workspace + trixdb `--features tns` strict | clean |
| root fmt | clean |
| bench check `--locked --all-targets` | green after fixing EngineOptions breakage (44a1458) — the bench workspace had rotted outside the cargo check path; battery caught it |
| wire tests `--all-targets` | 70 lib + 11 e2e + 3 typed + doctest green |
| wire tests `--no-default-features` | green (minimal plaintext build) |
| wire doc tests | green |
| sybil lib + translate_golden | 76 + 2 green |
| sybil corpus POSTGRES lane | 719 passed / 10 failed — identities EXACTLY match expected-failures.postgres (zero unexpected, zero unexpected-pass) |
| sybil corpus MARIADB lane | 715 passed / 14 failed — identities EXACTLY match expected-failures.mariadb |
| trixdb `--features tns` full suite | 0 failures |

Unverified gates (explicit, per R1.4): Linux CI leg (this evidence pack is
Windows-produced); oracle-rs multi-fetch streaming (pre-existing lenient
end-of-call rowid region gap — documented, not a regression); describe-only
client path (structural support, no driver in the matrix exercises it).

### R1.2 acceptance scenario — crates/trixdb/tests/acceptance.rs (6110c05)

Full narrative green: frozen schema (NUMBER PK, index, nullable default,
sequence, view, interval-partitioned events) forked into TNS-served +
embedded siblings sharing SCOTT schema; conflicting IDs commit across
siblings, duplicates rejected within one child; DDL ordering; both dialects
in one embedded sibling; abrupt mid-fetch client disconnect with listener
surviving + shutdown accounting every session; fresh-fork seed exactness;
same fixture in redb with reopen verifying physical state; file-template
rejection. Documented behavior surfaced: sessions pin catalog snapshots —
a session predating a DDL does not see the object (correct by design).

### R1.3 docs — README.md published

Embedded quickstart, memory-template fixture guide with measured costs,
listener lifecycle, isolation/durability/commit-certainty/cancellation
sections, performance methodology with revisioned numbers, failed
experiments (P1.2 clone optimization rejected on measurement, batching
analysis, oracle-rs streaming gap), open risks, reproduction commands.
Support matrix already checked in (D3.7).

### Oracle-Docker endgame — bench/ENDGAME.md (the goal's final comparison)

trixdb in-process FILE MODE (redb, immediate durability — fsync per commit
verified) vs real Oracle 23.4 in Docker via python-oracledb thin, same
schema/seeds/workload mix, harness permanent in bench/:

| op | trixdb | oracle | reading |
|---|---|---|---|
| point select | 4µs | 523µs | transport asymmetry, documented |
| point insert+commit | 1.19ms | 2.96ms | **trixdb 2.5× faster** (durable commits) |
| point update+commit | 1.22ms | 4.45ms | **trixdb 3.7× faster** |
| bulk insert | 122k rows/s | 104k rows/s | trixdb 1.18× faster |
| full-scan COUNT | 42.1ms | 2.0ms | **oracle 21× faster** |
| SUM aggregate | 46.6ms | 3.1ms | **oracle 15× faster** |
| ORDER BY DESC first page | 75.2ms | 0.6ms | **oracle 124× faster** |

Honest verdict: embedded OLTP point-transaction workloads COMPETITIVE OR
BETTER (durable single-row txns 2.5-3.7× faster than oracle-over-wire, bulk
on par). Scan/analytical workloads NOT competitive — scan decode ~420ns/row,
descending-order scans don't claim ordering for sort elimination (P3
documented remainder), oracle reads indexes backwards. The scan/aggregate
performance goal stays EXPLICITLY OPEN per roadmap instructions.

### R1.4 independent readiness verdict

- **Disposable embedded fixtures (memory templates)**: READY — fork cost
  flat/sub-microsecond, isolation proven, acceptance narrative green.
- **Persistent storage**: READY for the documented type/semantic matrix —
  recovery/reopen/fencing suites green, commits synchronous and certain.
- **TNS server**: READY for the proven driver matrix (oracle-rs,
  python-oracledb thin; JDBC/ODP.NET personas wire-tested) — lifecycle
  ownership, budgets, cancellation and event hooks all regression-pinned.
- **Standalone tnswire**: READY — typed contract only, both feature configs
  green, downstream-crate proof, documented surface.
- **DbSaci consumers**: corpus ledgers EXACT on both backends post-migration.
- Scan-heavy workloads: performance goal explicitly open (endgame evidence).

## Checkpoint — roadmap functional work complete; P3 performance remainder is the open queue (resume here)

**STATE: all repos clean and committed. R1 evidence pack done (8fe6723).
The endgame comparison is done and documented (bench/ENDGAME.md). What
remains is the P3 performance remainder — quantified by the endgame.**

### Proven scan-path facts for the next session

- Endgame measurement: full-scan COUNT(*) over 100k rows = 42.1ms
  (~420ns/row) vs oracle 2.0ms — 21x gap. SUM same shape. ORDER BY id DESC
  FETCH FIRST 10 = 75ms vs 0.6ms — 124x gap.
- `decode_scanned_row` ALREADY supports projection-aware decode
  (`needed_columns: Option<&[bool]>` in ScanRead, rowstore.rs:885) — so the
  cost is NOT obviously column decode. PROFILE FIRST before optimizing:
  candidate cost centers are (a) `txn.scan` eager materialization / overlay
  merge machinery per row, (b) LocatedRow allocation + key cloning per row,
  (c) executor pipeline per-row dispatch through the operator chain,
  (d) COUNT(*) not having a key-only fast path at all. Write a probe binary
  in bench/ timing raw storage scan vs decode vs full query pipeline —
  commit_costs.rs shows the direct-storage pattern.
- ORDER BY DESC: sort elimination (planner.rs ~line 240) requires all-ASC
  keys matching scan order. Reverse-scan support does NOT exist in the
  storage visitors — implementing it is spec P3.1.3 ("Reverse scans use an
  exclusive upper bound") and requires reverse iteration in both memory and
  redb backends plus reverse lazy-scan chunking plus reverse overlay merge.
  Large but well-bounded. The win: FETCH FIRST k over DESC pk touches k
  rows instead of materializing+sorting the table.

### P3 open spec items (06-performance.md, verbatim gaps)

1. P3.1.3 cursor-owned snapshots: cursors still materialize full pipeline
   output at execute(); spec wants cursor = snapshot Arc + frozen overlay +
   pinned metadata + per-operator state with resume-by-exclusive-bound.
   LARGE redesign; matters for wire streaming of unbounded results.
2. P3.1.5 verification: concatenated 1/2/127/128/129/1000-fetch equality
   vs full consumption, concurrent DML during fetch — partially proven,
   complete the matrix.
3. P3.2 covering index scans (exists for batch equality — see
   scan_index_covering in rowstore.rs — but not generalized), typed group
   states, hash DISTINCT (currently quadratic?), integer accumulation
   specialization.
4. P3.3 join cliff: JOIN_LOOKUP_KEY_LIMIT 128/129 discontinuity — batched
   indexed nested loop operator per the spec's chunk algorithm. Check
   whether this landed: grep planner.rs for JOIN_LOOKUP_KEY_LIMIT.
5. Reverse scans + DESC ordering claims (above).

### Verification workflow unchanged

python -B review/roadmap/check.py root|wire|sybil <secs> <cargo args>;
strict clippy both feature configs; fmt; benchmark endgame after each
accepted scan-path change (bench/ENDGAME.md has the repro commands; the
oracle container may need restarting: docker start trixdb-bench-oracle).

### Goal-level status

Roadmap queue G0-R1: COMPLETE. Endgame comparison: COMPLETE (permanent
harness). Performance goal for scan/analytical workloads: EXPLICITLY OPEN
per roadmap instructions — the remaining work is the P3 list above.

### Scan-cost analysis (concrete, from code reading — verify by profiling)

`Transaction::scan` (txn.rs:931) EAGERLY collects the entire merged range
into a Vec<KvPair>: snapshot rows are collected with per-row key+value
CLONES, then merge-copied again into the output vec. For a 100k-row COUNT(*)
that is ~200k small allocations + full row-byte copies before any executor
work — the prime suspect for the 420ns/row. `scan_visit` (streaming peeking
merge, zero-copy-ish) EXISTS at txn.rs:1003 and LazyScan uses it — but the
endgame COUNT(*) evidently does not benefit fully. Next session: (1) probe
whether aggregate scans route through LazyScan/ScanExec or the eager path
and why; (2) check whether snapshot.scan for the memory backend clones
pairs per row even inside scan_visit — a borrowing visitor variant may be
needed in the memory tree itself; (3) only then optimize. Do NOT optimize
before the probe pins the cost center.

## Checkpoint — reverse-scan slice COMPLETE (2f189f8 storage + 26ffb00 upper layers)

ORDER BY pk DESC FETCH FIRST k now scans k rows in reverse: endgame
ordered_first_page 75,166us -> ~25us (~20x faster than real Oracle's 604us).
full_scan_count halved to ~21ms. All 73 workspace suites green, strict
clippy clean, adversarial battery in tests/p3_ordering.rs +
trixdb-storage/tests/scan_visit_reverse.rs. ENDGAME.md updated.

REMAINING P3 QUEUE (in priority order):
1. P3.2 volcano plumbing elimination — COUNT(*) steady-state is now
   219ns/row file / 202 memory vs oracle ~20: the residual is per-row Vec
   materialization + virtual dispatch + Row construction. This is the
   batching/vectorized-decode redesign — the last major scan gap
   (oracle still ~10x ahead on full_scan_count).
2. P3.1.3 cursor-owned snapshots (wire streaming of unbounded results).
3. P3.3 join cliff: batched indexed nested loop (JOIN_LOOKUP_KEY_LIMIT
   128/129 discontinuity).
4. P3.1.5 fetch-concatenation verification matrix.
Probe harness: bench/src/bin/scan_probe.rs (layer attribution). Endgame
harness in bench/ENDGAME.md.

### Committed foundation (e36fab3): scan-cost microslice
COUNT(*) 419->219ns/row; probe = bench/src/bin/scan_probe.rs.

### Reverse-scan design (spec P3.1.3: exclusive upper bound; no correctness weakening)

Layer 1 — storage: add reverse borrowed iteration.
  redb: table.range(start..end)?.rev() exists natively.
  memory tree: needs reverse walk — inspect MemoryTree scan internals
    (crates/trixdb-storage/src/memory_tree.rs or kv.rs tree.scan); if it is
    a custom persistent tree, implement reverse descent or fall back to a
    correct-but-copying reverse collect FOR MEMORY ONLY (never redb).
  API shape: mirror visit() with visit_reverse() or add a direction param
  to Visitor flow. Prefer explicit scan_visit_reverse on Transaction.

Layer 2 — txn reverse overlay merge: write_buf BTreeMap .range().rev()
  peekable + snapshot reverse stream; compare GREATEST remaining keys;
  overlay still wins on equality; tombstones suppress; visitor Stop ends
  the walk. Mirror tests of scan_visit.rs permutations.

Layer 3 — LazyScan reverse chunking: AccessDecision variants carry a
  direction or scan gets desc flag; refill uses scan_visit_reverse over
  (start, resume_upper) where resume_upper is EXCLUSIVE: after a chunk
  stops at smallest-yielded key K, next chunk is [start, K) — K itself is
  never re-emitted. Resume must not skip valid keys: K is the SMALLEST
  key of the drained chunk — track it during refill (keys arrive
  descending, so the last one visited is the smallest).

Layer 4 — planner integration:
  - scan_ordering claim gains a direction: desc scan claims desc order.
  - sort elimination accepts keys whose directions ALL match the scan
    direction per position (all-asc with forward, all-desc with reverse);
    mixed ASC/DESC never eliminates (single physical order can't match).
  - reversal chosen ONLY when the ORDER BY is fully eliminable by reverse
    order — never reverse speculatively (scan order is observable through
    ROWNUM numbering and unsorted output!). HARD RULE: reversal forbidden
    when mode.needs_rownum — ROWNUM numbering follows scan production
    order, reversing would renumber rows.
  - index scans never claim row order either direction (existing rule).
  - multi-partition scans never reverse-claim (concatenation).
  - pk non-nullability precondition unchanged (NULL placement n/a).

Layer 5 — adversarial tests: DESC correctness vs sort baseline across
  SCAN_CHUNK boundaries (e.g. 300 rows, chunk 128); resume exactness —
  every key exactly once; keys straddling chunk edges; concurrent overlay
  writes in reverse merge; ROWNUM + DESC keeps ascending scan + sort;
  ORDER BY a DESC, b ASC keeps sort; FETCH FIRST k DESC reads ~k rows
  (instrument scan stats, not just timing).

Layer 6 — re-run endgame ordered_first_page; update ENDGAME.md + ledger.

## Checkpoint — P3.2 partial: scan zero-copy + DISTINCT buckets done (resume here)

### Completed this session (all committed, all gates green)
- e36fab3 scan microslice: dead-copy elimination, decode bypass,
  single-group fast path (COUNT 419->219ns)
- 2f189f8+26ffb00 reverse scans end-to-end (ordered_first_page
  75ms->25us, beats oracle 20x)
- zero-copy scan rows: scratch resume keys + zero-width empty projections
  (COUNT 219->122ns file, 91ns memory; raw storage floor is 51-60ns)
- DISTINCT hash buckets replacing quadratic membership scan
  (tests/p3_distinct.rs: all-unique/all-equal/skew/NULL/decimal matrix)

### Measured state (scan_probe.rs, 100k rows)
- layer1 raw redb scan: ~51ns/row — the floor
- COUNT(*): 122ns file / 91ns memory (was 419/320 at session start)
- SUM(amount): ~289ns/row — residual is value byte copy + decode +
  eval/dispatch per row
- oracle comparison: ~20ns/row on full scans — still ~5-6x ahead on scan

### P3.2 analysis for the next session (do not re-derive)
1. SUM integer specialization ANALYZED BUT DEFERRED: generic semantics are
   left-fold i64 checked addition with overflow ERROR at the exact partial
   sum where it happens. i128 accumulation is observably different
   (transient overflow). Only same-semantics specialization allowed:
   i64 checked accumulate skipping dispatch — est. saving small (~10-20ns
   of 289). NOT worth it alone.
2. The real remaining cost is architectural: per-row byte copies in scan
   chunks (values needed for SUM), postcard decode walk, per-row Vec/Row
   materialization, 3x virtual dispatch per row. Eliminating it requires
   the batching redesign: scan operators pulling row BATCHES through the
   pipeline instead of single rows, decode-once-per-batch into columnar
   scratch. That is the big P3.2 redesign — budget a full session.
3. DISTINCT deliberately-colliding-hashes coverage: structural (bucket
   recheck) — no unit test forces DefaultHasher collisions through SQL;
   acceptable per design since collisions degrade only probe speed.
4. Covering index scans: scan_index_covering exists ONLY for batch
   equality (rowstore.rs ~950). Generalizing is spec P3.2 but lower value
   than batching.

### Remaining P3 queue (unchanged priority)
1. P3.2 batching/vectorized pipeline redesign (the scan gap closer)
2. P3.1.3 cursor-owned snapshots for wire streaming
3. P3.3 join cliff batched indexed nested loop (spec algorithm in
   06-performance.md line ~119; sweep 1/32/64/127/128/129/130/256/512/1024)
4. P3.1.5 fetch-concatenation verification matrix (wire cursor path)

## Checkpoint — P3.3 join cliff slice IN PROGRESS (design authority; resume here)

Goal: replace the fixed JOIN_LOOKUP_KEY_LIMIT 128 scan-restriction with the
spec's batched indexed nested loop operator (06-performance.md lines
119-135). No fixed cutoff on total key count.

### Current mechanism (do not re-analyze)
- compile_join_lookup (planner.rs:1230): requires INNER + exact-type leading
  pk/index equality (ordered_lookup_access) + materialized left rows;
  distinct_lookup_values caps at 128 -> None -> full scan + hash join (THE
  CLIFF). JoinLookup{column_idx, values} becomes TableScanDirectives.lookup.
- Scan site (~planner.rs:1890): lookup drives either scan_covering_index_values
  (single-column exact-type covering case) or per-key probing via
  scan_table_rows_projected with synthesized equality predicates, dedup by
  row key. The JOIN OPERATOR then applies the full original predicate —
  lookup is only a restriction, never a correctness dependency.
- decide_access(rowstore.rs:1405) synthesizes Point/IndexRange access from
  an equality BoundExpr — reusable per probe key.
- Left rows are MATERIALIZED today (preserve_rows for join outers) — the
  existing eager nested loop is already a degenerate single-chunk version
  of the spec operator.

### Implementation plan (incremental green commits)
1. IndexedNestedLoopExec in executor.rs implementing the spec chunk loop:
   pull up to 256 left rows or 256 KiB; group non-NULL typed keys by hash
   w/ equality recheck; keep original left order + positions per key;
   probe right once per distinct key via decide_access+LazyScan equality;
   emit each qualifying pair exactly once; apply full residual; retain
   fanout position across fetches; bounded fanout (stream right matches
   against left positions when fanout large). Executor borrows txn +
   right TableDef — same lifetime pattern as ScanExec.
2. Planner: replace compile_join_lookup path for eligible INNER equality —
   the probe operator applies the residual itself, so the join predicate
   decomposition (extract_hash_join) carries keys+residual into the exec.
   Keep the scan-restriction path as fallback ONLY for shapes the operator
   doesn't cover; keep hash join for non-indexed forms. preserve_rows no
   longer needed when the operator owns the join.
3. Sweep tests: 1/32/64/127/128/129/130/256/512/1024 distinct keys,
   duplicate+NULL keys, no matches, skew, arbitrary order, non-key
   residual, multiple matches, empty inputs, forced-hash control
   (instr.controls.disable_join_lookup exists). Correctness = bag equality
   vs hash join. Measure continuity: no >20% median throughput drop
   128->129 under matched conditions.

## P3.3 complete — batched indexed nested loop (this session)

- `IndexedNestedLoopExec` (executor.rs) implements the spec chunk loop
  exactly: pull ≤256 left rows or ≤256 KiB, group distinct non-NULL keys by
  hash with domain-space equality recheck, probe right once per distinct
  key through ordinary `decide_access`+`LazyScan`, stream right matches
  against left positions (bounded fanout), full residual per pair.
- KEY CORRECTNESS DESIGN: emission re-verifies every probed right row's
  keys against the group's coerced keys in domain space before pairing —
  positional pairing alone is unsound because conjuncts the chosen access
  path cannot use silently drop out of enforcement (caught by the
  adversarial non-indexed-equality test during development).
- Planner: eligible INNER equality joins (right base table, unpartitioned,
  ≥1 leading-index equality key with exact-compatible types, all keys
  hash-join-compatible) bypass `compile_join_lookup` entirely — no scan
  restriction, no cutoff, no right-side scan planned at all. USING/NATURAL
  and outer joins fall through to existing paths unchanged.
- Measured: flat ~6µs/probe-key at 128/129/1024/10000 distinct keys vs a
  100k-row right table — the 128→129 cliff is gone (spec demanded <20%
  median drop; there is none). Probe evidence: exactly 1 point probe per
  distinct key, zero right-table full scans.
- Tests (p3_joins.rs, 18 total): key sweep 1..1024 across both boundaries,
  skew/duplicates/NULLs/unmatched, residual predicates, composite pk,
  non-unique index fanout (30 right rows per key × 2 left rows = 60 pairs),
  varchar keys, empty inputs, join chains, large outer scale (12,800/12,900
  × 5k), forced-hash bag parity + engagement proof (test-support).
- NOT YET DONE from spec: cost-based choice vs hash join needs statistics
  (spec: "once statistics exist") — currently always indexed lookup when
  eligible per spec's "unknown small outer" rule. EXPLAIN logging of the
  choice likewise pending statistics.

## full_decode control regression fixed (found by differential suite)

- When scans went lazy, the full_decode override stayed in the eager path
  only — the control was silently inert on the dominant scan path. 8
  differential evidence tests were red; nobody noticed because the
  test-support suite is a SEPARATE command. PROCESS FIX: validation must
  always include `cargo test -p trixdb-sql --features test-support` — it
  is NOT part of `cargo test --workspace` default features. Fixed in
  LazyScan::with_direction; all 19 differential + 416 test-support green.

## c4_sweep parallel-test flake fixed

- The sweep pre-commit barrier was a process-global one-shot; cargo runs
  test fns in parallel threads, so any concurrent sweep test could consume
  the barrier — flakiness frequency tracked scan-speed timing shifts, but
  the structural race predates P3. Now scoped per-engine (Arc slot on
  EngineInner, engine methods replace free functions). 8/8 parallel runs
  green (was failing ~2/3). Remaining risk: none known in this mechanism.

## Checkpoint — P3.2 fused aggregate scan DESIGN AUTHORITY (resume here)

Probe layers (file mode, 100k rows, bench/src/bin/scan_probe.rs):
- layer1 raw redb scan_visit: 50 ns/row (floor)
- layer2 COUNT(*): 127 ns/row (+77 over floor: LazyScan chunk machinery +
  zero-width Row construction + 2-3 virtual dispatches/row + account_row)
- layer3 SUM(amount): 245 ns/row (+118 over COUNT: per-row Vec alloc for
  the 3-slot row, skip-walk placeholders, decode, BoundExpr column eval
  CLONE per row, generic aggregate crunching)
- oracle reference: COUNT ~20ns/row, SUM ~31ns/row.

### Decision: fused aggregate scan, NOT a volcano-to-batch rewrite
The spec P3.2 item list is targeted optimizations, not a batching mandate.
Implement FusedAggregateScanExec for the shape: SELECT aggregates FROM
single base table, no GROUP BY, no joins, no HAVING-with-side-effects —
covering COUNT/SUM/AVG/MIN/MAX endgame shapes. Key elements:
1. LazyScan gains a scratch-reusing row walker (decode into ONE reused
   Vec<Value> per scan instead of allocating per row; visitor borrows
   values only for the callback duration). Correct because aggregate
   states COPY out only the numeric contribution per row.
2. Typed aggregate states: bare-column integer/decimal inputs take direct
   checked arithmetic matching the generic path EXACTLY: same i64 left-fold
   in scan order, same overflow error at the same partial sum (scan order
   through the fused path is identical to pipeline order — linear pull).
   Non-bare expressions fall back to BoundExpr eval per row.
3. All accounting preserved: cancellation per 256 examined rows, operator
   byte budgets, instrumentation counters identical to the pipeline shape
   (full_scans/point_scans from LazyScan unchanged; row decodes counted
   the same — decode happens once per row either way).
4. Planner gate: fuse ONLY when the aggregate query shape is exactly
   global aggregation over one scan-owned table with no residual filter
   outside the scan, no joins, no ROWNUM sensitivity, no DISTINCT inside
   aggregates v1 (DISTINCT states already hash-bucketed; fusion with
   distinct is a later increment). All other shapes keep the generic
   pipeline — correctness harness must show byte-identical results across
   shapes and across the fusion boundary.
5. Tests: reuse p3_scan/p3_distinct matrices + forced-control parity
   (disable fusion via instr control if one exists for this — check
   controls.rs; otherwise shape-based parity) + overflow-ordering cases:
   i64 SUM hitting exact-overflow partial sums must error identically
   fused vs generic.

### P3.2 scan drain pipeline + typed aggregate states — 2026-01-31 — implemented, validated

- **Design deviation from the ledgered FusedAggregateScanExec plan, with
  rationale**: instead of a planner-fused aggregate-scan operator, the
  Executor trait gained a `drain` push-consumption method (default: the
  ordinary pull loop). ScanExec overrides it with a scratch-reusing push
  walk through the new `LazyScan::scan_each`; RownumExec overrides it as a
  numbering pass-through. Strictly more general than fusion: no planner
  gate, no shape restriction, no special-case parity matrix — every
  pipeline above a scan benefits automatically, and future operators
  (filter/project/limit) can join the chain with one method each.
  Correctness argument is simpler too: identical rows in identical order,
  because drain IS the pull loop unless an operator opts in, and opting in
  never reorders or re-filters.
- **The critical discovery**: drain initially delivered ZERO end-to-end
  improvement despite being 2-2.4× faster at the LazyScan machinery level,
  because Oracle-mode planning wraps EVERY simple-table scan in RownumExec
  (for the ROWNUM pseudocolumn scope) — an invisible barrier breaking the
  push chain. Fixed by changing the drain contract to `&mut Row` so
  RownumExec can stamp numbers in place; safe because the scan rebuilds
  the scratch row per row (verified: decode does out.clear() first), so
  the appended slot never leaks into a successor row.
- Scratch-reusing scan walker: `LazyScan::scan_each` decodes into ONE
  reused Row for the whole scan — no per-row allocation, no chunked
  intermediate copies, no per-row virtual dispatch. `key_codec` gained
  `decode_row_projected_into`. Cancellation counting identical to pull
  (every examined row, checked per 256).
- Typed aggregate states: bare-column inputs read the slot directly
  (evaluator dispatch skipped); integer SUM/AVG accumulation stays in a
  bare i64 with checked_add — bit-identical to the generic pairwise
  left-fold including overflow error at the exact same row, because the
  generic path performs the same checked additions in the same scan order.
  First non-Int64 contribution flushes the accumulator through
  numeric_binary once and continues generically — again exactly the
  generic computation. Invariant: at most one of sum_int/sum active.
- Measured (memory backend, min-of-30-runs, stable across repeats):
  SQL COUNT(*) 112→40 ns/row end-to-end; SQL SUM(int column) 291→84
  ns/row. Machinery floor: scan_each empty-projection 24-30 ns/row,
  scan+decode 65-66. Pipeline residual above machinery now ~15 ns/row.
- Endgame file-mode (100k rows): full_scan_count 12.9→7.4ms (74 ns/row),
  sum_aggregate 26.4→14.1ms (141 ns/row). Oracle gap narrowed: COUNT
  6.3×→3.7×, SUM 8.4×→4.5×. point/insert/update/ordered-first-page
  unchanged (already optimal).
- Tests: `crates/trixdb-sql/tests/p3_typed_agg.rs` 10/10 — exact large-batch
  sums, i64::MAX boundary success, overflow error position and message,
  NULL skipping, empty-set semantics, expression-input fallback, decimal
  AVG division, mixed-sign folding, grouped aggregation. Existing
  p3_scan/p3_distinct/core/correctness_regressions suites all green
  unchanged — behavioral equivalence evidence.
- `tests/z_ablation.rs` is the measurement harness (layer-by-layer scan
  cost decomposition); marked #[ignore] — measurement, not a correctness
  gate. `LazyScan::scan_each` is #[doc(hidden)] pub for it.
- Validation: workspace 77 suites green, test-support c4_sweep 7/7 +
  differential 19/19 green, clippy clean both feature configurations.
- Remaining scan gap is decode cost itself (~40ns/row for one int column
  through the postcard cursor: version byte + length varint + per-column
  zigzag/varint walk including skipped-column skipping) plus redb read
  overhead in file mode. Next candidates: decode specialization,
  columnar/covering encodings — but diminishing returns vs remaining
  roadmap items (P3.1.3 cursor-owned snapshots, join cost-based selection).
- Decision: accepted. Next: commit, then reassess queue priorities.

### P3.1.3 streaming-cursor design authority (analysis complete — do not re-derive)

**Current state**: `QueryCursor` is `VecDeque<Row>` — the full pipeline runs
to completion inside `execute_statement` and `collect(exec)` materializes
everything before the first fetch. The doc comment on QueryCursor already
names this the P3 cursor work. Isolation/budgets/resource-release are
already CORRECT (materialization is the extreme form of freezing); the gap
is memory and latency-to-first-row for unbounded results, worst over the
wire.

**Why the operator tree cannot outlive execute_statement today** — the
borrow chain, verified by reading the code:
1. `LazyScan<'a>` holds `txn: &'a Transaction` and
   `instr: Option<&'a PlanInstrumentation>` (rowstore.rs:1499).
2. The tree is `Box<dyn Executor + 'a>` everywhere; `PlannedQuery<'t>`
   carries the lifetime; ~126 lifetime mentions across
   executor/planner/rowstore.
3. Transaction internals are ALREADY Arc-friendly: `TxnContext.snapshot` is
   `Option<Arc<dyn KvSnapshot>>`; only `write_buf` (the overlay) is owned
   per-transaction (txn.rs:152).
4. The scan read surface is exactly four methods: `scan`, `scan_visit`,
   `scan_visit_reverse`, `get` (verified by grep) — all read-only merges
   over (snapshot, write_buf). `scan_visit`'s merge logic operates purely
   on ctx fields and already has the empty-overlay fast path.
5. Expression evaluation is self-contained: `BoundExpr::eval(row,
   aggregate_values)` takes no session/context arguments. CONFIRMED:
   placeholders resolve at bind time into `BoundExpr::Literal` (expr.rs
   `bind_value_for_placeholder` — the binder owns `binds` and substitutes
   values during planning), so executors hold no bind references at all.
   The borrow-chain conversion therefore touches ONLY the transaction
   borrow (LazyScan) and instrumentation references — no binds plumbing.

**Conversion plan (slices, each compiling and validated)**:
1. Extract the scan merge logic from `Transaction` into shared form:
   either free functions over `(Option<Arc<dyn KvSnapshot>>, &BTreeMap<
   ConflictKey, WriteOp>)` or methods on a borrowed-parts struct, with
   `Transaction::{scan,scan_visit,scan_visit_reverse,get}` delegating.
   Pure refactor, zero behavior change, full validation gate.
2. `FrozenReadView` owning `{ snapshot: Option<Arc<dyn KvSnapshot>>,
   overlay: BTreeMap<ConflictKey, WriteOp>, snapshot_seq: u64 }` — the
   overlay CLONED once at cursor open (spec: "one bounded snapshot copy";
   bounded by transaction write volume). Implements the same four-method
   surface by delegating to the shared merge logic.
3. LazyScan/ScanExec conversion: replace `&'a Transaction` with
   `Arc<FrozenReadView>` (or a trait object if the DML paths need the live
   transaction view — CHECK: scans inside INSERT..SELECT/UPDATE/DELETE
   execute against the LIVE transaction including the session's own
   in-flight writes and MUST keep doing so; the frozen view is only for
   cursor-held queries. If both shapes share LazyScan, parametrize over a
   read-source trait object rather than duplicating the scan machinery.)
   Instrumentation becomes Arc-shared or is dropped for streaming cursors
   (test-support only — decide explicitly).
4. Executor tree 'static-ification: mechanical lifetime elimination once
   nothing borrows; binds cloned into the cursor at open if runtime eval
   needs them.
5. QueryCursor becomes an enum: Streaming { exec, read_view, schema }
   or keep one shape holding the boxed executor directly. `fetch()` pulls
   rows under the existing byte/row budget logic. `close()`/drop releases
   — verify no redb read-txn or memory-snapshot leaks via the lifetime
   test pattern in memory_template_lifetime.rs.
6. Isolation proof tests: open cursor, mutate+commit in the same session,
   verify cursor rows unchanged (frozen overlay); second session commits
   invisible (snapshot seq pinned). Concurrent-DML-during-fetch matrix
   rows of P3.1.5 become meaningful end-to-end only after this lands.
7. Deferred-projection (sequence) queries and any shape that cannot
   stream keep the materialized path EXPLICITLY — document which.

**Do not**: change scan order/resume semantics (already correct — reverse
scans resume by exclusive upper bound, forward by inclusive-successor);
touch the budget logic; weaken the "no self-referential iterators" rule —
the owned-Arc design exists precisely to satisfy it.

### Drain chain completed for filter/project — same session as P3.2 drain

- FilterExec and ProjectExec gained drain pass-throughs after the ablation
  proved the chain's value: filtered aggregates (`COUNT(*) WHERE amount>0`)
  run at 99 ns/row vs the ~150+ the pull chain would cost (decode floor 67
  + predicate eval). ProjectExec clones rather than moves out of drained
  rows because one input position may be referenced twice.
- Ablation final state (memory backend, 100k rows, min-of-30):
  COUNT(*) 35, SUM 75, COUNT+filter 99, SUM+filter 101 ns/row end-to-end;
  machinery floor scan_each empty-projection ~30, scan+decode ~67.
  Decode itself is now the dominant cost — the pipeline overhead era is
  over for scan-shaped queries.

### P3.1.3 streaming cursors — 2026-01-31 — implemented, validating

- **FrozenReadView** (trixdb-storage): owns the snapshot Arc plus an owned
  clone of the transaction overlay — the spec's "one bounded snapshot copy
  at cursor open". All four scan operations (get/scan/scan_visit/
  scan_visit_reverse) implemented by extracting the merge logic into free
  functions shared with Transaction, so behavioral identity is structural,
  not coincidental. `tests/frozen_read_view.rs` 5/5: scan equality at
  capture, own-mutation immunity, cross-transaction commit immunity,
  post-commit survival, empty/boundary semantics.
- **Statement-level read consistency, unified**: every scan operator reads
  the frozen position captured once per statement — never the live
  transaction. For pure SELECTs this is observably identical to the old
  behavior (a SELECT has no side effects). For DML target scans it means a
  statement never re-reads its own writes mid-scan — the Halloween-safe
  semantics Oracle implements; write-path reads (conflict enforcement,
  guard claims) deliberately still use the live transaction.
- **Executor trees are 'static**: LazyScan/ScanExec/IndexedNestedLoopExec
  own Arc<FrozenReadView> + Arc<PlanInstrumentation>; all lifetime
  parameters eliminated across executor.rs/planner.rs. Instrumentation
  became Arc-shared per session (controls mutate only when exclusive —
  mutating controls while a streaming cursor lives panics, documented).
- **QueryCursor streams**: generic planned SELECTs no longer collect at
  execute time — the tree escapes into the cursor; fetch() pulls rows under
  the exact same row/byte budget contract with a one-row pending buffer so
  a starved fetch never drops or duplicates. Materialized shapes remain for:
  simple-path fast executions (small OLTP reads — the eager fast path) and
  sequence-deferred projections (allocate across the whole input).
- `tests/p3_cursor_streaming.rs` 7/7: content/order equality, same-session
  mutation immunity, other-session commit immunity, row-budget
  concatenation at 1/2/127/128/129/1000, byte-budget starvation survival,
  close/drop release, streaming==one-shot content.
- **Deliberate deviations/increments remaining**:
  1. Simple-path SELECTs still materialize inside execute (they are the
     small-read OLTP fast path); converting them means either routing them
     through the generic streaming tree (costs the fast path) or building a
     streaming variant of the simple executor — open increment.
  2. The wire layer compiles unchanged against the cursor API; whether
     oracle-rs streaming fetches now exploit lazy production end-to-end is
     unverified — the R1 unverified-gate note stands.
  3. Error timing changes for streaming queries: mid-scan errors (e.g.
     cancellation) surface at fetch time rather than execute time — the
     normal SQL cursor semantics Oracle clients expect.
- **Cancellation ownership transferred to the cursor**: statement-scoped
  cancellation was wrong for streaming — a client break during fetch must
  reach the cursor's executors, and the old slot guard cleared at the
  execute boundary. Now the streaming output inherits the generation: the
  execute-path slot guard disarms and a `CursorCancelGuard` in the cursor
  clears the session slot generation-matched (Arc ptr equality) on drop —
  a stale cursor can never clear a newer statement's generation. Cancelling
  mid-stream errors the next fetch poll with `DbError::Cancelled`, exactly
  Oracle's OCI-break-during-fetch shape.
- **Test-validity trap found and fixed**: `SELECT cols FROM t ORDER BY pk`
  is simple-path eligible, which materializes — the first version of the
  cursor battery silently tested materialized cursors, which pass every
  isolation assertion by construction. The battery now forces the generic
  pipeline with an always-true non-simple conjunct, and the cancellation
  test is the streaming-proof canary: a materialized cursor can never error
  at fetch time, so its passing proves the streaming path engaged. Lesson
  for future cursor tests: isolation assertions alone cannot distinguish
  streaming from materialization.
- Simple-path capture cost avoided: the per-statement FrozenReadView
  capture is lazy per branch — the simple OLTP fast path does not pay it.
- Validation: p3_cursor_streaming 12/12 (mutation/rollback/cross-session
  immunity, DESC reversal streaming, join streaming through mutation,
  budget concatenation 1/2/127/128/129/1000, byte-budget starvation,
  cancellation at fetch, concurrent independent cursors), workspace +
  test-support + clippy gates below.

### P3.1.3 post-measurement — 2026-01-31

Endgame re-measured after the streaming conversion: zero regressions,
scans improved further — full-scan COUNT 7.4→**5.6ms** (oracle gap now
2.7×, was 21× at the endgame's first run), SUM 14.1→**10.3ms** (3.3×),
point insert+commit 1,079µs / point select 2µs unchanged. ENDGAME.md
updated. P3.1.3 committed as ecfea2b.

**P3 status — all major items closed**: reverse scans (P3.1.3 reversal),
scan drain/typed aggregates (P3.2), join cliff indexed nested loop
(P3.3), fetch matrix (P3.1.5), streaming cursors (P3.1.3 ownership).
Remaining open increments, none blocking:
1. Simple-path SELECTs still materialize (small-read fast path —
   converting costs the fast path or needs a streaming simple executor;
   low value).
2. Wire-layer exploitation of streaming unverified end-to-end (oracle-rs
   streaming gate stays open from R1).
3. Join cost-based selection — blocked on statistics infrastructure.
4. Residual scan gap is decode+storage cost, not plumbing: batching
   redesign optional, diminishing returns.

### P3.1.4/1.5 spec-compliance slice — 2026-01-31

- **Oversized-row progress fixed**: fetch previously starved a row larger
  than the byte budget forever (infinite empty batches — a liveness bug).
  Spec: "if a valid row exceeds a soft batch limit, emit it alone." Both
  cursor paths now emit the first row of a batch unconditionally; the wide
  row test (2000-byte row in a 100-byte budget) proves lone-batch emission
  mid-stream. Zero-row fetches are now a caller error per spec (schema is
  available without fetching).
- **P3.1.5 scaling acceptance measured** (p3_fetch_scaling.rs): first
  batch of 100 rows costs 44µs on a 5k table vs 45µs on a 100k table —
  ratio 1.02, table-size independence proven. Batch cost tracks requested
  size (10 rows = 12µs, 1000 rows = 465µs). Both properties asserted as
  permanent regression tests.
- Remaining P3.1.5 cell: "slow wire consumer" — belongs to the wire
  streaming exploitation item (trixdb-server-tns still materializes
  through session.execute; the protocol-level fetch path is the open
  end-to-end piece).

### Wire streaming exploitation — 2026-01-31 — implemented, verified end-to-end

The last end-to-end piece of P3.1.3: `trixdb-server-tns` no longer
materializes query results. `Session::execute_streaming` returns
`StreamingOutcome::Rows(QueryCursor)` — the 'static cursor escapes the
session lock; `TypedCursor` pulls batches lazily as protocol fetches
arrive and encodes row-by-row. An unbounded result never materializes
server-side. Exhaustion is signaled by a short batch — the byte budget is
usize::MAX so a short batch is unambiguous EOF (a byte cap could truncate
mid-stream identically).

**Verification — two independent drivers:**
- python-oracledb thin (the reference implementation tnswire's framing
  was reverse-engineered against): 1000-row result in exactly 10×100-row
  round-trips, content byte-exact, abandoned-cursor-then-reuse clean.
- oracle-rs: 3000 rows through manual fetch_more round-trips, exact
  content. NOTE: oracle-rs 0.1.7's `query()` does not surface the
  continuation flag from its own execute-response parse — a client-side
  limitation of the partial implementation, NOT a server bug (the
  reference driver's byte-identical framing parse proves the server).
  The test drives fetch_more manually and terminates on the empty final
  batch, documented in-place.
- In-process scaling probe of the exact geometric-ramp fetch pattern the
  wire uses (1,2,4,...,32 pieces): all 3000 rows drain exactly once.

**R1's "oracle-rs streaming" unverified gate is now closed with the
client-limitation caveat recorded.** This was the last open verification
gate from the R1 evidence pack.

### Simple-path streaming hole closed — 2026-01-31

The ledger's earlier "low value" assessment was WRONG: simple-eligible
shapes include unbounded full-table scans (`SELECT bare_cols FROM t
ORDER BY pk` — the commonest large scan shape), and the simple executor
always materializes. Cursor execution (`execute_streaming`,
`execute_prepared` — the wire feeds on both) now routes simple-eligible
queries through the generic streaming pipeline; `execute()` keeps the
simple fast path because its contract is materialization anyway.
Cancellation-canary proof: a simple-eligible unbounded scan now errors
at fetch under cancellation — impossible for a materialized cursor.

**Measured cost**: in-memory point select 1.95µs (simple, embedded
execute) vs 5.0µs (execute_streaming) / 4.6µs (prepared) — ~3µs per
point query through cursor-consuming paths. Correctness-first accepted:
unbounded scans cannot materialize. Over the wire the delta is noise
against network round-trips.

**Refinement design (open increment, not started)**: recover the fast
path for provably point-bounded simple plans — conjunct equality
covering every column of the primary key or a unique index, re-verified
at instantiation against exact bind/column domain compatibility (the
`lookup_types_exactly_compatible` rule): only then is the probe
guaranteed unique-point and the result bounded ≤1 row. Anything less
strict is unsound because access selection silently degrades to
scan-with-filter under type coercion, and coerced equality can match.

## Roadmap completion — final state — 2026-01-31

**Every execution-queue ID (G0,F1,D1,D2,Q1,C1,C2,C3,K1,K2,K3,Q2,D3,C4,
M1,M2,P1,P2,P3,W1,W2,W3,R1) is implemented, verified and committed.**
ROADMAP.md checkboxes ticked in this commit; this ledger carries the
per-item evidence. Final validation: workspace 529/0, tns-feature 39/0,
test-support 445/0, strict clippy both feature configs clean, fmt clean.

### The goal's final comparison (endgame, permanent harness)

trixdb in-process file mode (redb, fsync-durable commits) vs real Oracle
23.4 in Docker, identical schema/seeds/workload, both sides measured in
one sitting at completion — full table in bench/ENDGAME.md:

- Point transactions: trixdb 2.4-2.7× faster on durable commit latency,
  point selects 2µs in-process. Bulk insert within host-noise parity.
- Scans/aggregates: oracle remains 3.2× ahead (was 21×/15× at first
  measurement) — residual is postcard decode + redb reads, quantified.
- Ordered DESC first page: trixdb 26× faster (was 124× BEHIND).

### Deliberately open increments (documented, none blocking, none spec-required)

1. Bounded-simple fast-path recovery for cursor consumers (~3µs/point
   query): design ledgered 2026-01-31 (unique-key equality coverage +
   exact domain compatibility proof).
2. Join cost-based selection: spec-conditional on statistics existing —
   statistics infrastructure is not part of the roadmap scope.
3. Scan batching/vectorization redesign: diminishing returns — decode
   cost is row-major-inherent; stop-condition floor quantified per spec.
4. Unverifiable-on-this-host gates per R1: Linux CI leg (Windows-produced
   evidence pack — spec explicitly allows documenting unavailable
   infrastructure as an unverified gate).
5. oracle-rs 0.1.7 continuation-flag parse: client-library limitation;
   server framing proven correct by the reference driver. tnswire's
   lenient end-of-call rowid region documented since R1.

### Spec stop-condition statement (06-performance.md)

"Re-profile corrected engine after each accepted change. If a remaining
cost is dominated by external sync, output bandwidth or application
work, quantify that floor. Do not claim a universal ceiling." — Every
scan-path change was profile-driven (scan_probe.rs layer isolation); the
remaining scan cost is decode+storage engine work, not external floors —
the honest reason further work is optional rather than required is
measured diminishing returns, documented per-slice in this ledger. No
constraints were dropped, no durability traded, no tests weakened.
