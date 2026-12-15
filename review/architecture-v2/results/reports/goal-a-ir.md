# Goal A — IR, validity and program ownership (source pass)

Scope: G05.A/B, G15.A–C, G16.A–D from current HEAD. No Cargo/build/server/
benchmark commands were run; all statements below are source inspection only.

## G05.A/B — One validity key and pinned-cut invalidation

- `trixdb_ir::BindKey` now carries the unified binding context: dialect,
  schema and `search_path`, input policies, NLS date/timestamp formats, time
  zone, routine package, semantics version, language epoch, mode bits,
  collation and descriptor `bind_types`. `ContextFingerprint::to_bind_key` /
  `to_bind_key_with_types` are the only constructors used by prepared handles
  and plan caches (`crates/trixdb-ir/src/lib.rs`, `crates/trixdb-sql/src/prepared.rs`).
- `trixdb_ir::ObjectVersion` now records kind, canonical name, stable object
  id and definition generation. `Validity::matches_with_objects` checks the
  execution engine id, binding context, conservative catalog generation and
  every recorded object/negative-resolution dependency.
- Prepared handles store an immutable `Validity` proof instead of separate
  generation/fingerprint fields. `Session::prepare` collects real object
  dependencies from the parsed statement against the pinned catalog
  (`collect_object_versions`, including synonyms, sequences and negative
  relation resolution). `validate_handle_identity` and
  `validate_handle_generation` in `session/execute.rs` check the proof against
  the execution's pinned cut (live cut for a READ COMMITTED refresh, otherwise
  `pinned_catalog`/live), through `object_version_matches`. `Precompiled`
  carries that proof into `run_admitted`, which checks it again against the
  actual cut pinned for the attempt (and guards the fast snapshot path) before
  authorization, frames or effects.
- All setting mutations route through one session setter
  `Session::update_session_config` / `clear_plan_caches` (`session/mod.rs`):
  `ALTER SESSION`, MySQL `USE`/`SET`/`DROP DATABASE`, stored-unit frame schema
  changes and `Session::reset` now clear the text, normalized and simple-plan
  caches together. `TextCache` entries are keyed by generation + `BindKey`
  (`simple_plan` and `logical_template` paths); the cache remains bounded by
  entries and byte estimate, and prepared handles own their artifacts
  independently of text-cache eviction.
- `ContextFingerprint` remains the config-side fingerprint feeding `BindKey`;
  the old separate planner cache checks were replaced by `same_context`
  comparisons on `BindKey`.

Path: `Database::session_with` → `Session::prepare` →
`collect_object_versions` → `Prepared::new` (stores `Validity`) →
`Session::execute_prepared_inner` → `validate_handle` →
`validate_handle_generation` → `matches_with_objects` /
`object_version_matches` → `execute_statement`.
Previous path: `Compiled { generation, fingerprint }` compared ad hoc against
the live catalog generation with an empty dependency list.
Witness/deferred assertion: DDL and NLS/time-zone/schema changes must return
`StaleStatement(CatalogChanged|ContextChanged)` before effects; shared handles
must evaluate slots from the executing session. Unrun regression cases:
`crates/trixdb/tests/g05_g16_validity.rs`.

## G15/G16 — Parser-free IR, immutable programs, typed access operators

- `trixdb-ir::ExprOp` adds typed `IsNull`; `ProgramOp::IndexRange` now carries
  typed `eq`/`lower`/`upper` `RangeBoundProgram` bounds. `Program` still owns
  only immutable ops/exprs/output/validity; binds, read views, cuts and cursors
  stay in per-call `Execution`.
- `trixdb-planner::lower_plan` now lowers:
  - PK equality scans to `PkGet` (guarded when key expressions may be NULL);
  - complete equality on a physical unique secondary index to `UniqueGet`;
  - leading-column equality/range predicates on an unpartitioned physical
    secondary index to `IndexRange` with the original predicate retained as
    residual;
  - non-null runtime guards to `GuardedChoice` (fast access vs generic `Scan`
    fallback). `PlanControls.generic_only` / `force_base_scan` still force
    generic `Scan` lowering.
  Extra guard expressions are appended to the immutable program expression
  arena; no per-execution plan template instantiation is used for direct point
  programs.
