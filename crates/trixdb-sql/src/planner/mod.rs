//! Query planning pipeline: AST -> [`LogicalQuery`] ->
//! [`trixdb_planner::simplify::optimize_logical`]
//! -> [`PhysicalQuery`] -> [`physical::build_executor`] (`Box<dyn Executor>`).
//!
//! * [`bind`]: Name resolution, dialect rules, view expansion, type checking,
//!   and AST-to-`LogicalPlan` lowering (zero storage or executor coupling).
//! * `trixdb_planner::logical` / `simplify`: the parser-free logical tree and
//!   its algebraic rewrites.
//! * [`access_path`]: Physical decisions (`LogicalPlan -> PhysicalPlan`): access
//!   paths (`decide_access`, `analyze_covering`), partition pruning, join
//!   algorithm selection (`MergeJoin`, `IndexedNestedLoop`, `HashJoin`,
//!   `NestedLoop`), and sort elimination.
//! * [`physical`]: Mechanical `PhysicalPlan -> Box<dyn Executor>` instantiation.
//! * [`program`]: The bound and rewritten form kept for repeated execution.

pub(crate) mod access_path;
pub(crate) mod bind;
mod cost;
pub(crate) mod physical;
pub(crate) mod program;
mod recursive;
mod pivot;
pub(crate) mod rewrite;
pub(crate) mod rowid;
mod semijoin;
pub(crate) mod subquery;

use std::collections::HashSet;
use std::ops::ControlFlow;

use sqlparser::ast::{
    Expr, JoinConstraint, JoinOperator, Query, SelectItem, SetExpr, visit_expressions,
};
use trixdb_core::{ColumnMeta, DbError, Row, Value};
use trixdb_storage::Transaction;

use crate::config::LanguageState;
use crate::executor::{Executor, collect};
use trixdb_ir::expr::BoundExpr;
use crate::ident::normalize_ident;
use trixdb_planner::logical::{self, PlanPayload};

use trixdb_ir::expr::map_bound_children;
pub(crate) use bind::oracle_heading_of;
pub(crate) use program::QueryProgram;

/// What this frontend plans after binding: captured subquery syntax and the
/// language state a view body was bound under.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SqlPayload;

impl PlanPayload for SqlPayload {
    type Subquery = crate::expr::ScalarSubqueryCapture;
    type ViewEnv = LanguageState;
}

pub(crate) type LogicalPlan = logical::LogicalPlan<SqlPayload>;
pub(crate) type LogicalQuery = logical::LogicalQuery<SqlPayload>;
pub(crate) type LogicalSubqueryBatch = logical::LogicalSubqueryBatch<SqlPayload>;
pub(crate) type LogicalViewScan = logical::LogicalViewScan<SqlPayload>;

