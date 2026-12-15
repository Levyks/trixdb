# Recovery, G03 and G04 progress

[Supervision rules](../SUPERVISOR.md) · [Remaining implementation](THROUGH-G20.md)

R1 is closed. The other claims from `4562a06` are reopened for independent review. Verify existing work first. The Sonnet recorder appends the four evidence lines in SUPERVISOR.md after Opus acceptance. Split partial claims into notes and keep their parent box open.

## Recovery

- [x] **R1** Remove the disconnected G05–G20 code in a forward commit. Preserve G03, partial G04, docs and independent edits. No public versioned facade remains.
  - Path Forward removal of the five disconnected sprint commits in `566e66c` across the workspace, crates and bench.
  - Previous Kept G03 and the partial G04 sources at `881c72b`. Later implementation changes are separate.
  - Witness `git diff --exit-code 881c72b 566e66c -- Cargo.toml Cargo.lock crates bench` returned 0. No further revert.
  - Review 566e66c independently confirmed in the pre-dispatch repository audit.

## G03 | [Full specification](../G03.md)

- [ ] **3A** Show denial before unintended effects for session and transaction read-only restrictions. Cover locks, sequences, namespace DDL, pending DML, savepoints and rollback. Separate vendor-specific exceptions from general policy.
- [ ] **3B** Demonstrate authorization against the correct catalog cut, including live grants, refresh and restart. Validate arguments before effects. Record the applicable DDL pre-commit behavior and its evidence.
- [ ] **3C** Exercise text, prepared, optimized and forced fallback batches, including zero rows and failures at first, middle and last row. Show the counters that distinguish the paths, allowed commits, retained prior work and successful reuse after denial.
- [ ] **3D** Exercise nested SQL, routines, trigger work, views, RETURNING and MySQL commands through their real entry points. Check inherited restrictions, effective rights and wire-visible behavior.

## G04 | [Full specification](../G04.md)

- [ ] **4A** Separate trusted owner, development access, authenticated identity and schema. Cover missing user, role, absent verifier, absent grant, schema switch and restricted view-only access.
- [ ] **4B** Carry the verified identity into both session factories. Reject a stale or wrong-engine proof and same-name replacement. Show the defined post-login behavior for rotation, account drop, grant changes and historical reads.
- [ ] **4C** Use one credential policy everywhere. Prove catalog-only defaults, explicit development mode, actual bound address validation, pre-bound sockets, IPv4/IPv6, wildcard refusal, secret redaction and protection-mode behavior.
- [ ] **4D** Make bootstrap atomic and idempotent. Demonstrate concurrent initialization, recovery after injected failure and preservation of existing roles, non-admin users and passwords.
- [ ] **4E** Migrate real consumers including facade, network fixtures, examples and both difftest listeners. Show successful login and authorized work, refused login and denied statements on both protocols. Verify default embedded behavior.

## Verification and continuation

Use the shared [check log](THROUGH-G20.md). Record protocol, runtime, bind policy, principal class, login outcome and statement outcome for observed listener cases. Keep secrets out. Link deferred runs and continue through G20. A clean recovery diff by itself closes only R1.
