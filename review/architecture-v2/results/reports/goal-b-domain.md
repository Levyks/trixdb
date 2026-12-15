# Goal B: domains and catalog (source pass)

Scope: G10.A, G10.B, G10.C, G11.A, G11.B, G11.D, plus keeping the G11.C copy
covering every record type. No Cargo, compiler, formatter, test or server
command was run. Everything below is source inspection.

Commits on `goal-b-domain`: `614e373` (interrupted checkpoint), `dc2d296`
(merge of v2 `9ae5095`), `c431f41` (completion), `4635864` (upgrade accessor
fix). The merge had one conflict, in `program_exec.rs`; v2's removal of
`pk_equality_plan` was kept.

## G10.A: checked domains

- Path: `CREATE/ALTER/CTAS/VIEW` -> `ColumnDef::visible` / `set_declared` /
  `set_data_type` -> `Domain::from_data_type[_and_declared]` -> stored in
  `ColumnDef.domain`. Reopen: `decode_column` -> `decode_domain` ->
  `ColumnDef::validate_domain`.
- Previous: infallible parse of the declaration on each use, no constructor
  checks. Removed.
- Added in completion: numeric zero stays year zero (the checkpoint mapped it to
  2000); `BINARY(n)`/`VARBINARY(n)` enforce a byte limit; MySQL `DECIMAL(p,s)`
  refuses `s < 0` or `s > p` (`values::decimal_type`); case-insensitive column
  collation is refused; `LengthUnit` derives the traits `Domain` requires; a
  `Result` arm type mismatch in the decimal branch is fixed.
- Witness: `trixdb-core` `domain_tests`, `g10_domain_key.rs`.
- Status: complete, with limitations. Explicit `COLLATE` clauses keep their
  earlier behavior. No DDL path selects `Utf8mb4GeneralCi`. `BINARY(n)` does not
  zero-fill stored bytes. `TEXT`/`BLOB` family size caps are not enforced.
  Duplicate `ENUM` members are not refused. `Text` limits count characters.

## G10.B: one assignment path

- Path: INSERT (literal, bind, default), UPDATE, MERGE, upsert, trigger NEW,
  CTAS, generated column, function-index and ADD COLUMN backfill, MODIFY,
  INSTEAD OF view insert -> `values::coerce_column` -> `coerce_value` ->
  `CoercionPlan::validate` -> `Domain::normalize_input` -> `enforce` -> row and
  key writers. FK cascade only deletes or writes NULL.
- Previous: `coerce_value`, a parsed domain, then `mysql_type::enforce` parsing
  again. `mysql_type::enforce` is deleted. `CoercionPlan` now borrows the column
  domain (no per-value clone or validation).
- Status: complete. `expr::bind::normalize_literal` still parses the
  declaration once per bound literal at bind time, because `BoundExpr::Column`
  carries the text and not the domain.

## G10.C: comparison, hash and keys

- Path: writers, probes, unique/PK guards, FK checks, consistency check and
  index builds -> `ColumnDef.domain.canonical_key` (`TableDef::canonical_pk`,
  `canonical_index`, `canonical_slots`). Probes:
  `rowstore::encode::probe_column_key` / `probe_domain_key`, used by the program
  operators, direct point/range reads, scan analysis and index nested loop.
  Join/group: `Domain::comparison_numeric` / `hash_grouped` / `eq_grouped`,
  opaque hash and equality for non-numeric positions.
- Removed: `key_codec::canonical_column_key` and `canonical_key_tuple`,
  `TableDef::pk_types`/`index_types`, the duplicate probe converter in `scan.rs`,
  and the checkpoint's per-row declaration parsing in `eval.rs`,
  `coerce.rs` and `simple_plan.rs` (binary collation is now the only column
  collation, so raw comparison is the domain order).
- Status: incomplete in two places.
  1. A MySQL `BOOLEAN` column has `DataType::Bool` but stores `Int64` under its
     `tinyint(1)` domain. `executor/volcano/semi.rs` still canonicalizes by
     expression type (`canonical_key_value`), so a semi-join on such a column
     would report a type mismatch. This predates this branch.
  2. The generated property cases G10.C asks for (2^53, 2^63, ±0, descending,
     partial NULL, embedded NUL) were not added beyond the listed tests.

## G11.A: header and tag registry

- Path: any catalog persist -> `upgrade::stamp_header_in_txn`; open ->
  `load_state_checked` -> `check_header_in_txn`. Tags:
  `upgrade::tag_registry` (table fields 12 and 13 added). Domain variant tags:
  `catalog_codec::domain_tags`.
- Previous: ad hoc constants, header written only by the upgrade copy.
- Status: complete. Two first-DDL transactions on a brand-new store both write
  the header key and can raise a commit conflict.

## G11.B: versions, dependencies, provenance, migration

- Path: `persist_table`/`view`/`sequence` increment `definition_version`;
  published state is decoded from the commit write buffer
  (`CatalogDiff::from_write_buf`). Legacy columns migrate once in
  `decode_column` through `Domain::migrate_declared`; without a declaration the
  canonical domain is kept and marked `LegacyUnknown`.
- Dependencies: checks, FKs and partitions are derived in
  `refresh_local_dependencies`; triggers and views are maintained by
  `ddl::sync_dependency` on create and drop.
- Status: incomplete. No edges are recorded for routines or statistics, views
  reaching a table through a synonym or another view are not recorded, and
  nothing consumes the lists beyond persistence. Program units, synonyms,
  grants and comments have no per-object version.
- Witness: `catalog_codec.rs` legacy migration, domain round trip,
  version/dependency round trip.

## G11.D: catalog ownership

- Path: `Database::memory_template` -> `Engine::memory_template_cut` (image and
  catalog pin inside one `begin_with`) -> `MemoryTemplate::fork` ->
  `from_template_child` -> `Catalog::from_pinned_state`.
- Previous: the template shared the parent's mutable statistics store until
  fork time. The cut now copies it.
- `trixdb-catalog` no longer uses `trixdb-ir` in source (`CatalogScope` moved to
  `trixdb-sql`). The Cargo dependency is left in place so `Cargo.lock` stays
  valid; remove both together during stabilization.
- Witness: `g10_domain_key.rs::memory_template_forks_do_not_share_catalog_or_rows`.
- Status: complete. Fork cost was not measured.

## G11.C: copy upgrade (preservation)

- Copies every key of every live partition and stamps the header. It now skips
  the backend's format marker and partition lifecycle records
  (`storage::is_storage_private_key`). Before, a freshly initialized redb
  destination counted as non-empty. Destination partitions are created before
  the copying transaction begins.
- Not verified by execution, and no redb upgrade test was added.

## Risks

- Nothing has been compiled. `upgrade.rs` called a nonexistent
  `CatalogState::sequences` and several other compile errors were found by
  reading, so more may remain.
- `Domain::enforce` now rejects any value outside its domain; the old code
  passed unknown pairs through.
- Outside MySQL, `MODIFY` to a different type now drops the old MySQL
  declaration.
