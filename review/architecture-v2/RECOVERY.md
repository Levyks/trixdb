# Recover the production engine and finish G04

Start here on branch `v2` after the sprint at `0bfc8cb`. This assignment replaces the speedrun instructions and the individual stop points in G03 and G04. Use the [live checklist](results/RECOVERY-G04.md) throughout. G01 and G02 stay closed. Stop at G04. G05 owns the next broad workspace run.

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

## 1. Remove the disconnected changes in a forward commit

Inspect local changes and recent commits first. Preserve the current branch, the roadmap, other people's work and the sibling checkout. Use [desktop setup](DESKTOP.md) only if the dependency needs restoration. The original sprint remains accessible in Git. No reset, clean, history rewrite or force push.

The recovery base is `61100f0` plus the **partial** G04 work in `881c72b`. Keep G04's catalog-only defaults while repairing the implementation. Do not reintroduce development credentials by default.

On a clean checkout with only documentation changes after `0bfc8cb`, review the following range. These five commits contain the G05–G20 prototypes. The last command applies their inverse to the index and working tree for inspection.

```sh
git status --short --branch
git log --oneline 881c72b..HEAD
git diff --stat 881c72b f919194
git revert --no-commit f919194 a1d84be 618af97 6a49afc a66cfb7
```

Check the exit status at each step. If the checkout has other work, inspect the affected paths and remove only the prototype hunks. Never discard later edits or include them in the recovery commit. On the unchanged source tree, `git diff --cached --exit-code 881c72b -- Cargo.toml Cargo.lock crates bench` must show no difference. Review the staged names and diff before committing. Keep the documentation changes. Record the recovery commit separately. Do not spend time making discarded prototypes compile.

## 2. Close G03 and implement G04

Read [G03](G03.md) and [G04](G04.md) in full. They define the scope. The checklist is a record of evidence. If G04 currently prevents compilation, repair those interfaces before testing G03. Group changes into coherent commits. Finish independent work even if one case is blocked.

Trace the current paths before editing. Check the actual symbols in the checkout.

- Admission starts in `trixdb-sql/src/session/execute.rs`. Follow text, prepared and batch dispatch to `admission.rs`, nested work in `TriggerHost::run` and `block.rs`, and early commands in `mysql_stmt.rs`. Record which implementation is selected. A successful result alone cannot show which path ran.
- For identity, follow `trixdb/src/lib.rs` through listener creation, `trixdb-server-mysql/src/session.rs`, `trixdb-server-tns/src/{lib,backend}.rs` and `trixdb-sql/src/session/account.rs`. Include clients of the server crates that bypass the facade. Inspect the actual sibling protocol contract before designing the proof handoff.
- Make one policy own the fallback material. Validate the bound socket before any bootstrap side effect. Keep trusted embedded access explicit. A wire connection must never acquire embedded-owner access. Represent local development identities and privileges explicitly.
- Bind the proof to the principal and verifier actually checked. Carry the proof from that exchange into session creation. A raw name is insufficient. Use a deterministic test interleaving for rotation or replacement between verification and open. Verify live grants after open. Exercise the public path with a real local client on each protocol.
- If a sibling change is necessary, keep it separately reviewable and reproducible from the pinned base, including the existing heading change. Record the exact dependency revision or portable patch and update desktop setup. Keep sibling changes local. Never record secrets.

## 3. Run focused checks on the desktop

Use [VERIFY](VERIFY.md) and the watchdog. Run these against the final relevant code. Reuse a passing result if no inputs changed. A targeted test also compiles its target. Run a separate check where a different configuration or consumer warrants it. Keep commands individual so failures remain visible.

```sh
python -B review/roadmap/check.py root 1800 test --locked -p trixdb-sql --features test-support --test integration -- g03_admission:: g04_auth::
python -B review/roadmap/check.py root 1200 test --locked -p trixdb-server-mysql
python -B review/roadmap/check.py root 1200 test --locked -p trixdb-server-tns --all-features
python -B review/roadmap/check.py root 1800 test --locked -p trixdb --features tns,tns-smol,mysql --test network_auth_readonly
python -B review/roadmap/check.py root 1200 check --locked -p trixdb --no-default-features
python -B review/roadmap/check.py root 1800 check --locked -p trixdb -p trixdb-difftest --all-targets --all-features
```

Register the new `g04_auth` module in `tests/integration.rs` or adjust the filter to its actual name. Check that **both** SQL modules ran. Include additional targeted commands for new tests in other binaries, changed sibling contracts or feature-specific paths. Exercise actual TNS and MySQL requests locally. The facade test above uses TNS. The MySQL wire tests belong in the MySQL server package. Compiling a second runtime does not demonstrate its behavior. Use test-owned loopback fixtures and deterministic failure injection. Do not touch existing containers.

No per-edit workspace sweep, strict Clippy, unrelated formatting or benchmarks. Run the smallest affected checks again after repairs. Report any required unavailable check as open. Never downgrade an assertion, silently skip a target or count a zero-test result. A failed required check leaves the goal open.

## 4. Handoff

Update the [live checklist](results/RECOVERY-G04.md) as each behavior is proven. Check G03 and G04 separately in [the queue](README.md) only when each has evidence for all its requirements. Link the same report from both rows. Leave a precise next action and commit the documentation. No push. No work on G05 in this assignment.
