# Goal M: access decisions and operator ownership (source pass)

Scope asked: the G15/G16 remainder in `goal-l-planner.md`, items (a) to (f) in
order. Source inspection and mechanical edit scripts only. No Cargo, compiler,
formatter, test or server command was run. Nothing here has been compiled, and
every test named below is unrun.

**G15 and G16 are still not complete.** Item (a) is done except for moving the
lowering code itself. Items (b) to (f) were not started.

## Status by item

| Item | Status |
|---|---|
| (a) Access decisions apart from scan execution, operators on the executor side | Done for both; `access_path.rs` has not moved to `trixdb-planner` |
| (b) Join, access path and sort chosen at compile time with guards | Not done |
| (c) Property inference and safe rewrites | Not done |
| (d) Compile the remaining statement kinds | Not done |
| (e) Retire superseded `simple_plan` paths | Not done |
| (f) Finish D10 | Not done |

## Access decisions (commit `ba488b9`)

- Production path: `planner/access_path.rs` calls
  `trixdb_planner::access::{choose_access, partition_bounds, exactly_enforced,
  equality_key_ordering, ordered_access, probe_shapes}`, which return
  `trixdb_ir::access::{AccessPath, ProbeShape}` in canonical key values.
  `trixdb_executor::LazyScan::new` encodes an `AccessPath` into key bytes.
  DML, DDL, constraints, statistics and `simple_plan.rs` take the same route.
- Previous owner and disposition: `trixdb-sql/src/rowstore/scan.rs` (decision
  and execution together) and `executor/inl_access.rs` are deleted.
  Execution is in `trixdb-executor/src/{scan,inl}.rs`. The four `LazyScan`
  constructors are one. `probe_column_key` is now `ColumnDef::probe_key` over
  `trixdb_core::probe_domain_key`.
- The indexed nested loop takes its probe shapes from lowering. It no longer
  builds a predicate and analyses it on the first probe, and its executor has
  no planner dependency.
- Witness: the existing access, join and plan-equivalence suites (unrun).

## Operator construction (commits `3414c0e`, `b618521`)

- Production path: `access_path::lower_query` returns
  `trixdb_executor::PhysicalQuery`; `planner::build_operators` calls
  `trixdb_executor::build_query_executor` with a `BuildContext`.
  `PhysicalScanSpec` names the read; the scan is opened only when operators are
  built.
- Previous owner and disposition: `trixdb-sql/src/executor/` and
  `planner/physical.rs` are moved, with no re-export. Dictionary relations are
  built by the frontend and handed over as `PhysicalPlan::Source`.
  `LogicalSetOpKind` is `trixdb_ir::spec::SetOperator`.
- Witness: `trixdb-executor/src/operators/merge_join_tests.rs` and the planner
  suites (unrun).

## Behaviour changes to check first

- Contradictory bounds now encode an empty range. Before, an index with such
  bounds was passed over for the next one, and a primary-key range could end
  before it started. Results are the same.
- A probe value that is not a key value now reads every row when no other shape
  applies; the join still filters it.
- Counters: a full scan turned into an ordered index walk now counts as an
  index scan (it was counted before the switch). Counting a chunk of join
  matches no longer builds a probe first, so it no longer counts that scan.
- `trixdb-rowstore` and `trixdb-executor` gained `test-support` features,
  enabled by `trixdb-sql/test-support`. Without them the poisoned-slot decode
  was compiled out and `OMITTED_SLOT_POISON` did not exist under the feature.
- Two defects visible by reading were fixed by the move: the join count used
  `SWEEP_SKIPS_PER_KEY` without importing it, and a recycled non-index probe
  scan could be reset as an index scan.

## Remaining

- (a): `access_path.rs`, `cost.rs` and `program.rs` are still in `trixdb-sql`.
  Their remaining ties are `ReadContext` (transaction, partition metadata,
  statistics churn, session controls), the semi-join and subquery builders
  (parser syntax and `LanguageState`), and the dictionary relations.
  `PhysicalPlan` lives in the executor, which the planner may not depend on;
  moving lowering needs the plan in `trixdb-ir` (which would then need
  `TableDef`) and the operator-holding `Source` variant replaced by a spec.
- (b): every open of a program still runs `lower_query`. `AccessPath` and
  `ProbeShape` are the values a compiled choice would hold; the access
  analysis still works on filled-in literals, not on operand slots.
- (c) to (f): unchanged from `goal-l-planner.md`.

## Stabilization risks

- Never compiled, and three large moves. Expect import, visibility and
  unused-item errors in `trixdb-executor` and `trixdb-sql`.
- `bench/Cargo.toml` gained `trixdb-planner` and `trixdb-executor`. The
  lockfiles still need regeneration from earlier passes.
