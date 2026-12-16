# Goal K: IR move and compiled subqueries (source pass)

Scope asked: complete G15, G16 and the related G08.B moves. Source inspection
only. No Cargo, compiler, formatter, test or server command was run. Nothing
here has been compiled.

**G15 and G16 are not complete.** Bound expressions, operator specs and the
evaluator are now IR, subquery bodies compile once per execution, and program
nodes share the operator rules. The planner crate move, the remaining statement
kinds, compile-time access paths, `simple_plan` retirement and property
inference were not done.

## Status by item

| Item | Status |
|---|---|
| Move `BoundExpr`, specs, evaluator to `trixdb-ir` (G08.B, G15.A) | Done, with the D10 gaps below |
| One rule set for expression evaluation | Done |
| Lower subqueries and correlation into the IR once (G15.B, G16.C) | Partial |
| Parser-free logical plan and planner in `trixdb-planner` | Not done |
| Compile the remaining statement kinds (G16.A) | Not done |
| Access paths chosen at compile time with guards (G16.B) | Not done |
| Retire superseded `simple_plan` paths (G16.D) | Not done |
| Property inference (G15.C) | Not done |

## Expressions and specs in the IR (commit `8627ed1`)

- Production path: `expr/bind.rs::Binder` produces `trixdb_ir::expr::BoundExpr`;
  operators evaluate it through `trixdb_ir::expr` and the `VolcanoExpr` impl in
  `trixdb-executor/src/volcano/bound.rs`.
- Moved to `trixdb-ir`: `expr/{mod,eval,coerce,functions,json,mysql,mysql_basic,
  oracle,transform}.rs`, `value.rs` (coercion and arithmetic, from
  `values.rs`), `zone.rs`, `json_spec.rs`, `spec.rs` (from
  `volcano/model.rs`, plus `JoinType`, `FetchWindow`, `FetchCount`), and the
  MySQL `Basic` operation enum (from `trixdb-dialect-mysql`, which keeps the
  spellings and arity).
- Previous owners: the originals are moved or deleted; no re-export was left in
  `trixdb-sql`. `trixdb-sql/src/expr` keeps the AST binder, the builtin registry
  (`builtins.rs`, with the former registry tests) and `ScalarSubqueryCapture`.
- Port: `ScalarSubqueryEval` holds `SubqueryHandle(Arc<dyn SubqueryValues>)`,
  implemented by `executor::ScalarSubqueryEvaluator`. Handle equality is now
  identity; it was a comparison of slot shapes.
- Dependencies: `trixdb-ir` gained `chrono`, `chrono-tz`, `rand`, `regex` and
  `serde_json` (all already locked). `trixdb-sql` lost `chrono-tz` and
  `serde_json`.
- Witness: the existing expression, function and type suites (unrun).

## One set of operator rules (commit `6e0c51d`)

- Path: `execute_program` -> `eval_ir_expr` -> `trixdb_ir::expr::{eval_unary,
  eval_binary}`.
- Previous: `eval_ir_expr` had its own comparison, logic, arithmetic and
  concatenation arms. They are deleted.
- Behavior change in program evaluation: comparisons use SQL comparison rules,
  arithmetic covers every numeric domain, and `AND`/`OR` evaluate both sides, as
  bound expressions already did. `LazyCase` uses `truthy`.
- Witness: `trixdb-engine/tests/g16_program.rs` (unrun).

## Subquery bodies compiled once (commit `f058e2e`)

- Path: `planner/subquery.rs::build_subquery_specs` ->
  `QueryProgram::compile` -> `ScalarSubquerySpec::open` (from
  `AstSubqueryRunner` and `dml.rs::DmlSubqueryEval`) -> `QueryProgram::open`
  with the outer row in `ReadContext::subquery_outer`. LATERAL uses the same
  program in `planner/bind.rs`.
- The binder records a correlated column as `BoundExpr::Outer { index, .. }` in
  a program template; `planner/program.rs::Frame` fills it per open.
- Previous: each outer row re-bound and re-planned the captured syntax tree.
  That remains only for a body the template binder cannot compile (statement
  clock, views, recursive `WITH` and the other uncacheable shapes), and when the
  plan cache is disabled for planned (not DML or LATERAL) subqueries.
- Session slots for planned subqueries are captured once per runner.
- Witness: `program_reuse.rs::compiled_subqueries_match_planning_each_outer_row_from_the_syntax_tree`
  (unrun).

## Limitations and remainder

- D10 is partial. `BoundExpr::eval(row, aggregates)` and the `VolcanoExpr`
  signature still take aggregate values, and planned subquery nodes still carry
  their evaluator instead of reading it from `EvalCtx`.
- The volcano operators remain generic over `VolcanoExpr`, with one
  implementation, and `executor/mod.rs` still names the instantiations.
- Two expression representations remain: `BoundExpr` and the `ExprNode` arena
  of `trixdb_ir::plan`. They now share rules but not shape.
- The planner move is blocked on: `ScalarSubqueryCapture` holding a parser
  `Query` in `LogicalPlan`; `LogicalViewScan` holding `LanguageState`;
  `LogicalLockSpec` using storage lock types; and `physical.rs` building
  executor operators and `LazyScan` values.
- `ScalarSubqueryCapture` still carries the syntax tree, and every open of the
  enclosing program compiles the subquery again (once per execution, not once
  per statement). A nested subquery is recompiled for each row of the level
  above it. Correlation reaches one level, as before.
- The binder, `semijoin.rs`, `rewrite.rs`, `rowid.rs`, `recursive.rs` and
  `pivot.rs` still work on the parser AST.

## Stabilization risks

- Never compiled. Most likely failures are imports left by the mechanical move,
  unused imports under strict lint, and borrow errors in `planner/bind.rs`
  (LATERAL) and `subquery_runner.rs`.
- `Cargo.lock` needs regeneration (workspace and `bench/`), so `--locked`
  commands fail until then.
- Template binding is now applied to subquery bodies for the first time. A
  binder decision that depended on an outer value being a literal would differ;
  the case above is the check to run first.
