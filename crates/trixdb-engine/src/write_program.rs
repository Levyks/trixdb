//! The compiled form of a write, kept with the program it belongs to.
//!
//! A program is compiled for one catalog cut and one binding context, so what
//! binding produced for it stays valid as long as the program does. Parameters
//! and session values remain slots and are filled per execution. A statement
//! whose binding reads something that moves between executions (a user
//! variable) is remembered as such and lowered every time.

use std::borrow::Cow;
use std::sync::{Arc, Mutex};

use trixdb_catalog::{CatalogState, CompiledSlot};
use trixdb_compiler_port::dml::*;
use trixdb_compiler_port::frame::Frame;
use trixdb_compiler_port::{BindConfig, BindInputs, Compiler, DefinitionNotes};
use trixdb_core::{ColumnMeta, DataType, DbError, Value};
use trixdb_ir::access::AccessPath;
use trixdb_ir::expr::{BoundExpr, ExprKind, ExprRef, ScalarFunc};
use trixdb_ir::{BinaryOp, CompareOp};
use trixdb_planner::access::{AccessTemplate, choose_access, partition_bounds};

use crate::dml::{CompiledTarget, InsertProgram, strip_subquery_conjuncts};

/// What lowering a write reads. One value serves the template and, for a
/// statement that has none, each execution.
#[derive(Clone, Copy)]
pub struct Lowering<'a> {
    pub catalog: &'a CatalogState,
    pub config: &'a dyn BindConfig,
    pub inputs: BindInputs<'a>,
    pub notes: &'a dyn DefinitionNotes,
    pub compiler: &'a dyn Compiler,
}

impl<'a> Lowering<'a> {
    fn context(&self, deferred: bool) -> LowerContext<'a> {
        LowerContext::new(self.catalog, self.config, self.inputs, deferred)
    }
}

/// `None`: the statement is lowered on every execution.
struct Template<T>(Option<Arc<T>>);

/// The template in `slot`, lowered on first use.
fn resolve<T: Send + Sync + 'static>(
    slot: &CompiledSlot,
    lowering: &Lowering<'_>,
    lower: impl Fn(&LowerContext<'_>) -> Result<T, DbError>,
) -> Result<Arc<T>, DbError> {
    let template = slot.get_or_try_init::<Template<T>, DbError>(|| {
        let context = lowering.context(true);
        // Lowering that fails without values is retried with them, which
        // reports the error the statement really has.
        Ok(Template(match lower(&context) {
            Ok(lowered) if context.is_reusable() => Some(Arc::new(lowered)),
            _ => None,
        }))
    })?;
    match &template.0 {
        Some(lowered) => Ok(Arc::clone(lowered)),
        None => lower(&lowering.context(false)).map(Arc::new),
    }
}

/// A bound `UPDATE` or `DELETE`.
pub struct CompiledWrite {
    pub captures: Option<Arc<dyn DmlSubqueryPlan>>,
    /// MySQL `IGNORE`: row errors become warnings and the row is skipped.
    pub ignore: bool,
    pub body: CompiledWriteBody,
    /// A single integer primary-key equality whose bind can remain a slot
    /// when the execution supplies an exact integer value.
    point_bind: Option<usize>,
}

fn point_bind(primary_key: &[usize], predicate: &BoundExpr) -> Option<usize> {
    let (left, right) = match predicate.node() {
        ExprKind::Binary {
            left,
            op: BinaryOp::Eq,
            right,
        } => (left, right),
        ExprKind::Scalar {
            func: ScalarFunc::MySql(call),
            args,
        } if matches!(call.func, trixdb_ir::mysql::Func::Compare(CompareOp::Eq, _))
            && args.len() == 2 =>
        {
            (args.at(0), args.at(1))
        }
        _ => return None,
    };
    let match_side = |column: ExprRef<'_>, operand: ExprRef<'_>| {
        let ExprKind::Column {
            index,
            data_type: DataType::Int64,
            declared,
        } = column.node()
        else {
            return None;
        };
        // YEAR has special literal normalization even when represented as an integer.
        if primary_key != [*index] || declared.starts_with("year") {
            return None;
        }
        let operand = operand.typed_bind().unwrap_or(operand);
        match operand.node() {
            ExprKind::BindSlot {
                index,
                data_type: DataType::Int64,
            } => Some(*index),
            _ => None,
        }
    };
    match_side(left, right).or_else(|| match_side(right, left))
}