pub struct ReadContext<'a, 't> {
    pub txn: &'t Transaction,
    /// Frozen scan read position for this statement (P3.1.3): the snapshot
    /// Arc plus the statement-start overlay copy. Every scan operator in the
    /// executor tree reads through this — never the live transaction — so a
    /// cursor-held tree stays consistent no matter what the session does
    /// after execution starts, and scans never observe writes made by their
    /// own statement mid-execution (statement-level read consistency).
    pub frozen: &'a std::sync::Arc<trixdb_storage::FrozenReadView>,
    /// Immutable catalog cut pinned at transaction begin (C3). Planning,
    /// access paths, virtual tables and reads resolve object definitions
    /// exclusively against this state — never the live catalog — so a
    /// transaction can never mix rows of one schema generation with index
    /// definitions of another.
    pub catalog: &'a crate::catalog::CatalogState,
    pub config: &'a LanguageState,
    pub binds: &'a [Value],
    /// Lexical bind layout fixed at parse time for the executing statement.
    pub layout: &'a crate::params::BindLayout,
    /// Optional planner trace used by EXPLAIN. Normal execution leaves this
    /// unset; the trace records committed/MVCC-visible partition pruning
    /// decisions without executing the scan operators.
    pub partition_trace: Option<&'a std::sync::Mutex<Vec<PartitionScanTrace>>>,
    /// When true, build the same access-path plan but do not read row data.
    /// The executor is never pulled in this mode; EXPLAIN uses it only to
    /// validate bindability and observe deterministic scan decisions.
    pub explain_only: bool,
    /// Canonical `(schema, view)` expansion chain. Views are re-planned from
    /// their stored SQL at execution time; this immutable path rejects direct
    /// and indirect recursive definitions without relying on a depth heuristic.
    pub view_path: &'a [(String, String)],
    /// Per-session plan controls and execution counters. `None` means stock
    /// behavior with no counting and is what internal DDL/DML read contexts
    /// use when no session instrumentation is available.
    pub instr: Option<std::sync::Arc<crate::controls::PlanInstrumentation>>,
    /// Cooperative cancellation token for the executing statement. Scan and
    /// blocking operators poll it at least every 256 examined rows.
    pub cancel: trixdb_core::cancel::Cancel,
    /// Correlation context for planning a scalar subquery body: the outer
    /// scope references cascade into, plus the row values to substitute as
    /// literals (None = probe planning, which substitutes NULL purely for
    /// shape validation). `None` for ordinary statement planning.
    pub subquery_outer: Option<(trixdb_ir::Scope, Option<std::sync::Arc<Vec<Value>>>)>,
    /// Correlation observation channel: when planning a subquery body, the
    /// binder's outer-resolution hits are mirrored here so the caller can
    /// distinguish correlated from uncorrelated captures (cache eligibility).
    pub outer_used_out: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Storage handle for scalar-subquery runtime construction: the
    /// evaluation operator owns a dedicated read transaction because the
    /// planner's read context requires one for partition metadata
    /// visibility. Row data never flows through it — scans read the shared
    /// frozen view. Absent in probe/describe contexts, where scalar
    /// subqueries in projections fail honestly if captured.
    pub storage: Option<trixdb_storage::Storage>,
    /// Pinned catalog as an Arc for the same runtime: executor trees are
    /// 'static and cannot borrow the planning frame.
    pub catalog_pin: Option<std::sync::Arc<crate::catalog::CatalogState>>,
    /// Uncommitted per-table write churn in the current transaction, so the
    /// owning session sees its own uncommitted churn without polluting the
    /// shared statistics store before commit.
    pub pending_stat_churn: Option<&'a std::collections::BTreeMap<u32, u64>>,
    /// Runtime locking handle and wait policy when executing `SELECT ... FOR UPDATE`.
    pub for_update: Option<ForUpdateRuntime>,
    /// Materialized recursive `WITH` results visible to the query being
    /// planned; a later entry shadows an earlier one.
    pub cte_rows: &'a [CteRows],
    /// The rights stored code called from this statement runs under, with the
    /// security view they were checked on. Always present: a context without a
    /// session behind it says so with [`crate::rights::RightsContext::trusted`].
    pub rights: std::sync::Arc<crate::rights::RightsContext>,
    /// Dynamic session values captured once at the statement boundary.
    /// `None` captures from `config` at instantiation.
    pub slots: Option<&'a trixdb_ir::RuntimeSlotFrame>,
}

/// The rows a recursive common table expression name stands for.
#[derive(Debug, Clone)]
pub struct CteRows {
    pub name: String,
    pub columns: Vec<ColumnMeta>,
    pub rows: std::sync::Arc<Vec<Row>>,
}

impl<'a, 't> ReadContext<'a, 't> {
    /// This context planning a body that correlates against `outer`.
    pub(crate) fn with_subquery_outer<'b>(
        &'b self,
        outer: Option<(trixdb_ir::Scope, Option<std::sync::Arc<Vec<Value>>>)>,
    ) -> ReadContext<'b, 't>
    where
        'a: 'b,
    {
        let mut context = self.with_cte_rows(self.cte_rows);
        context.subquery_outer = outer;
        context
    }

    /// This context with another set of recursive `WITH` results.
    fn with_cte_rows<'b>(&self, cte_rows: &'b [CteRows]) -> ReadContext<'b, 't>
    where
        'a: 'b,
    {
        ReadContext {
            txn: self.txn,
            frozen: self.frozen,
            catalog: self.catalog,
            config: self.config,
            binds: self.binds,
            layout: self.layout,
            partition_trace: self.partition_trace,
            explain_only: self.explain_only,
            view_path: self.view_path,
            instr: self.instr.clone(),
            cancel: self.cancel.clone(),
            subquery_outer: self.subquery_outer.clone(),
            outer_used_out: self.outer_used_out.clone(),
            storage: self.storage.clone(),
            catalog_pin: self.catalog_pin.clone(),
            pending_stat_churn: self.pending_stat_churn,
            for_update: self.for_update.clone(),
            cte_rows,
            rights: self.rights.clone(),
            slots: self.slots,
        }
    }
}

