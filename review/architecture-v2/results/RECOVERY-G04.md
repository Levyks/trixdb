# Recovery, G03 and G04 progress

This is the opening portion of the [implementation record](THROUGH-G20.md). Follow [RECOVERY](../RECOVERY.md) once. Each box records source implementation. Replace its evidence line with the actual change, production entry points and symbols, previous behavior removed or constrained, and a discriminating observation or test. Cite a run ID or mark the check deferred with a concrete follow-up. Keep partial implementation unchecked. Continue directly into G05.

## Recovery

- [ ] **R1** Remove the disconnected G05–G20 code in a forward commit. Preserve G03, partial G04, docs and independent edits. No public versioned facade remains.
  - Evidence pending. Record the source comparison against `881c72b`, any intentional differences and the recovery commit.

## G03 | [Full specification](../G03.md)

- [ ] **3A** Show denial before unintended effects for session and transaction read-only restrictions. Cover locks, sequences, namespace DDL, pending DML, savepoints and rollback. Separate vendor-specific exceptions from general policy.
  - Evidence pending.
- [ ] **3B** Demonstrate authorization against the correct catalog cut, including live grants, refresh and restart. Validate arguments before effects. Record the applicable DDL pre-commit behavior and its evidence.
  - Evidence pending.
- [ ] **3C** Exercise text, prepared, optimized and forced fallback batches, including zero rows and failures at first, middle and last row. Show the counters that distinguish the paths, allowed commits, retained prior work and successful reuse after denial.
  - Evidence pending.
- [ ] **3D** Exercise nested SQL, routines, trigger work, views, RETURNING and MySQL commands through their real entry points. Check inherited restrictions, effective rights and wire-visible behavior.
  - Evidence pending.

## G04 | [Full specification](../G04.md)

- [ ] **4A** Separate trusted owner, development access, authenticated identity and schema. Cover missing user, role, absent verifier, absent grant, schema switch and restricted view-only access.
  - Evidence pending.
- [ ] **4B** Carry the verified identity into both session factories. Reject a stale or wrong-engine proof and same-name replacement. Show the defined post-login behavior for rotation, account drop, grant changes and historical reads.
  - Evidence pending.
- [ ] **4C** Use one credential policy everywhere. Prove catalog-only defaults, explicit development mode, actual bound address validation, pre-bound sockets, IPv4/IPv6, wildcard refusal, secret redaction and protection-mode behavior.
  - Evidence pending.
- [ ] **4D** Make bootstrap atomic and idempotent. Demonstrate concurrent initialization, recovery after injected failure and preservation of existing roles, non-admin users and passwords.
  - Evidence pending.
- [ ] **4E** Migrate real consumers including facade, network fixtures, examples and both difftest listeners. Show successful login and authorized work, refused login and denied statements on both protocols. Verify default embedded behavior.
  - Evidence pending.

## Verification and continuation

Use the shared [check log](THROUGH-G20.md). Record protocol, runtime, bind policy, principal class, login outcome and statement outcome for observed listener cases. Keep secrets out. Link deferred runs and continue through G20. A clean recovery diff by itself closes only R1.
