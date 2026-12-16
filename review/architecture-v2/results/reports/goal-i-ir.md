# Goal I: typed IR and compiled programs for the generic pipeline

Scope asked: G15 and G16 for the generic query pipeline. Source inspection
only. No Cargo, compiler, formatter, test or server command was run; every
test named here is unrun and the changed crates have never been compiled.

**G15 is not done and G16 is partial.** Generic queries are now compiled once
and reused. The expression IR, the evaluator move and the parser-free planner
were not attempted beyond the one item below.

## Item 1: typed IR with checked ids, slots and arenas (not done)

The generic pipeline still uses `LogicalPlan` trees of `BoundExpr` in
`trixdb-sql`. `trixdb-ir::Plan` still covers only point and range access.
SQL comparison and domain rules still live in `trixdb-sql/src/expr`; nothing
was moved or duplicated.

## Item 2: parser-free planner (partial, small)

- Production path: `planner/bind.rs::bind_select` gives each top-level `WHERE`
  conjunct a `ConjunctId`; `extract_scan_pushdown` returns the id of the one
  conjunct a scan took; `access_path::lower_table_scan` reports it and
  `drop_bound_enforced_conjuncts` removes by id.
- Previous: `LogicalConjunct.ast` and `LogicalTableScan.extracted_selection`
  held `sqlparser::ast::Expr`, matched by AST equality. Both fields deleted.
  `logical.rs` and `access_path.rs` no longer import `sqlparser`.
- Witness: the existing `enforcement_elimination` suite (unrun).
- Commit `b0e8b14`.
- Limitations: `LogicalSubqueryBatch` captures still hold parser queries,
  semi-join decorrelation still binds a parser query during lowering, and
  `bind.rs`, `semijoin.rs`, `subquery.rs`, `recursive.rs`, `rewrite.rs`,
  `rowid.rs`, `pivot.rs` and `planner/mod.rs` still use the parser AST.

## Item 3: immutable program, per-call state, volcano operators (partial)

- Production path: `Session::prepare` or the text-cache miss in
  `execute_statement` -> `QueryProgram::compile` (bind with slots, then
  `optimize_logical`) -> stored in the prepared handle or `TextCache` ->
  `PreparedQuery::plan` -> `QueryProgram::open` -> `access_path::lower_query`
  borrowing the program with a `Frame` (binds, runtime slots) ->
  `physical::build_query_executor` -> the same volcano operators, cursors,
  lazy scans, partition pruning and cancellation as before.
- Previous: `CompiledQueryTemplate` was cloned, instantiated node by node and
  re-optimized on every execution (`plan_from_logical_template`,
  `instantiate_logical_query`, `instantiate_plan`, `instantiate_expr` and the
  spec helpers). All deleted.
- Symbols: `planner/program.rs::{QueryProgram, Frame}`.
- Witness: `trixdb-sql/tests/suites/program_reuse.rs` (unrun): one compile and
  one open per execution, parity with a cache-disabled session, clock queries
  stay uncompiled.
- Commit `4c4184b`, tests `805e229`.
- Limitations:
  - The program is the bound logical tree. Join algorithm, access path,
    covering decision and sort elimination are still chosen at every open,
    and a `PhysicalPlan` tree is still allocated per open. There is no
    `GuardedChoice` over compiled alternatives for generic queries.
  - Expressions are copied into operators per open, as before.
  - Statements the binder marks uncacheable (row locks, recursive `WITH`,
    views, `PIVOT`, statement clock, MySQL user and system variables, bound
    `LIMIT`, lateral joins and others) are still planned from the AST on every
    execution. Scalar subqueries are re-planned from their AST by the runtime
    evaluator, as before.
  - Prepare still runs one extra probe `plan_query` for result metadata.

## Item 4: delete obsolete paths, properties, counters (partial)

- Template instantiation deleted (above).
- `StatementEvalGuard` and its thread-local frame deleted
  (`expr/eval.rs`, commit `a1e5f6e`). Only compiled programs produce slots, and
  lowering fills all of them before an operator owns an expression.
  `BoundExpr::eval` no longer reads ambient state, and statements no longer
  copy their binds and slots into a frame.
- Counters: `program_compiles`, `program_uncacheable`, `program_opens` in
  `PlanStats`. There is no per-reason uncacheable or deopt counter.
- Not done: property inference, removal of `simple_plan.rs`.

## Risks

- Never compiled. Most likely failures are borrow and type errors in
  `access_path.rs` (`lower_node` changed from owning to borrowing) and in
  `PreparedQuery::plan`, which consumes the struct inside the locking closure.
- The evaluator now fails with "bind slot out of bounds or unbound" if a slot
  reaches an operator, where the thread-local frame used to resolve it. The
  logical fields lowering reads were enumerated by hand; an expression field
  added to `LogicalPlan` must go through `Frame`.
- `optimize_logical` now runs on slot expressions at compile time;
  `Frame::expr` folds the slot-bearing expressions again after filling, so
  bound constants can still choose an index.