fn plain_point_bind(index: Option<usize>, binds: &[Value]) -> bool {
    index.is_some_and(|index| matches!(binds.get(index), Some(Value::Int64(_))))
}

#[cfg(test)]
mod point_bind_tests {
    use super::*;

    #[test]
    fn only_exact_integer_primary_key_equalities_use_runtime_binds() {
        let column = || BoundExpr::column(0, DataType::Int64, "int".into());
        let bind = || BoundExpr::bind_slot(0, DataType::Int64);
        let equal = BoundExpr::binary(column(), BinaryOp::Eq, bind());
        let reversed = BoundExpr::binary(bind(), BinaryOp::Eq, column());
        assert_eq!(point_bind(&[0], &equal), Some(0));
        assert_eq!(point_bind(&[0], &reversed), Some(0));
        assert_eq!(point_bind(&[1], &equal), None);
        assert_eq!(point_bind(&[0, 1], &equal), None);
        let compound = BoundExpr::binary(equal.clone(), BinaryOp::And, equal.clone());
        assert_eq!(point_bind(&[0], &compound), None);
        let wrong_type = BoundExpr::binary(
            column(),
            BinaryOp::Eq,
            BoundExpr::bind_slot(0, DataType::Varchar { max_len: None }),
        );
        assert_eq!(point_bind(&[0], &wrong_type), None);
        let year = BoundExpr::binary(
            BoundExpr::column(0, DataType::Int64, "year".into()),
            BinaryOp::Eq,
            bind(),
        );
        assert_eq!(point_bind(&[0], &year), None);
        let slot = point_bind(&[0], &equal);
        assert!(plain_point_bind(slot, &[Value::Int64(42)]));
        assert!(!plain_point_bind(slot, &[]));
        assert!(!plain_point_bind(slot, &[Value::Null]));
        assert!(!plain_point_bind(slot, &[Value::Varchar("42".into())]));
        assert!(!plain_point_bind(None, &[Value::Int64(42)]));
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "the single-table variant is the common plan; boxing it buys nothing"
)]
pub enum CompiledWriteBody {
    Single {
        target: CompiledTarget,
        exprs: WriteExprs,
        /// How candidate rows are read, decided with the template from the
        /// predicate's subquery-free conjuncts.
        access: AccessTemplate,
    },
    Join {
        source: SourceQuery,
        targets: Vec<CompiledJoinTarget>,
    },
}

/// One target table of a multi-table write with its bound expressions.
#[derive(Clone)]
pub struct CompiledJoinTarget {
    pub target: CompiledTarget,
    pub columns: Vec<usize>,
    pub assignments: Vec<(usize, BoundExpr)>,
}

/// The candidate read of one execution. It narrows the rows visited; the whole
/// predicate is still evaluated on each.
pub struct CandidateAccess {
    pub path: AccessPath,
    pub partition_bounds: Vec<(usize, trixdb_ir::CompareOp, trixdb_core::Value)>,
}

impl CompiledWrite {
    pub fn update(
        slot: &CompiledSlot,
        lowering: &Lowering<'_>,
        source: &dyn UpdatePlanSource,
    ) -> Result<Arc<Self>, DbError> {
        resolve(slot, lowering, |context| {
            Self::compile(lowering, source.lower(context)?)
        })
    }

