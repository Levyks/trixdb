# review-exec: planner, executor, rowstore, engine

Source review only. No Cargo command, compiler or test was run, so nothing here
is verified by a build.

## Defects found and fixed

- `crates/trixdb-executor/src/scan.rs` (imports; used by `compile_raw_preds`):
  `DataType` was not imported after the move out of `trixdb-sql`. Compile error.
- `crates/trixdb-rowstore/src/mutate.rs` (`display_value`, `unique_violation`):
  the moved helper had taken over the doc comment of `unique_violation`.
  Cosmetic.

## Checked, no defect found

- Module paths, re-exports and Cargo dependencies of the four crates.
- Operator constructor arity between `physical.rs` and `volcano`/`operators`.
- Match coverage of `ExprOp`, `ProgramOp`, `PhysicalPlan`.
- `trixdb-engine` re-exports and the `g16_program` test imports and main call
  signatures against `trixdb-sql`.
- Semantics against `1f7e57a`: access choice order, key range bounds (including
  descending indexes), exact-predicate elimination, NULL keys, sort-walk
  direction, join probe shapes, the index-only count sweep, operator
  construction and filter pushdown into scans.

## Remaining

No known defects in these crates. Limits of the review:

- Type inference and borrow checks were judged by reading; unchanged files
  inside these crates (for example `keyutil.rs`, `partition_runtime.rs`,
  `connect_by.rs` bodies) were checked through their diffs and signatures only.
- `trixdb-sql` owns whether an eliminated sort falls back when a key guard fails
  or a scan spans partitions, and whether its calls into these crates match;
  only the calls in `planner/compiled.rs` and `dml.rs` scan paths were sampled.
- A compiled key operand that never becomes a literal fails the whole key guard
  for that execution; the fallback decides from literals only. This matches the
  previous behavior and is not a regression.
