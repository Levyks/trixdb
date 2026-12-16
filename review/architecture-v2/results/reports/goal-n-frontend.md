# G14 frontends and G08 edges (source pass)

No Cargo, compiler, server, benchmark or graph-checker command was run. All
statements come from reading source. Every regression case is unrun.

## G14.A inventory and source fidelity: partial

Production path of a statement: `session/prepared.rs` ->
`parser::parse_statement` -> one `Frontend::for_dialect` -> Oracle
(`account::parse`, `ddl::parse_oracle_ddl_statement`, `dml::scan_insert_all`,
`ddl::preprocess_oracle_ddl`, `grammar::parse_statements`) or MySQL
(`grammar::parse_statements`) -> `params::scan_statement` for bind slots ->
`headings::pin_headings` -> `ParsedStatement` -> `effects::classify`.

| Extension input | Owner now |
| --- | --- |
| `COMMENT ON`, synonyms, `ALTER SEQUENCE/TABLE`, program units | `trixdb-dialect-oracle/src/ddl.rs` |
| `DEFAULT ON NULL`, storage clauses | `dialect-oracle/src/ddl.rs::preprocess_oracle_ddl` |
| `EXPLAIN PLAN FOR`, `_rowid`, `ORDER SIBLINGS BY`, `FOR UPDATE WAIT`, interval types, `KEEP`, constraint states, partition DDL, sequence clauses | `dialect-oracle/src/grammar.rs` |
| `PARTITION BY RANGE ... INTERVAL ... RETENTION` | `dialect-oracle/src/partition.rs` |
| JSON clauses | `dialect-oracle/src/json_clause.rs` |
| `MOD` keyword, JSON arrow precedence | `dialect-mysql/src/grammar.rs` |
| `CREATE USER/ROLE`, `GRANT`, `ALTER SESSION` | `trixdb-sql/src/account.rs` (not moved) |
| `INSERT ALL/FIRST` | `trixdb-sql/src/dml.rs` (not moved) |
| MySQL session commands | `trixdb-sql/src/session/mysql_stmt.rs` (not moved) |

No `Parsed` value with an extension side structure or origin map exists.

## G14.B frontend ownership: partial

- **Grammar** (commit `e451a46`). Previous owner: `trixdb-sql`
  `parser.rs`, `ddl.rs`, `json_clause.rs`; deleted there, no re-exports.
  Production caller: `parser::parse_statement`. Symbols:
  `trixdb_dialect_oracle::{grammar::parse_statements, ddl, partition,
  json_clause}`, `trixdb_dialect_mysql::grammar::parse_statements`. The
  partition parser lost its unreachable MySQL case-folding branch.
- **Builtins** (commit `ce9be9c`). Previous owner:
  `trixdb-sql/src/expr/builtins.rs` (deleted). Model:
  `trixdb_ir::expr::{Builtin, BuiltinDef, Determinism, common_builtin}`.
  Spellings: `dialect-{oracle,mysql}/src/functions.rs`. Callers:
  `expr/bind.rs` through `Frontend::builtin`; `constraints.rs::validate_check`
  and `ddl.rs::validate_virtual_expr` through
  `Frontend::{is_nondeterministic_call, is_system_value}`.
- **Behavior change:** those two validators used one hardcoded name list for
  both dialects. They now also refuse `SYS_GUID` (Oracle) and `UUID`, `NOW`
  (MySQL), which includes function-based index expressions.
- **Witness:** `functions::tests` in both dialect crates,
  `definition_language::stored_expressions_refuse_the_frontends_nondeterministic_builtins`,
  both grammar test modules.
- **Limitations:**
  - No strictness or effect flags and no signature/return-type model. Nothing
    consumes them yet, so none were added. Planner constant folding does not
    read `Determinism`.
  - Still in `trixdb-sql`: bind scanning (`params.rs`), statement
    classification (`effects.rs`, `parser.rs`), account grammar, `INSERT ALL`,
    MySQL session commands, declared-type mapping
    (`values.rs::convert_data_type`), coercion policy in `expr/bind.rs`,
    builtins bound by special cases in `expr/bind.rs`, and other `Dialect`
    matches in binding and execution.
  - Shared binder and planner call `trixdb_dialect_oracle::json_clause`
    directly (`parse`, `unfold_heading`).
  - Procedural code has no narrow host port.

## G14.C source preservation: not advanced

Stored view, default, check and generated text is still the formatted AST.
Oracle text rewrites (now confined to the Oracle crate) still have no origin
map, so parser error columns can refer to rewritten text. Reserved markers
(`TRIXDB$SIBLINGS`, `TRIX$JSON:`, the `KEEP` respelling, interval type names)
are not rejected when a user writes them: stored definitions are reformatted
ASTs that contain them and are reparsed, so rejection first needs stored
original source.

## G14.D typed virtual relations: not advanced

No filter pushdown. Providers stay in `trixdb-sql/src/sysrel`.

## G08.B/C edges (by reading manifests and imports)

- Dialect crates depend only on core, ir, catalog and sqlparser. The moves
  added no manifest dependency and no cycle: `trixdb-sql` -> dialects ->
  {core, ir, catalog}.
- Planner, executor, rowstore and ir have no parser or frontend imports.
- Commit `13e826f` deletes 26 module exceptions whose source module or
  `json_clause` target no longer exists in `trixdb-sql`, or whose `parser.rs`
  reference is gone, and lowers `max` (`module-edge` 102 -> 78,
  `module-external` 12 -> 10).
- **Not verified:** the checker was not run. Other entries may be stale or
  have changed site counts (the concurrent planner work and earlier
  extractions move them); run `shrink-exceptions` in stabilization. New edges
  `constraints`/`ddl`/`expr::bind` -> `dialect` map to `ir` and should be
  allowed.
- **Remaining violations:** `trixdb-catalog` still declares an unused
  `trixdb-ir` dependency (removal changes `Cargo.lock`). Both servers and the
  facade still depend on `trixdb-sql`; `trixdb-server-tns` still depends on
  `sqlparser`.

## Risks

- Nothing was compiled. The moves were mechanical slices; unused or missing
  imports are the likely errors.
- `parse_oracle_ddl_statement` and `preprocess_oracle_ddl` lost their dialect
  argument; in-tree callers and tests were updated.
- `rules.json` still lists the removed `json_clause` module unit.
