//! Parser-free DML plans and execution ports shared by the engine mutation
//! pipeline and the SQL frontend lowerers. No parser node appears here:
//! captured source queries and scalar subqueries are compiler-owned plan
//! objects invoked through the traits below.

use std::sync::Arc;

use trixdb_catalog::{CatalogState, TableDef};
use trixdb_core::cancel::Cancel;
use trixdb_core::{ColumnMeta, DbError, Row, Value};
use trixdb_ir::expr::BoundExpr;
use trixdb_ir::{PlanRights, RuntimeSlotFrame, Scope};
use trixdb_storage::{FrozenReadView, Storage, Transaction};

use crate::bind::{BindInputs, BindLayout};
use crate::bind_config::BindConfig;
use crate::query::QueryContext;
use crate::scope::DefinitionNotes;
use crate::trigger::{TriggerEvent, TriggerTiming};

/// Resolved target table identity, reusable at execution on the same catalog
/// cut. `qualifier` is the normalized name column references bound against.
#[derive(Debug, Clone)]
pub struct BoundTable {
    pub schema: String,
    pub name: String,
    pub qualifier: String,
}

impl BoundTable {
    pub fn resolve(&self, catalog: &CatalogState) -> Result<Arc<TableDef>, DbError> {
        catalog
            .table(&self.schema, &self.name)
            .ok_or_else(|| DbError::TableNotFound(format!("{}.{}", self.schema, self.name)))
    }
}

/// One cell of a bound VALUES row: either `DEFAULT` or a bound expression.
#[derive(Debug, Clone)]
pub enum ValuesCell {
    Default,
    Expr(BoundExpr),
}

/// A MySQL `WITH CHECK OPTION` predicate over the base row image.
#[derive(Debug, Clone)]
pub struct ViewRowCheck {
    /// Qualified target view shown in `CHECK OPTION failed '...'`.
    pub view: String,
    pub predicate: BoundExpr,
}

/// The expressions one UPDATE or DELETE execution evaluates.
#[derive(Debug, Clone)]
pub struct WriteExprs {
    pub assignments: Vec<(usize, BoundExpr)>,
    pub predicate: Option<BoundExpr>,
    pub order_keys: Vec<(BoundExpr, bool)>,
    pub limit: Option<BoundExpr>,
    /// `RETURNING` items over the stored row image.
    pub returning: Vec<BoundExpr>,
    /// Precomputed headings of the `RETURNING` items; `Some` iff the statement
    /// asked for them.
    pub returning_names: Option<Vec<String>>,
    /// Predicates of a MySQL view chain that every selected old row must
    /// satisfy (all underlying view `WHERE` clauses).
    pub selection_predicates: Vec<BoundExpr>,
    /// MySQL `WITH CHECK OPTION` predicates every new row must satisfy.
    pub row_checks: Vec<ViewRowCheck>,
}

/// A fully bound UPDATE or DELETE statement.
#[allow(
    clippy::large_enum_variant,
    reason = "the single-table variant is the common plan; boxing it buys nothing"
)]
pub enum BoundWritePlan {
    Single(BoundSingleWrite),
    Join(BoundJoinWrite),
}

/// The direct scan-and-write form of one table.
pub struct BoundSingleWrite {
    pub table: BoundTable,
    pub captures: Option<Arc<dyn DmlSubqueryPlan>>,
    pub exprs: WriteExprs,
    /// MySQL `UPDATE IGNORE` / `DELETE IGNORE`: row conversion and constraint
    /// failures become warnings and the row is skipped.
    pub ignore: bool,
}

/// One target table of a multi-table UPDATE or DELETE.
pub struct BoundJoinTarget {
    pub table: BoundTable,
    /// Source-row position of each physical column of `table`, in the table's
    /// column order.
    pub columns: Vec<usize>,
    /// Target column index and the expression over the joined source row.
    pub assignments: Vec<(usize, BoundExpr)>,
}

/// A multi-table UPDATE or DELETE driven by one joined source query.
pub struct BoundJoinWrite {
    /// Produces one row per matched join combination, carrying the physical
    /// columns of every source table.
    pub source: SourceQuery,
    pub targets: Vec<BoundJoinTarget>,
    pub captures: Option<Arc<dyn DmlSubqueryPlan>>,
    /// MySQL `UPDATE IGNORE`: row conversion and constraint failures become
    /// warnings and the row is skipped.
    pub ignore: bool,
}

/// Bound `RETURNING` expressions and their output headings.
pub struct BoundReturning {
    pub exprs: Vec<BoundExpr>,
    pub names: Vec<String>,
}

/// Target table and bound target column indices of one INSERT.
pub struct BoundInsertTarget {
    pub table: BoundTable,
    pub target_columns: Vec<usize>,
}