#[derive(Clone)]
pub struct ForUpdateRuntime {
    pub wait_secs: Option<u64>,
    pub lock_handle: trixdb_storage::TxnLockHandle,
    pub snapshot_seq: u64,
    pub storage: trixdb_storage::Storage,
    pub retry_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub own_write_keys: std::sync::Arc<std::collections::HashSet<(u64, Vec<u8>)>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionScanTrace {
    pub schema: String,
    pub table: String,
    pub selected_partition_ids: Vec<u64>,
    pub selected_partition_names: Vec<String>,
    pub selected_partitions: usize,
    pub total_partitions: usize,
}

/// A sequence-carrying final projection evaluated after the synchronous
/// pipeline drains (Q2.2). Rows flow through scan/filter/sort/limit in input
/// layout; allocation happens per materialized row at the statement boundary,
/// then references materialize to literals and the projection evaluates.
/// ORDER BY keys are rebound against the input scope at plan time, so no
/// operator below ever observes a sequence reference.
pub struct DeferredProjection {
    /// Projection expressions over executor output rows, with sequence
    /// identities resolved against the catalog.
    pub exprs: Vec<BoundExpr>,
    pub schema: Vec<ColumnMeta>,
}

pub struct PlannedQuery {
    pub exec: Box<dyn Executor>,
    /// Present when the outermost projection contains sequence pseudocolumn
    /// references. `exec` then produces pre-projection input rows and the
    /// caller must perform allocation + projection per row.
    pub deferred: Option<DeferredProjection>,
}

/// Entrypoint for full query planning: runs AST -> LogicalPlan -> Optimization
/// -> PhysicalPlan -> Box<dyn Executor>.
pub fn plan_query<'t>(query: &Query, ctx: &ReadContext<'_, 't>) -> Result<PlannedQuery, DbError> {
    let column_usage = analyze_query_column_usage(query, ctx.config.dialect);
    plan_query_with_column_usage(query, ctx, &column_usage)
}

pub(crate) fn plan_query_with_column_usage<'t>(
    query: &Query,
    ctx: &ReadContext<'_, 't>,
    column_usage: &QueryColumnUsage,
) -> Result<PlannedQuery, DbError> {
    let logical = bind::bind_query(query, ctx, column_usage)?;
    let optimized = trixdb_planner::simplify::optimize_logical(logical);
    let physical =
        access_path::lower_query(&optimized, ctx, column_usage, &program::Frame::new(ctx))?;
    physical::build_query_executor(physical, ctx)
}

pub fn collect_planned(
    query: &Query,
    ctx: &ReadContext<'_, '_>,
) -> Result<(Vec<ColumnMeta>, Vec<Row>), DbError> {
    let planned = plan_query(query, ctx)?;
    if planned.deferred.is_some() {
        return Err(DbError::Internal(
            "sequence-carrying query reached the synchronous collector".into(),
        ));
    }
    collect(planned.exec)
}

/// Plan `query` and drain the pipeline. Sequence-carrying projections return
/// the pre-projection rows plus the deferred projection for the caller;
/// ordinary queries return final rows and no deferred work.
pub type MaybeDeferredRows = (Vec<ColumnMeta>, Vec<Row>, Option<DeferredProjection>);

pub fn collect_planned_maybe_deferred(
    query: &Query,
    ctx: &ReadContext<'_, '_>,
) -> Result<MaybeDeferredRows, DbError> {
    let planned = plan_query(query, ctx)?;
    let schema = match &planned.deferred {
        Some(deferred) => deferred.schema.clone(),
        None => planned.exec.schema().to_vec(),
    };
    let (_, rows) = collect(planned.exec)?;
    Ok((schema, rows, planned.deferred))
}

#[derive(Debug, Clone, Default)]
pub(crate) struct QueryColumnUsage {
    pub(crate) all_columns: bool,
    pub(crate) unqualified: HashSet<String>,
    pub(crate) qualified: HashSet<(String, String)>,
    /// References outside every join constraint (J1).
    pub(crate) output_unqualified: HashSet<String>,
    pub(crate) output_qualified: HashSet<(String, String)>,
}