    pub fn delete(
        slot: &CompiledSlot,
        lowering: &Lowering<'_>,
        source: &dyn DeletePlanSource,
    ) -> Result<Arc<Self>, DbError> {
        resolve(slot, lowering, |context| {
            Self::compile(lowering, source.lower(context)?)
        })
    }

    fn compile(lowering: &Lowering<'_>, plan: BoundWritePlan) -> Result<Self, DbError> {
        match plan {
            BoundWritePlan::Single(plan) => {
                let table = plan.table.resolve(lowering.catalog)?;
                let target = CompiledTarget::compile(
                    lowering.catalog,
                    table,
                    lowering.notes,
                    lowering.compiler,
                )?;
                // Subquery conjuncts cannot select keys: they run once rows are
                // read.
                let predicate = plan
                    .exprs
                    .predicate
                    .as_ref()
                    .and_then(strip_subquery_conjuncts);
                Ok(Self {
                    ignore: plan.ignore,
                    captures: plan.captures,
                    point_bind: plan
                        .exprs
                        .predicate
                        .as_ref()
                        .and_then(|predicate| point_bind(&target.table.primary_key, predicate)),
                    body: CompiledWriteBody::Single {
                        access: AccessTemplate::compile(&target.table, predicate.as_ref(), false),
                        target,
                        exprs: plan.exprs,
                    },
                })
            }
            BoundWritePlan::Join(plan) => {
                let mut targets = Vec::with_capacity(plan.targets.len());
                for target in plan.targets {
                    let table = target.table.resolve(lowering.catalog)?;
                    let compiled = CompiledTarget::compile(
                        lowering.catalog,
                        table,
                        lowering.notes,
                        lowering.compiler,
                    )?;
                    targets.push(CompiledJoinTarget {
                        target: compiled,
                        columns: target.columns,
                        assignments: target.assignments,
                    });
                }
                Ok(Self {
                    ignore: plan.ignore,
                    captures: plan.captures,
                    point_bind: None,
                    body: CompiledWriteBody::Join {
                        source: plan.source,
                        targets,
                    },
                })
            }
        }
    }

    /// The expressions with this execution's parameters and session values.
    pub fn runtime_point_bind(&self, binds: &[Value]) -> bool {
        plain_point_bind(self.point_bind, binds)
    }

    pub fn instantiate(
        &self,
        frame: &Frame<'_>,
        runtime_point: bool,
    ) -> Result<Cow<'_, WriteExprs>, DbError> {
        let _span = trixdb_core::stage::enter(trixdb_core::stage::Stage::Instantiation);
        let CompiledWriteBody::Single { exprs, .. } = &self.body else {
            return Err(DbError::Internal(
                "instantiate a multi-table write as a single-table write".into(),
            ));
        };
        let slotted = exprs
            .assignments
            .iter()
            .map(|(_, expr)| expr)
            .chain(&exprs.predicate)
            .chain(exprs.order_keys.iter().map(|(expr, _)| expr))
            .chain(&exprs.limit)
            .chain(&exprs.returning)
            .any(BoundExpr::has_slots);
        if !slotted {
            return Ok(Cow::Borrowed(exprs));
        }
        Ok(Cow::Owned(WriteExprs {
            assignments: fill_assignments(frame, &exprs.assignments)?,
            predicate: if runtime_point {
                exprs
                    .predicate
                    .as_ref()
                    .map(|expr| frame.expr_with_runtime_binds(expr))
            } else {
                frame.option(&exprs.predicate)?
            },
            order_keys: exprs
                .order_keys
                .iter()
                .map(|(expr, descending)| Ok((frame.expr(expr)?, *descending)))
                .collect::<Result<_, DbError>>()?,
            limit: frame.option(&exprs.limit)?,
            returning: frame.exprs(&exprs.returning)?,
            returning_names: exprs.returning_names.clone(),
            selection_predicates: frame.exprs(&exprs.selection_predicates)?,
            row_checks: fill_row_checks(frame, &exprs.row_checks)?,
        }))
    }

    /// The multi-table targets with this execution's parameters and session
    /// values.
    pub fn instantiate_join(&self, frame: &Frame<'_>) -> Result<Vec<CompiledJoinTarget>, DbError> {
        let _span = trixdb_core::stage::enter(trixdb_core::stage::Stage::Instantiation);
        let CompiledWriteBody::Join { targets, .. } = &self.body else {
            return Err(DbError::Internal(
                "instantiate a single-table write as a multi-table write".into(),
            ));
        };
        targets
            .iter()
            .map(|target| {
                Ok(CompiledJoinTarget {
                    target: target.target.clone(),
                    columns: target.columns.clone(),
                    assignments: fill_assignments(frame, &target.assignments)?,
                })
            })
            .collect()
    }

    /// The compiled access with this execution's keys. When a key guard fails,
    /// the filled predicate decides.
    pub fn access(
        &self,
        target: &CompiledTarget,
        access: &AccessTemplate,
        filled: Option<&BoundExpr>,
        frame: &Frame<'_>,
    ) -> Result<CandidateAccess, DbError> {
        let table = &target.table;
        let bound = access.bind(table, |key| frame.key(&key.side, &key.operand))?;
        Ok(match bound {
            Some(bound) => CandidateAccess {
                path: bound.path,
                partition_bounds: bound.partition_bounds,
            },
            None => {
                let predicate = filled.and_then(strip_subquery_conjuncts);
                CandidateAccess {
                    path: choose_access(table, predicate.as_ref(), false),
                    partition_bounds: partition_bounds(table, predicate.as_ref()),
                }
            }
        })
    }
}

