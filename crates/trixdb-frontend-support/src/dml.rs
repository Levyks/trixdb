//! Parser-free DML plans and the plan-source ports between the SQL frontend
//! and the executor-owned mutation pipeline.
//!
//! A frontend lowers one parsed INSERT/UPDATE/DELETE/MERGE/INSERT ALL into
//! these types; the executor never names parser nodes. `SourceQuery` keeps a
//! captured source query opaque to the executor, whose engine host plans it.

use std::sync::Arc;

use sqlparser::ast::Query;
use trixdb_catalog::{CatalogState, TableDef};
use trixdb_core::{DbError, Value};
use trixdb_ir::Scope;
use trixdb_ir::expr::BoundExpr;

use crate::bind::{BindInputs, BindLayout};
use crate::expr_bind::{BindConfig, ScalarSubqueryCapture};

/// A captured SELECT source query, owned by the frontend layer and planned by
/// the engine's statement host.
#[derive(Debug, Clone)]
pub struct SourceQuery {
    query: Query,
}

impl SourceQuery {
    pub fn new(query: Query) -> Self {
        Self { query }
    }

    /// The parser AST, for the engine host that plans captured frontend SQL.
    pub fn ast(&self) -> &Query {
        &self.query
    }
}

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
}

/// A fully bound UPDATE or DELETE statement.
pub struct BoundWritePlan {
    pub table: BoundTable,
    pub captures: Vec<ScalarSubqueryCapture>,
    pub exprs: WriteExprs,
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
        captures: Vec<ScalarSubqueryCapture>,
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
    pub captures: Vec<ScalarSubqueryCapture>,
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
    pub captures: Vec<ScalarSubqueryCapture>,
}

/// Frontend lowering port for one parsed UPDATE.
pub trait UpdatePlanSource {
    /// Validate the statement shape and report whether `RETURNING` was asked.
    fn validate(&self, config: &dyn BindConfig) -> Result<bool, DbError>;

    /// Bind assignments, predicate, ordered/limit keys and returning items.
    fn lower(
        &self,
        catalog: &CatalogState,
        config: &dyn BindConfig,
        inputs: BindInputs<'_>,
        deferred: bool,
    ) -> Result<(BoundWritePlan, bool), DbError>;
}

/// Frontend lowering port for one parsed DELETE.
pub trait DeletePlanSource {
    fn validate(&self, config: &dyn BindConfig) -> Result<bool, DbError>;

    fn lower(
        &self,
        catalog: &CatalogState,
        config: &dyn BindConfig,
        inputs: BindInputs<'_>,
        deferred: bool,
    ) -> Result<(BoundWritePlan, bool), DbError>;
}

/// Frontend lowering port for one parsed INSERT. Methods are called in the
/// executor's statement order so error timing matches the single-pass path.
pub trait InsertPlanSource {
    fn returning_requested(&self) -> bool;

    fn lower_target(
        &self,
        catalog: &CatalogState,
        config: &dyn BindConfig,
    ) -> Result<BoundInsertTarget, DbError>;

    fn lower_inputs(
        &self,
        catalog: &CatalogState,
        config: &dyn BindConfig,
        inputs: BindInputs<'_>,
        width: usize,
    ) -> Result<BoundInsertInputs, DbError>;

    fn lower_upsert(
        &self,
        catalog: &CatalogState,
        config: &dyn BindConfig,
        inputs: BindInputs<'_>,
        table: &TableDef,
    ) -> Result<Option<BoundUpsert>, DbError>;

    fn lower_returning(
        &self,
        table: &TableDef,
        config: &dyn BindConfig,
        inputs: BindInputs<'_>,
    ) -> Result<Option<BoundReturning>, DbError>;
}

/// Frontend lowering port for one parsed MERGE.
pub trait MergePlanSource {
    /// Validate clause/output shape and report whether `RETURNING` was asked.
    fn validate(&self) -> Result<bool, DbError>;

    fn lower_target(
        &self,
        catalog: &CatalogState,
        config: &dyn BindConfig,
    ) -> Result<BoundTable, DbError>;

    fn lower_returning(
        &self,
        table: &TableDef,
        target_scope: &Scope,
        config: &dyn BindConfig,
        inputs: BindInputs<'_>,
    ) -> Result<Option<BoundReturning>, DbError>;

    fn lower_source(&self, config: &dyn BindConfig) -> Result<BoundMergeSource, DbError>;

    fn lower_body(
        &self,
        catalog: &CatalogState,
        table: &TableDef,
        target_scope: &Scope,
        source_scope: &Scope,
        config: &dyn BindConfig,
        inputs: BindInputs<'_>,
    ) -> Result<BoundMergeBody, DbError>;
}

/// Frontend lowering port for one parsed Oracle multitable INSERT.
pub trait InsertAllPlanSource {
    fn effective_layout<'a>(&'a self, fallback: &'a BindLayout) -> &'a BindLayout;

    fn source_query(&self) -> &SourceQuery;

    fn lower_plan(
        &self,
        catalog: &CatalogState,
        config: &dyn BindConfig,
        binds: &[Value],
        layout: &BindLayout,
        source_scope: &Scope,
    ) -> Result<BoundInsertAllLowered, DbError>;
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