/// Input of one INSERT after frontend lowering.
pub enum BoundInsertInputs {
    /// No source query was written; the executor reports/constructs the empty
    /// row according to the target width.
    Missing,
    Values {
        rows: Vec<Vec<ValuesCell>>,
        captures: Option<Arc<dyn DmlSubqueryPlan>>,
    },
    Query(Box<SourceQuery>),
}

/// Parser-free MySQL conflict action.
pub enum BoundUpsert {
    Ignore,
    Replace,
    Update(Vec<(usize, BoundExpr)>),
}

/// One materialized MERGE source: a SELECT query plus its qualifier.
pub struct BoundMergeSource {
    pub query: SourceQuery,
    pub qualifier: Option<String>,
}

/// Bound clauses of a MERGE statement.
pub enum BoundMergeClause {
    MatchedUpdate {
        clause_pred: Option<BoundExpr>,
        update_pred: Option<BoundExpr>,
        delete_pred: Option<BoundExpr>,
        assignments: Vec<(usize, BoundExpr)>,
    },
    MatchedDelete {
        clause_pred: Option<BoundExpr>,
    },
    NotMatchedInsert {
        clause_pred: Option<BoundExpr>,
        insert_pred: Option<BoundExpr>,
        target: BoundInsertTarget,
        values_rows: Vec<Vec<ValuesCell>>,
    },
}

/// Bound ON condition and clauses of one MERGE.
pub struct BoundMergeBody {
    pub on_cond: BoundExpr,
    pub clauses: Vec<BoundMergeClause>,
    pub captures: Option<Arc<dyn DmlSubqueryPlan>>,
}

/// One target of an Oracle multitable INSERT.
pub struct BoundInsertAllTarget {
    pub table: BoundTable,
    pub target_columns: Vec<usize>,
    pub values: Option<Vec<ValuesCell>>,
}

/// Bound control flow of an Oracle multitable INSERT.
pub enum BoundInsertAllPlan {
    Unconditional(Vec<BoundInsertAllTarget>),
    Conditional {
        is_first: bool,
        whens: Vec<(BoundExpr, Vec<BoundInsertAllTarget>)>,
        elses: Vec<BoundInsertAllTarget>,
    },
}

/// Bound multitable INSERT plus its scalar subquery captures.
pub struct BoundInsertAllLowered {
    pub plan: BoundInsertAllPlan,
    pub captures: Option<Arc<dyn DmlSubqueryPlan>>,
}

/// Shared arity error for INSERT-shaped statements.
pub fn insert_arity_error(found: usize, expected: usize) -> DbError {
    DbError::ColumnCountMismatch { found, expected }
}

/// Resolve sequence catalog identities in bound DML expressions once, before
/// caching or row evaluation. Allocation revalidates the captured identity.
pub fn resolve_dml_sequence_refs(
    exprs: Vec<BoundExpr>,
    catalog: &CatalogState,
) -> Result<Vec<BoundExpr>, DbError> {
    fn resolve(expr: BoundExpr, catalog: &CatalogState) -> Result<BoundExpr, DbError> {
        use trixdb_ir::expr::{BoundExpr, ExprKind};
        match expr.node() {
            ExprKind::SequenceRef {
                sequence_id: None,
                schema,
                name,
                op,
            } => {
                let (schema, name) = catalog.resolve_object_name(schema, name);
                let sequence = catalog
                    .sequence(&schema, &name)
                    .ok_or_else(|| DbError::TableNotFound(format!("sequence {schema}.{name}")))?;
                Ok(BoundExpr::sequence_ref(
                    Some(sequence.id),
                    schema,
                    name,
                    *op,
                ))
            }
            _ => trixdb_ir::expr::map_bound_children(&expr, |child| {
                resolve(child.to_expr(), catalog)
            }),
        }
    }
    exprs
        .into_iter()
        .map(|expr| resolve(expr, catalog))
        .collect()
}

/// Request to plan one source query (`INSERT .. SELECT`, `MERGE` source or
/// multitable INSERT source) under the statement's pinned read view.
pub struct DmlSourceQuery<'a> {
    pub for_update: Option<trixdb_executor::ForUpdateRuntime>,
    pub txn: &'a Transaction,
    pub frozen: &'a Arc<FrozenReadView>,
    pub catalog: &'a CatalogState,
    pub config: &'a dyn BindConfig,
    pub binds: &'a [Value],
    pub layout: &'a BindLayout,
    pub cancel: Cancel,
    pub storage: Option<Storage>,
    pub catalog_pin: Option<Arc<CatalogState>>,
    pub rights: Arc<dyn PlanRights>,
}

