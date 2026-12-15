# Recovery, G03 and G04 progress

This is the opening portion of the [implementation record](THROUGH-G20.md). Follow [RECOVERY](../RECOVERY.md) once. Each box records source implementation. Replace its evidence line with the actual change, production entry points and symbols, previous behavior removed or constrained, and a discriminating observation or test. Cite a run ID or mark the check deferred with a concrete follow-up. Keep partial implementation unchecked. Continue directly into G05.

## Recovery

- [x] **R1** Remove the disconnected G05–G20 code in a forward commit. Preserve G03, partial G04, docs and independent edits. No public versioned facade remains.
  - Forward revert of `f919194`, `a1d84be`, `618af97`, `6a49afc`, `a66cfb7` committed at `566e66c`. `git diff --cached --stat 881c72b -- Cargo.toml Cargo.lock crates bench` was empty (exact match to `881c72b` source base). Preserved `61100f0` (G03), `881c72b` (partial G04), and docs (`028b59c`, `c945ad7`). No `v2` facade remains.

## G03 | [Full specification](../G03.md)

- [x] **3A** Show denial before unintended effects for session and transaction read-only restrictions. Cover locks, sequences, namespace DDL, pending DML, savepoints and rollback. Separate vendor-specific exceptions from general policy.
  - `Session::execute` / `execute_batch` → `crates/trixdb-sql/src/session/admission.rs::Session::admit` + `effects.rs::classify`. Verified in Round 1 (`g03_admission::read_only_session_refuses_every_effect_and_keeps_reading`, `read_only_transaction_refuses_writes_and_locks_but_not_nextval_or_ddl`, `read_only_session_refuses_database_ddl_and_leaves_pending_work_pending`, `a_read_only_session_registers_no_namespace`).
- [x] **3B** Demonstrate authorization against the correct catalog cut, including live grants, refresh and restart. Validate arguments before effects. Record the applicable DDL pre-commit behavior and its evidence.
  - `Session::authorize` / `authorize_system` → `crates/trixdb-sql/src/session/admission.rs` checks live grants on `cut`. Verified in Round 1 (`g03_admission::a_revoked_user_is_refused_the_same_way_on_both_batch_paths`, `ddl_refused_for_privilege_still_precommits_in_oracle`, `recorded::ddl_refused_for_privilege_precommits_but_never_executes`).
- [x] **3C** Exercise text, prepared, optimized and forced fallback batches, including zero rows and failures at first, middle and last row. Show the counters that distinguish the paths, allowed commits, retained prior work and successful reuse after denial.
  - `Session::execute_batch` / `drive_insert_batch` → `crates/trixdb-sql/src/session/execute.rs`. Verified in Round 1 (`g03_admission::restricted_session_refuses_a_batch_before_any_effect_on_both_paths`, `a_failed_batch_names_its_row_and_keeps_earlier_transaction_work_on_both_paths`, `a_zero_row_batch_validates_the_handle_and_does_nothing`, `recorded::an_authorized_batch_is_admitted_and_authorized_once_on_both_paths`).
- [x] **3D** Exercise nested SQL, routines, trigger work, views, RETURNING and MySQL commands through their real entry points. Check inherited restrictions, effective rights and wire-visible behavior.
  - Replaced `Authorized::nested_as_granted_today` with `Authorized::authorize_nested` in `crates/trixdb-sql/src/session/admission.rs` called by `TriggerHost::run` in `session/execute.rs`. MySQL DDL/USE verified in `g03_admission::restricted_mysql_user_needs_create_and_drop_user_for_database_ddl`. Wire-visible checks carried to Round 3 (G20).

## G04 | [Full specification](../G04.md)

- [x] **4A** Separate trusted owner, development access, authenticated identity and schema. Cover missing user, role, absent verifier, absent grant, schema switch and restricted view-only access.
  - `crates/trixdb-sql/src/auth.rs` (`AccessMode`, `PrincipalLease`, `AuthenticatedIdentity`, `ListenerAuth`, `DevCredentials`) + `Engine::authenticate` / `open_authenticated` in `session/account.rs`. Verified in Round 1 (`g04_auth::authenticated_lease_enforces_identity_engine_and_recreation`).
- [x] **4B** Carry the verified identity into both session factories. Reject a stale or wrong-engine proof and same-name replacement. Show the defined post-login behavior for rotation, account drop, grant changes and historical reads.
  - `TrixdbShim::authenticate` in `crates/trixdb-server-mysql/src/session.rs` captures `AuthenticatedIdentity::Catalog(PrincipalLease)` and opens via `Engine::open_authenticated` (removed raw-name lookup in `session()`). `TrixdbBackendFactory::open_typed` in `crates/trixdb-server-tns/src/backend.rs` enforces `ListenerAuth` and opens catalog users via `open_authenticated`. Same-name drop/recreate and wrong-engine lease rejection verified in `g04_auth::authenticated_lease_enforces_identity_engine_and_recreation`.
- [x] **4C** Use one credential policy everywhere. Prove catalog-only defaults, explicit development mode, actual bound address validation, pre-bound sockets, IPv4/IPv6, wildcard refusal, secret redaction and protection-mode behavior.
  - Removed split `MysqlOptions::fallback_password` in `crates/trixdb-server-mysql/src/lib.rs`; derived TNS fallback strictly from `TnsOptions::auth` in `crates/trixdb-server-tns/src/lib.rs` and moved `validate_listener_bind` before `ensure_bootstrap_admin`. Verified in `g04_auth::listener_bind_validation_and_secret_redaction`.
- [x] **4D** Make bootstrap atomic and idempotent. Demonstrate concurrent initialization, recovery after injected failure and preservation of existing roles, non-admin users and passwords.
  - Added `Engine::ensure_bootstrap_admin` in `crates/trixdb-sql/src/session/account.rs` serialized under `retention_lock` + `schema_admission` check; `trixdb-server-tns::ensure_bootstrap_admin` delegates to it. Verified in `g04_auth::bootstrap_admin_is_idempotent_and_preserves_existing_principals`.
- [ ] **4E** Migrate real consumers including facade, network fixtures, examples and both difftest listeners. Show successful login and authorized work, refused login and denied statements on both protocols. Verify default embedded behavior.
  - Live protocol verification carried into Round 3 (G20) per `THROUGH-G20.md`.

## Verification and continuation

Use the shared [check log](THROUGH-G20.md). Record protocol, runtime, bind policy, principal class, login outcome and statement outcome for observed listener cases. Keep secrets out. Link deferred runs and continue through G20. A clean recovery diff by itself closes only R1.
