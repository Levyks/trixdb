# TrixDB compatibility support matrix

This matrix is versioned with the repository. The baseline for the entries
below is the integrated `v2` pre-release tree recorded in
[ROADMAP.md](ROADMAP.md#current-position). Entries marked **Unverified** are
explicitly not release-qualified; they must not be read as passes.

## Database and protocol profiles

| Profile / path | Status | Evidence and minimal reproduction |
|---|---|---|
| Embedded Oracle frontend (memory and redb, text/prepared, optimized/generic) | Verified locally | `cargo test -p trixdb-engine --test integration`, including the Oracle corpora listed in [CASES.md](crates/trixdb-difftest/CASES.md); TNS loopback tests in `crates/trixdb/tests/network_oracle_rs.rs`.
| Embedded MySQL frontend (memory and redb, embedded and wire) | Verified locally | `cargo test -p trixdb-engine --test integration` and `crates/trixdb-server-mysql` suites; corpus inputs in `crates/trixdb-difftest/corpus/mysql`.
| Oracle TNS listener (Tokio and smol runtimes) | Verified locally | `crates/trixdb-server-tns` tests, `network_oracle_rs.rs`, `network_smol_oracle_rs.rs`, `protocol_fuzz.rs`; malformed-frame and hostile-count guards.
| MySQL wire listener | Verified locally | `crates/trixdb-server-mysql` unit/wire tests and `malformed_execute.rs`; raw malformed EXECUTE bodies return protocol errors while the listener remains healthy.
| Real Oracle 11g server | **Unverified** — unavailable | Inputs/ledgers: `crates/trixdb-difftest/CASES.md`, `expected-failures.oracle-11.txt`. No reference run has been recorded; expected results were not generated from TrixDB.
| Real Oracle 23 Free server | **Unverified** — unavailable | Inputs/ledgers: `CASES.md`, `expected-failures.oracle-23.txt`. Reference-server qualification remains open.
| Real MySQL 8.4 server | **Unverified** — unavailable | Inputs/ledgers: `CASES.md`, `expected-failures.mysql-8.txt`. Reference-server qualification remains open.
| Real MariaDB server | **Unverified** — unavailable | MariaDB cases are called out separately in `CASES.md`; no reference-server run has been recorded.

## Clients and tools

| Client / environment | Status | Evidence or exclusion |
|---|---|---|
| `oracle-rs` (workspace TNS client, Tokio and smol) | Verified locally | `network_oracle_rs.rs`, `network_smol_oracle_rs.rs`, `trixdb-server-tns` backend/loopback tests. |
| `python-oracledb` thin | Harnessed locally; **Unverified** when the Python module is absent | `crates/trixdb/tests/network_python_oracledb.rs` runs the probe and reports a skip when `oracledb` cannot be imported; no reference-server run. |
| JDBC Thin (`ojdbc11` 23.5.0.24.07) | Harnessed locally; **Unverified** when Java/JDK is absent | `crates/trixdb/tests/network_jdbc.rs`; skips if `javac`/`java` or the driver jar is unavailable. |
| ODP.NET managed client | Harnessed locally; **Unverified** when .NET/dependency restore is absent | `crates/trixdb/tests/network_dotnet_odp.rs`; local probe directory `crates/trixdb/tests/dotnet_odp`; restore/runtime failures are reported as skips. |
| OCI, DBeaver, DataGrip, vendor simulator, Java/ORM workflows | **Unverified** — unavailable | Not exercised in this environment; no claim is made. |

## Build and transport targets

| Target / feature set | Status | Minimal reproduction |
|---|---|---|
| Native Windows host, workspace default/all features | Verified locally | `python -B review/roadmap/check.py root 1800 test --locked --workspace`; strict Clippy/documented in `ROADMAP.md`.
| Feature matrix: default, minimal, redb, `tns`, `tns-smol`, `mysql`, all-features | Verified locally | `cargo check --locked -p trixdb ...` per feature set as recorded in `ROADMAP.md`; standalone MySQL uses the vendored pure-Rust `flate2` backend documented in `vendor/opensrv-mysql/PATCHES.md`.
| `wasm32-unknown-unknown` minimal memory build and smoke | Verified locally | `cargo check --locked -p trixdb --no-default-features --target wasm32-unknown-unknown`; Node memory create/insert/commit/select smoke recorded in `ROADMAP.md`; wall clock uses a JS `Date.now` shim.
| Native Linux, cross-platform fixture exchange, time-zone/path-encoding matrix | **Unverified** — unavailable | Not exercised in this environment.
| External `tnswire` high-count Execute allocation inside valid packets; vendored `opensrv-mysql` internal panics | **Known upstream/vendor limits** | Server adapters guard counts/panics (documented in `ROADMAP.md`); upstream/vendor sources remain the long-term fix point.

## Precise exclusions and qualification rules

- Embedded differential and golden profiles are not substitutes for running
  the reference servers: rows marked **Unverified** stay open in the release
  gate.
- A skipped client probe is not a pass. Client probes report runtime or
  dependency skips explicitly in the test output.
- Malformed-input and protocol fuzz coverage is deterministic in-process
  coverage with fixed seeds; it is not a long-running external fuzz campaign.
- Full `cargo package` publish verification is blocked until internal crates
  are published in dependency order; staged-consumer packaging and package
  content listing are verified instead.
