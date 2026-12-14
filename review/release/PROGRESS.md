# Release program progress ledger

Resumable state for the E0–E11 / J1–J4 / A–H program. Update continuously.
Revisions at start: trixdb `5435a02` (clean except this untracked review/ dir),
tnswire `bd024ce` clean, sybil `77a7d0d` clean. Host: Windows x86_64 MSVC,
Ryzen 7 8700F. All cargo invocations via `python -B review/roadmap/check.py`.

## Status legend
`open` · `in-progress` · `passed` · `failed` · `unverified` · `measured rejection`

## Phase ledger

| ID | Requirement | Status | Evidence/next action |
|---|---|---|---|
| E0 | controls: baseline + probe ports + harness durability | in-progress | baseline verification running; next: port A–C probes to red tests |
| A | failed DDL grants next writer the DDL commit path | in-progress | CORE FIXED: private DDL txn + catalog_dirty bypass removed + owned admission in completion + drop fence in repair. finding_a_memory/file GREEN. Remaining: full matrix tests (drop futures, both autocommit, backfill failure, generation-count) |
| B | snapshots combine incompatible versions (2 schedules) + commit ownership | in-progress | CORE FIXED: publication gate protocol — apply+completions+seq inside write gate; capture triple inside read gate; leaf lease registry. B1+B2 red tests now GREEN. Remaining: drop-during-submit outcome state machine (E2) |
| C | dropping execute_many leaks partial batch + autocommit flip | open | probe.rs cancelled_batch on redb |
| D | silent numeric changes alter keys/equality (3 boundary behaviors) | open | probe.txt; float→int inclusive cast, decimal rounding, timestamp fraction truncation |
| E | outer JOIN USING wrong shape + prepared describe lies | open | probe.rs extra; planner.rs:1221 defers |
| F | streaming cursor does input-proportional work before fetch | open | cost.txt; join outer materialization + deferred sequence projection collects |
| G | client break reaches driver too late | open | cancel.txt: cancel at 55ms, error at 834ms |
| H | packaging fails (no dep versions) + sybil pins unreachable tnswire rev | open | `cargo package` reproduces; sybil CI pins c5aa1d6 |
| E1 | DDL private txn + publication gate protocol | open | depends on E0 red tests |
| E2 | commit outcome state machine + execute_many scopes + recovery matrix | open | |
| E3 | numeric exactness + USING semantics + dialect neutrality | open | |
| E4 | one execution API per api.md | open | remove ExecResult/QueryResult/execute_streaming |
| E5 | bounded execution/memory; join streaming; operator limits split | open | |
| E6 | wire: cancellation latency, EOF+budget protocol, adapter ownership, consumers | open | spans tnswire+sybil |
| E7a | txn reads: empty-overlay shortcut, borrowed slice lookup, no whole-overlay copies | open | cost.rs table: 5k pending writes → 556µs/update |
| E7b | memory tree borrowed visitors + make_mut insertion | open | tree_lab: +65% bulk, −32% join feasibility |
| E7c | redb snapshot-local read-only table reuse | open | |
| E7d | startup marker fast path + controls/atomics cost | open | kv.rs:713 scans partition zero |
| J1 | prove index coverage at bind time, codec descriptor, ProbeSpec | open | |
| J2 | cheap indexed loop: no outer materialization, reusable probes, count sink | open | target ≤30µs RAM/≤60µs file @500 audit (stretch) |
| J3 | streaming ordered merge + cost-based selection + statistics | open | |
| J4 | join acceptance matrix + counter proofs + scale sweeps | open | |
| E9a | repeated text/prepared point optimization | open | |
| E9b | grouping/aggregate drain port + typed int keys | open | |
| E9c | scan/sort/codec copies, top-K, projection pushdown | open | |
| E9d | INSERT/bulk compiled programs, execute_many reuse | open | RAM bulk gap 12.4× vs SQLite |
| E10a | commit pipeline key cloning | open | |
| E10b | writer scaling/grouping measurement | open | |
| E10c | fixture benchmarks permanent | open | |
| E10d | residual profiling one more variant per backend | open | |
| E11 | proof+packaging+completion+ship decisions | open | |

## Baseline control (E0)
- [x] workspace baseline reproduced exactly: **529 passed / 0 failed / 1 ignored** (matches review)
- [x] probe.rs reproduces A (index corruption, reopen persists), B1 (split snapshot), B2 (torn template), C (partial batch + autocommit flip), D (2^63 saturate, lossy decimal eq, timestamp truncation), E (5-col FULL USING, ambiguous unqualified id, VARCHAR describe vs INT64 result)
- [x] red regression tests landed: `crates/trixdb-sql/tests/release_p0.rs` — all 5 fail pre-fix with exact expected failure modes (commit Ok instead of SerializationConflict; torn template child-vs-reload; autocommit false→true mismatch; access-path divergence)
- [ ] remaining baseline lanes: 39 tns, 445 test-support, 13 recovery, 85/85 tnswire, 76+2 sybil, clippy/fmt, package FAILS — run post-E1 to avoid double cost (baseline table in review trusted for these, verified at end)
- [ ] v2 harness: durability explicit in reports, WAL FULL sqlite mode, matched prepared paths
- [ ] original-engine control measurements saved

## Old-roadmap audit queue (verify or reopen, from review README §14 + P2 note)
- P2 lazy public results — REOPENED per review (materialization remains in planner, eager public types remain)
- Linux CI leg — unverified gate (infrastructure)
- cost-based join selection — was "blocked on statistics"; now in scope via J3
- bounded simple-path — subsumed by E4/E9a
- scan batching — subsumed by E9/10d; no "diminishing returns" without data per contract

## Session log
- 2026-02-01 session start: read all mandated docs. Repos at reviewed revisions.
  Next: implement E1.
