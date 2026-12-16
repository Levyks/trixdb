# Production paths

Traces at code revision `e115b7c`, updated where the second round (`round2-ir`, `round2-storage`, `round2-wire`) changed a path, from source reading only. **Nothing was compiled or run.** The [work record](THROUGH-G20.md) is authoritative for item status; symbols below are the ones to re-follow during stabilization. Paths are under `crates/`.

## A. Prepared read and generic query

- **Point and index-range reads.** `Database::session_with` -> `Session::prepare` (`trixdb-sql/src/session/prepared.rs`: parse, `QueryProgram::compile_body`, `QueryProgram::direct_select`, `Validity`) -> `execute_prepared` -> validity rechecked on the pinned cut -> `planner::direct::{execute_snapshot, execute_txn}` -> `trixdb_executor::{read_row_bytes_with, unique_index_row_key, IndexWalk}`. A text statement derives its `DirectPlan` once per cache entry (`planner::direct::compile`). Declared bind types (`prepare_typed`, or an execution whose values would be read as other types) take no direct plan; such an execution is bound again from the parsed statement.
- **Everything else.** `execute_statement` -> `PreparedQuery::plan` -> `planner/program.rs::QueryProgram` (physical plan compiled once per `PlanKey`) -> `planner/compiled.rs::open_query` -> `trixdb_executor::build_query_executor` -> volcano operators -> `QueryCursor::streaming(..).tracked(..).owned_by(..)`.
- **Removed.** Per-execution logical-template instantiation, the thread-local evaluation guard, the materializing simple-select path.
- **Remaining.** Some shapes are still planned from the AST each time; lowering is still in `trixdb-sql`. `prepare` describes a query from its compiled program and probe-plans only queries that have none.

## B. Constrained write and settlement

- `execute_statement` -> `dml::insert_tracked` / `update_tracked` / `delete_tracked` / `merge_tracked` -> `TableWriter` (statement-before, row locks, BEFORE ROW, virtual columns, NOT NULL, CHECK) -> `insert_row_effects_parts` -> `trixdb_executor::publish_visible_row`, `remove_visible_row` or `rewrite_visible_payload` -> rowstore -> AFTER ROW -> `TableWriter::finish` (`verify_written`, `apply_referential_actions`) -> statement-after.
- `UPDATE`/`DELETE`, including their candidate access, compile once per cut in `mutation_program.rs::ProgramSlot`. Array `INSERT` uses the same row effects for trigger-free targets.
- Settlement: `Session::commit_outcome` -> `TxnState::apply_event` -> `CommitSettlement.durable`; `TransactionGuard::commit` copies it. Unknown outcome settles the guard and still returns the error.
- **Client rows.** `RETURNING` outside stored code returns rows from `run_admitted`; a guarded scope refuses `COMMIT` and `ROLLBACK` from stored code. Over TNS, OUT binds are framed for python-oracledb thin only.

## C. Persistence and stored definitions

- Create: `ddl.rs` -> `CreationContext::capture` -> `persist_program_unit` / table and view codecs under `[0x22][kind][schema][0][name]` and the catalog keys -> commit -> `CatalogDiff::from_write_buf` publishes.
- Reopen: `Catalog::load` checks the header, then decodes. MySQL `CALL` -> `Frontend::procedural_entry` -> `execute_admitted_block` -> `routine::resolve_callable` -> `RightsContext::enter` -> `with_language(&unit.creation)` -> `parsed_subprogram` compiled once. A function in a MySQL query goes through `routine::call_function`; triggers through `SessionTriggers::run`.
- Keys and assignment: `values::coerce_column` -> `CoercionPlan` -> `Domain::enforce`; writers and probes -> `Domain::canonical_key`; join and group -> `hash_grouped` / `eq_grouped`; predicates -> `compare_in_domain`; sorts and `MIN`/`MAX` -> the column domain.
- **Upgrade.** `Database::upgrade_catalog` -> `trixdb_engine::upgrade_database_directory` -> `upgrade_catalog_copy`: copies every live partition, verifies records and references, rebuilds row, index and guard keys, reopens, then renames into place. One in-memory transaction.

## D. Embedded API and both wire paths

| Step | TNS | MySQL |
|---|---|---|
| Authentication | `TrixdbCredentialSource` -> `login_ticket` -> O5LOGON -> `open_session` | `authenticate` -> `verify_mysql_native` -> `Engine::check_lease` (`CREATE SESSION`) -> session opened on first use; initial database applied by `USE` |
| Execute | claim -> `Workers::admit` (COMMIT/ROLLBACK unqueued) -> `spawn_blocking` -> `Session::run_cancellable` -> `execute` / `execute_batch_cached` | claim -> `run_worker` -> `run_cancellable` -> `execute` / `execute_current` |
| Fetch and encode | `TypedCursor` -> one `fetch_bounded` per client fetch -> `ColumnEncoder` | `stream_outcome` -> `CreditGate` -> `RowEncoder`; explicit `Eof`/`Failed` |
| Cancel | claim's own `CancelSignal` (statement) or cursor flag (fetch); an idle break reaches nothing | claim's `CancelSignal`; socket EOF via `relay_socket` |
| Worker end | `ActiveWorker` in the closure; `TnsHandle::shutdown` | `ActiveWorkerGuard`; `MysqlHandle::shutdown` |

Embedded: `Database` -> `Engine` -> `Session`; `typed::query_*` -> `query_statement_ref`; `fetch_bounded` and `execute_many_stream` bound memory.

