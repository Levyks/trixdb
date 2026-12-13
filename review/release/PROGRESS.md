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
| A | failed DDL grants next writer the DDL commit path | open | reproducer review/release/probe.rs sections A; fix: private DDL txn + owned admission guard |
| B | snapshots combine incompatible versions (2 schedules) + commit ownership | open | probe.rs split_snapshot; fix: one publication gate protocol |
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