- `trixdb-executor::run_op` implements `UniqueGet` and `IndexRange` in addition
  to `PkGet`, `Scan`, `FilterProject` and `GuardedChoice`: exact probe
  conversion (`rowstore::encode::probe_column_key`), index prefix encoding,
  bounded key scans, pk-suffix row lookup, projection decoding, residual
  filtering, cancellation checks and memory accounting. `PointRead` now
  dispatches ordered scans for transaction, snapshot and frozen views.
- Production direct point path: `SimpleSelectPlan` compiles an immutable
  `direct_program: Arc<Program>` once at compile time with `ExprOp::Bind`
  key slots. `try_execute_direct_point` evaluates/canonicalizes only the
  probe values per execution and calls `Execution::new` +
  `execute_program` for both primary-key and unique-index point reads. The old
  per-call `execute_primary_key` + `pk_equality_plan` compiler in
  `program_exec.rs` was removed. `compile_and_execute_plan` remains the
  public plan entry and now also lowers/executes `UniqueGet`, `IndexRange` and
  guarded choices for engine callers.
- Instrumentation: `PlanStats` adds `program_executions`,
  `program_validation_failures` and `program_fallbacks`; simple-plan point
  execution and prepared validation update them through the existing
  per-session instrumentation. `PlanStats::count` and
  `PlanInstrumentation::new` were made public so cross-crate callers compile.
- Restored the missing `CatalogState::table_by_id` lookup used by planner and
  executor physical operators.

Path: prepared/text `SELECT ... WHERE pk = ?` / `unique = ?` →
`Session::execute_*` → `simple_plan_cached` / prepared `simple_plan` →
`compile_simple_select` → `compile_direct_point_program` →
`trixdb_planner::optimize_plan` → `lower_plan` (`PkGet`/`UniqueGet` wrapped in
`GuardedChoice`) → `try_execute_direct_point` → `Execution::new` →
`execute_program` → `execute_program::run_op` → `read_row_bytes_with` /
index scan → row decoded → residual/projection consumed by
`SimpleSelectPlan` caller. Direct engine callers go
`compile_and_execute_plan` → `lower_plan` → `execute_program`.
Previous path: PK point reads recompiled a fresh `Plan`/`Program` on every
call and unique-index probes were manually scanned in
`simple_plan::try_execute_direct_point`; `IndexRange` had no interpreter.
Witness/deferred assertion: source inspection shows unique-index lowering and
execution through `UniqueGet`, range lowering/execution through `IndexRange`,
and generic-only parity through `PlanControls`. Unrun regression cases:
`crates/trixdb-engine/tests/g16_program.rs`. No runtime qualification is
claimed.

## Remaining limitations / risks

- No compiler was run, so type/borrow errors in new code remain possible and
  must be resolved in the stabilization pass. Targeted tests are intentionally
  unexecuted.
- `simple_plan` still owns index-range execution for unprepared/text range
  queries (including streaming/limit/sort paths); the typed `IndexRange`
  interpreter is reachable through `compile_and_execute_plan` and the
  prepared direct-point migration but not yet used to replace the entire
  `DirectIndexRangeSpec` path.
- `UniqueGet`/`IndexRange` programs reject non-unpartitioned tables and
  non-exact probes with explicit `Unsupported` errors rather than an in-op
  deopt; production direct-point callers pre-validate probes and fall back to
  the generic scan before invoking the program. `IndexRange` currently emits
  `covering: false` and always reads the heap row.
- Program interpreter still covers only point/lookup/range/scan/filter/guarded
  choice; joins, aggregates, windows, hierarchy and correlated plans remain on
  the volcano operators.
- Object dependency collection records relations and sequence pseudocolumns;
  stored routine/trigger bodies still rely on the conservative catalog
  generation guard.
- `execute_prepared` validation is still per-execution proof checking (no
  separate second validation barrier after pinning inside the statement); the
  catalog generation/object check is conservative, and READ COMMITTED checks
  against the live cut before the driver refresh as before.
