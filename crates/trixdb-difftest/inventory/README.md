# Compatibility inventory

This directory is the single machine-readable denominator for each dialect
(permanent parents `OR01`–`OR30` in [ORACLE.md](../../../ORACLE.md) and
`MY01`–`MY34` in [MYSQL.md](../../../MYSQL.md)). One versioned record file is
expected per dialect next to this schema:

- `oracle.json` — Oracle 11g and 23 Free profiles; includes the historical
  `expected-failures.oracle-11.txt` and `expected-failures.oracle-23.txt`
  provenance (the 23 ledger is attributed to Oracle 26ai Free 23.26.4, not
  silently rewritten as a 23 Free observation).
- `mysql.json` — MySQL 8.4 profile.

`inventory` records are authored from source tracing and independent reference
observations. They are not generated from a TrixDB pass/fail count.

Provisional expectations in `crates/trixdb-difftest/corpus/oracle_probes.sql`
are authored from the pinned Oracle 11g/23 manuals, not observed on a pinned
server; the same rule applies to any MySQL manual expectations. Until a real
reference run produces checksummed artifacts, the affected profile remains
`unverified` with blockers, entries keep `evidence: []` and no entry may claim
`Reference verified` or `Qualified`.

## Validate

```sh
# Integrated acceptance: requires BOTH production records oracle.json and
# mysql.json. Fails if either record, a required profile or a required family
# is absent (no silent skip while the other owner is authoring):
python -B review/roadmap/inventory.py check

# Select a single dialect / record while authoring (or for fixture checks):
python -B review/roadmap/inventory.py check --dialect oracle
python -B review/roadmap/inventory.py check --dialect mysql
python -B review/roadmap/inventory.py check --inventory path/to/inventory.json --root path/to/root --schema crates/trixdb-difftest/inventory/schema.json --corpus path/to/corpus
python -B review/roadmap/inventory.py check --root path/to/fixture-root --schema crates/trixdb-difftest/inventory/schema.json

# Derive counts and gaps (same validation logic as check; integrated default
# also fails if either production record is absent):
python -B review/roadmap/inventory.py report --json
python -B review/roadmap/inventory.py report --dialect oracle

# Shared validator self-test (positive both-record fixture, feature-coverage,
# silent-clause, missing family/profile/record negatives, mutation rules):
python -B review/roadmap/inventory_selftest.py
```

`--dialect all` without `--inventory` is the integrated check and always
expects both `crates/trixdb-difftest/inventory/oracle.json` and
`crates/trixdb-difftest/inventory/mysql.json`; a missing record is reported as
a failure, never as a skipped dialect. `--inventory` (or `--root` pointing at a
fixture tree with both records) uses the same validator for both files.

The validator reads `schema.json` (`x-schema-version`, family IDs, required
profiles, trace/source kinds, open-trace kinds, states and dispositions) and
enforces:

- unique entry/source/manual/evidence IDs, required families per required
  profile (`OR01`–`OR30` for `oracle-11g` and `oracle-23free`; `MY01`–`MY34`
  for `mysql-8.4`), and at least one `in_scope` entry per family;
- every declared manual section assigned to an entry of the same profile;
- every corpus case imported by an entry (or explicitly left as a zero-case
  entry with a gap), and every `case_ids` ID existing in that dialect corpus;
- every source reference (`path`, `path:line`, `path#symbol`) existing and its
  symbol present;
- both directions of the source cross-reference: every trace/source surface
  points at a real source file/symbol, every entry is named by at least one
  `source_inventory` surface, all ten source kinds are present, and an
  `unreachable` advertised surface cannot back an entry claiming
  `Implemented` or stronger;
- state promotion: `Implemented`+ needs a reachable `callsite` trace, no open
  trace (`parsed_ignored`, `recorded_only`, `silent_default`, `todo`,
  `unreachable`, `missing_consumer`) and corpus cases; `Tested`+ needs cases;
  `Reference verified`/`Qualified` needs non-empty evidence whose artifact
  exists and matches its `sha256:` checksum, non-empty observations, matching
  `implementation_revision` and `evidence_manifest_revision`, and a profile
  whose reference status is `available` (an unavailable reference cannot be
  promoted);
- non-`in_scope` dispositions (`outside_boundary`, `version_inapplicable`,
  `approved_divergence`) carry `disposition_justification` with reason,
  reference, user-visible behavior, approval and non-empty rejection tests;