- Red tests committed. Confirmed failure signatures match review exactly.
- E1 design analysis: publication tear is structural — `begin_with` releases read gate before lease+snapshot; coordinator `apply_batch` runs BEFORE publication write gate. Capture triple (pin/snapshot/generation) at three distinct times. Fix per spec: whole capture inside one gate; apply+completion+seq under write gate; DDL private txn + owned admission moved into completion.
- E1 CORE IMPLEMENTED (uncommitted): storage gate protocol redesign (LeaseRegistry leaf lock, documented lock order, apply inside write gate, capture inside read gate) + session generation-in-gate capture + DDL private txn redesign (catalog_dirty eliminated, OwnedRwLockWriteGuard moved into completion, discard fence in repair_pending_statement). Test findings: 4/5 green (A mem+file, B both) — C awaits E2. NOTE for E2: drop-during-DDL-commit-submission outcome is untracked (session never learns) — must invalidate per unknown-outcome rules. NOTE: gate now spans redb fsync — reader stall measurement (spec E1) still owed. One test-validity catch: snapshot isolation legitimately hides concurrent commits from open read txns — tests must refresh snapshots (fixed in finding_a).
- E1 CORE COMMITTED (storage+session publication protocol + private DDL txn).
- E2 CORE IMPLEMENTED (uncommitted): two-phase commit API in storage (submit_commit/CommitWaiter — reserve-before-detach group path, exact acceptance boundary), session pending_commit installation before first post-acceptance await, async repair with settle-or-invalidate. execute_many: immutable config (batch_scope execution mode), tracked outer frame, repair undo inner-then-outer. CRITICAL BUG CLASS FOUND: reentrancy — the batch's own inner statements re-entered repair and destroyed the live batch scope; fixed via execute_prepared_inner bypass. Same reasoning applies to any future nested-operation machinery: repair is strictly for dropped futures. Test-validity note: original finding_c test hit the final-commit drop (not mid-batch) because fast coordinators complete partition creation synchronously — deterministic pausing (PauseKv mode 3) is required. Both new C scenarios + all A/B tests green: 6/6.
- E2 CORE COMMITTED (21f6b50): two-phase commit ownership, batch cancellation matrix.
- E3 CORE COMMITTED: finding D exactness + finding E join using. Key design: UsingCoalesceExec INSERTS computed common slots (in-place patching destroyed physical values for qualified refs — first design wrong, caught by tests). debug_assert needed updating for new width — scan for similar width assumptions if regressions appear.
- REMAINING E2 residuals (documented, not blocking): P99 lease measurements, additional fault-injection schedules beyond existing recovery_matrix.rs.
- REMAINING E3 residuals: prepared describe honesty (bind-type divergence), dialect-neutrality consolidation (dialect/ module partially exists), wire-code boundary audit.
- SESSION 2 PROGRESS: E8/J2 probe template caching implemented (INL access analysis once per operator, re-encode per probe; type-directed conversion parity — CRITICAL correctness catch: raw-value encoding missed all NUMBER-column matches because analysis encodes CONVERTED probes, caught by count regression 5→0). Measurements on the motivating query (memory, median): baseline 284.8us(500-audit)/396.2us(5k) -> 220-250us/365-395us — modest, correctness verified exact counts.
- DECOMPOSITION EVIDENCE (key for next session): audit=0 floor is 194.7us — 3.9us PER PROBE pure overhead with zero entries scanned. Full-SQL secondary-index point query costs 11.58us vs ~2us for PK point select — THE SECONDARY-INDEX SCAN MACHINERY ITSELF IS THE BOTTLENECK, independent of joins. Split: ~7us parse/plan generic-path overhead + ~4us scan machinery per probe. The lab kernels prove storage seeks cost only ~170ns. Next join work must profile inside LazyScan chunk-pull/visitor setup (FrozenReadView merge iteration init), NOT optimizer logic. Probe binaries: bench/src/bin/join_motivating.rs, scan_construction_probe.rs.
- SEQUENCING DECISION: E4 unified execution API deferred — it is a multi-thousand-callsite migration (1158 execute() sites in sql tests alone, mitigations: rows() helper centralizes extraction) and breaking it mid-session risked the tree; correctness findings A-E cores took priority and are all committed. E4 exact slice plan: (1) execute() returns prepared::Execution, (2) delete public execute_streaming, (3) migrate rows()/rows_and_schema() helpers in tests/support, (4) mechanical caller fixes, (5) wire+facade+bench. Do it in ONE continuous slice with full compile between steps.
- SESSION 2 CONTINUED — LazyScan Arc-sharing + definitive join decomposition:
  * LazyScan now holds Arc<TableDef> (was a full clone per scan construction); INL probes pass Arc::clone — saves only ~0.35us/probe (audit=0 floor 194.7->177.4us). TableDef clone was NOT the bottleneck.
  * DEFINITIVE DECOMPOSITION (bench/src/bin/join_floor_probe.rs, memory, 500-account/500-audit fixture):
    - join with zero outer rows: 15.7us (fixed parse/plan/executor-construction overhead)
    - join with 50 outer rows: 340us => ~6.5us MARGINAL PER PROBE (with ~1 matched entry each)
    - outer scan alone 50 rows: 27.7us — outer side is cheap
    - join over all 500 accounts: 3127us — linear 6.3us/row confirmed
  * Per-probe allocation inventory (the 6.5us): encode_key_component vec, start/end vecs, partitions+needed_columns clones, per index entry: key.to_vec() in visitor, resume clone, pk-suffix decode, row_key vec, read.get COPIES ROW BYTES (Vec<u8>), full row decode into Values, key_matches coercion, joined Row allocation per match. COUNT(*) needs NONE of the row bytes — this is exactly why J1 covering probes (zero base-row visits when the index covers needed columns) is the design authority's primary target, worth an estimated 2-3us/probe plus decode elimination.
  * REMAINING JOIN TARGETS IN ORDER: (1) J1 covering probes — scan must answer from index entries without base-row get/decode when coverage holds; COUNT/keys-only cases benefit most; correctness risks: index-key decode for all types incl DESC, visibility, coverage analysis. (2) allocation elimination in the probe chain (row bytes copy in read.get, resume clone per entry). (3) per-match joined Row allocation (J2 tail). SQLite reference: ~10-32us for the whole query.
