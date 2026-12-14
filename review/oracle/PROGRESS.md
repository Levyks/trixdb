# Oracle compatibility program — resumable evidence ledger

Legend: `open` `in-progress` `verified` `partial` `unsupported` `blocked` `measured rejection`

## Revisions

| repo | revision | state |
|---|---|---|
| trixdb | `2c2319f` (post section-timing checkpoint) | clean; 600/600 workspace + 542/542 gated green at `6cd7f4f` lineage |
| tnswire | `4b6080d`+ | clean, unpushed ahead of remote |
| sybil | `5d34ec8`+ | clean, unpushed ahead of remote |

## Infrastructure inventory

| resource | state | evidence |
|---|---|---|
| Java JDKs | temurin-17.0.20.1, temurin-25 present under user jdks | dir listing |
| sybil ojdbc11.jar | present at sybil/clients/java/lib/ojdbc11.jar | verified; exact version unconfirmed |
| ojdbc8 21.1.0.0 | NOT yet located — needed (exact version of hanging app) | next action |
| maven | not on PATH | — |
| python oracledb | sybil clients/python probe lineage exists | unverified locally |
| ODP.NET | sybil clients/dotnet probe lineage exists (net10.0) | unverified locally |
| oracle-rs | pure-Rust client, existing trixdb integration tests | in-tree |
| real Oracle container | not yet verified this session; gvenzl/oracle-xe lineage in sybil bench | docker available |
| abstraction.mdc app | C:\Users\Levyks\dev\eletra\eletra.mdcdataintegration\abstraction\abstraction.mdc confirmed (pom.xml, src, Dockerfile, libs) | untouched |
| diagnostic worktree | C:\Users\Levyks\dev\eletra\eletra-mdc-trixdb-wt exists — state not yet inspected | preserve unrelated work |

## Phase ledger

| ID | Requirement | Status | Evidence/next action |
|---|---|---|---|
| P0.1 | ledger artifacts | verified | this file set committed |
| P0.2 | real-driver probe harness | in-progress | inventory above; next: locate ojdbc8 21.1, standalone probe compile |
| P0.3 | differential harness skeleton | open | |
| P1.1 | reproduce ojdbc error hang | open | |
| P1.2 | req_seq/error-framing repair | open | hypothesis recorded below |
| P1.3 | error-then-reuse driver matrix | open | |
| P1.4 | E6 remainder real-client cancellation/EOF/memory/shutdown | open | |
| P2.x | SQL compatibility core | open | known entry points: NOT NULL ENABLE, scalar subqueries, TRUNC(datetime), ROWNUM pagination, DISTINCT alias ordering |
| P3.x | session model | open | |
| P4.x | data dictionary | open | |
| P5.x | JDBC metadata/IDE acceptance | open | |
| P6.x | application acceptance | open | |
| P7.x | PL/SQL staged | open | |
| P8.x | performance obligations | in-progress | see PERFORMANCE.md oracle/ + release/PERFORMANCE.md |

## Wire error-path reconnaissance (P1 pre-work, this session)

Facts established by code inspection (tnswire `4b6080d` lineage):

1. `wire.rs::write_end_of_call_jdbc` documents: "call number (ub1) — **must
   echo the request's TTC seq**". It accepts `req_seq` and `cursor_id` params.
2. `wire.rs::build_error_response_at` — the function used for ALL JDBC/thin
   error responses — hardcodes `req_seq = 0` AND `cursor_id = 0` in its
   `write_end_of_call_jdbc` call. It does not even accept req_seq.
3. `server.rs::write_error_response` receives `req_seq` from callers and uses
   it correctly on the OCI dialect path (`build_error_response_oci`), but on
   the thin/JDBC path delegates to `build_error_response_at`, dropping req_seq.
4. Additional hardcoded zeros in the error frame: end-to-end sequence,
   current-row-number (fine for errors), success iters, DALC fields.
5. The flags field is compact-encoded correctly per an earlier fix (comment
   in code); the 20c+ trailer fields presence is keyed off negotiated TTC
   version — `write_end_of_call_ext` strictness exists for a code path.

Hypothesis (per goal instruction: hypothesis, not predetermined root cause):
ojdbc thin may use the echoed call number to match an error frame to its
outstanding request; a zero echo on a nonzero request sequence could cause
the driver to disregard the frame and await further bytes → the observed
hang. Alternative hypotheses: framing length divergence under the negotiated
12.2 TTC version, missing end-of-response semantics, or cursor-id confusion.
Discriminating experiment: real ojdbc8 21.1 against a listener build with
req_seq echo repaired vs current, plus byte-level capture comparison against
real Oracle error frames (sybil bench infrastructure can capture).

## Session log

- Session 1 (this): read goal-mandated docs (release/README, roadmap/02,03,07
  wire/dialect/semantics). Checkpointed prior performance experiment:
  statement-section timing committed at trixdb `2c2319f` — decomposition
  result: entry 0.07µs / execute_statement ~85-90% / close 0.12µs of the
  ~2µs per-statement floor (memory backend, point select prepared).
  Wrote review/oracle/ artifact set. Next: P0.2 harness + P1.1 reproduction.