fn fill_assignments(
    frame: &Frame<'_>,
    assignments: &[(usize, BoundExpr)],
) -> Result<Vec<(usize, BoundExpr)>, DbError> {
    assignments
        .iter()
        .map(|(column, expr)| Ok((*column, frame.expr(expr)?)))
        .collect()
}

fn fill_row_checks(
    frame: &Frame<'_>,
    checks: &[ViewRowCheck],
) -> Result<Vec<ViewRowCheck>, DbError> {
    checks
        .iter()
        .map(|check| {
            Ok(ViewRowCheck {
                view: check.view.clone(),
                predicate: frame.expr(&check.predicate)?,
            })
        })
        .collect()
}

/// One row of cells with this execution's values.
pub fn fill_cells(frame: &Frame<'_>, cells: &[ValuesCell]) -> Result<Vec<ValuesCell>, DbError> {
    cells
        .iter()
        .map(|cell| {
            Ok(match cell {
                ValuesCell::Default => ValuesCell::Default,
                ValuesCell::Expr(expr) => ValuesCell::Expr(frame.expr(expr)?),
            })
        })
        .collect()
}

/// A bound `INSERT` into one table.
pub struct CompiledInsert {
    pub program: InsertProgram,
    pub target: CompiledTarget,
    pub inputs: BoundInsertInputs,
    upsert: Option<BoundUpsert>,
    returning: Option<BoundReturning>,
    checks: Vec<ViewRowCheck>,
    /// MySQL `INSERT IGNORE`: conversion failures become warnings.
    pub ignore: bool,
    /// Every value of an execution is a slot, so other binds may fill it.
    template: bool,
}

impl CompiledInsert {
    pub fn inputs_are_template(&self) -> bool {
        self.template
    }

    pub fn resolve(
        slot: &CompiledSlot,
        lowering: &Lowering<'_>,
        source: &dyn InsertPlanSource,
    ) -> Result<Arc<Self>, DbError> {
        resolve(slot, lowering, |context| {
            let target = source.lower_target(context)?;
            let program = InsertProgram::compile(lowering, &target)?;
            let table = Arc::clone(&program.table);
            Ok(Self {
                inputs: source.lower_inputs(context, program.target_columns.len())?,
                upsert: source.lower_upsert(context, &table)?,
                returning: source.lower_returning(context, &table)?,
                checks: source.lower_checks(context, &table)?,
                target: CompiledTarget::compile(
                    lowering.catalog,
                    table,
                    lowering.notes,
                    lowering.compiler,
                )?,
                program,
                ignore: source.ignore(),
                template: context.is_reusable(),
            })
        })
    }

