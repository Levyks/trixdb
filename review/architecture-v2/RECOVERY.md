# Opening work for the continuous run through G20

R1 was completed in `566e66c` and independently confirmed. Never repeat the cleanup. The original findings below describe an older revision. Use the [current supervisor brief](SUPERVISOR.md) for the actual starting point and [opening checklist](results/RECOVERY-G04.md) for G03–G04.

## Why the sprint was reopened

At `0bfc8cb`, the facade and both servers still depend on `trixdb-sql`. None of the eight new crates is in their production dependency graph. Commit `618af97` added 2,650 lines and moved no existing SQL code. A query can still pass an old integration test without touching the claimed replacement. The earlier [sprint report](results/IMPLEMENTATION-SPRINT.md) is a historical inventory of proposed code. Its status labels have been withdrawn.

| Area | Review finding at that revision | Required when its goal comes up |
|---|---|---|
| G03 | Admission runs in ordinary, optimized and nested paths. Evidence is incomplete. | Trace authorization, exercise each path and fix gaps now. |
| G04 | Bind policy and credential fields can disagree. Identity is resolved again after authentication. | Finish the actual handshake, session and bootstrap paths now. |
| G05–G07 | New cache, comparison and measurement types lack production consumers or runnable measurements. | Change the existing caches, runner and benchmark binaries. Capture a fresh pre-G08 baseline after G07. |
| G08–G14 | New crates sit beside the existing implementation. MySQL still consumes Oracle errors in `trixdb-core/src/codes.rs`. | Move real code and callers. Prove the dependency direction and retire the corresponding old owner. |
| G15–G17 | Some operators silently return empty results or NULL. Index scans use a table scan. The new write path lacks existing uniqueness protection. | Preserve working algorithms. Exercise real operators, indexes, guards, undo and error paths. |
| G18–G19 | A second public namespace wraps the original API. The receipt hard-codes durability and query helpers collect all rows. | Replace the API in place. Migrate all callers. Derive receipts from real commit outcomes and bound fetches. |
| G20 | Neither protocol consumes the new stream types. MySQL still drains rows in `session.rs::collect`. | Trace actual socket writes to bounded fetches and show that disconnect settles workers. |

## 1. Completed cleanup

The production source immediately after recovery matches `881c72b`. See R1 in the opening record. Retain subsequent fixes, tests and the sibling changes.

## 2. Close G03 and implement G04

Read [G03](G03.md) and [G04](G04.md) in full. They define the scope. The checklist is a record of evidence. If G04 currently prevents compilation, repair those interfaces before testing G03. Group changes into coherent commits. Finish independent work even if one case is blocked.

Trace the current paths before editing. Check the actual symbols in the checkout.

- Admission starts in `trixdb-sql/src/session/execute.rs`. Follow text, prepared and batch dispatch to `admission.rs`, nested work in `TriggerHost::run` and `block.rs`, and early commands in `mysql_stmt.rs`. Record which implementation is selected. A successful result alone cannot show which path ran.
- For identity, follow `trixdb/src/lib.rs` through listener creation, `trixdb-server-mysql/src/session.rs`, `trixdb-server-tns/src/{lib,backend}.rs` and `trixdb-sql/src/session/account.rs`. Include clients of the server crates that bypass the facade. Inspect the actual sibling protocol contract before designing the proof handoff.
- Make one policy own the fallback material. Validate the bound socket before any bootstrap side effect. Keep trusted embedded access explicit. A wire connection must never acquire embedded-owner access. Represent local development identities and privileges explicitly.
- Bind the proof to the principal and verifier actually checked. Carry the proof from that exchange into session creation. A raw name is insufficient. Use a deterministic test interleaving for rotation or replacement between verification and open. Verify live grants after open. Exercise the public path with a real local client on each protocol.
- If a sibling change is necessary, keep it separately reviewable and reproducible from the pinned base, including the existing heading change. Record the exact dependency revision or portable patch and update desktop setup. Keep sibling changes local. Never record secrets.

## 3. Continue with G05

Record real paths and implementation changes in the opening checklist. Carry the admission and identity cases into the G05 round, and real wire tests into the G20 round. Write down any uncovered behavior as deferred verification. Follow the [three focused rounds](THROUGH-G20.md). Proceed to [G05](G05.md) immediately without waiting for approval or full qualification.