/// Collect every column reference in the query before binding.
pub(crate) fn analyze_query_column_usage(
    query: &Query,
    dialect: trixdb_core::Dialect,
) -> QueryColumnUsage {
    let mut usage = QueryColumnUsage::default();
    if let SetExpr::Select(select) = query.body.as_ref() {
        usage.all_columns = select.projection.iter().any(|item| {
            matches!(
                item,
                SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(_, _)
            )
        });
        let has_natural_join = select.from.iter().any(|table| {
            table.joins.iter().any(|join| {
                matches!(
                    join.join_operator,
                    JoinOperator::Join(JoinConstraint::Natural)
                        | JoinOperator::Inner(JoinConstraint::Natural)
                        | JoinOperator::Left(JoinConstraint::Natural)
                        | JoinOperator::LeftOuter(JoinConstraint::Natural)
                        | JoinOperator::Right(JoinConstraint::Natural)
                        | JoinOperator::RightOuter(JoinConstraint::Natural)
                        | JoinOperator::FullOuter(JoinConstraint::Natural)
                )
            })
        });
        if has_natural_join {
            usage.all_columns = true;
        }
        for table in &select.from {
            for join in &table.joins {
                let using = match &join.join_operator {
                    JoinOperator::Join(JoinConstraint::Using(columns))
                    | JoinOperator::Inner(JoinConstraint::Using(columns))
                    | JoinOperator::Left(JoinConstraint::Using(columns))
                    | JoinOperator::LeftOuter(JoinConstraint::Using(columns))
                    | JoinOperator::Right(JoinConstraint::Using(columns))
                    | JoinOperator::RightOuter(JoinConstraint::Using(columns))
                    | JoinOperator::FullOuter(JoinConstraint::Using(columns)) => columns.as_slice(),
                    _ => &[],
                };
                for column in using {
                    if let Some(part) = column.0.last() {
                        let text = match part {
                            sqlparser::ast::ObjectNamePart::Identifier(ident) => {
                                Some(normalize_ident(ident, dialect))
                            }
                            _ => None,
                        };
                        if let Some(text) = text {
                            usage.unqualified.insert(text);
                        } else {
                            usage.all_columns = true;
                        }
                    } else {
                        usage.all_columns = true;
                    }
                }
            }
        }
    }
    let _ = visit_expressions(query, |expr| {
        match expr {
            // ROWID lowers to the key columns, which this pass cannot see.
            Expr::Identifier(ident)
                if ident.quote_style.is_none() && ident.value.eq_ignore_ascii_case("ROWID") =>
            {
                usage.all_columns = true;
                usage.unqualified.insert(normalize_ident(ident, dialect));
            }
            Expr::Identifier(ident) => {
                usage.unqualified.insert(normalize_ident(ident, dialect));
            }
            Expr::CompoundIdentifier(parts) if parts.len() >= 2 => {
                let column = normalize_ident(
                    parts.last().expect("compound identifier len checked"),
                    dialect,
                );
                if column == "ROWID" {
                    usage.all_columns = true;
                }
                let qualifier_parts = &parts[..parts.len() - 1];
                let full = qualifier_parts
                    .iter()
                    .map(|part| normalize_ident(part, dialect))
                    .collect::<Vec<_>>()
                    .join(".");
                let terminal = normalize_ident(
                    qualifier_parts.last().expect("qualifier len checked"),
                    dialect,
                );
                usage.qualified.insert((full, column.clone()));
                usage.qualified.insert((terminal, column));
            }
            _ => {}
        }
        ControlFlow::<()>::Continue(())
    });
    let has_joins = matches!(query.body.as_ref(), SetExpr::Select(select) if select
        .from
        .iter()
        .any(|table| !table.joins.is_empty()));
    let mut blanked;
    let output_tree = if has_joins {
        blanked = query.clone();
        if let SetExpr::Select(select) = blanked.body.as_mut() {
            for table in &mut select.from {
                for join in &mut table.joins {
                    let blank = |operator: &mut JoinOperator| {
                        if let JoinOperator::Join(constraint)
                        | JoinOperator::Inner(constraint)
                        | JoinOperator::Left(constraint)
                        | JoinOperator::LeftOuter(constraint)
                        | JoinOperator::Right(constraint)
                        | JoinOperator::RightOuter(constraint)
                        | JoinOperator::FullOuter(constraint) = operator
                        {
                            *constraint =
                                JoinConstraint::On(Expr::Value(sqlparser::ast::ValueWithSpan {
                                    value: sqlparser::ast::Value::Boolean(true),
                                    span: sqlparser::tokenizer::Span::empty(),
                                }));
                        }
                    };
                    blank(&mut join.join_operator);
                }
            }
        }
        &blanked
    } else {
        query
    };
    let _ = visit_expressions(output_tree, |expr| {
        match expr {
            Expr::Identifier(ident) => {
                usage
                    .output_unqualified
                    .insert(normalize_ident(ident, dialect));
            }
            Expr::CompoundIdentifier(parts) if parts.len() >= 2 => {
                let column = normalize_ident(
                    parts.last().expect("compound identifier len checked"),
                    dialect,
                );
                let qualifier_parts = &parts[..parts.len() - 1];
                let full = qualifier_parts
                    .iter()
                    .map(|part| normalize_ident(part, dialect))
                    .collect::<Vec<_>>()
                    .join(".");
                let terminal = normalize_ident(
                    qualifier_parts.last().expect("qualifier len checked"),
                    dialect,
                );
                usage.output_qualified.insert((full, column.clone()));
                usage.output_qualified.insert((terminal, column));
            }
            _ => {}
        }
        ControlFlow::<()>::Continue(())
    });
    usage
}