    pub fn has_upsert(&self) -> bool {
        self.upsert.is_some()
    }

    pub fn upsert(&self, frame: &Frame<'_>) -> Result<Option<BoundUpsert>, DbError> {
        Ok(match &self.upsert {
            None => None,
            Some(BoundUpsert::Ignore) => Some(BoundUpsert::Ignore),
            Some(BoundUpsert::Replace) => Some(BoundUpsert::Replace),
            Some(BoundUpsert::Update(assignments)) => {
                Some(BoundUpsert::Update(fill_assignments(frame, assignments)?))
            }
        })
    }

    pub fn returning(&self, frame: &Frame<'_>) -> Result<Option<BoundReturning>, DbError> {
        fill_returning(frame, &self.returning)
    }

    pub fn checks(&self, frame: &Frame<'_>) -> Result<Vec<ViewRowCheck>, DbError> {
        fill_row_checks(frame, &self.checks)
    }
}

fn fill_returning(
    frame: &Frame<'_>,
    returning: &Option<BoundReturning>,
) -> Result<Option<BoundReturning>, DbError> {
    returning
        .as_ref()
        .map(|returning| {
            Ok(BoundReturning {
                exprs: frame.exprs(&returning.exprs)?,
                names: returning.names.clone(),
            })
        })
        .transpose()
}

/// A body bound against the columns its source query produced, kept while the
/// query keeps producing them.
struct SourceBound<T>(Mutex<Option<(Vec<ColumnMeta>, Arc<T>)>>);

impl<T> Default for SourceBound<T> {
    fn default() -> Self {
        Self(Mutex::new(None))
    }
}

impl<T> SourceBound<T> {
    fn resolve(
        &self,
        lowering: &Lowering<'_>,
        headings: &[ColumnMeta],
        lower: impl Fn(&LowerContext<'_>) -> Result<T, DbError>,
    ) -> Result<Arc<T>, DbError> {
        let known = self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .filter(|(bound_for, _)| bound_for.as_slice() == headings)
            .map(|(_, bound)| Arc::clone(bound));
        if let Some(bound) = known {
            return Ok(bound);
        }
        let context = lowering.context(true);
        match lower(&context) {
            Ok(bound) if context.is_reusable() => {
                let bound = Arc::new(bound);
                *self.0.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some((headings.to_vec(), Arc::clone(&bound)));
                Ok(bound)
            }
            _ => lower(&lowering.context(false)).map(Arc::new),
        }
    }
}

/// A bound `MERGE`. Its clauses read the columns of a source that only
/// running the source names.
pub struct CompiledMerge {
    pub bound: BoundTable,
    pub target: CompiledTarget,
    pub source: BoundMergeSource,
    returning: Option<BoundReturning>,
    body: SourceBound<MergeBody>,
}

pub struct MergeBody {
    pub on: BoundExpr,
    pub clauses: Vec<MergeClause>,
    pub captures: Option<Arc<dyn DmlSubqueryPlan>>,
}

pub enum MergeClause {
    Update {
        clause: Option<BoundExpr>,
        update: Option<BoundExpr>,
        delete: Option<BoundExpr>,
        assignments: Vec<(usize, BoundExpr)>,
    },
    Delete {
        clause: Option<BoundExpr>,
    },
    Insert {
        clause: Option<BoundExpr>,
        insert: Option<BoundExpr>,
        program: InsertProgram,
        rows: Vec<Vec<ValuesCell>>,
    },
}

impl CompiledMerge {
    pub fn resolve(
        slot: &CompiledSlot,
        lowering: &Lowering<'_>,
        source: &dyn MergePlanSource,
    ) -> Result<Arc<Self>, DbError> {
        resolve(slot, lowering, |context| {
            let bound = source.lower_target(context)?;
            let table = bound.resolve(lowering.catalog)?;
            Ok(Self {
                returning: source.lower_returning(context, &table, &bound.qualifier)?,
                source: source.lower_source(context)?,
                target: CompiledTarget::compile(
                    lowering.catalog,
                    table,
                    lowering.notes,
                    lowering.compiler,
                )?,
                bound,
                body: SourceBound::default(),
            })
        })
    }

