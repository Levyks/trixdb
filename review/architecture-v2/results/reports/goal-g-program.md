# Goal G: programs and access operators (source pass)

Scope: G15.A-C, G16.A-D and one G10.C defect. No Cargo, compiler, formatter,
test or server command was run. Everything below is source inspection, and
every test named here is unrun.

**None of the seven G15/G16 items is complete.** This pass moves one operator
(index range) onto the typed program spec and its owning crate, hardens the IR
verifier and fixes defects found on the way. It does not compile the generic
query pipeline.

Commit: the single commit that adds this report on `goal-g-program`.

## G16.B/C/D: index range replaces the `DirectIndexRangeSpec` walk (partial)

- Path: cached simple SELECT -> `compile_simple_select` ->
  `build_direct_index_range_spec` -> `trixdb_planner::choose_index_range` ->
  `RangeProgram` (stored in the plan) -> `execute_fast_{snapshot,txn}` ->
  `try_execute_direct_index_range` -> `trixdb_executor::IndexWalk::bind` ->
  `collect_index_range` (constant LIMIT) or `IndexRangeExec` (lazy) ->
  `SimpleRowDecoder` (selective decode, typed residual, projection).
- Previous and disposition: `build_index_range_bounds`, `SimpleIndexExec` and
  the bounded walk in `simple_plan.rs` are deleted; the walk now lives in
  `trixdb-executor/src/index_range.rs`. The planner's separate
  `extract_index_range` and the executor's materializing `IndexRange` arm are
  deleted; lowering and `execute_program` use the same selection and walk.
- `ProgramOp::IndexRange` now holds `RangeProgram` (bounds, direction, NULL
  skip). The unused `covering` flag is gone.
- Fixed on the way: the interpreted `IndexRange` evaluated its residual against
  the projected row; an unrepresentable probe now deoptimizes to a scan instead
  of failing.
- Witness: `g10_g16_access.rs` (streaming resume, reverse, NULL and
  contradictory bounds), `g16_program.rs`.
- Limitations: the cached plan stores `RangeProgram` plus SQL operands, not an
  `Arc<Program>`, because the residual is still evaluated by SQL comparison
  rules that the IR evaluator does not implement. Index range never reads
  index-only (it did not before either). Partitioned tables still use the scan
  path.

## G15.A/C: verifier and properties (partial)

- `verify_plan` now rejects forward or self expression references, relational
  cycles, `Outer` at depth 0, duplicate output slots and ragged `VALUES`.
- `infer_expr_props`: `IS NULL` no longer claims to reject NULL; arithmetic and
  unary operators record possible failure; `AND`/`OR` combine null rejection.
- `eval_ir_expr` returned the current row's column for an `Outer` reference; it
  now returns `Unsupported`.
- Planner key extraction requires the probe side to be constant-like, so
  `pk = other_column` no longer lowers to `PkGet`.

## G16.D: placeholders removed

`ProgramOp::{HashJoin, MergeJoin, LookupJoin}` are deleted. No executor arm ran
them and lowering dropped the join's `ON` predicate and keys.

## Latent defects fixed in the cached simple path

A comparison between two columns (`code > other`, `id = other`) could be chosen
as a point key or range bound and then failed with "column operand in point key
lookup". `column_probe` admits only literals and binds, and such an equality no
longer counts as proving a unique bound.

## Compile errors found by reading in the previous `trixdb-executor`/planner

`table_row_prefix` and `Transaction::scan_prefix` do not exist;
`table_by_id` returns `Arc<TableDef>` where `&TableDef` was expected;
`partition_ids_for_table` returned `Vec<u32>` for `u64` partition ids. All are
fixed. More may remain: treat both crates as never compiled.

## G10.C: MySQL BOOLEAN semi-join and edge cases

- Cause: the column is typed `Bool` but stores `Int64` under `tinyint(1)`;
  semi-join keys were canonicalized by expression type.
- Fix: `planner/semijoin.rs::key_type` keys such columns as `Int64`, which the
  unchanged `SemiJoinExec` consumes. `probe_domain_key` applies the same rule to
  integer and decimal probes, so key access paths accept them too.
- Witness: `g10_g16_access.rs::semi_join_on_mysql_boolean_columns_keys_the_stored_integers`,
  `trixdb-storage/tests/key_domain_edges.rs` (2^53, 2^63, 2^64, 38 digits,
  signed zero, negative epochs, embedded NUL, prefixes, descending, partial
  NULL).
- Limitations: no edge cases for TimestampTz offsets or intervals.
  `convert_probe_value`, which has only a type, still rejects these probes.

## Remainder, by item

- G15.A: the IR is still built only for point access. No physical-lowering slot
  offsets, checked `DomainId`/`ParamId` indices or source spans.
- G15.B: joins, aggregates, windows, set operations, correlated plans,
  recursive WITH, hierarchy, locks, sequences, virtual relations and stored
  code are not converted. `planner/logical.rs` and `access_path.rs` still hold
  `sqlparser` expressions.
- G15.C: no ordering, uniqueness, bound or required-column inference over the
  IR, and no view/CTE column derivation.
- G16.A: `plan_from_logical_template` still instantiates and lowers per
  execution for every generic query; no compile-once proof exists for them.
  Describe and variant-cache bounds are unchanged.
- G16.B: fetch and ordering proofs are compiled once only on the cached simple
  path. No cardinality-driven specialization.
- G16.C: joins, aggregates, hierarchy, locks and correlated subplans are still
  volcano operators built per execution. No streaming limit program operator.
  `execute_program` materializes its result.
- G16.D: `simple_plan.rs` and logical-template instantiation remain. No compile
  or deopt-reason counters.