/// Materialized rows (and optional deferred projection) of a DML source query.
pub type DmlSourceRows = (
    Vec<ColumnMeta>,
    Vec<Row>,
    Option<trixdb_executor::DeferredProjection>,
);

/// Compiler-owned source query. The engine carries and invokes it through this
/// parser-free port; it never inspects or downcasts the frontend plan.
pub trait DmlSourcePlan: Send + Sync + std::fmt::Debug {
    fn plan(&self, request: DmlSourceQuery<'_>) -> Result<DmlSourceRows, DbError>;
}

#[derive(Clone)]
pub struct SourceQuery {
    plan: Arc<dyn DmlSourcePlan>,
}

impl std::fmt::Debug for SourceQuery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("SourceQuery").field(&self.plan).finish()
    }
}

impl SourceQuery {
    pub fn new(plan: Arc<dyn DmlSourcePlan>) -> Self {
        Self { plan }
    }

    pub fn plan(&self, request: DmlSourceQuery<'_>) -> Result<DmlSourceRows, DbError> {
        self.plan.plan(request)
    }
}

/// Request to open a subquery evaluator bound to one statement's read view.
pub struct DmlEvaluatorRequest<'a> {
    pub for_update: Option<trixdb_executor::ForUpdateRuntime>,
    pub frozen: &'a Arc<FrozenReadView>,
    pub catalog_pin: &'a Arc<CatalogState>,
    pub storage: Option<&'a Storage>,
    pub config: &'a dyn BindConfig,
    pub binds: &'a [Value],
    pub layout: &'a BindLayout,
    pub cancel: &'a Cancel,
    pub slots: &'a RuntimeSlotFrame,
    pub rights: Arc<dyn PlanRights>,
    pub routine_host: Option<Arc<dyn crate::QueryRoutineHost>>,
}

/// Bound expression evaluator that resolves captured subqueries per row.
pub trait DmlSubqueryEval {
    fn eval(&mut self, txn: &Transaction, expr: &BoundExpr, row: &Row) -> Result<Value, DbError>;
}

/// Compiler-owned scalar-subquery group. The engine stores it in a bound plan
/// and asks it to open an evaluator; the frontend plan owns the captures and
/// their generation-scoped cache.
pub trait DmlSubqueryPlan: Send + Sync + std::fmt::Debug {
    fn open<'a>(
        &self,
        probe_txn: &Transaction,
        request: DmlEvaluatorRequest<'a>,
    ) -> Result<Box<dyn DmlSubqueryEval + 'a>, DbError>;
}

/// Trigger hooks the engine session supplies to the DML pipeline. The DML
/// owner runs rows through triggers without importing the engine's trigger
/// parser or session state.
pub trait DmlTriggerHost {
    fn table_triggers<'t>(
        &'t self,
        catalog: &CatalogState,
        table: &TableDef,
    ) -> Result<Option<Box<dyn DmlTableTriggers + 't>>, DbError>;
}

/// The triggers defined on one table, already resolved for this catalog cut.
pub trait DmlTableTriggers {
    /// The environment of the firing MySQL statement.
    fn mysql(&self) -> Option<&trixdb_ir::mysql::Env>;

    fn observe_sequences(&self, currval: &mut trixdb_executor::seqproj::SequenceCurrval);

    fn statement(
        &self,
        txn: &mut Transaction,
        table: &TableDef,
        timing: TriggerTiming,
        event: TriggerEvent,
        changed: &[usize],
    ) -> Result<(), DbError>;

    #[allow(clippy::too_many_arguments)]
    fn row(
        &self,
        txn: &mut Transaction,
        table: &TableDef,
        fire: crate::trigger::RowFire<'_>,
        old: Option<&[Value]>,
        new: Option<&mut Vec<Value>>,
    ) -> Result<(), DbError>;
}

/// Engine services the DML pipeline needs without naming frontend modules:
/// stored-definition notes and the statement's planning rights context.
pub trait DmlSubqueryHost {
    fn notes(&self) -> &dyn DefinitionNotes;
    fn plan_rights(&self) -> Arc<dyn PlanRights>;
}

/// What one lowering binds against, and what it learned about the result.
pub struct LowerContext<'a> {
    pub catalog: &'a CatalogState,
    pub config: &'a dyn BindConfig,
    pub inputs: BindInputs<'a>,
    /// Leave binds and session values as slots instead of reading them, so the
    /// result can serve later executions.
    pub deferred: bool,
    reusable: std::cell::Cell<bool>,
}

impl<'a> LowerContext<'a> {
    pub fn new(
        catalog: &'a CatalogState,
        config: &'a dyn BindConfig,
        inputs: BindInputs<'a>,
        deferred: bool,
    ) -> Self {
        Self {
            catalog,
            config,
            inputs,
            deferred,
            reusable: std::cell::Cell::new(deferred),
        }
    }