    pub fn returning(&self, frame: &Frame<'_>) -> Result<Option<BoundReturning>, DbError> {
        fill_returning(frame, &self.returning)
    }

    /// The clauses of one execution over a source with these columns.
    pub fn body(
        &self,
        lowering: &Lowering<'_>,
        source: &dyn MergePlanSource,
        headings: &[ColumnMeta],
        frame: &Frame<'_>,
    ) -> Result<MergeBody, DbError> {
        let template = self.body.resolve(lowering, headings, |context| {
            let scope = source_scope(headings, self.source.qualifier.as_deref());
            let body =
                source.lower_body(context, &self.target.table, &self.bound.qualifier, &scope)?;
            Ok(MergeBody {
                on: body.on_cond,
                clauses: body
                    .clauses
                    .into_iter()
                    .map(|clause| merge_clause(lowering, clause))
                    .collect::<Result<_, _>>()?,
                captures: body.captures,
            })
        })?;
        Ok(MergeBody {
            on: frame.expr(&template.on)?,
            clauses: template
                .clauses
                .iter()
                .map(|clause| clause.instantiate(lowering, frame))
                .collect::<Result<_, _>>()?,
            captures: template.captures.clone(),
        })
    }
}

/// The columns of a materialized source as later clauses name them.
fn source_scope(headings: &[ColumnMeta], qualifier: Option<&str>) -> trixdb_ir::Scope {
    trixdb_ir::Scope {
        columns: headings
            .iter()
            .map(|heading| {
                trixdb_ir::ScopeColumn::new(
                    heading.name.clone(),
                    qualifier.map(str::to_string),
                    heading.data_type.clone(),
                    false,
                )
            })
            .collect(),
        fulltext_indexes: Vec::new(),
    }
}

fn merge_clause(lowering: &Lowering<'_>, clause: BoundMergeClause) -> Result<MergeClause, DbError> {
    Ok(match clause {
        BoundMergeClause::MatchedUpdate {
            clause_pred,
            update_pred,
            delete_pred,
            assignments,
        } => MergeClause::Update {
            clause: clause_pred,
            update: update_pred,
            delete: delete_pred,
            assignments,
        },
        BoundMergeClause::MatchedDelete { clause_pred } => MergeClause::Delete {
            clause: clause_pred,
        },
        BoundMergeClause::NotMatchedInsert {
            clause_pred,
            insert_pred,
            target,
            values_rows,
        } => MergeClause::Insert {
            clause: clause_pred,
            insert: insert_pred,
            program: InsertProgram::compile(lowering, &target)?,
            rows: values_rows,
        },
    })
}

impl MergeClause {
    fn instantiate(&self, lowering: &Lowering<'_>, frame: &Frame<'_>) -> Result<Self, DbError> {
        Ok(match self {
            Self::Update {
                clause,
                update,
                delete,
                assignments,
            } => Self::Update {
                clause: frame.option(clause)?,
                update: frame.option(update)?,
                delete: frame.option(delete)?,
                assignments: fill_assignments(frame, assignments)?,
            },
            Self::Delete { clause } => Self::Delete {
                clause: frame.option(clause)?,
            },
            Self::Insert {
                clause,
                insert,
                program,
                rows,
            } => Self::Insert {
                clause: frame.option(clause)?,
                insert: frame.option(insert)?,
                program: program.for_statement(lowering)?.into_owned(),
                rows: rows
                    .iter()
                    .map(|row| fill_cells(frame, row))
                    .collect::<Result<_, _>>()?,
            },
        })
    }
}

/// A bound Oracle multitable `INSERT`.
#[derive(Default)]
pub struct CompiledInsertAll {
    body: SourceBound<InsertAllBody>,
}

pub struct InsertAllBody {
    pub plan: InsertAllPlan,
    pub captures: Option<Arc<dyn DmlSubqueryPlan>>,
}

pub enum InsertAllPlan {
    Unconditional(Vec<InsertAllTarget>),
    Conditional {
        is_first: bool,
        whens: Vec<(BoundExpr, Vec<InsertAllTarget>)>,
        elses: Vec<InsertAllTarget>,
    },
}

pub struct InsertAllTarget {
    pub program: InsertProgram,
    pub values: Option<Vec<ValuesCell>>,
}

impl InsertAllTarget {
    fn instantiate(&self, lowering: &Lowering<'_>, frame: &Frame<'_>) -> Result<Self, DbError> {
        Ok(Self {
            program: self.program.for_statement(lowering)?.into_owned(),
            values: self
                .values
                .as_deref()
                .map(|cells| fill_cells(frame, cells))
                .transpose()?,
        })
    }
}

impl CompiledInsertAll {
    pub fn resolve(slot: &CompiledSlot) -> Result<Arc<Self>, DbError> {
        slot.get_or_try_init(|| Ok(Self::default()))
    }

