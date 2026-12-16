# Goal L: planner move and compile-once remainder (source pass)

Scope asked: the G15/G16 remainder listed in `goal-k-ir.md`. Source inspection
only. No Cargo, compiler, formatter, test or server command was run. Nothing
here has been compiled, and every test named below is unrun.

**G15 and G16 are still not complete.**

## Status by item

| Item | Status |
|---|---|
| 1. Parser-free logical plan and planner in `trixdb-planner` | Partial: plan and rewrites moved |
| 2. Nothing re-planned from the AST per execution | Partial |
| 3. Join, access path and sort chosen at compile time with guards | Not done |
| 4. Retire superseded `simple_plan` paths | Not done |
| 5. Property inference and safe rewrites | Not done |
| 6. Finish D10 | Partial: aggregate argument removed |
| AND/OR semantics check | Done, no SQL change found |

## 1. Logical plan and rewrites (commit `abf3c4d`)

- Production path: `planner/bind.rs` builds
  `trixdb_planner::logical::LogicalQuery`, then
  `trixdb_planner::simplify::optimize_logical`, then
  `planner/access_path.rs::lower_query`.
- Previous owners: `trixdb-sql/src/planner/{logical,optimize}.rs`, moved. No
  re-export. `planner/mod.rs` names the instantiations with type aliases.
- Blockers removed: captured subquery syntax and a view's `LanguageState` are
  the associated types of `PlanPayload` (implemented by `SqlPayload`); row locks
  are `LogicalLockSpec { exclusive, wait: RowLockWait }`, converted to storage
  types in `attach_for_update`.
- Limitations: the planner's types name no parser type, but the `trixdb-sql`
  instantiation still carries subquery syntax at run time. The binder,
  `access_path.rs`, `cost.rs`, `physical.rs` and `program.rs` remain in
  `trixdb-sql`.
- Still blocking the rest of the move: `access_path.rs` and `cost.rs` call the
  scan code in `trixdb-sql/src/rowstore/scan.rs` (`LazyScan`, `decide_access`,
  `scan_exactly_enforces`, `partitions_for_scan_controlled`,
  `convert_probe_value`, `UniqueKey`, `ScanOrderKey`), and `PhysicalPlan::Scan`
  holds a live `LazyScan`. Access decisions have to be separated from scan
  execution first (G08 gives planner no rowstore edge). `physical.rs` still
  builds the operators and was not moved.

## 2. Compile once

### Views and locking reads (commit `c71804f`)

- Path: `bind_table_factor` binds a view body with the caller's template flag;
  `bind_query_impl` puts the row-lock request in the program;
  `access_path.rs::lower_query` applies `WAIT n` from the executing statement.
- Previous: both shapes returned "uncacheable" and were planned every time.
- Also fixed: lowering a view body now uses `ctx.rights.definer(owner)`, as
  binding already did. It passed the caller's rights, which subqueries and
  stored functions inside the view were then built with.
- Witness: `program_reuse.rs::view_and_locking_queries_compile_once_and_see_later_rows`.

### Captured subquery bodies and semi-joins (commit `5350e45`)

- Path: `planner/subquery.rs::CompiledCapture`, a field of
  `ScalarSubqueryCapture`, used by `build_subquery_specs`, `DmlSubqueryEval`
  and `semijoin.rs::decorrelate`. Keyed by catalog generation and shared by
  clones of the capture, so nested subqueries no longer recompile per outer row.
- Previous: each open of the enclosing program re-analysed and recompiled every
  capture, and re-derived and re-bound every semi-join.
- Not kept: bodies with no program, and anything built under `disable_cache` or
  `force_base_scan`. A "not decorrelatable" answer is kept.
- Witness: `program_reuse.rs::repeated_executions_reuse_the_compiled_subquery_body`
  (counter `subquery_compiles`).

### Still planned from syntax on each execution

Recursive `WITH` and `LATERAL` (both run operators inside the binder and need
logical operators of their own), system relations, `PIVOT`/`UNPIVOT`,
statement-clock expressions, `FETCH ... PERCENT` and row limits over open
values, temporal arithmetic over parameters, and the other
`template_uncacheable` sites in `expr/bind.rs`. `INSERT`, `MERGE` and DDL
expression binding were not examined in this pass.

## 6. D10 (commit `1ae06d0`)

- `BoundExpr::eval` and `eval_ref` take the row alone. `VolcanoExpr` has
  `eval_group` for post-aggregation expressions, which passes the values through
  `EvalCtx`. All consumers in `crates/` were updated; `bench/` had none.
- Remaining: `BoundExpr::ScalarSubqueryEval` still carries its
  `SubqueryHandle`. Removing it means every operator that evaluates such a node
  (filter, rownum filter, project, semi-join fallback, sort, DML) holds the
  evaluator and supplies it through `EvalCtx`.

## AND/OR semantics

`BoundExpr` evaluation has evaluated both sides of `AND`/`OR` since before the
move to the IR (checked in `7edb2ac^`, `24d8a53^` and `8627ed1^`), so SQL
statements are unchanged. Only `eval_ir_expr` lost its short-circuit in
`6e0c51d`. Its production programs are point reads built by `simple_plan.rs`
(column-to-bind equalities joined by `AND`) and the planner's `IS NOT NULL`
guards, and probe values are canonicalized or rejected before execution, so no
error that was skipped before is reachable. A future program carrying a fallible
right operand would raise it, as the bound evaluator does.

## Stabilization risks

- Never compiled. Likely failures: imports and visibility after the move,
  `PlanPayload` derive bounds, and auto-trait evaluation of the recursive type
  `ScalarSubqueryCapture -> CompiledCapture -> QueryProgram`.
- `Cargo.lock` still needs regeneration from the previous pass.
- View bodies are now bound as templates for the first time. Session values in a
  view body become runtime slots filled from the caller's statement, not baked
  from the view's binding state. Compare a view using session functions, and a
  cross-dialect view, with `disable_cache`.
- The view rights change can alter which calls inside a view are permitted.
- The new tests assume the outer statements reach the compiled-program path
  rather than a `simple_plan` path.
