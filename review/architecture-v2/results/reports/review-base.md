# Base crates review (source only, nothing compiled)

Scope: `trixdb-core`, `trixdb-ir`, `trixdb-storage`, `trixdb-catalog`,
`trixdb-dialect-oracle`, `trixdb-dialect-mysql`. No Cargo, compiler, test or
server command was run. Every statement below comes from reading source and from
throwaway text-search scripts.

## Defects found and fixed

| Where | Defect | Fix |
| --- | --- | --- |
| `trixdb-ir/src/lib.rs` `SortSpec` | `plan.rs` `Rel::Sort` and `PlanProperties::ordering` derive `Serialize`/`Deserialize` over `Vec<SortSpec<_>>`, which had neither. | Derive both. |
| `trixdb-ir/Cargo.toml` `serde` | `Plan::schema: Arc<[OutputSlot]>` is serialized without serde's `rc` feature. | Enable `rc` (feature only, no new package). |
| `trixdb-dialect-oracle/src/grammar.rs` `normalize_explain_plan_for` | Calls `word_at`, which stayed private in `partition.rs` after the move. | `partition::word_at` is `pub(crate)` and imported. |
| `trixdb-catalog/src/upgrade.rs` `tag_registry::PROGRAM_UNIT_FIELDS` | Tag 5 (`definition_version`), written by the codec, was not registered. | Registered. |
| `trixdb-dialect-oracle/src/partition.rs` `InitialPartitionClause` | Truncated comment `// h` left by the script move. | Replaced with a doc comment. |

## How far the reading went

- Read in full or nearly: `core` `domain.rs`, `txn_state.rs`, `sqltext.rs`,
  `types.rs`; `ir` `lib.rs`, `plan.rs`, `access.rs`, `controls.rs`, `value.rs`,
  `expr/{mod,eval,transform,builtin}.rs`; `catalog` `catalog.rs`,
  `catalog_codec.rs`, `upgrade.rs`, `principal.rs`, `creation.rs`; both
  dialects' grammar, DDL, function, heading and naming modules.
- Compared by diff against the pre-move source, not reread: `ir`
  `expr/{coerce,functions,json,mysql,mysql_basic,oracle}.rs` and the storage
  changes.
- Not reread: files unchanged since `6e61bfe`.
- Text-search passes for unresolved `use`/path references, cross-crate
  visibility, `Type::member` and struct-field names, and derive bounds. They are
  approximate and do not check types, method resolution or borrows.

## F2 trace: Oracle definition, reopened, invoked from MySQL

1. Create: `trixdb-sql/src/ddl.rs`, the `CreateProgramUnit` arm, captures
   `CreationContext::capture(config)` (dialect, schema, empty-string rule,
   binding settings), rights and owner id.
2. Persist: `trixdb_catalog::persist_program_unit` bumps the definition version
   and writes `encode_program_unit` (`TXPU\x01`, tags 1 creation, 2 rights,
   3 owner, 4 source, 5 version) under `[0x22][kind][schema][0][name]`.
3. Publish: `CatalogDiff::from_write_buf` decodes the staged value.
4. Reopen: `Catalog::load` checks the header, then
   `decode_program_unit_entry` takes schema, kind and name from the key and the
   rest from the value. `decode_creation` restores dialect and settings; the
   compiled slot starts empty.
5. Invoke from MySQL: `Session::execute` -> `plsql::mysql_call_as_block` ->
   `names_stored_unit` -> `execute_admitted_block` (EXECUTE check) ->
   `execute_block` -> `routine::resolve_callable` -> `Frames::enter` ->
   `RightsContext::with_language(&unit.creation)` (the frame's dialect, not the
   caller's) -> `parsed_subprogram` compiles the stored source once.
6. Function in a MySQL query: `routine::lower_query` -> subquery runner ->
   `routine::call_function`, then the same frame entry.

No codec or routing defect was found on this path. MySQL prepared-protocol
`CALL` was not traced. Nothing here was executed.

Codec tags: within every record type (column, index, index column, partition
spec, check, foreign key, dependency, table, view, sequence, program unit,
partition metadata, identity, column extras, table extras, creation, bind
settings, each domain variant) the field tags are unique, and each struct field
is both written and read. Synonym, principal and grant use their own binary
layouts, which also round-trip on reading. Metadata key tags `0x10..=0x22` do
not collide.

## Remaining defects and risks

- `Cargo.lock` is stale: `trixdb-ir` (chrono, chrono-tz, getrandom, rand,
  regex, serde_json), `trixdb-sql`, `trixdb-server-mysql`, `trixdb-server-tns`
  and `trixdb` entries do not match their manifests. `--locked` commands will
  fail until it is regenerated. Not edited here.
- `key_codec::canonical_key_value` now goes through `Domain::canonical_key`,
  which enforces length, precision and scale. It used to check the type family
  only. `trixdb-executor/src/volcano/semi.rs` calls it with expression result
  types, so a value wider than the reported type (for example a `CASE` typed
  from its first branch) would now raise instead of being keyed. Needs a test;
  not changed.
- `trixdb-catalog` still declares an unused `trixdb-ir` dependency.
- Borrow and type errors can only be ruled out by a compiler.