/// Hidden key columns of function-based indexes are always read, because the
/// lowering that points expressions at them runs after usage analysis.
fn is_function_index_column(column: &crate::catalog::ColumnDef) -> bool {
    column.hidden && column.name.starts_with(crate::ddl::FUNCTION_INDEX_PREFIX)
}

pub(crate) fn output_reachability_for_table(
    table: &crate::catalog::TableDef,
    qualifier: &str,
    usage: &QueryColumnUsage,
) -> Vec<bool> {
    if usage.all_columns {
        return vec![true; table.columns.len()];
    }
    let qualified_table = format!("{}.{}", table.schema, table.name);
    let qualifiers = [qualifier, table.name.as_str(), qualified_table.as_str()];
    table
        .columns
        .iter()
        .map(|column| {
            is_function_index_column(column)
                || usage.output_unqualified.contains(&column.name)
                || qualifiers.iter().any(|qualifier| {
                    usage
                        .output_qualified
                        .contains(&((*qualifier).to_string(), column.name.clone()))
                })
        })
        .collect::<Vec<_>>()
}

pub(crate) fn needed_columns_for_table(
    table: &crate::catalog::TableDef,
    qualifier: &str,
    usage: &QueryColumnUsage,
) -> Option<Vec<bool>> {
    if usage.all_columns {
        return None;
    }
    let qualified_table = format!("{}.{}", table.schema, table.name);
    let qualifiers = [qualifier, table.name.as_str(), qualified_table.as_str()];
    let needed = table
        .columns
        .iter()
        .map(|column| {
            is_function_index_column(column)
                || usage.unqualified.contains(&column.name)
                || qualifiers.iter().any(|qualifier| {
                    usage
                        .qualified
                        .contains(&((*qualifier).to_string(), column.name.clone()))
                })
        })
        .collect::<Vec<_>>();
    Some(needed)
}

pub fn object_name_parts(
    name: &sqlparser::ast::ObjectName,
    config: &LanguageState,
) -> Result<Vec<String>, DbError> {
    object_name_parts_for_dialect(name, config.dialect)
}

pub fn object_name_parts_for_dialect(
    name: &sqlparser::ast::ObjectName,
    dialect: trixdb_core::Dialect,
) -> Result<Vec<String>, DbError> {
    let mut out = Vec::new();
    for part in &name.0 {
        let Some(ident) = part.as_ident() else {
            return Err(DbError::Unsupported(
                "dynamic object name parts are not supported".into(),
            ));
        };
        out.push(normalize_ident(ident, dialect));
    }
    Ok(out)
}

pub fn resolve_schema_name(parts: &[String], config: &LanguageState) -> (String, String) {
    match parts {
        [name] => (config.schema.clone(), name.clone()),
        [schema, name] => (schema.clone(), name.clone()),
        _ => (
            config.schema.clone(),
            parts.last().cloned().unwrap_or_default(),
        ),
    }
}