    pub fn body(
        &self,
        lowering: &Lowering<'_>,
        source: &dyn InsertAllPlanSource,
        headings: &[ColumnMeta],
        frame: &Frame<'_>,
    ) -> Result<InsertAllBody, DbError> {
        let compile = |targets: Vec<BoundInsertAllTarget>| {
            targets
                .into_iter()
                .map(|target| {
                    Ok(InsertAllTarget {
                        program: InsertProgram::compile(
                            lowering,
                            &BoundInsertTarget {
                                table: target.table,
                                target_columns: target.target_columns,
                            },
                        )?,
                        values: target.values,
                    })
                })
                .collect::<Result<Vec<_>, DbError>>()
        };
        let template = self.body.resolve(lowering, headings, |context| {
            let lowered = source.lower_plan(context, &source_scope(headings, None))?;
            Ok(InsertAllBody {
                plan: match lowered.plan {
                    BoundInsertAllPlan::Unconditional(targets) => {
                        InsertAllPlan::Unconditional(compile(targets)?)
                    }
                    BoundInsertAllPlan::Conditional {
                        is_first,
                        whens,
                        elses,
                    } => InsertAllPlan::Conditional {
                        is_first,
                        whens: whens
                            .into_iter()
                            .map(|(when, targets)| Ok((when, compile(targets)?)))
                            .collect::<Result<_, DbError>>()?,
                        elses: compile(elses)?,
                    },
                },
                captures: lowered.captures,
            })
        })?;
        let fill = |targets: &[InsertAllTarget]| {
            targets
                .iter()
                .map(|target| target.instantiate(lowering, frame))
                .collect::<Result<Vec<_>, DbError>>()
        };
        Ok(InsertAllBody {
            plan: match &template.plan {
                InsertAllPlan::Unconditional(targets) => {
                    InsertAllPlan::Unconditional(fill(targets)?)
                }
                InsertAllPlan::Conditional {
                    is_first,
                    whens,
                    elses,
                } => InsertAllPlan::Conditional {
                    is_first: *is_first,
                    whens: whens
                        .iter()
                        .map(|(when, targets)| Ok((frame.expr(when)?, fill(targets)?)))
                        .collect::<Result<_, DbError>>()?,
                    elses: fill(elses)?,
                },
            },
            captures: template.captures.clone(),
        })
    }
}
