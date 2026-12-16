# G13 and G14: definition contexts and frontend ownership (source pass)

No Cargo, compiler, server or benchmark command was run. Every statement below
comes from reading source, and every regression case is unrun.

Implementation commit: `581b45b` (merge of `v2` at `9ae5095` plus the finishing
work on top of the checkpoint `b660286`).

## G13.A persisted definition contexts: complete

- **Production path:** DDL (`ddl.rs`: `create_table_with_hints`, `create_view`,
  `alter_add_columns`, `alter_modify_columns`, `alter_column_op`,
  `function_index_column`, `CreateProgramUnit`; `constraints.rs::define`) ->
  `CreationContext::capture` -> `catalog_codec` -> catalog reopen.
- **Consumers:** `dml.rs::compile_insert_program_for_columns` and
  `VirtualColumns::compile`, `constraints.rs::bind_checks`,
  `ddl.rs::evaluate_virtual_columns`, `planner/bind.rs` (views),
  `rights.rs::RightsContext::{enter, trigger_frame}`.
- **Classification:** documented at the top of `trixdb-catalog/src/creation.rs`.
  Language and name scope are captured. Formats and time zone are captured for
  checks, generated columns and expression indexes. Defaults, views and units
  take them from the caller (`config.rs::caller_binding_config`).
- **Previous:** unit values were raw source bytes; the trigger path assumed
  Oracle. Legacy raw values still decode (`decode_program_unit`) as Oracle,
  definer rights, `owner_id` 0.
- **Witness:** `catalog_codec::legacy_program_unit_source_decodes_...`,
  `definition_language::{alter_added_default_..., a_default_uses_the_...}`.

## G13.B resolution, rights, invalidation: partial

- **Implemented:** units parse in their creation language. Definer units and
  triggers resolve in the owner's schema; `AUTHID CURRENT_USER` keeps the
  caller's (`rights.rs::scope_change`). The persisted owner principal id pins
  the definer. Unit nesting is bounded at 64, recursion through SQL at 16
  (`RightsContext::{enter, sql_call}`). View cycles use `view_path`.
  `trigger.rs::header` compiles each trigger header once into
  `ProgramUnitDef::compiled`, discarded with the definition.
- **Design decision:** no dependency list is persisted. Views, defaults, checks
  and unit bodies are compiled from source against the statement's cut on every
  use, so drop/recreate/alter is observed by construction, and a recreated
  compatible table works again (Oracle and MySQL behavior). The checkpoint's
  `Dependency` records rejected such objects permanently and were removed,
  with their hand-written lexical scanner.
- **Gap:** only trigger headers are cached. There is no compiled-definition
  cache keyed by a typed dependency key for unit bodies, views or defaults.
  No `INVALID` status is exposed in the dictionary.
- **Witness:** `definition_language::{a_replaced_or_recreated_trigger_...,
  a_view_recompiles_..., recursion_through_sql_is_bounded}`; existing
  `g03_admission::a_definer_frame_resolves_names_in_its_owners_schema`.

## G13.C nested invocation frame: partial

- **Trace (Oracle definition invoked from MySQL):** Oracle `CREATE TRIGGER` ->
  `persist_program_unit` -> reopen -> `decode_program_unit` -> MySQL `INSERT`
  -> `dml.rs` `TableTriggers::new` -> `trigger::header` ->
  `SessionTriggers::run` -> `trigger_frame` -> `plsql::run_trigger` ->
  `TriggerHost::run` -> `parse_statement` (Oracle) -> `execute_statement` on
  the parent transaction, pinned catalog and cancel token.
- **Restore:** session frames save and restore `NameScope` only
  (`admission.rs::{push_frame, unwind_frames}`); trigger and function hosts own
  their frame stacks.
- **State:** trigger `DBMS_OUTPUT` and `CURRVAL` now reach the session
  (`execute.rs::NestedState`); both were discarded before.
- **Diagnostics:** up to 8 `in definition OWNER.NAME` suffixes, added where the
  error leaves the interpreter or a trigger (`plsql.rs::with_causes`). Only
  `Oracle`, `PlsqlCompile` and `InvalidObject` variants carry them.
- **Gaps:** a MySQL statement cannot call a stored function directly
  (`routine.rs::lower_query` is gated on Oracle, unchanged) and MySQL has no
  `CALL` of these units, so the cross-dialect paths are views and triggers.
  `DBMS_OUTPUT` of a function called from a query is still discarded. A value
  the firing statement itself allocated is not visible to `CURRVAL` in its
  triggers.
- **Witness:** `definition_language::{oracle_trigger_context_persists_...,
  trigger_output_and_failures_...}`.

## G14.A inventory and source fidelity: incomplete

- Lexical cases exist for q-quotes, backticks, escapes, comments, UTF-8 and
  repeated binds (`definition_language`, `sqltext::heading_scan_tests`).
- **Gaps:** no written inventory and end-to-end trace; no `Parsed` value with an
  extension side structure or origin map. The checkpoint's `OriginMap` only
  ever recorded the whole statement and nothing read it, so it was removed.

## G14.B frontend ownership: incomplete

- **Moved:** result headings (`dialect-*/headings.rs`, shared scan
  `core::sqltext::select_item_sources`), infix `MOD` and `FROM DUAL`,
  identifier folding (`naming.rs`), virtual relation names and qualification
  (`relations.rs`), MySQL builtin spellings and arity (`functions.rs`).
- **Removed duplicates:** `trixdb_engine::{Frontend, Invocation}` and
  `parse_{oracle,mysql}_statement`, none of which had a production caller.
- **Gaps, still in `trixdb-sql`:** bind scanning (`params.rs`), Oracle text
  preprocessing and MySQL grammar dispatch (`parser.rs`), DDL lowering
  (`ddl.rs`), statement classification (`effects.rs`), Oracle and most MySQL
  function registries (`expr/functions.rs`), coercion policy (`values.rs`,
  `expr/bind.rs`). Functions have no strictness, determinism or effect model.
  `trixdb-sql` still matches on `Dialect` in shared binding and execution code.

## G14.C source preservation: partial

- No cross-dialect rewriting. MySQL `SET expr` no longer formats the AST and
  reparses it (`mysql_stmt.rs::scalar_of`). Statement source is immutable
  (`ParsedStatement::original_sql`).
- **Gaps:** stored view, default, check and generated text is still the
  formatted AST, reparsed in the same language. Oracle extensions are still
  handled by text rewriting inside the Oracle branch without an origin map.

## G14.D typed virtual relations: partial

- Existing `sysrel` providers give typed columns, projection, rights filtering
  and the statement's catalog cut; naming rules now come from the frontends.
  No code inspects client application names.
- **Gaps:** no filter pushdown; providers and procedural runtime are still in
  `trixdb-sql`, without a narrow host port in a frontend crate.

## Risks and behavior changes

- Nothing was compiled. `v2` calls `CreationContext::capture` and
  `binding_config` without importing `CreationContextExt`; imports were added,
  and the same class of extraction error may exist elsewhere.
- Defaults and views now follow the caller's NLS formats and time zone
  (previously engine defaults).
- Some error messages gain the definition suffix.
- Recursion through SQL deeper than 16 stored functions is refused. The limit
  is chosen for host stack depth and has not been measured.
