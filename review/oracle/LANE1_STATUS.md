# Lane 1 (Core) status, 2026-12-14

Branch `goal2-core`, committed locally, nothing pushed. Work stopped here on request.
Nothing was compared with a real Oracle.

## Done

| Commit | What |
|---|---|
| `b7b4e78` | Exact Oracle `NUMBER` (38 digits) and distinct temporal types |
| `4e23908` | Users, roles, grants, `ALTER SESSION`, `USER`, `SYS_CONTEXT` |
| `0b4c50f` | Password verifiers and `ALTER USER ... IDENTIFIED BY` |

Details and evidence for the first two are in [ACCEPTANCE.md](ACCEPTANCE.md) under "Lane 1".

## Extra, beyond the original task

- **Password verifiers** (asked for during the session): Oracle 11g and 12c, MySQL
  `mysql_native_password` and `caching_sha2_password`. Passwords are never stored.
  `Engine::verify_password` and `Engine::login_user` use them. The MySQL ones are
  unsalted because the protocols require it, so weak passwords are easier to crack
  from the database file.
- Four DDL race tests in `ddl_exit_matrix.rs` now wait for the writer instead of sleeping.

## Verification

| State | Check | Result |
|---|---|---|
| `b7b4e78` | workspace tests, all features | 904 passed, 0 failed, 1 ignored; clippy clean |
| before `4e23908` | workspace tests, all features | 913 passed, 1 failed (sleep race, fixed before the commit); clippy clean |
| `0b4c50f` | `trixdb-sql` tests and clippy only | 1 query-cancellation test failed once, then passed 3 times alone |

**The whole workspace has not been run on `0b4c50f`.** A run was started and stopped on request.

## Missing

### Password authentication (started)
Wire logins still check `TnsOptions` only. Remaining:
1. `tnswire` must accept a stored verifier instead of a plaintext password. Requested from
   lane 2; no reply yet. Requested shape: `CredentialSource::secret_for(user)` returning
   `Secret::Password(String)` or `Secret::Verifier(PasswordVerifier)`.
2. `trixdb-server-tns`: `TnsOptions` names are superusers; other names must be database
   users (open them with `Engine::login_user`); unknown names are rejected.
3. Make the shared `trixdb` password an explicit development option and update the
   network tests in `crates/trixdb/tests`.
4. Record in ACCEPTANCE.md and COMPATIBILITY.md.

For the later MySQL layer: schema-wide (`db.*`) grants are not there yet.

### `READ COMMITTED` and `FOR UPDATE` (design only, no code)
The coordinator allowed editing `trixdb-storage/src/txn.rs`.

- A lock table in storage with shared and exclusive row locks, wait-for deadlock
  detection, and release on commit, rollback and savepoint rollback.
- Under `READ COMMITTED`, after each statement lock the keys it wrote (exclusive) and
  its conflict keys (shared). If a lock is busy or the row changed, roll the statement
  back, wait, refresh the snapshot and run it again.
- The commit coordinator rejects writes to keys locked by another transaction, and
  marks keys as committing until they are published. Snapshot transactions stay
  optimistic.
- `FOR UPDATE [NOWAIT | SKIP LOCKED]` on a single table, locking by row id.
- Errors ORA-00054, ORA-00060, ORA-30006, with a lock wait limit so one thread holding
  two sessions cannot hang forever.
- `ALTER SESSION SET ISOLATION_LEVEL = READ COMMITTED` returns "not supported" today.

Merge note: lane 2 has an uncommitted change to `txn.rs` adding `SIGNAL_PUBLISH` /
`SIGNAL_CHECK` conflict partitions. Row locks must skip those.

### Dictionary and MySQL proof (not started)
- Lazy snapshot-backed `sysrel` providers.
- `USER_` / `ALL_` / `DBA_` / `V$` views (FINISH 4.5), filtered by privilege. Until then
  a restricted user can list other schemas' objects.
- Embedded MySQL proof (FINISH 3): `INFORMATION_SCHEMA`, `SHOW ...`, date types,
  dialect errors, cross-dialect tests.

## Known gaps in what is done
- NLS formats affect `TO_DATE` / `TO_TIMESTAMP` only; `TO_CHAR` format models are unimplemented.
- Time zones are fixed offsets only.
- No column privileges, no `SET ROLE`, only the system privileges the engine checks.
- A user without `CREATE SESSION` gets ORA-01031; Oracle gives ORA-01045.

## Follow-ups outside this lane's task
- `bench check --all-targets` fails in `decode_probe`, `commit_costs` and `count_scan_probe`,
  which still `.await` the now synchronous API.
- `cancel_budget::concurrent_cancel_*` tests are timing-sensitive.