**Remaining.** LOB locators only for compact thin TNS clients; declared bind types reach the binder only when a value would be read as another type; TNS describes raw text while execute renumbers binds (sparse `:2`, `:4` labels may differ); TNS batch errors carry the row only in text.

## E. Dependencies, gaps and deferred checks

Manifest edges against the G08 table:

| Edge | Status |
|---|---|
| storage, ir -> core; planner -> core, ir, catalog; executor -> core, ir, rowstore, catalog, storage; rowstore -> core, storage, catalog, ir; frontends -> core, ir, catalog, sqlparser | As specified |
| servers -> engine, core | As specified; diagnostics, parser helpers and authentication come through `trixdb-engine` |
| facade -> engine, core, optional servers | As specified; storage is a dev-dependency only |

`trixdb-ir` raises `DbError::Function`; only the Oracle renderer numbers it. `.github/workflows/architecture.yml` runs the graph check, every facade feature set and the facade surface test. The graph checker was not run. Epoch 5 of `review/roadmap/graph-exceptions.json` was edited by hand, so module-edge and module-external entries may be stale or missing.

## F. Frontend inventory and origin (G14.A)

`ParsedStatement` (`trixdb-sql/src/parser.rs`) is the parsed value: `original_sql` (source), `statement` (AST), `account` / `extension` / `partition_clause` / `for_update_wait` / `create_hints` (side structures keyed by statement or column name), `bind_layout` (lexical parameters with byte spans) and the frontend's classification. `parse_statement` dispatches once to `trixdb-dialect-{oracle,mysql}::statement::parse`. Spans of the rewritten text reach a client only in parser messages; `trixdb-frontend-support::origin::OriginMap` maps them there.

| Module | Holds | Language split today |
|---|---|---|
| `trixdb-sql/src/parser.rs` | `ParsedStatement` | Closed `Frontend` dispatch only |
| `trixdb-dialect-{oracle,mysql}::{script,binds,statement}`, `trixdb-dialect-oracle::insert_all` | Splitting, procedural entry, bind numbering, markers, heading pins, classification, multitable inserts | Owned by each frontend |
| `trixdb-dialect-oracle::{grammar,ddl,json_clause,partition}`, `trixdb-dialect-mysql::grammar` | Same-language rewrites and fallback parsers | Owned by each frontend |
| `trixdb-frontend-support::{bind,classify,origin,script,lower,ddl}` | Scanners, classification, positions, and the lowering ports | Neutral; each frontend passes its rules |
| `trixdb-dialect-{oracle,mysql}::{functions,lower,table,types}` | Builtin spellings, vendor expression forms, column and constraint lowering | Owned by each frontend |
| `trixdb-dialect-oracle::{outer_join,rowid,pivot}` | `(+)`, `ROWID` and function-index, `PIVOT` rewrites | Oracle; reads relations through `RelationShapes` |
| `trixdb-dialect-oracle::plsql` | PL/SQL parser and interpreter behind `PlsqlHost` | Also reads MySQL stored routines and triggers |
| `ident.rs`, `dialect/mod.rs` | Name folding and the closed dispatch | Delegate to the frontend crates |
| `trixdb-sql` `ddl.rs`, `expr/bind.rs`, `planner/{bind,rewrite,recursive}.rs` | Resolution, persistence, the shared binder, `WITH` and recursion | Read `DialectSemantics` |
| `trixdb-dialect-{oracle,mysql}::dictionary` | Typed virtual relations | Owned by each frontend; `trixdb-sql/src/sysrel/mod.rs` is the `RelationHost` |
| `trixdb-dialect-mysql::{session,variables}` | MySQL session command grammar and system variables | Owned by the frontend; `session/mysql_stmt.rs` runs the commands |
| `trixdb-dialect-oracle::account` | Oracle account and `ALTER SESSION` grammar | Owned by the frontend; `account.rs` in `trixdb-sql` executes |

Traces, from the client's bytes (`Session::execute`, `session/execute.rs`):

| Statement | Oracle | MySQL |
|---|---|---|
| `SELECT` | not a block -> `prepare_execution_with_norm` -> `parse_statement` -> `trixdb_dialect_oracle::statement::parse` -> `execute_parsed_core_with` -> admission and authorization -> `execute_statement` -> `planner` -> executor cursor | `session_command` declines -> `trixdb_dialect_mysql::statement::parse` -> the same execution path |
| `CREATE TABLE` | as above; `preprocess_oracle_ddl` collects hints -> `Statement::CreateTable` -> `ddl::create_table_with_hints(.., original_sql)` -> `stored_text` -> catalog; extension DDL goes to `execute_oracle_ddl_command` | `Statement::CreateTable` -> the same `create_table_with_hints` |
| Session setting | `ALTER SESSION`: `Frontend::parse_account` -> `ParsedStatement::account` -> `execute_account` -> `alter_session` | `SET`: `try_mysql_session_statement` parses with `MySqlDialect` -> `assign_variable`; `SET autocommit` continues to the statement driver |

Anonymous blocks and `CALL` leave the path before SQL parsing (`Frontend::procedural_entry`). Lexical fixtures: `oracle_lexical_fixtures`, `mysql_lexical_fixtures` in `parser.rs`.

Deferred to stabilization: every compile, lint and feature build (default, minimal, redb, tns, tns-smol, mysql, all, wasm32); all test binaries including `integration` and `integration_test_support`; driver clients; live reference runs; G07 measurements; the three round lines. Start with the action named in the work record.
