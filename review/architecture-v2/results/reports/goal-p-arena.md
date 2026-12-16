# Goal P: arena IR (source pass)

Scope asked: all of G15 (G15.A-C), starting with an expression arena. Source
inspection and mechanical edit scripts only. No Cargo, compiler, formatter, test
or server command was run. Nothing here has been compiled; every test is unrun.

## Arena migration (branch `g15-arena`)

Source pass, never compiled. The "not built" and "Arena design" text below
predates this branch.

### Done

- `trixdb-ir/src/expr/arena.rs`: `BoundExpr(Vec<ExprNode>)`, postorder, root
  last, one representation. `ExprRef<'a>` is a borrowed subtree slice;
  `node()` returns `ExprKind<'a>` by value with the old variant and field names,
  every scalar field a reference. `ExprList` and `Arms` allocate nothing when
  iterated through `iter()`. Children are back offsets; there is no `args` side
  vector, so appending rewrites nothing.
- `BoundExpr` kept as the owned name. Constructors are `BoundExpr::binary(..)`
  and the like; recursive helpers take `ExprRef` or `impl Into<ExprRef>`.
- Walkers, evaluator, builtins, planner, executor, frontends, `trixdb-sql` and
  the g07 bench are moved. `git grep -E "BoundExpr::[A-Z]"` is empty.
- `VolcanoExpr` has an associated `Shape<'a>` view (`VolcanoShape`) for the
  join residual walk.

### Next

1. `cargo check` (all targets, all features, `bench/` too) and fix the errors.
   Expect mostly `&T` versus `T` in match bindings (`*index`, `.clone()`),
   `ExprRef` passed where `&BoundExpr` is wanted (widen the parameter, or
   `to_expr()`), `.as_ref()`/`.as_deref()` on children that are already
   `ExprRef`, borrows of a temporary `node()` in `let ... else`, and missing or
   unused imports of `ExprKind`/`ExprRef`.
2. Then `trixdb-ir`, `trixdb-planner`, join, DML subquery and `plan_rewrites`
   tests. `ExprRef` Debug output must match the old tree's.
3. Profile evaluation: `node()` builds a view per node visit.

### Not done from the design

`ty` and `span` on nodes, typed ids, and slot ids (relations follow-up).

**G15 is not complete and the arena was not built.** No box was checked. Only two
safe rewrites (part of G15.C) landed, in `d37b4c8`. The assigned expression
migration was not started: it touches about 860 sites in some 35 files, and this
pass did not judge that it could finish it as one coherent commit, so it left the
boxed representation whole instead of committing two.

## Landed

- Path: every caller of `simplify::optimize_logical`.
- `trixdb-planner/src/nulls.rs::{rejects_nulls, reduce_outer_joins}`: a filter of
  a selection that cannot hold over the null-extended side of a `LEFT`, `RIGHT`
  or `FULL` join narrows the join type. Joins with `USING`/`NATURAL` key pairs,
  and everything below them, are left alone. `ON` predicates of enclosing inner
  joins are not used as evidence.
- `properties::unique_keys`: grouping columns (exact types, plain columns) and
  `DISTINCT` rows are keys; an aggregate without grouping has at most one row.
- Previous owner: none.
- Witnesses: `trixdb-planner` `nulls::tests`, `trixdb-sql`
  `tests/suites/plan_rewrites.rs`.
- Effect to expect: reduced joins become eligible for inner-only strategies,
  reordering and pushing filters to the right input, so `EXPLAIN` text and
  unordered row order may change. A right-join candidate keeps its bind-time
  merge-join rejection.

## Arena design (not implemented)

- `trixdb-ir`: `Expr { nodes: Vec<ExprNode>, args: Vec<u32> }`, postorder with
  the root last. `ExprNode { op: Node<ExprId>, ty: DataType, span: Span }`.
  Children are stored as offsets back from the parent, so joining two arenas
  appends without rewriting nodes.
- Consumers read `ExprRef<'a> { nodes, args, at }`; `ExprRef::node()` returns
  `Node<ExprRef<'a>>` by value, with argument lists as a borrowing iterator, so
  evaluation allocates nothing.
- Typed ids: `ExprId`, `SlotId`, `ParamId`, `AggregateId`, `SubqueryId`, built
  through checked constructors. The binder stamps spans from
  `sqlparser::ast::Spanned`.
- `map_bound_children`, `child_exprs`, `collect_*`, `shift_bound_columns`,
  `materialize_sequence_refs` and `strip_subquery_conjuncts` become one generic
  rebuild and one generic walk; do those first.
- Order: ir (`mod`, `transform`, `eval`, `functions`, `json`, `mysql`,
  `oracle`, `builtin`, `coerce`), frontend lowering ports, `expr/bind.rs`,
  `planner/bind.rs`, `trixdb-planner`, `compiled.rs`, executor, `dml.rs` and the
  remaining callers. One commit.
- Relations follow: `Plan { nodes, exprs, root, schema, deps }`, slot ids
  replacing input positions, offsets assigned in lowering.

## Exact remainder

- G15.A: all of it.
- G15.B: `ScalarSubqueryCapture` still holds a parser `Query` and compiles per
  execution; semi-join decorrelation and uncacheable subquery shapes still read
  the syntax tree; no per-family verifiers.
- G15.C: no nullability, ordering, bounds, effect or required-column property on
  nodes; no predicate movement in the logical tree; no uniqueness through joins
  or unique indexes; volatility and possible failure exist for builtins only.

## Risks

- Never compiled.
- Null rejection relies on each operator it lists returning NULL for NULL input,
  and on `NullBehavior::Strict` being accurate for builtins. Check the
  `plan_rewrites`, join, `(+)` and plan-equivalence suites first.