    /// The result holds a value of this execution that no slot stands for.
    pub fn depends_on_values(&self) {
        self.reusable.set(false);
    }

    pub fn is_reusable(&self) -> bool {
        self.reusable.get()
    }
}

/// Frontend lowering port for one parsed UPDATE.
pub trait UpdatePlanSource: Send + Sync {
    fn returning_requested(&self) -> bool;

    fn ignore(&self) -> bool {
        false
    }

    fn lower(&self, context: &LowerContext<'_>) -> Result<BoundWritePlan, DbError>;
}

/// Frontend lowering port for one parsed DELETE.
pub trait DeletePlanSource: Send + Sync {
    fn returning_requested(&self) -> bool;

    fn ignore(&self) -> bool {
        false
    }

    fn lower(&self, context: &LowerContext<'_>) -> Result<BoundWritePlan, DbError>;
}

/// Frontend lowering port for one parsed INSERT.
pub trait InsertPlanSource: Send + Sync {
    fn returning_requested(&self) -> bool;

    fn ignore(&self) -> bool {
        false
    }

    fn lower_target(&self, context: &LowerContext<'_>) -> Result<BoundInsertTarget, DbError>;

    fn lower_inputs(
        &self,
        context: &LowerContext<'_>,
        width: usize,
    ) -> Result<BoundInsertInputs, DbError>;

    fn lower_upsert(
        &self,
        context: &LowerContext<'_>,
        table: &TableDef,
    ) -> Result<Option<BoundUpsert>, DbError>;

    fn lower_returning(
        &self,
        context: &LowerContext<'_>,
        table: &TableDef,
    ) -> Result<Option<BoundReturning>, DbError>;

    /// MySQL view `WITH CHECK OPTION` predicates checked on each new base row.
    fn lower_checks(
        &self,
        _context: &LowerContext<'_>,
        _table: &TableDef,
    ) -> Result<Vec<ViewRowCheck>, DbError> {
        Ok(Vec::new())
    }
}

/// Frontend lowering port for one parsed MERGE. `qualifier` is the name the
/// target's columns are read through.
pub trait MergePlanSource: Send + Sync {
    fn returning_requested(&self) -> bool;

    fn lower_target(&self, context: &LowerContext<'_>) -> Result<BoundTable, DbError>;

    fn lower_returning(
        &self,
        context: &LowerContext<'_>,
        table: &TableDef,
        qualifier: &str,
    ) -> Result<Option<BoundReturning>, DbError>;

    fn lower_source(&self, context: &LowerContext<'_>) -> Result<BoundMergeSource, DbError>;

    fn lower_body(
        &self,
        context: &LowerContext<'_>,
        table: &TableDef,
        qualifier: &str,
        source_scope: &Scope,
    ) -> Result<BoundMergeBody, DbError>;
}

/// Frontend lowering port for one parsed Oracle multitable INSERT.
pub trait InsertAllPlanSource: Send + Sync {
    fn source_query(&self) -> &SourceQuery;

    fn lower_plan(
        &self,
        context: &LowerContext<'_>,
        source_scope: &Scope,
    ) -> Result<BoundInsertAllLowered, DbError>;
}

/// One row an `INSTEAD OF` trigger decides about, in view column order.
#[derive(Debug, Clone)]
pub struct ViewRow {
    pub old: Option<Vec<Value>>,
    pub new: Option<Vec<Value>>,
}

/// The rows a write names in a view it cannot write itself. They are read once,
/// before the first trigger runs.
pub trait ViewRowSource: Send + Sync {
    fn rows(&self, ctx: &QueryContext<'_>) -> Result<Vec<ViewRow>, DbError>;
}

/// A write to a view that its `INSTEAD OF` triggers carry out.
#[derive(Clone)]
pub struct ViewWrite {
    pub schema: String,
    pub name: String,
    pub event: TriggerEvent,
    pub source: Arc<dyn ViewRowSource>,
}

/// A lowered write. The frontend keeps the bound expressions behind its plan
/// source; the engine owns every effect.
#[derive(Clone)]
pub enum Mutation {
    Insert(Arc<dyn InsertPlanSource>),
    Update(Arc<dyn UpdatePlanSource>),
    Delete(Arc<dyn DeletePlanSource>),
    Merge(Arc<dyn MergePlanSource>),
    InsertAll(Arc<dyn InsertAllPlanSource>),
    View(ViewWrite),
}

impl std::fmt::Debug for Mutation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Insert(_) => "Insert",
            Self::Update(_) => "Update",
            Self::Delete(_) => "Delete",
            Self::Merge(_) => "Merge",
            Self::InsertAll(_) => "InsertAll",
            Self::View(_) => "View",
        })
    }
}
