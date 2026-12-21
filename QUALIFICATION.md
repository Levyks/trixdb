# Evidence and release qualification

[Roadmap](ROADMAP.md#qualification) · [Claim index](COMPATIBILITY.md) · [Workflow](AGENTS.md#verification-cadence)

A release claim is tied to a revision, profile, platform and execution path. A passing command can still contain skipped clients, missing observations or a matching ledger of failures. Count what actually ran. Keep release status **HOLD** until the entire contract is satisfied.

## Inventory and evidence

Use [MySQL](MYSQL.md) and [Oracle](ORACLE.md) family IDs as permanent parents. Each names a set of obligations. During the baseline create one versioned, machine-readable inventory alongside the [comparison runner](crates/trixdb-difftest) and derive reports from it. Keep raw observations in immutable artifacts with checksums and reproducible commands. Track implementation revision separately from the evidence manifest revision so a documentation-only update cannot be mistaken for a new tested binary. Avoid a second hand-maintained list of completion claims.

1. Pin the exact release, edition, manual revision, platform and server settings. Enumerate documented statements, optional clauses and combinations, types, conversions, operators, builtin overloads, variables, catalog views and columns, error classes, privilege and transaction transitions, stored packages, protocol operations and application workflows. Include syntax rejected by the current parser.
2. Cross-reference source in both directions. Inventory parser branches, explicit refusals, silent defaults, TODOs, unreachable handlers, grammar extensions, advertised variables/capabilities, builtin registries, dictionary rows, codecs, stored calls and adapter commands. Trace each from public input to its effect or documented rejection. A parsed clause with no consumer stays open.
3. Import every corpus case, ledger entry, known discrepancy, application transcript and independent failure. Preserve original IDs, target suffixes and provenance. Add an explicit zero-case entry for every uncovered feature. Map shared semantics to separate profile observations. Reconcile duplicate cases without losing their coverage.
4. Split a family until every leaf has one observable contract, a native reference, required paths and discriminating tests. For every mode or clause include a positive case, boundary, invalid input and a case that distinguishes it from ignoring the feature. Include interactions that change parsing, plans, locking, output or persistence.
5. Require a machine check for duplicate IDs, missing families, unassigned manual sections, unreachable advertised capabilities, missing test IDs, incompatible evidence revisions and zero observations. Run a negative fixture removing a feature from coverage and another silently ignoring a clause. Both must fail. Require a reviewed delta when moving reference versions.

**Campaign 2 inventory review.** Require the production `mysql.json` and `oracle.json` records in the comparison runner's inventory directory. A single-dialect development check may run explicitly. The integrated check must fail if either file, a required profile or a family is absent, even when schema fixtures pass. Exercise each omission in a negative test. Distinguish provisional expectations sourced from manuals from observations made against the pinned servers. Retain zero-case gaps. Use the schema as the authority for record structure and share validation logic between reports and checks.

The following is a conceptual example before any reference has been run. Use the actual inventory schema for persisted records and keep statuses per target.

```json
{
  "id": "MY02.ansi_quotes.identifier",
  "profile": "mysql-8.4",
  "state": "Partial",
  "contract": "Changing ANSI_QUOTES changes double-quoted token interpretation",
  "owner": "trixdb-sql::dialect::mysql",
  "paths": ["embedded-text", "embedded-prepared", "wire-text", "wire-prepared"],
  "case_ids": [],
  "evidence": [],
  "gap": "Compare a fresh parse, a retained handle and reset with the pinned server"
}
```

### State transitions

| State | Minimum evidence |
|---|---|
| Unassessed | Surface identified. No implementation or absence claim yet |
| Missing | Trace identifies the absent or unconnected behavior |
| Partial | Some real behavior exists. Name missing variants, unresolved failures or absent proof |
| Implemented | All specified branches reachable from production callers. Old path removed. Record code, invariant, and a test that detects disconnection |
| Tested | Focused positive, negative and boundary cases pass locally on applicable paths. Include regression output and independent expected values |
| Reference verified | Matched pinned real server observations on every applicable native path. Reviewed every discrepancy and harness limitation. For internal-only behavior supply an independent model or fault oracle with justification |
| Qualified | Repeated on the frozen candidate across required platforms, integration paths and release checks, including the final endurance gates |

Record the highest justified state for each observed path. An aggregate cannot exceed its weakest required leaf. A blocker is a reason alongside the last proved state. A missing client, unknown edition, skipped path, ledger exemption or unavailable server cannot promote it. Invalidate affected evidence when an implementation, dependency, encoding, fixture or setting changes.

Separate disposition from maturity. Record in-scope, outside the [product boundary](ROADMAP.md#compatibility), version-inapplicable, or explicitly approved divergence. Require reason, reference, user-visible behavior, approving decision and rejection tests where applicable. An unsupported feature inside scope is a gap. Any new exclusion requires owner approval. Publish the full denominator, gaps, differences and uncovered interactions. Never infer compatibility percentages from the number of passing SQL examples.

## Differential verification

The [runner](crates/trixdb-difftest/src/main.rs), [case index](crates/trixdb-difftest/CASES.md) and corpus are starting points. Record the exact TrixDB and sibling revisions, build flags, seed, image digest, server banner, edition, driver build, runtime, charset, time zone, locale, modes, schema, privileges, isolation, transaction boundaries and path selection. Remove credentials and private data.

For each step preserve original SQL, bind names, directions, values and types, descriptor names, widths, precision, scale, nullability, native tags, affected and matched counts, generated IDs, ordered warnings, error code/state/phase, result values, transaction effects, final rows and catalog. Compare ordered sequences when order is defined and multisets with multiplicity otherwise. For partial ordering compare tied groups. Use explicit tolerance only for justified approximate types with a discriminating bound. Never flatten NULL, binary data, decimals, dates or intervals into display strings. Compare nondeterminism using documented properties or controlled clocks.

### Reproduction

Use an owned isolated environment with local images only. The managed runner creates and removes its own disposable server and can reset its data. Clear inherited endpoint and admin variables. Never attach to an existing server or container. The examples below use POSIX child-scoped environment syntax. On Windows use an equivalent child environment. Supply an actual absolute JDBC jar path. Verify the observed server identity after startup. A tag alone cannot qualify a release.

```sh
python -B review/roadmap/check.py root 900 run --locked -p trixdb-difftest -- --coverage crates/trixdb-difftest/CASES.md

TRIXDB_MYSQL_DISPOSABLE=1 python -B review/roadmap/check.py root 3600 run --locked -p trixdb-difftest -- --dialect mysql --managed-mysql mysql:8.4 --require-reference --require-targets mysql,mysql-wire

TRIXDB_ORACLE_DISPOSABLE=1 python -B review/roadmap/check.py root 5400 run --locked -p trixdb-difftest -- --dialect oracle --managed-oracle gvenzl/oracle-xe:11 --ojdbc-jar /absolute/path/ojdbc11.jar --require-reference --require-targets memory,memory-prepared,redb,tns

TRIXDB_ORACLE_DISPOSABLE=1 python -B review/roadmap/check.py root 5400 run --locked -p trixdb-difftest -- --dialect oracle --managed-oracle gvenzl/oracle-free:23-slim --ojdbc-jar /absolute/path/ojdbc11.jar --require-reference --require-targets memory,memory-prepared,redb,tns
```

These invocations establish initial coverage. Require nonempty executed counts per requested target. Add `--variants` groups for text, plan, fetch, reopen and wire, and enforce named targets for those runs. Compare no-cache, generic, optimized, full scan, full decode, poisoned projections, index-only, fetch 1/2/17/large and prepared wire paths. Extend the harness where a required variant lacks an implementation. Run simultaneous [mixed-dialect scenarios](ARCHITECTURE.md#shared-database-contract) separately.

Use `--generate` and `--holdout` with disjoint seeds, schemas and shapes. Preserve failures and minimize with `--shrink`. Review reductions against the original symptom. Use `--filter` during diagnosis only. Keep legacy ledgers and their product provenance. Use `--write-ledger` only on an unused output for independent review. `--ledger` checks a known discrepancy set and can pass with failures. Require strict target and signature matching, review fixed and stale rows, and retain original raw evidence. Never regenerate expectations from TrixDB alone.

Classify every difference as engine semantics, frontend, transport, driver, fixture, version, approved divergence or unresolved. A decoder limitation needs independent capture and a second client. A client workaround cannot establish server compatibility. Re-run each fix against the affected real profile and retain a minimal regression.

## Integrated release checks

Run narrow checks during development using [AGENTS.md](AGENTS.md). Before the final runs complete every applicable check below on the proposed release tree. Repeat affected checks after fixes and establish a consistent final evidence manifest.

| Gate | Required evidence |
|---|---|
| Build and ownership | Clean reproducible checkout, both locks, [pinned clean wire library](ROADMAP.md#wire-dependency) with no consumer patch, graph self-test, strict package/module/feature/export checks, formatting, workspace tests, Clippy with all targets/features and warnings denied, rustdoc links, minimum supported compiler |
| Platforms | Native Windows and Linux exchanging verified fixtures, Unicode and long paths, time zones, read-only folders, low disk, interrupted sync, failed cleanup. Exercise default, minimal, redb, Tokio TNS, smol TNS, standalone MySQL and all features. Build wasm32 without defaults and run memory create/insert/commit/select in a supported runner |
| Public API | Compile README and examples from an external consumer. Check authentication, typed binds, errors, rollback, commit uncertainty, cancellation, lifetime, shutdown, persistent reopen, template isolation and resource bounds |
| Faults and models | [Storage matrix](STORAGE.md#fault-matrix), generated transaction histories, lock schedules, failure injection and independent invariants. Verify migration from each prior fixture, backup restore, interrupted cutover and rollback |
| Fuzzing | Seed lexical extensions, binds, stored grammar, IR, planning, numeric and temporal operations, catalog TLVs, rows, keys, resource limits and protocol frames. Mutate valid inputs, test adversarial counts before allocation and preserve minimized seeds. Specify budget and report coverage separately from deterministic regressions |
| Native compatibility | All inventory leaves through reference verification. Repeat all required [MySQL](MYSQL.md) and [Oracle](ORACLE.md) profiles, transports, drivers, applications, mixed histories and diagnostics. Verify actual skips from logs |
| Performance | Full [grid](PERFORMANCE.md#qualification-grid), baseline reconstruction, paired evidence, backend decision, memory ceilings, latency, failure rates and worst regressions. Resolve each regression or record a reviewed tradeoff |
| Distribution | Clean install, dependency and license review, source and package content audit, no embedded credentials or host-specific distribution paths. Exercise [staged packages](review/release/stage_packages.py) and [distribution audit](review/release/audit_distribution.py). Distinguish local staged-consumer checks from registry publication |
| Operational readiness | Document supported configurations, transport restrictions, setup, users, isolation including write skew, limits, recovery, backup, upgrade, cancellation, diagnostics and explicit exclusions. Have a second reproduction from clean inputs. Review design and code, remove dead paths and temporary exceptions, apply fixes, refresh affected evidence |

Freeze a local release candidate with exact source, dependencies, configuration, data manifest, changelog and checksummed artifacts. Record all residual risks and explicit decisions. Verify there are no unresolved correctness, authorization, durability, compatibility or resource defects. Approval to test a candidate does not authorize publishing it.

## Final endurance checks

**The 24-hour soak is the last test in this entire roadmap.** Do not start either endurance run while implementation, cleanup, review, fixes, benchmarks, migration rehearsals, client or vendor work, or any other qualification check is unfinished, failed, skipped or blocked. Do not overlap either run with other work. If an environment is missing, continue other useful work and leave both runs pending.

1. On the frozen candidate, run a dedicated one-hour stress pass on disposable storage. Combine abandoned cursors, long readers, failed logins, DDL churn, hot writers, forks, cancellation, disconnect and retention. Track RSS, allocator and handle counts, pending workers, queue age, pinned snapshots, stalls, disk growth, integrity checks and recovery after interruption. Require predefined bounds, no leaks or silent errors and a successful recovery check as part of this pass.
2. Confirm the same candidate and configuration are unchanged, the stress pass succeeded and the soak is the **sole remaining check**. Run the 24-hour soak with the same monitoring, representative durable traffic and continuous integrity checks. Record start/end, workload, failures and resource trends. An interrupted or incomplete run cannot pass. A necessary code change invalidates the candidate. Requalify it and repeat the final sequence.

After the soak only record evidence, update the supported claims and issue the explicit ship or hold decision. Publication requires separate authorization.