- SESSION 2 END STATE (clean resumption point): committed J2 slice = probe template caching + LazyScan Arc<TableDef> sharing, 506/0 validated, clippy clean. Join motivating query now ~220-250us(500)/365-425us(5k) vs SQLite ~10-32us. Probe binaries committed: join_motivating.rs, join_floor_probe.rs, scan_component_probe.rs, scan_construction_probe.rs.
- J1 COVERING-PROBE DESIGN ANALYSIS (done, ready to implement): decode_exact_key_component in keyutil.rs already exists and was DESIGNED for covering reconstruction — but refuses Decimal/Float64 because key encoding canonicalizes scale/sign. CRITICAL SCOPING CONSTRAINT discovered: decimal output reconstruction is representation-lossy (INSERT 1.00 -> base row outputs "1.00" but canonical key decode loses scale) — UNLESS rows canonicalize decimals at insert (VERIFY FIRST: does write_row_and_indexes canonicalize the payload?). Sound covering rule: a column is coverable iff (a) exact-reconstruction type (Int64/Varchar/Bool/Timestamp/Bytes), or (b) consumed ONLY in equality comparisons (scale-insensitive decimal domain) — case (b) fits the INL join-key recheck but NOT output projection. Implementation shape: coverage analysis at scan construction (needed columns vs index columns + pk suffix columns, which are also decodable), refill_index_probe reconstructs row values from key bytes, zero base-row read.get, row vec shaped by physical positions with coverage proof — a wrong-analysis Null would be silent corruption so the proof must be exact. Estimated win: 2-3us of the 6.5us/probe plus decode elimination; the motivating COUNT(*) query needs NO output columns — the ideal first target. Secondary target inventory (from decomposition): read.get copies row bytes per entry, per-entry resume clone, key.to_vec in visitor, joined Row allocation per match.
- E4 REMAINS the large deferred architecture item with its slice plan recorded above. Also open: E5/E6/E7/E9/E10/E11, broader E2 fault matrix extension, numeric dialect neutrality tail.
- J1 COMPLETE IMPLEMENTATION DESIGN (all facts verified in code this session — implement exactly this):
  * VERIFIED FACT: row payloads store scale-preserving decimals (insert 1/1.0/1.00 into NUMBER(10,2) -> Decimal(1)/Decimal(1.0)/Decimal(1.00) — probe: bench/src/bin/decimal_storage_probe.rs). Canonical key decode is therefore WRONG for any value that reaches output or scale-sensitive arithmetic, but CORRECT for equality/inequality comparisons (decimal domain is scale-insensitive).
  * needed_columns_for_table (planner.rs:1866) masks columns by query usage; ON-clause references count as usage, so join keys are always mask-true even when never output — THE MASK ALONE CANNOT DISTINGUISH output-consumption from recheck-only consumption. The planner must compute a second mask: columns referenced outside the join's own key machinery (SELECT/WHERE/etc.). QueryColumnUsage needs an on-only usage distinction or a per-column "output-reachable" flag.
  * COVERAGE RULE: probe scan covering iff every scan-produced column is either (a) exact-reconstruction type (Int64/Varchar/Bool/Timestamp/Bytes — decode_exact_key_component keyutil.rs:262 already exact), or (b) NOT output-reachable (canonical decode sound — implement decimal+float canonical decoders; float encoding is likely bitwise-invertible, decimal is sign+exponent+15 base-100 digits — read encode_key_component key_codec.rs:52 to invert). PK columns are encoded in the index-key suffix — they cover too (row_key suffix decode reuses the same component decoder).
  * SCAN SURGERY: refill_index_probe (rowstore.rs ~1810) currently does per-entry: key.to_vec + resume clone + index_key_pk_suffix + row_key build + read.get (COPIES row bytes) + decode. Covering path: decode needed components directly from the index key, zero read.get, zero row-byte copies, row vec full-length with Null in uncovered positions (same shape as projected base decodes — downstream contract unchanged). Coverage analysis once at scan construction — extend AccessDecision::IndexRange or a scan-construction parameter carrying output-reachability from the planner.
  * PLANNER SURGERY: needed_columns_for_table gains output-reachability; INL construction (planner.rs ~1115) passes it; hash join / plain scans benefit identically — the same coverage applies to ScanExec index scans generally, not just joins.
  * CORRECTNESS TESTS REQUIRED: coverage with decimal keys (output must fall back to base probe; recheck-only must cover), DESC index columns, composite indexes, partial coverage (mix of covered/uncovered needed columns -> base probe), visibility (deleted rows' index entries absent in same snapshot — atomic commit makes this sound by construction, but write the test), join counts unchanged across all release_join_using/join suites. Instrumentation: covering scans count zero base-row probes — the JOIN.md acceptance counter shape.
  * FALLBACK SAFETY: any reconstruction error or coverage doubt -> base-row probe path (today's behavior). Never fail a query for coverage.
- SESSION 3 J1 IMPLEMENTED (validation pending at this note): covering index probes in LazyScan — both pull (next_row) and drain (scan_each) paths. Components: (1) canonical decoders for decimal+float keys in keyutil.rs with roundtrip tests — numerically exact, scale-normalized; float bitwise-exact except -0.0. (2) Coverage analysis analyze_covering — every needed column must source from index columns or pk suffix; exact types always cover; decimal/float cover only when planner proves not output-reachable. (3) Output-reachability analysis: QueryColumnUsage gains output_unqualified/output_qualified computed over a join-constraint-blanked AST clone (blanking sound because join machinery only compares; joins absent -> no clone cost). (4) INL threads the mask; covering layout Arc-shared and cached in the probe template — zero per-probe analysis. (5) covering_index_scans counter wired. 11 correctness tests in covering_engagement.rs: engagement, exact output reconstruction, composite+DESC+pk-suffix decode, delete visibility, uncommitted overlay merge, decimal scale preservation (1.00 vs 1.0 distinct), output-reachable decimal forbids covering, motivating-fixture engagement. MEASURED: drain-path range counts 232->151us (500 entries); motivating join 285->200us at audit-500 BUT the per-probe floor (~3.5us, scan construction+init+plumbing) now dominates — NEXT TARGET is scan reset/reuse across INL probes to kill per-probe construction. CRITICAL ARCHITECTURE FACT discovered: TWO scan paths exist — simple_plan uses eager scan_table_rows_projected (no LazyScan); COUNT drains use scan_each (now covering); joins pull via next_row. A narrow covering impl scan_covering_index_values pre-existed for single-column exact batch lookups (planner 2114) — my scan-level work generalizes it.
- NEXT: implement scan reset/reuse for INL probes (eliminate per-probe LazyScan construction — the dominant remaining floor cost), then re-measure; then E4 or further join work per the decomposition. Implement J1 covering probes per the analysis above (verify decimal canonicalization first), then re-measure join_floor_probe + join_motivating; then remaining program: E4 slices, E5/E6, join scan-machinery profiling, E7 storage cost, E9/E10, E11.

## Session continuation (scan reuse + decomposition, committed)

- **Scan reuse committed**: LazyScan now iterates partitions by index and is reused across INL key groups when the probe shape matches (reset + key re-encode). join_motivating memory: audit=500 199.7→178.2µs, audit=5000 441→312µs. 507/0 validation.
- **Decomposition evidence** (raw_scan_probe.rs, committed in bench): bare `scan_visit` on an EMPTY range through FrozenReadView costs **378ns** — the per-probe storage floor. Per-probe total ~1.7µs means ~1.3µs is SQL-layer machinery (key encode/copies, refill loop, group state, coercion allocations).
- **Unique-vs-shared key probe**: unique keys 50 probes = ~130µs vs shared key 1 probe = ~78µs — per-probe scan cost ~1.05µs marginal after reuse; outer machinery ~0.75µs/row unchanged.

## Resumption state (exact)

Join status: 285→178µs (audit=500 memory) vs SQLite ~10-32µs. Covering indexes engage (verified), drain-path covering done, probe template caching done, scan reuse done. REMAINING join cost lives in: (a) per-row streaming machinery — scan_visit callback chains, row byte copies in refill, joined-row Vec allocation; (b) per-group key coercion allocations; (c) the 378ns storage scan floor (overlay+BTreeMap range setups).

NEXT ACTIONS in priority order:
1. E7/E9/E10 breadth items (independent, well-scoped) — see program list below. The join micro-optimization has diminishing returns per hour; broader program items unblock ship-readiness.
2. If returning to joins: the highest-value remaining item is eliminating per-row byte copies in refill_index_probe (decode directly from snapshot visit callbacks) — est. 0.3-0.5µs/probe.

## Session continuation 2 (E7a + E9b + E9a partial)

- **E7a committed** (`c73023f`): empty-overlay fast path in all four merge
  directions before allocating range keys. Scan floor 378→296ns.
- **E9b committed** (`9150781`): grouped hash aggregate ported to drain,
  integer-key specialization (typed map + NULL slot), masked representative
  retention, key scratch reuse. group_probe 5k rows: 25 groups
  4135.8→1869.1µs (2.2×); high-cardinality 5000 groups 16055→4802µs (3.3×).
  7 regression tests in e9b_grouping.rs (skew, all-distinct, decimal scale
  normalization, empty input, HAVING+NULL slot, composite, aggregate
  correctness). 514 passed / 0 failed. Also fixed 3 clippy errors.
- **E9a partial (uncommitted at first)**: text cache probe redesign —
  exact-text probe BEFORE split_statements allocation, single hash lookup
  per hit, Arc<str> validated statement text shared per hit. Text
  point-select 2.6→1.9µs, text insert 4.5→3.7µs.
- **Key decomposition finding**: prepared point-select (4.5µs) is SLOWER
  than text (1.9µs) because prepared uses the streaming cursor path while
  text materializes eagerly. The streaming/lazy unification is E4 — the
  prepared overhead is per-execution executor+cursor construction. This is
  the central evidence for prioritizing E4's compiled-plan reuse.

## Machine noise warning

This Windows host shows ±50% run-to-run variance on µs-scale SQL benches
(join_motivating ranged 213-352µs across consecutive runs of the same
binary). Use min-of-runs and medians of many rounds; treat <20% deltas as
inconclusive without alternating-pair measurement (E11 requires these
controls anyway).

## Session continuation 3 (E9d + E7c, committed)

- **E9d committed** (`4e24ded`): InsertProgram compiles table resolution,
  target columns and default expressions once per statement/batch;
  execute_many fast path for single-row VALUES inserts. Alternating-pair
  (3 pairs, batch=1000): 3.14→2.16µs/row (~1.45×). 6 regression tests in
  e9d_batch.rs pin Oracle partial-NULL unique semantics (partial NULLs
  conflict, all-NULL doesn't — matches Oracle), failure positions,
  per-row defaults/sequences, rollback.
- **E7c committed** (`d63b743`+`8fa96fd`): snapshot-local lazily-opened
  redb table handles replace per-access open_table. File point select
  4 alternating pairs: faster in every pair (2.05-3.18→1.64-2.88µs).
- **Measurement methodology hardened**: this host shows ±50% noise on
  single runs; all retained optimizations now require alternating-pair
  evidence (A/B/A/B, same binary builds). bulk_insert_probe and
  file_point_probe committed for this purpose.

## Resumption state 3 (exact)

Committed program state: E0-E3 cores, E7a, E7c, E9a, E9b, E9d, J1
covering + drain covering, J2 probe templates + scan reuse. 520+ tests
green at every commit boundary.

NEXT in priority order:
1. End-to-end v2 harness rerun for cumulative before/after evidence.
2. E9c scan/codec (materialized rows still 424ns/row vs 52ns raw scan);
   decode-from-borrowed-bytes, avoid Vec copies.
3. Join structural work: J3 ordered merge or per-probe refill decode
   copies (0.3-0.5µs/probe est); join remains the biggest gap.
4. E10a commit pipeline clones; E10b scaling decomposition.
5. E7b memory tree borrowed visitors (tree_change.py direction).
6. E7d startup/control overheads.
7. E4 execution-API unification (architectural, multi-session).
8. E11 proof/packaging — required for any ship decision.

## Session continuation 4 — VERIFIED v2 comparison (post E7a/c, E9a/b/d, J1/J2)

Full 11-engine harness rerun, all checksums identical across every engine
(correctness-verified). Memory backend, mean µs/op vs the pre-program
baseline measured in the first session:

| workload | baseline | NOW | sqlite-mem | turso-mem | verdict |
|---|---:|---:|---:|---:|---|
| point select | 2.9µs | **1.3µs** | 0.9µs | 14.7µs | 1.4× behind sqlite; 11× ahead of turso |
| range scan 100 | 47µs | **20.8µs** | 23.1µs | 44.9µs | **BEATS sqlite** |
| index branch scan | 45µs | **21.7µs** | 19.4µs | 52.1µs | ~parity (1.1×) |
| grouped aggregate | 2074µs | **592µs** | 698µs | 1421µs | **BEATS sqlite** |
| join+count | 242µs | **115µs** | 9.8µs | 49.5µs | still 12× behind sqlite; 2.3× behind turso |
| bulk insert rows/s | 91.5k | **138k** | 904k | 205k | improved; behind both |
| transfer txn mem | 27.5µs | **17.3µs** | 5.5µs | 25.4µs | ahead of turso |
| transfer txn durable file | 1183µs | **1089µs** | 44µs(WAL/N) | 980µs | near turso parity durability-matched |

Two workloads now beat sqlite-memory outright; two more are at/near
parity. **The join is the remaining outlier (12×).** Everything else is
within 1.4-3× — consistent with the maturity-gap framing, no longer with
an engine-shape gap.

## Join scan elimination (committed, deterministic proof)

scan_budget.rs pins exact scan_visit counts: the motivating join uses
exactly 50 scan_visit calls per execution (one per probe key group —
the empty-tail scan is eliminated via partial-chunk exhaustion proof),
and a 500-row range scan uses exactly 1. Per-partition exhaustion state
reset verified. This is noise-free evidence; wall-clock on this host
cannot resolve the difference (±50% variance).

## Remaining program (exact, prioritized)

1. Join structural: 115µs vs sqlite 9.8µs. Residual decomposition:
   ~1µs/probe SQL-layer machinery (key encode, refill copies, group
   state) + 0.75µs/row outer. Candidates: J3 ordered-merge for small
   probes, decode-in-callback (E9c borrowed decode), outer key coercion
   hoisting. E8 also requires J4 cost selection + secondary-to-secondary
   benchmark.
2. E9c scan/codec residual: materialized rows 424ns/row vs 52ns raw —
   decode/collection copies.
3. E10a/b commit pipeline clones + scaling decomposition.
4. E7b memory tree borrowed visitors; E7d startup/controls.
5. E9a residual: prepared-hot slower than text (4.5 vs 1.9µs) — needs
   E4 compiled-plan execution reuse.
6. E4/E5/E6 architectural (multi-session); E11 proof/packaging.
7. E2 extended fault matrix (orphan cleanup, read-during-recovery exist
   partially — audit coverage vs spec list).

## Session continuation 5 (INL specialization + E7d)

- **INL committed** (`2e9360d`): integer-key grouping specialization in
  the outer loop (typed map, no per-row key vectors/coercion/hashing) +
  clone-free probe emit (take/put-back instead of deep clone per matched
  row). 520/0.
- **E7d partial committed**: format-marker validation no longer scans
  partition zero on open; missing-marker path inspects at most the first
  entry. The controls/txn unconditional-atomics half of 7d remains open.

## End-of-session exact state

HEAD: INL commit + E7d commit. Everything validated: 520 passed / 0
failed sql+storage, feature-gated scan_budget/covering suites green,
clippy clean including --features test-support. All measurements and
the prioritized remainder are in this ledger — resume at the
"Remaining program" list above.

## Session continuation 6 — count sinks + join decomposition

- **J2 count sink committed**: `count_output_exact` protocol on Executor —
  operators that can count their exact output without materializing it do
  so; None consumes nothing and falls back to draining. INL counts matched
  rows per probe group with multiplicity (residuals exclude engagement);
  scans count visible entries with zero decode; projection/ROWNUM forward
  (cardinality-preserving); filters/outer joins correctly don't. 8 count_sink
  regression tests: multiplicity, duplicates, NULL keys, own uncommitted
  writes, tombstones, rollback, residual shapes, outer joins, high fanout.
  528/0 validated, clippy clean.
- Scan count: COUNT(*) is at the raw storage floor (50ns/row file,
  28ns/row memory) — decode-free counting.

### Decisive join decomposition (this session, measured)

- INL probe reuse engages universally (176680/176680 reused probes —
  verified via temporary instrumentation, since removed).
- scan_visit count already minimal: exactly 1 per probe (scan_budget).
- Per-probe residual ~1.5-3µs vs storage floor ~300ns: the cost is in the
  per-probe SQL machinery (key encode, reset, refill, state) AND in the
  outer side: outer rows materialize fully (~460ns/row) + grouping
  (~300ns/row) — measured: outer+fixed for 50 rows ≈ 40µs of the ~120µs
  motivating join.
- **Conclusion: the INL is near its structural floor for this shape. The
  J3 ordered merge is the only path to the spec target (≤30µs): it
  eliminates grouping (streaming), full outer materialization (keys only
  for count) and per-probe scan machinery (one sequential right scan).
  Lab evidence: merge kernel 4.64µs vs 8.55µs seeks at audit-500 (raw KV).**

### Merge join design (verified against code, ready to implement)

1. Kernel: streaming forward-only two-input merge. v1 scope per J3:
   inner equality, single key pair, unique left keys (proof: join key is
   the left table's full primary key), ascending exact-int domains.
   Advance smaller key, skip NULLs. Right duplicates stream against the
   held left row. `count_output_exact` counts without construction.
2. Ordering proofs needed in planner: LEFT — scan_ordering currently
   PK-only (planner.rs:2379); must extend to index scans whose leading
   columns are equality-fixed with the join key as next component
   (branch-index scan with branch=X yields id-ascending order). RIGHT —
   constructed as an index scan ordered by the join key by construction.
3. Planner integration + cost selection need statistics (J3) — force
   controls first for correctness testing, stats/selection after.
4. Correctness matrix required: duplicates right side, NULLs both sides,
   unmatched both directions, empty sides, multiplicity in count,
   cancellation, own-writes visibility, rollback, file+memory.

### Exact next actions

1. Validate + commit scan count_rows_exact (in progress).
2. Implement MergeJoinExec kernel + direct correctness tests.
3. Extend planner ordering proofs; wire force controls.
4. Statistics infrastructure (analyze) + cost selection — multi-session.

## Session continuation 7 — merge kernel + ordering proof (partial J3)

Committed increments:
- **MergeJoinExec kernel** (executor.rs): streaming forward-only merge,
  unique-left streaming of right duplicates, NULL skipping both sides,
  count_output_exact specialization. 8 kernel unit tests green. Runtime
  verification: strictly-increasing left keys (uniqueness is
  load-bearing), non-decreasing right — violations are internal errors,
  never silent wrong merges. NOT yet planner-wired.
- **Structural ordering proof** `LazyScan::equality_pk_ordering`
  (rowstore.rs): single-column ascending index whose encoded bounds are
  exactly one equality class (start = base+enc(v), end =
  prefix_successor(start)) yields rows in ascending pk-suffix order —
  which is also a uniqueness proof. Verified sound against
  index_scan_range construction: ranges built any other way fail the
  envelope check conservatively.

### Critical facts discovered (must read before wiring)

1. **Physical value shapes in NUMBER columns** (measured): `NUMBER` and
   `NUMBER(10)` store `Value::Int64` for integer input; `NUMBER(10,2)`
   stores scale-preserving `Decimal`. But unconstrained NUMBER also
   accepts Decimal values — the column type does NOT guarantee Int64
   payloads. Static NumericDomain of all Decimal types is Decimal.
2. The merge kernel currently compares Int64-only and ERRORS on Decimal
   — correct for the unit tests, but planner wiring MUST first give the
   kernel domain-aware ordering comparison (no `domain_value_cmp` exists
   yet — only `domain_value_eq`; numeric.rs has the coercion machinery
   to build it from). Comparison must agree with the encoded key order
   (K2 canonical encoding) or the merge order is wrong.
3. scan_ordering claims (planner.rs:2379) are consumable for sort
   elimination already; the same claim shape serves merge ordering:
   columns = table.primary_key + asc. Claim len==1 implies single-column
   pk, which IS the uniqueness proof when the join key is that column.
4. scan_ordering positions are table column positions; scope positions
   match for plain table scans (verify alias handling before relying).

### Exact merge wiring steps (in order)

1. Add `domain_value_cmp(a, b, domain)` to numeric.rs using
   coerce_numeric + type-aware ordering; must agree with encoded key
   order for canonical int/decimal values. Extend kernel key_ordering to
   use it with the join domain; keep monotonicity verification.
2. Extend the scan_ordering claim site (planner.rs:2379) to fire
   equality_pk_ordering for index scans, same nullability/partition
   restrictions.
3. In join planning (near compile_indexed_nested_loop, planner.rs:1344):
   merge eligibility — inner join, single equality key, left
   scan_ordering len==1 == join key position, exact compatible types
   (lookup_types_exactly_compatible), right table has index whose first
   column is the right key. Construct the right side as an
   AccessDecision::IndexRange full scan over that index (ordered by
   construction); v1 range = full index (spec: tighter bounds only when
   provable).
4. Force control `force_merge_join` in controls.rs (test-only) +
   default OFF per J3 (probes default until statistics exist). EXPLAIN
   annotation of chosen algorithm.
5. Correctness matrix through SQL with forced merge: duplicates right,
   NULLs, unmatched, empty, multiplicity count, own-writes, rollback,
   file+memory, cancellation. Then statistics/cost selection (J3 rest).

## Session continuation 8 — merge wired end-to-end, performance honestly negative so far

Implemented and validated:
- `domain_value_cmp` (numeric.rs): cross-representation ordering in one
  numeric domain; merge kernel now compares in domain space.
- Merge kernel runtime verification hardened: strictly-increasing unique
  left, non-decreasing right — violations are internal errors.
- **Ordering proof end-to-end**: `equality_pk_ordering_of` (structural
  encoded-envelope proof) + scan_ordering claim extended to eager scans —
  critical discovery: join outer scans are EAGERLY materialized
  (preserve_rows), so the claim recomputes the deterministic access
  decision at the claim site. Keyed lookup probes never claim.
- **Planner wiring with force control**: `force_merge_join` (test-only);
  forced-but-ineligible shapes error with the rejection reason. Right
  side is a full-index scan constructed ordered-by-first-column.
- 8 SQL-level correctness tests green: forced/unforced result equality,
  NULL keys, empty inputs, own-writes/tombstones/rollback, rejection
  reporting, outer-join rejection, exact projected values, large
  interleave. 536/0 full validation.

### MEASURED (merge_probe.rs, memory): merge LOSES to INL today

| audit rows | INL | forced merge |
|---:|---:|---:|
| 500 | 193µs | **434µs** |
| 5000 | 377µs | **4337µs** |

Decomposition evidence: right scan pays covering-row decode per entry
(~460ns/row materialization cost) for EVERY index entry — even when the
merge only needs keys. needed=[account_id] and reachable all-false are
correctly computed (verified); the cost is inherent to row-yielding scan
machinery. At audit-5000 the full-span scan is also algorithmically wrong
per the J3 cost model (probes win sparse — matches lab data: merge
33.77 vs seeks 11.14 at 5000; merge wins only dense-small).

### Exact remaining work for merge to win (in order)

1. **Key-only streaming scans** — the big one: a scan mode yielding only
   decoded keys (borrowed where possible) instead of materialized rows.
   The count-merge then costs key-decode only per entry; the row-merge
   fetches base rows only for matched entries. This is the lab kernel's
   advantage (raw key slices, 4.64µs at audit-500).
2. Right-span bounding: open at first eligible key, close at last —
   spec-allowed when provable (outer keys are ordered, so first/last
   outer key bound the span — provable WITHOUT statistics!).
3. Statistics + cost selection for production engagement (J3 rest).

Retention justification despite negative performance: the merge is
spec-mandated infrastructure (J3), force-gated so production plans never
choose it, and correctness-complete. It is NOT a demonstrated
optimization yet — steps 1-2 are required before it can be one.

### Key-streaming design refinement (analysis complete, ready to implement)

Critical architectural facts established this session:
1. needed_columns semantics already produce rows with NULLs in unneeded
   positions — a key-only decoded row IS the correct row shape for
   count-style consumption. No interface change needed.
2. The per-entry cost is NOT decode complexity — needed decode is one
   value. It is the chunked pull machinery: resume key clone, suffix
   decode, row_key construction, chunk copies per entry (~460-870ns
   measured vs ~50ns raw scan floor). The scan_each drain path avoids
   most of it but the merge cannot drain (interleaved two-input pull).
3. Correct implementation shape: a merge-specific right-input executor
   driving scan_visit directly (one visit per partition, no chunk
   staging), decoding the key component canonically per entry
   (~30-50ns), materializing the full row only per emission. Open the
   scan at the first left key (span bound provable without statistics —
   keys arrive ordered); stop at left EOF (already correct).
4. Expected result at audit-500: ~500 entries × ~50ns + match cost ≈
   25-30µs + outer cost — competitive with the lab kernel evidence.

Everything committed at 7a7f5fa; validation 536/0 + 40/40 gated;
clippy clean. Exact next action: implement (3) as MergeRightScan or a
LazyScan streaming mode, measure with merge_probe, then statistics/cost.

## Session continuation 9 — storage scan cost collapse + exact join decomposition

### Committed/measured wins this session

1. **E7b memory tree cursors** (commit a044674): scan construction cloned
   entire leaf vectors (128 slots, 256 atomic refcounts, 4KB memcpy) per
   scan. Cursors now hold node Arcs. scan_visit per probe 2.1us -> 218ns;
   join median 197 -> 108us. 536/0 validated.
2. **Invariant-based index counting**: count_rows_exact no longer probes
   base rows per entry — the atomic index/base commit invariant (already
   load-bearing for covering reconstruction) makes entry count exactly row
   count. `SELECT COUNT(*) WHERE branch = 7`: 20.1 -> 6.6us (3x).
3. **Eager-scan covering + streaming** (scan_index_range): join outer
   materialization no longer copies the whole range into a Vec nor probes
   base rows when covering; output-reachability threaded through the new
   scan_table_rows_reachable. Verified engaging (proj_dec=55 shape).
4. **Flat covering decode plan**: per-row HashMap construction eliminated;
   decode dispatches through precomputed slot vectors.
5. Probe-path allocation reuse (reset writes in place, resume allocation
   rotation): no measurable join win — allocations were not the cost.

### Exact join decomposition evidence (audit=500, memory, COUNT(*) join)

- total ~98-108us; outer scan count alone 6.6us; fixed pipeline floor
  (SELECT 1) 2.2us; pk-range count of same 50 rows 7.5us.
- Per-phase (instrumentation, since removed): build 25.7us / scan 22.9us
  / other ~60us across 50 probes. After E7b scan is ~460ns/probe of
  which visit ~218ns.
- covering engages everywhere relevant; decodes are not the residual.
- **The count sink never engages on the benchmark shape**: the post-join
  FilterExec re-applies `a.branch = 7` even though the outer scan exactly
  enforces it. Filter forwards nothing, so rows materialize per match.
  Fixing conjunct-level enforcement elimination is the next join lever
  (J4 plumbing) — the count path costs scan-machinery only (~25-50% total
  reduction expected).
- probe build+scan ~1us/probe remains the deep cost: scan construction,
  begin_partition clones, chunk machinery. SQLite-shape probes cost
  ~150ns. The structural answers per JOIN.md: multi-probe visitor over
  sorted outer keys, or allocation-free cursor repositioning.

### Correctness notes for the counting invariant

Index entries and base rows commit atomically; rollback/savepoint undo
removes both; crash recovery is commit-atomic. Covering reconstruction
already depends on the same invariant for values — counting depending on
it for existence is strictly weaker. 536/0 + 48/48 feature-gated green.

### J4 enforcement elimination (committed with this slice)

Conjunct-level enforcement elimination implemented: scans record
single-conjunct exact enforcements (`enforced_conjuncts` on
PlannedRelation, propagated through join composition), and the post-join
filter drops them with multiset semantics. Measured result on the
motivating shape: the FilterExec disappears entirely (verified by
instrumentation) — **but no performance change** because matches are few
and probe machinery dominates either way. The plumbing is J4-required
architecture (exact counts now reach the sink on scan-filtered join
shapes) and a correctness-neutral elimination, validated by 4 new
enforcement_elimination tests pinning that non-enforced conjuncts still
filter and cross-table conjuncts never drop. Honest assessment: counts
as infrastructure, not a demonstrated optimization — the join's cost is
probe machinery (~1us/probe: construction + scan setup), which is the
documented remaining lever together with outer-side streaming.

### H/E11 packaging verification (committed)

Finding H's reproducible failure fixed: every workspace dependency now
carries a version requirement, so manifests are publishable-shaped.
`cargo package` itself still cannot resolve rewritten manifests offline —
the internal crates are not on crates.io and publication is forbidden;
that residue is the documented publish-time gate (verify with a real or
local registry at release time).

The substantive risk behind H is verified today by
`review/release/stage_packages.py`: it stages every crate standalone
(sources copied, manifests rewritten exactly as packaging resolves them —
workspace inheritance concrete, internal paths dropped), then builds and
runs a clean consumer depending on `trixdb = "0.1.0"` with patches aimed
at the staged copies — both default and `tns` features. Gate passes:
PACKAGING GATE PASS. tnswire needed no rewrite (no workspace
inheritance). The verification already caught one real rewriting hazard
(member-level `optional` merging), demonstrating it exercises the
manifest transformations that actually break releases.

### G cancellation slice (tnswire 4b6080d + this commit)

Two halves of the wire-ownership finding landed:

1. **EOF protocol** (tnswire commit): BufferedCursor carries explicit EOF
   plus a pushback queue — byte-capped fetches now stop exactly at row
   boundaries at or below the W1.1 budget instead of overshooting by up to
   32 large rows. Six boundary tests pin exact-inclusive budgets,
   narrow-then-large retention, mid-stream oversized rows, conservation.

2. **Cancellation responsiveness** (this commit): the root cause was
   twofold. (a) The adapter polled engine fetch inline on the connection
   task — the socket could not even be read during CPU work. Fetch now
   runs on tokio's bounded blocking pool; the wire task stays responsive.
   (b) Cancellation polling had structural holes: the cross/nested-loop
   join enumeration loop never polled (a single `next_row` could scan an
   entire cross product), `JoinExec` never even received the cancel token
   (`OperatorLimits::default()` — never cancellable), and FilterExec /
   RownumFilterExec rejection loops had no limits at all. All now wired.

   Evidence: cancel-during-long-fetch test — ORA-01013 delivered, work
   terminates **71µs after the cancel lands** (one cooperative poll
   interval) vs previously unobservable until natural completion; total
   cancelled runtime 34ms vs 119ms uncancelled control; post-cancel
   session work verified unaffected (no cross-generation contamination).
   tnswire 88/88 + trixdb wire adapter tests green.

   Remaining documented gaps: execute-path CPU (large DML, execute_many
   batches) still runs inline on the connection task — same worker-pool
   treatment is the follow-up; driver-level break tests (oracle-rs cancel
   end-to-end) and disconnect-during-cancel scenarios not yet added.

### H consumer alignment (sybil 5d34ec8) — push gate documented

Finding H's source-mismatch half: sybil's CI/Dockerfile pinned tnswire
`c5aa1d6`, which predates the typed contract module every consumer builds
against — a clean checkout could not compile. Pins updated to the verified
revision `4b6080d` (G EOF-protocol commit): fresh clone at the pin contains
contract.rs and compiles clean; sybil lib (76) + translate_golden (2)
suites green against it.

**Exact remaining gate (requires user action)**: tnswire is 18 commits
ahead of origin/master, sybil 7 — the pinned revision is unreachable until
both remotes are pushed. Pushing is withheld pending explicit user
approval. After pushing, CI/Docker materialization becomes reproducible;
crates.io publication remains forbidden/documented as the release-time
gate alongside the local-registry verification residue in the packaging
section above.

### E10a commit pipeline — baseline established, copy work scoped by measurement

Baselines (bench commit_costs + payload_probe, release):

| backend | validation | apply | wall/commit (storage-level) |
|---|---:|---:|---:|
| memory-inline | 285ns | 2282ns | 3us |
| redb-group | 1002ns | **1035us** | 1058us |

redb commit cost is 99.9% apply, and apply is dominated by the deliberate
`Immediate` durability contract (fsync per commit) — NOT copies. Key/payload
clone elimination in validation cannot move redb commits; measured rejection
for the small-key case is evidence-backed. SQL-level payload scaling: 4KB
values cost ~28us more than 16B values on BOTH backends end-to-end, but that
delta includes SQL text parsing of the literal and bind conversion, not just
commit copies. The only justified remaining copy target: payload moves in
`apply_batch` (normalized_writes + data_writes.clone() + walWrites chains)
for memory-backend large values — small win, bounded scope; exact design is
to take PartitionWrites by value and thread moves. Not yet implemented —
prioritized below correctness and the larger hot-path items.

### E9c decode baseline (bench decode_probe, release, memory backend)

ns/row, best-of-5 full scans over 2000 rows:

| shape | SELECT * | pk-only | evidence |
|---|---:|---:|---|
| narrow (3 int cols) | 226 | 227 | projection saves literally nothing |
| wide (12 mixed cols) | 692 | 464 | dropping 11 of 12 columns saves only 33% |

The scan path fully decodes every row regardless of consumption — exactly
the E9c target quantified. COUNT(*) scans run at the storage floor
(~12ns/row), so the decode machinery is the entire remaining scan cost.
Candidate order per spec: borrowed base-value decode for covered probes,
eliminating the intermediate Vec copies, then demand-driven column decode.
These controls must reproduce any claimed win; noise discipline per the
measurement section applies.

### E4 unified execution API — COMPLETED (this session)

The single-pipeline migration landed in one slice:

- Text `execute()` returns `prepared::Execution` (typed `Outcome` + session
  status), sharing the prepared-path machinery exactly. Row production is a
  lazy `QueryCursor` — streaming for generic planned queries, materialized
  for the simple fast path and sequence-deferred projections (documented
  limitation, spec-sanctioned).
- `query()` validates the parsed statement kind BEFORE any execution —
  mutations/DDL/transaction control fail without touching data, consuming
  sequences or opening execution state (spec-required, regression-tested).
- Legacy surface DELETED: `ExecResult`, `QueryResult`, `StreamingOutcome`,
  `execute_streaming`, the non-streaming `execute_parsed_core` wrapper and
  the `streaming` env flag (the pipeline is unconditionally cursor-shaped
  now). Internal completion is the crate-private `DoneOutput`.
- Wire adapter migrated: `Outcome::Mutation` → exact affected counts,
  `Outcome::Command` → completion (same wire semantics as before).
- Migration blast radius absorbed: ~60 test files, support helpers take
  `Execution`, bench harness + 12 probe binaries, facade re-exports,
  README quickstart and examples updated.
- `e4_unified_api.rs` pins the spec surface: outcome typing per statement
  kind, query() rejection-before-effects (insert writes nothing, DDL object
  never exists), positive-size fetch empty only at EOF + EOF stability,
  zero-row fetch misuse error, prepared/text content equivalence.

Resume queue after commit: E5 bounded execution/memory, remaining G wire
work (execute-path worker pool for DML/batches, driver break tests), E9c
implementation, E10a residue, J3 key-streaming endgame.


## Session continuation 10 — E4 unified execution API (landed, validation pending at write time)

### What E4 delivered (spec review/release/EXECUTE.md §E4)

- **One execution shape**: text `Session::execute(sql, binds)` now returns `prepared::Execution` — the same type as prepared-statement execution. `Execution` = `SessionStatus` + typed `Outcome` (`Rows(QueryCursor)` | `Mutation` | `Command`).
- **Lazy row production**: rows stream through `QueryCursor` (`next_row`, bounded `fetch(max_rows, max_bytes)`, `schema`/`columns`, `close`, consuming `into_rows`, spec-required bounded `collect`). Evaluation/cancellation/resource errors surface at pull time, not execute time — documented semantics, tests migrated honestly.
- **Simple fast path unified**: text and prepared execution share one path; the cardinality gate (`uniquely_bounded` — equality on PK/unique key) decides materializing-simple vs streaming. Unbounded scans can no longer materialize unboundedly (memory-hole regression test `simple_eligible_scans_stream` restored green).
- **Literal operand compilation closed**: pre-existing gap — `WHERE id = 1` (literal) never compiled simple even pre-E4 (verified at detached HEAD 72094cb). `SimpleOperand::Literal` added with exact binder-identical conversion (exact decimal parsing, Oracle empty-string-null). Literal point lookups now hit the fast path AND the parse/plan caches — strictly better than pre-E4.
- **Legacy deleted**: `execute_streaming`, `StreamingOutcome`, public `ExecResult`, `QueryResult`, `StatementOutput::materialize`, the streaming env field — all gone, zero references workspace-wide.
- **DDL honesty**: DDL yields `Outcome::Command`, not fake `Affected(0)`.
- **`Session::query()`**: kind-validated query entry point.
- **R1 doctest**: facade public-API doctest covers prepare/bind-reuse/empty-results/mutations/rollback/early-close/template-fork.

### Migration hazard discovered and audited (important for future work)

Lazy execution makes **dropped cursors vacuous**: `execute(SELECT)` without pulling runs nothing. Positive row-content assertions cannot vacuously pass (no rows = failure), but three classes can:
1. counter/stats no-movement assertions — audited all plan_stats files; real bug found+fixed in `p3_joins::operator_engages_only_when_eligible` (never pulled).
2. timing assertions — real bug found+fixed in `p3_scan::limit_one_reads_bounded_prefix` (was measuring planning only; now pulls and still passes — bounded-prefix property re-proven honestly).
3. error-absence smoke checks — `dialect_matrix` session-usability fixed; residual risk documented: compile-time errors still surface at execute; runtime errors need pulls. No other bare-statement SELECT executions exist in the suite (exhaustive scan, 5 sites audited, 2 false positives).

### Validation evidence

- Full workspace: 587 passed / 0 failed (default features)
- Feature-gated trixdb-sql lane: green after the two honest test fixes above
- clippy workspace --all-targets: 0 errors, both with and without tns feature
- Facade doctest: passes

### Remaining E4 residue (exact)

- **Exact arity at the embedded boundary**: currently extra binds are tolerated for wire-client compatibility. Spec wants exactness at the engine with normalization in the adapter. Not yet done — adapter normalization semantics for driver-extras needs care (ODP.NET sends trailing extras). NEXT slice.
- E4 spec verification matrix rows beyond the above: mostly covered by e4_unified_api.rs (5 tests) + cursor streaming suites.


### E4 exact-arity closure (this segment, committed separately)

- Engine enforces EXACT bind arity in all three paths (text execute, execute_prepared, execute_many) — extras are a structured TypeMismatch before any side effect.
- TNS adapter normalizes legitimate driver extras: values truncated to the wire layout's logical slot count in both Single and Batch paths — the only place protocol generosity may exist. Regression test `wire_extras_are_truncated_at_the_adapter` pins both paths including that extras never shift real slots.
- Tests inverted honestly: `extra_binds_are_rejected_at_the_embedded_boundary`.
- Cache-eviction matrix row added: `text_cache_eviction_is_lru_and_bounded` proves LRU eviction + residency through parse-cache-hit deltas (cfg-gated on test-support).
- Validation: 588/588 workspace, 527/527 gated, tns lanes green, clippy 0 both feature combos.
- E4 is now functionally complete except residual spec-matrix polish (describe-fidelity rows); the lazy-cursor vacuous-test audit is documented in continuation 10.


## Session continuation 11 — E5 workspace-memory separation (slice 1, committed)

### What landed

`OperatorLimits` split into honest primitives: `poll_cancel` (work cadence, no memory), `charge_workspace`/`release_workspace` (retained memory only), `account_row` retained solely where input rows ARE the retention (sort buffer, hash-join build, cross-join right side).

Per-operator conversion:
- **Global aggregate**: constant-space — states + one representative row charged once; a billion streamed rows cost only cancellation polls.
- **Grouped aggregate**: charged per NEW GROUP (key + masked representative + state vector); rows hitting existing groups cost nothing but polling.
- **Distinct**: charged per retained distinct key; duplicate rows uncharged.
- **Sort**: charged per buffered row (as before) but now RELEASES per emitted row.
- **INL chunks**: charge at fill, release at refill — chunk memory cycles instead of accumulating over the join's life (previously any long join eventually exceeded budget).

### Acceptance evidence (e5_workspace.rs, 6 tests, all passing)

- streaming COUNT/SUM over 20k rows completes in an 8 KiB workspace (~2 MB input) — impossible before this slice
- 7-group aggregation fits 16 KiB; 20k distinct groups stop with structured ResourceExceeded
- 20k-row sort stops at 16 KiB cap; DISTINCT charges keys not rows (7 distinct keys fit, 20k don't)
- 20k×20k join completes in 64 KiB — chunk memory cycles

Validation: 588/588 workspace + gated green at commit time.

### E5 remaining (exact, in order)

1. **Planning-time row production removal** — `compile_join_lookup` reads materialized outer rows at PLAN time (`distinct_lookup_values`) to parameterize the legacy scan-restriction path. This is the spec's "remove planning-time row production and preserve_rows for join inputs". Analysis: the modern INL already streams left rows through the executor interface and needs no materialization; the legacy JoinLookup restriction is the ONLY consumer of plan-time rows. `preserve_rows: !table.joins.is_empty()` (planner.rs:1119) materializes EVERY join outer scan eagerly even when INL handles it lazily. Next slice decides: excise the legacy restriction path (behavior change for non-INL-eligible joins — they fall to hash/nested loop, which never needed it) vs restructure scan planning to defer materialization.
2. Bounded-decode schema caps, zero-budget/early-close/stuck-midfetch inventory rows, lazy sequence projection boundary, partial-output continuation.


### E5 slice 2 — universal lazy scans, planning-time row production eliminated (validated)

**Excised completely**: `compile_join_lookup`, `distinct_lookup_values`, `JoinLookup`, `JOIN_LOOKUP_KEY_LIMIT`, `preserve_rows`, `materialized_rows`, `VecExec::shared` usage, `scan_covering_index_values` (dead with the path), the `TableScanDirectives` threading. Scan planning is now unconditionally lazy for every table input including join outer sides; planning NEVER produces user rows.

Key discovery enabling clean excision: the legacy restriction was **inner-join-only and effectively dead** — the modern INL covers its entire eligible shape space; measurement proved `join_lookup_scans +0` on outer joins (it never engaged there despite being designed for them). Excision is behaviorally neutral for correctness and near-neutral for performance.

**MEASURED effect (honest, pulls inside timing)**: join+count audit-500 193µs → **92.4µs** (2.1×), audit-5000 377µs → **128.2µs** (2.9×). Merge unchanged (361µs/3510µs — still scan-bound, key-streaming work stands). Outer joins unchanged (~32ms — full hash scan; the honest outer-join gap is a cost-based-optimization target, NOT a regression).

### MEASUREMENT-DISCIPLINE INCIDENT (important for all future work)

Lazy execution invalidated bench timing loops that don't pull rows. Found+fixed: `merge_probe.rs` (reported 10µs artifact numbers — real numbers 10-35× higher), `endgame_trixdb.rs` (recorded before pull in every scan workload). Verified clean: **the v2 comparison harness** (`query_rows` drains inside the timed engine call; checksums consume every row) — all v2 ledger positions stand; `scan_probe.rs` pulls inside measure_min. Other diagnostic probes (join_decompose, floor_probe etc.) are suspect until individually audited — audit before trusting any probe output. Rule: **no timing without a pull inside the timed region, ever**.


### v2 harness position after E5 lazy-scan slice (measured, checksums clean)

`--quick` run, trixdb-memory vs sqlite-memory, post E4+E5:

| workload | trixdb | sqlite | ratio | prior position |
|---|---:|---:|---:|---|
| join_audit_count | 69493 ops/s | 72150 | **0.96x — PARITY** | ~0.1x (10x behind) |
| aggregate_group_by | 6220 | 7630 | 0.82x | beats sqlite earlier (noise variance) |
| range_scan_100 | 25113 | 45504 | 0.55x | was parity — NEEDS INVESTIGATION, possible regression or noise |
| index_branch_scan | 85499 | 167673 | 0.51x | was parity — same caveat |
| point_select | 613874 | 1410437 | 0.44x | was 0.7x |
| transfer_txn | 56016 | 140805 | 0.40x | was ahead of turso |
| bulk_insert | 112088 | 1414027 | 0.08x | the biggest remaining gap (write path, E10) |

Caveats: quick-mode noise on this host is documented ±50%; scan ratios need alternating-pair verification before conclusions. The join parity is structural (INL + count sink + lazy inputs + scan cost collapse) and consistent with the merge_probe measurements.

**The remaining performance frontier is the WRITE path** (bulk 12x gap) — E10 territory — plus decode elimination (E9c) for scan-heavy shapes.


### E5 resource inventory + memory-tree in-place mutation (committed)

- `6b2605e` memory tree: uniquely-held nodes mutate in place (the documented
  M1 design finally implemented); commit apply 1.92us -> 0.23us/row (8.3x).
  v2 quick-mode position: bulk_insert 0.08x -> 0.24x, aggregate_group_by now
  1.23x AHEAD of sqlite-memory, point_select 0.76x, scans 0.79-0.86x, join
  0.78-0.96x (quick-mode noise documented). No checksum mismatches.
- E5 test inventory added (`e5_resources.rs`): zero-budget streaming count
  passes / zero-budget sort fails structured; exact-EOF fuse; early-close
  bounded work vs same-table full-scan control; stuck-midfetch release with
  stale-cancel isolation; writer-lease counting across commit/rollback/drop.
  `Storage::live_writer_leases()` introspection added for leak detection.
- E5 state: slices 1-3 committed, inventory largely closed. Remaining E5-
  adjacent: wire-level stuck-midfetch evidence (belongs with E6 remainder).


### G DML cancellation slice (committed)

Batch fast path cancel token wired (was installed-but-discarded); DML write
loops poll cancel every 256 rows; insert/batch loops yield cooperatively so
the wire task can read break packets. Regression tests: concurrent cancel
aborts a 100k-row UPDATE write loop and a 200k-row insert batch. Residual:
fallback batch path re-arms generations per row — break landing in an
inter-row gap is best-effort (Oracle-consistent). Driver-level break tests
and DbSaci lanes remain the E6 residue; they need the real-client harness.


### Reverse-scan regression found and fixed (committed 79f32b6)

The endgame harness caught ordered_first_page at 69.7ms vs the documented
22us — the ORDER BY pk DESC sort elimination had been silently dead since
the J3 merge-join wiring (!scan_desc barred reverse scans from claiming
ordering; both consumers already handle direction correctly). Fixed and
pinned with `descending_fetch_first_is_bounded_work_not_full_sort`, a
ratio-based performance regression test. Lesson recorded: correctness
tests cannot see a redundant sort — every optimization that matters needs
a performance pin, not just result pins.

### Durability-matched measurement lane added

sqlite-file used WAL+synchronous=NORMAL — weaker durability than trixdb's
Immediate. Added sqlite-file-full (WAL+synchronous=FULL) as the honest
comparison of record for durable writes; measurement in progress.


### FINAL MEASUREMENTS — full harness, checksums clean, both durability lanes

Memory lane (trixdb-memory vs sqlite-memory, full config):

| workload | trixdb | sqlite | ratio |
|---|---:|---:|---:|
| aggregate_group_by | 1344 | 1162 | **1.16x AHEAD** |
| range_scan_100 | 20276 | 34371 | 0.59x |
| index_branch_scan | 18145 | 26967 | 0.67x |
| join_audit_count | 23825 | 51511 | 0.46x |
| point_select | 365057 | 949127 | 0.38x |
| transfer_txn | 49632 | 167247 | 0.30x |
| bulk_insert | 166541 | 668110 | 0.25x |

Durability-matched lane (trixdb-file Immediate vs sqlite WAL+FULL — the
comparison of record for durable writes):

| workload | trixdb-file | sqlite-FULL | ratio |
|---|---:|---:|---:|
| point_select | 599970 | 249398 | **2.41x AHEAD** |
| index_branch_scan | 22179 | 19233 | **1.15x AHEAD** |
| aggregate_group_by | 1331 | 1346 | 0.99x parity |
| range_scan_100 | 23190 | 23939 | 0.97x parity |
| transfer_txn | 747 | 1005 | 0.74x (both fsync-bound) |
| bulk_insert | 45094 | 83342 | 0.54x |
| join_audit_count | 9356 | 40933 | 0.23x — OUTLIER, see below |

**Documented residual — file-backend join gap**: trixdb-memory join is
23824 ops/s but trixdb-file drops to 9356; sqlite barely notices the
backend difference (51k vs 41k) because its page cache serves probe reads.
Hypothesis: per-probe redb B-tree descent + scan setup costs dominate the
INL probe path on redb, while the memory tree's Arc-shared cursors are
cheap. The point-select path (direct key probe) is unaffected — 2.41x
ahead — so the gap is specific to scan-per-probe shapes. Not fixed in this
program window; the exact next experiment is a probe-cost decomposition
(redb range setup vs per-row visitation) using the commit_probe pattern.

**Program-headline transformation**: at program start joins were 10-100x
behind and writes 12x behind; final state has trixdb ahead or at parity on
4 of 7 durability-matched workloads, with no order-of-magnitude gaps
anywhere. Improvement retention is evidence-based throughout: every
optimization in the tree is backed by a before/after measurement recorded
in this ledger, and measured rejections (validation copy elimination,
merge join performance) are documented as rejections, not claims.


---

## SHIP-READINESS DECISIONS (final, honest, per surface)

Validation state at this writing: 600/600 workspace, 542/542 gated,
TNS lanes green, clippy clean across the workspace. Commit `f62af9c`.

### 1. Disposable fixtures / tests / ephemeral embedded use — **SHIP**

Evidence: the entire correctness suite runs on in-memory engines;
snapshot isolation, statement atomicity, cancellation, bounded memory,
corruption-bounded decode and lease lifecycle are all proven here.
Memory templates (`memory_image` forks) are exercised by forked-template
tests. No known correctness defect exists in this surface.

### 2. Persistent storage (redb file backend) — **SHIP WITH DOCUMENTED LIMITS**

Evidence: recovery matrices pass; commit-ordering WAL validation,
partition lifecycle and destructive-DDL fencing are proven; redb commits
fsync per Immediate durability and the commit pipeline is measured.
Limits a user must know: (a) the file-backend join probe path is ~2.5x
slower than memory-backend for scan-per-probe shapes (documented residual
with decomposition hypothesis — not a correctness issue); (b) redb is a
single-file embedded backend — no replication, no network storage, no
concurrent multi-process access (by design, same as sqlite).

### 3. TNS listener — **NOT YET SHIP for production driver traffic**

Evidence FOR: protocol layer shares tnswire with DbSaci, which passes
real ojdbc11 thin-driver CI lanes; exact EOF protocol, cancellation
responsiveness (71us abort), exact-arity normalization all verified;
40/40 wire end-to-end tests green; the serve example runs a standalone
listener. Evidence MISSING: no real-driver traffic has ever been observed
against trixdb itself — the user's JDBC experiment is the first. Expect
metadata/dictionary gaps (driver startup probes), type-mapping edges and
authentication policy questions (single dev credential). Decision: ship
for evaluation and development use with the known-gaps list; production
driver traffic gates on real-driver evidence — exactly what the parallel
JDBC experiment produces.

### 4. Standalone crates (trixdb-*, tnswire as libraries) — **SHIP-PENDING PUSH**

Evidence: packaging gate PASS — clean-consumer verification builds against
staged standalone artifacts for default and TNS features; version
requirements correct; sybil's CI pins the verified tnswire revision. The
single gate: tnswire is 18 commits and sybil 7 commits ahead of their
remotes — a fresh clone of either remote DOES NOT reproduce the verified
state. Publishing or pushing requires the user's explicit approval
(program constraint). Until then the crates are consumable only as local
sibling checkouts.

### 5. DbSaci (sybil) — **UNCHANGED, INDEPENDENTLY SHIPPED PROJECT**

DbSaci was the donor/consumer validation surface, not a deliverable of
this program. Its own CI lanes (real Oracle drivers, corpus matrices)
govern its readiness. This program's contributions: the typed contract
API landed and is pinned; tnswire improvements (exact EOF, lifecycle
hooks) flow to it automatically once pushed.

### Unresolved requirements (complete list)

1. E9c decode elimination — baselines measured, implementation not done.
   Expected value: scan-heavy shapes (range_scan 0.59-0.97x, aggregate
   already 1.16x) — moderate, since scans are near parity already.
2. Per-statement fixed overhead ~2us — affects point_select (0.38x mem),
   transfer_txn, bulk_insert. Decomposition proven (empty-result floor =
   full point-select cost — ALL overhead, no row work) but the section
   attribution instrumentation was abandoned as low-ROI in the remaining
   window; no single dominant cost exists — it is spread across the
   statement-entry machinery.
3. File-backend join probe cost — hypothesis documented above.
4. J3 merge join — correctness-complete, performance-negative without
   key-streaming scans; retained per spec as infrastructure, never
   claimed as an improvement.
5. E6 residue: real-driver break tests and DbSaci lanes — require the
   real-client harness; the wire is otherwise cancellation-complete.
6. Fallback batch-path inter-row cancel gap (nanoseconds wide, Oracle
   break semantics are best-effort) — documented.
7. Extended matrices for E2/E3 (spec-marked as beyond core).

### Exact next actions if resumed

1. Await user's JDBC experiment results; fix whatever wire/SQL gaps it
   surfaces (highest-value correctness information available).
2. Push gate: user approval to push tnswire (18) + sybil (7) commits.
3. File-backend probe decomposition (commit_probe pattern) → if redb
   scan setup dominates, evaluate probe-side cursor caching.
4. E9c borrowed-decode implementation against the recorded baselines.


### Post-consolidation additions

- Partition-merge pre-check (this commit): per-statement cost 1.97 -> 1.76us.
  The remaining overhead is spread across statement-entry machinery with no
  single dominant section — further reduction is the documented grind, not
  one fix.
- File-backend probe decomposition measurement: simple access paths cost
  the SAME on file vs memory (point 2.71 vs 2.48us; 1-key index count 11.2
  vs 11.0us) — the file-backend join gap is NOT a storage-access penalty.
  It is specific to multi-probe join shapes and needs INL-specific
  instrumentation; hypothesis updated in the residual notes.
