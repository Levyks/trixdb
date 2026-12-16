# Goal O: compile once (source pass)

Scope asked: the G15/G16 items left by `goal-m-access.md`, in the order (b),
(c), (e), (d), (f). Source inspection and mechanical edit scripts only. No
Cargo, compiler, formatter, test or server command was run. Nothing here has
been compiled, and every test named below is unrun.

**G15 and G16 are still not complete.**

## Status by item

| Item | Status |
|---|---|
| (b) Join, access path and sort chosen once, with guards | Done for `SELECT` programs |
| (c) Property inference and safe rewrites | Partial: one rewrite |
| (e) Retire superseded `simple_plan` paths | Partial: statement materializing path |
| (d) Compile the remaining statement kinds | Partial |
| (f) Finish D10 | Not done |

## (b) One physical plan per program (`088573e`)

- Path: `planner/program.rs::QueryProgram::physical` calls
  `planner/access_path.rs::compile_query` once per `PlanKey` (the plan controls,
  `explain_only`, whether it runs inside an outer row). Every execution calls
  `planner/compiled.rs::open_query`, which fills slots, binds keys, prunes
  partitions and assembles the `PhysicalPlan`. Queries with no program take the
  same two functions.
- Access analysis: `trixdb_planner::access::AccessTemplate` selects
  `AccessPath<usize>` over operand slots with the same selection functions
  `choose_access` uses for literal predicates (generic over the key type).
- Previous owner: `access_path.rs::lower_query`, run per execution over filled
  expressions. Deleted, with `ordered_access` and `PhysicalScanSpec::predicate`.
- Runtime guards:
  - A key that is NULL or not exactly representable: that scan calls
    `choose_access` on the filled predicate, and no sort is elided.
  - Sort elimination requires the driving scan to resolve to one partition.
  - `JoinStrategy::Indexed` keeps a compiled hash alternative; `cost.rs`
    picks per execution from statistics and the bound values.
- Behaviour change: an eliminated sort is no longer pushed through a derived
  table or view. The old walk mapped outer projection positions onto the inner
  table's columns, which could claim an order that did not hold.
- Witness: `program_reuse.rs::one_physical_plan_serves_values_that_hold_and_fail_its_guards`
  (counter `plan_lowerings`).
- Limitations: a plan is not recompiled for changed statistics or cardinality
  (only the hash/indexed choice reacts). One plan is kept per program, so a
  program alternating between two `PlanKey`s recompiles each time. `UPDATE`,
  `DELETE` and the `simple_plan` subquery evaluator still call `choose_access`
  per execution. Semi-join and subquery evaluators are still constructed per
  execution. The compiled tree is `trixdb-sql` code; nothing moved crates.

## (c) Property inference (`2f0163b`, `b308cff`)

- Path: `simplify::optimize_logical` uses `properties::unique_keys` to drop
  `DISTINCT` when the compared columns include the primary key of an
  unpartitioned table (numeric and datetime keys only). Not under row locks.
- Previous owner: none.
- Witness: `program_reuse.rs::distinct_over_a_unique_key_returns_every_row_once`.
- Remaining: no inference of bounds (at most one row), no ordering property on
  the logical tree (sort elimination is still decided in `access_path.rs`), no
  uniqueness through joins, grouping or unique indexes, no required-column
  pruning beyond what the binder derives from syntax.

## (e) `simple_plan` (`c810793`)

- Path: `compile_simple_select` now returns a plan only for a direct point or
  index walk. Other shapes open the compiled program.
- Previous owner: `execute_simple_select` and the `uniquely_bounded` branch in
  `session/execute.rs`, deleted. The fast paths are untouched.
- Witness: existing differential and simple-select suites.
- Remaining: `try_execute_direct_point` (its own `lower_plan` program), the
  direct index range, and `execute_simple_select_with_outer` for subqueries in
  `subquery_runner.rs` and `dml.rs`. The last materializes per outer row; the
  compiled program could replace it, but it would build operators per row and
  that was not judged safe without a measurement.
- A direct point path that declines a value on a text execution has no cached
  program (`session/execute.rs` skips the lookup for `uniquely_bounded`), so
  that execution compiles from the syntax tree. Prepared handles keep one.

## (d) Newly compiled statement kinds

- Dictionary relations, `PIVOT`, `UNPIVOT` (`5aedcbb`, `f6963e6`). Rows are
  read when the plan is opened. Previous: binder marked them uncacheable.
- Recursive `WITH` and `LATERAL` (`58bbf69`). `planner/recursive.rs::{Member,
  RecursiveTable}` hold compiled members; `compiled.rs::{open_block,
  open_lateral}` produce the rows. `LogicalPlan::Materialized` is replaced by
  `WorkingTable`, and `Lateral` is a logical node. Binding executes nothing.
  Previous: `recursive::materialize` and `bind_lateral_join` ran queries inside
  the binder on every execution.
- `SYSDATE`, `CURRENT_DATE`, `LOCALTIMESTAMP`, `NOW()` and `UTC_TIMESTAMP`
  compile to `RuntimeSlot::ClockMicros` (`ce5d547`, a small edit in
  `expr/bind.rs`). This also makes `UPDATE`/`DELETE` programs that read the
  clock reusable.
- Witnesses: `program_reuse.rs::{dictionary_and_pivot_queries_compile_once,
  a_compiled_dictionary_query_sees_later_ddl,
  recursive_and_lateral_queries_compile_once_and_see_later_rows,
  the_statement_clock_is_read_by_each_execution_of_one_program}`.
- Still planned per execution: zoned clocks (`SYSTIMESTAMP`,
  `CURRENT_TIMESTAMP`), `CURDATE`, MySQL `@`/`@@` variables, `ROW_COUNT()`,
  `+`/`-` over temporal parameters, `FETCH ... PERCENT` and row limits over
  parameters, and whatever else sets `template_uncacheable` in `expr/bind.rs`.
  `INSERT`, `MERGE` and DDL binding were not examined.

## (f) D10

`BoundExpr::ScalarSubqueryEval` still carries its `SubqueryHandle`. Unchanged.

## Stabilization risks

- Never compiled. Likely failures: borrow and closure inference in
  `trixdb-planner/src/access.rs` and `planner/compiled.rs`; imports after the
  split; auto traits of the recursive types through `QueryProgram`'s `Mutex`.
- `compiled.rs` mirrors the previous lowering by hand. Compare the access,
  join, plan-equivalence, partition-pruning and `EXPLAIN` suites first.
- A recursive CTE's column types now come from binding its first anchor, not
  from its executed schema. A scalar subquery there is typed as the unsized
  `VARCHAR` placeholder.
- Recursive member errors (column count, names) are now raised at binding.
- The `SYSDATE` slot takes the statement frame's clock, so every block of a
  statement sees one instant.
- `simple_selects` counts fall for sorted unique-key and partitioned-key shapes
  that left the simple path.
- `Cargo.lock` still needs regeneration from earlier passes.
