# Compatibility and release claims

**Pre-release · HOLD.** TrixDB exposes both dialects. Neither has completed live qualification on the current revision. MySQL can be selected explicitly today. Treat primary-dialect readiness as an open engineering requirement. The [roadmap](ROADMAP.md#current-position) tracks the current action.

## Select a profile

| Entry point | Current behavior | Required evidence |
|---|---|---|
| `Database::session()` | Trusted embedded owner with Oracle defaults | [Oracle SQL, PL/SQL, catalog and transaction contracts](ORACLE.md) |
| `Database::session_with(SessionConfig::mysql())` | Trusted embedded MySQL profile, autocommit enabled | [MySQL 8.4 language, modes, roles and application workflows](MYSQL.md) |
| TNS listener | Oracle wire path with Tokio or smol | [TNS and driver matrix](ORACLE.md#tns-clients-and-qualification) |
| MySQL listener | MySQL protocol path | [Text, binary and application matrix](MYSQL.md#stored-programs-and-protocol) |
| Both listeners on one store | Shared catalog and transaction engine | [Cross-dialect reads, writes, rights and restart](ARCHITECTURE.md#shared-database-contract) |

Use authenticated login for untrusted callers. Review [listener restrictions](README.md#listener-authentication-and-transport) before exposing a socket. The embedded default does not select an Oracle server version for qualification.

## What is actually evidenced

The following are local regression entry points, not per-release certifications. Previous local runs are useful for diagnosis. Repeat them at the relevant [checkpoints](AGENTS.md#verification-cadence) on the candidate.

| Surface | Evidence available to reproduce | Still required |
|---|---|---|
| SQL and storage | [Integration suite](crates/trixdb-sql/tests/integration.rs), [facade tests](crates/trixdb/tests), [recovery tests](crates/trixdb-storage/tests) | Live MySQL 8.4, Oracle 11g and Oracle 23 Free on exact builds. Independent histories and crash matrix |
| MySQL wire | [Server tests](crates/trixdb-server-mysql/tests), [malformed execute](crates/trixdb-server-mysql/tests/malformed_execute.rs) | Real drivers, captured protocol comparisons, mode changes, reset, binary metadata, stalled clients and migration workflows |
| Oracle wire | [Tokio](crates/trixdb/tests/network_oracle_thin.rs), [smol](crates/trixdb/tests/network_smol_oracle_thin.rs), [malformed frames](crates/trixdb-server-tns/tests/protocol_fuzz.rs) | Live references, matching driver captures, OCI, interval and LOB paths, hostile-count handling in dependencies |
| Applications | [Python](crates/trixdb/tests/network_python_oracledb.rs), [JDBC](crates/trixdb/tests/network_jdbc.rs), [.NET](crates/trixdb/tests/network_dotnet_odp.rs) | Record exact client versions, executed cases and environment skips. Complete both dialects' CLI, GUI, simulator and ORM workflows |
| Builds and distribution | [CI matrix](.github/workflows/architecture.yml), [release tooling](review/release) | Clean dependency reconstruction, Windows and Linux fixture exchange, feature closure, wasm memory execution, package and consumer checks |

The [case index](crates/trixdb-difftest/CASES.md) and failure ledgers identify comparison inputs. Historical MariaDB fixtures do not qualify MySQL. MariaDB is outside the supported profiles. A matching failure ledger, skipped driver, local golden or deterministic fuzz regression cannot prove vendor equivalence.

## Updating this page

Publish one row per qualified profile, platform and client with the tested revision, vendor and driver versions, settings, path, minimal reproduction, artifact digest, explicit limitations and known differences. Link the underlying [inventory and evidence](QUALIFICATION.md#inventory-and-evidence). Keep unassessed surfaces visible. Advance support claims only after the [release gates](QUALIFICATION.md#integrated-release-checks).