- declared historical ledgers import every non-comment ledger line with the
  exact case ID and target suffix (`case@target`) and matching profile;
- duplicate IDs, incompatible evidence revisions, zero observations and
  required MySQL/Oracle profile mismatches are errors.

## Record shape (schema 1.0.0)

Top-level fields: `schema_version`, `dialect`, `implementation_revision`,
`evidence_manifest_revision`, `profiles`, `manual_sections`, `entries`,
`source_inventory`, `ledger_sources`.

- `profiles.<id>` pins release, edition, compatibility, manual revision/url,
  platform, settings, image ref/digest, driver name/build and reference status
  with `probe_command`, `artifact_directory`, `artifacts` and `blockers`.
  `banner`, `digest` and driver `build` remain `null` and `status` stays
  `unavailable` until a real reference runs; blockers are mandatory when
  unavailable.
- An entry has one `profile`, one observable `contract`, `family` (permanent
  parent), `state`, `disposition`, `owner`, `paths`, `manual_section`,
  `source_ref`, `case_ids` (empty with `zero_case: true` for uncovered
  features), `evidence`, `implementation_trace`, `gap`, optional
  `disposition_justification` and `ledger_refs`.
- Shared semantics are represented as separate per-profile entries (for
  example `OR09.date_typed_value.11g` and
  `OR09.date_typed_value.23free`); version-inapplicable surfaces on 11g stay
  explicit with their rejection behavior.
- `implementation_trace` kinds distinguish live consumers (`callsite`,
  `parser`, `builtin`, `dictionary_view`, `codec`, `stored_call`,
  `adapter_command`) from open gaps (`parsed_ignored`, `recorded_only`,
  `silent_default`, `todo`, `unreachable`, `missing_consumer`). A parsed
  clause without a consumer stays open.
- `evidence` items are immutable independent observations (`id`, `kind`,
  release, banner, image digest, driver, command, artifact, checksum,
  implementation and evidence-manifest revisions, non-empty observations).
  Do not create a record for a server that did not run.

Common `paths` labels: embedded execution (`embedded-text`,
`embedded-prepared`, `embedded-unopt`), persistence (`redb`), Oracle wire
(`tns`, `tns-jdbc`) and application clients (`application-clients`), plus the
MySQL protocol labels (`wire-text`, `wire-prepared`, `mysql-wire`, `mysql`,
`mysql-redb`). The validator requires non-empty lower-kebab labels without
restricting future target names.

## MySQL record contract notes

`mysql.json` uses the same schema 1.0.0 and validation rules as `oracle.json`:
`profiles` is an object keyed by `mysql-8.4` (not a list), top-level
`implementation_revision` and `evidence_manifest_revision` replace nested
`implementation`/`evidence_manifest` objects, `manual_sections` declares
section IDs that every entry's `manual_section` references, `source_inventory`
provides the reverse cross-reference and must contain all ten source kinds,
and historical ledgers are declared in `ledger_sources` with every ledger line
imported by an entry's `ledger_refs` (preserving `case@target`). Legacy fields
(`manual`, `reference`, `profiles[].id`, `source_ref` arrays, string
`implementation_trace` items) are not accepted; move profile pins into the
profile object, use a primary `source_ref` string plus structured
`implementation_trace` `{kind, ref}` items, and add `zero_case` (true only when
`case_ids` is empty). Provisional manual expectations are not observations:
keep `evidence` empty and profiles `unverified` with blockers until a pinned
MySQL 8.4 reference run produces checksummed artifacts.

## Negative fixtures

`review/roadmap/fixtures/inventory/positive` passes, and
`positive_integrated` (root layout with both records) passes the integrated
default check. Required failing fixtures:

- `negative_removed_feature` removes one leaf whose corpus case is then
  unimported while its family remains;
- `negative_ignored_clause` claims `Implemented` with a parsed-but-ignored
  clause, no callsite and no cases;
- `negative_missing_family` removes family `OR13`;
- `negative_missing_profile` removes required profile `oracle-23free`;
- `integrated_missing_mysql` has only `oracle.json` in a root layout;
- `integrated_missing_oracle` has only `mysql.json` in a root layout.

`inventory_selftest.py` additionally mutates the positive fixture for every
other mandatory rule.
