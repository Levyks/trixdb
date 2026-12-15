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
- [x] **4B** Carry the verified identity into both session factories. Reject a stale or wrong-engine proof and same-name replacement. Show the defined post-login behavior for rotation, account drop, grant changes and historical reads.
  - Path TNS `TrixdbCredentialSource::resolve` (`trixdb-server-tns/src/lib.rs`) -> `Engine::login_ticket` (`trixdb-sql/src/session/account.rs`, one storage snapshot of principal id and stored verifier) -> tnswire `PasswordVerification` callback (`TicketVerification`) -> `LoginTicket::verify_password` (`auth.rs`) -> `TnsLoginProof::Catalog(PrincipalLease)` carried in `LoginContext.proof` -> `TrixdbBackendFactory::open_typed` (`backend.rs`, no proof or a proof for another name opens nothing) -> `Engine::open_session`. MySQL `TrixdbShim::authenticate` (`trixdb-server-mysql/src/session.rs`) -> `LoginTicket::verify_mysql_native` -> stored identity -> lazy `session()` -> `Engine::open_session`. `Engine::open_authenticated` checks engine id, principal id, credential digest (`password::credential_version` = SHA-256 of the stored verifier record) and `CREATE SESSION` on one pinned cut; `open_development` refuses a name that is a catalog principal under shared schema admission. The session keeps `SessionIdentity` (`session/mod.rs`; Owner, Development, Principal(id)); the commit funnel rule in `session/txn.rs` (`commit`, `commit_txn_inner`, `identity_is_live_under_admission`) and `session/admission.rs` (`identity_is_live`) rolls back and refuses when the principal is gone or replaced. Drop or same-name recreate kills open sessions, grant changes apply at the next statement, rotation affects only later opens, historical snapshots are read with live grants.
  - Previous `Engine::issue_verified_lease`, `Engine::login_user`, `credential_epoch` as `catalog.generation()` and the name re-lookup after the handshake are deleted (no match in `crates`). `Engine::login` remains only as the trusted embedded owner entry, documented as never used by listeners.
  - Witness `trixdb-sql/tests/suites/g04_auth.rs`: `authenticated_lease_enforces_identity_engine_and_recreation`, `same_name_recreation_is_another_principal_at_open_and_for_open_sessions`, `rotation_between_verification_and_open_is_refused_but_unrelated_ddl_is_not`, `login_tickets_are_for_users_with_a_verifier_and_verify_before_leasing`, `live_grants_apply_to_a_historical_snapshot`, `development_identity_never_becomes_a_catalog_session`, `a_dead_principal_can_only_roll_back_and_every_commit_route_rolls_back_and_refuses`, `a_dead_principal_can_roll_back_and_open_cursors_keep_their_snapshot`, `a_development_session_dies_when_its_name_becomes_an_account_and_reset_keeps_identities`; server-tns `the_secret_and_the_proof_come_from_one_read`, `catalog_identity_is_kept_and_never_falls_back_to_an_owner_session`, `development_identity_never_turns_into_a_catalog_session`, `a_login_without_matching_evidence_opens_nothing`, `tests/backend.rs` `catalog_user_lacking_create_session_is_denied_ora_01045`; server-mysql `credentials_are_checked_against_the_user_that_exists`, `catalog_identity_reaches_the_open_and_never_falls_back_to_an_owner_session`, `development_identity_never_turns_into_a_catalog_session`; `trixdb/tests/network_auth_readonly.rs`. Merged run at `cee6925` (log below): `check.py root` trixdb-sql integration 680 passed 0 failed 1 ignored; server-tns 12+11; server-mysql lib 3; network_auth_readonly 4.
  - Review cee6925 (reviewed as a30229a with tnswire 3e90f3e, integrated at cee6925) REV-G04A, Opus accepted
- [ ] **4C** Use one credential policy everywhere. Prove catalog-only defaults, explicit development mode, actual bound address validation, pre-bound sockets, IPv4/IPv6, wildcard refusal, secret redaction and protection-mode behavior.
- [x] **4D** Make bootstrap atomic and idempotent. Demonstrate concurrent initialization, recovery after injected failure and preservation of existing roles, non-admin users and passwords.
  - Path `Engine::ensure_bootstrap_admin` (`session/account.rs`) -> `AccountStatement::BootstrapAdmin` (`account.rs`, not parser-reachable) -> `account::apply` under exclusive schema admission (existing user is a no-op, role or reserved name is `NameConflict`, absent creates the user and grants DBA) -> one `commit_ddl_private`. `Database::ensure_bootstrap_admin` (`trixdb/src/lib.rs`) and `TnsOptions.bootstrap_admin` (`trixdb-server-tns/src/lib.rs`) delegate to it.
  - Previous The two separate two-commit routines (engine and facade `CREATE USER` then `GRANT DBA`) and the bootstrap use of `retention_lock` are deleted; `retention_lock` itself remains for retention only.
  - Witness `g04_auth.rs`: `bootstrap_is_one_physical_commit` (physical commits delta 1, none for an existing user), `bootstrap_failure_at_any_commit_leaves_the_administrator_whole_or_absent` (Nth-commit and lost-acknowledgement fault points, reopen, retry), `bootstrap_retry_on_the_same_engine_after_a_refused_commit`, `concurrent_bootstrap_initializers_both_succeed_and_exactly_one_creates` (barrier), `bootstrap_keeps_existing_identities_and_never_elevates`, `bootstrap_admin_is_idempotent_and_preserves_existing_principals`; `network_auth_readonly.rs` `bootstrap_admin_creates_once_and_preserves_rotated_password_across_reopen` and `database_ensure_bootstrap_admin_is_idempotent`. Same merged run at `cee6925`.
  - Review cee6925 (reviewed as a30229a with tnswire 3e90f3e, integrated at cee6925) REV-G04A, Opus accepted
- [ ] **4E** Migrate real consumers including facade, network fixtures, examples and both difftest listeners. Show successful login and authorized work, refused login and denied statements on both protocols. Verify default embedded behavior.

## Reviewed, awaiting merge

These checkpoints stay unchecked until their branches are integrated and the evidence lines can cite the merged revision.

- 4A: review accepted on branch `eng-g04-policy` (G04-W2 `2ca57ab`); waits for merge.
- 3A and 3C: REV-G03A accepted at `4fc24ce` (G03-W1); waits for merge.

## Verification and continuation

Use the shared [check log](THROUGH-G20.md). Record protocol, runtime, bind policy, principal class, login outcome and statement outcome for observed listener cases. Keep secrets out. Link deferred runs and continue through G20. A clean recovery diff by itself closes only R1.
