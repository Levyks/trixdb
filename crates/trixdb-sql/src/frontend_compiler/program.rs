//! Compiled query programs.
//!
//! A [`QueryProgram`] is bound and rewritten once from a parsed query, and its
//! physical plan is compiled once per set of plan controls. Each execution
//! opens that plan with its own [`Frame`] (bind values and captured session
//! slots) and builds fresh operators, which own copies of the expressions with
//! the frame's values filled in.

use std::sync::{Arc, Mutex};

use sqlparser::ast::Query;
use trixdb_core::{ColumnMeta, DbError, Value};
use trixdb_executor::PlannedQuery;
use trixdb_planner::access::{AccessTemplate, BoundAccess};
use trixdb_planner::simplify;

use crate::catalog::TableDef;
use crate::dialect::BindConfig;
use trixdb_ir::expr::{
    AggregateSpec, BoundExpr, ExprKind, ExprRef, HierarchyExtras, HierarchyPath, SortKey,
    WindowFunc, WindowSpec, child_exprs,
};

use super::compiled::{CompiledQuery, open_query};
use super::direct::DirectPlan;
use super::{
    LogicalQuery, QueryColumnUsage, ReadContext, access_path, bind, build_operators,
    map_bound_children,
};

pub(crate) struct QueryProgram {
    catalog_generation: u64,
    logical: LogicalQuery,
    /// The physical plan last compiled from `logical`.
    compiled: Mutex<Option<(PlanKey, Arc<CompiledQuery>)>>,
}

/// What of an execution's context a physical plan's shape depends on.
#[derive(Clone, Copy, PartialEq, Eq)]
struct PlanKey {
    force_base_scan: bool,
    force_merge_join: bool,
    disable_join_lookup: bool,
    explain_only: bool,
    /// Opened inside an enclosing block's row, where `EXISTS` / `IN` are not
    /// decorrelated.
    in_subquery: bool,
}

impl PlanKey {
    fn of(ctx: &ReadContext<'_, '_>) -> Self {
        let controls = ctx
            .instr
            .as_ref()
            .map(|instr| instr.controls)
            .unwrap_or_default();
        Self {
            force_base_scan: controls.force_base_scan,
            force_merge_join: controls.force_merge_join,
            disable_join_lookup: controls.disable_join_lookup,
            explain_only: ctx.explain_only,
            in_subquery: ctx.subquery_outer.is_some(),
        }
    }
}

impl QueryProgram {
    /// Compile `query`. `None` means its shape depends on the execution it was
    /// bound in, so every execution has to plan it from the syntax tree.
    pub(crate) fn compile(
        query: &Query,
        ctx: &ReadContext<'_, '_>,
        usage: &QueryColumnUsage,
    ) -> Result<Option<Self>, DbError> {
        let _span = trixdb_core::stage::enter(trixdb_core::stage::Stage::Lowering);
        let program = Self::compile_body(query, ctx, usage)?;
        if let Some(instr) = &ctx.instr {
            let counter = if program.is_some() {
                &instr.stats.program_compiles
            } else {
                &instr.stats.program_uncacheable
            };
            instr.stats.count(counter, 1);
        }
        Ok(program)
    }

    /// [`Self::compile`] for a block of an enclosing statement, which is not
    /// counted as a statement program.
    pub(crate) fn compile_body(
        query: &Query,
        ctx: &ReadContext<'_, '_>,
        usage: &QueryColumnUsage,
    ) -> Result<Option<Self>, DbError> {
        let logical = bind::bind_query_template(query, ctx, usage)?;
        Ok(logical.map(|logical| Self {
            catalog_generation: ctx.catalog.generation(),
            logical: simplify::optimize_logical(logical),
            compiled: Mutex::new(None),
        }))
    }

    /// The physical plan of one execution inside an enclosing block's plan.
    pub(crate) fn lower(
        &self,
        ctx: &ReadContext<'_, '_>,
        frame: &Frame<'_>,
    ) -> Result<trixdb_executor::PhysicalQuery, DbError> {
        open_query(&*self.physical(ctx)?, ctx, frame)
    }

    /// The compiled physical plan for this context. The lock is not held while
    /// compiling, which compiles nested programs of its own.
    fn physical(&self, ctx: &ReadContext<'_, '_>) -> Result<Arc<CompiledQuery>, DbError> {
        let key = PlanKey::of(ctx);
        let cached = self
            .compiled
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .filter(|(compiled_for, _)| *compiled_for == key)
            .map(|(_, plan)| Arc::clone(plan));
        if let Some(plan) = cached {
            return Ok(plan);
        }
        let plan = Arc::new(access_path::compile_query(&self.logical, ctx)?);
        *self
            .compiled
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some((key, Arc::clone(&plan)));
        Ok(plan)
    }

    /// The result columns of an execution in `ctx`, taken from its physical
    /// plan. No operator is built. A scalar subquery column is typed by the
    /// plan, not by the logical tree.
    pub(crate) fn describe(&self, ctx: &ReadContext<'_, '_>) -> Result<Vec<ColumnMeta>, DbError> {
        let physical = self.lower(ctx, &Frame { describing: true, ..Frame::new(ctx) })?;
        Ok(if physical.deferred_projection.is_some() {
            physical.output_schema
        } else {
            physical.plan.output_schema().to_vec()
        })
    }

    /// The direct point or index walk that runs this statement without
    /// operators, when its shape has one.
    pub(crate) fn direct_select(&self) -> Option<DirectPlan> {
        DirectPlan::select(&self.logical, self.catalog_generation)
    }

    /// The per-outer-row evaluation of a subquery body without operators, when
    /// its shape allows one.
    pub(crate) fn direct_subquery(&self) -> Option<DirectPlan> {
        DirectPlan::subquery(&self.logical, self.catalog_generation)
    }

    /// Result columns of every execution of this program.
    pub(crate) fn output_schema(&self) -> &[ColumnMeta] {
        &self.logical.output_schema
    }

    /// Whether the query reads a column of an enclosing block.
    pub(crate) fn is_correlated(&self) -> bool {
        self.logical.used_outer
    }

    pub(crate) fn is_current(&self, catalog_generation: u64) -> bool {
        self.catalog_generation == catalog_generation
    }

    /// Build the operators of one execution.
    pub(crate) fn open(&self, ctx: &ReadContext<'_, '_>) -> Result<PlannedQuery, DbError> {
        let captured;
        let slots = match ctx.slots {
            Some(slots) => slots,
            None => {
                captured = ctx.config.capture_runtime_frame();
                &captured
            }
        };
        let frame = Frame { describing: false,
            binds: ctx.binds,
            outer: outer_values(ctx),
            config: ctx.config,
            slots: Some(slots),
        };
        if let Some(instr) = &ctx.instr {
            instr.stats.count(&instr.stats.program_opens, 1);
        }
        let physical = self.lower(ctx, &frame)?;
        build_operators(physical, ctx)
    }
}

/// The per-execution values opening fills into a compiled plan's expressions.
pub(crate) struct Frame<'a> {
    pub(super) describing: bool,
    binds: &'a [Value],
    /// The enclosing block's row, for a correlated program.
    outer: &'a [Value],
    config: &'a dyn BindConfig,
    slots: Option<&'a trixdb_ir::RuntimeSlotFrame>,
}

impl<'a> Frame<'a> {
    pub(crate) fn new<'c: 'a>(ctx: &'a ReadContext<'c, '_>) -> Self {
        Self { describing: false,
            binds: ctx.binds,
            outer: outer_values(ctx),
            config: ctx.config,
            slots: ctx.slots,
        }
    }

    /// A frame over values the caller captured itself.
    pub(crate) fn with_values(
        binds: &'a [Value],
        config: &'a dyn BindConfig,
        slots: &'a trixdb_ir::RuntimeSlotFrame,
    ) -> Self {
        Self { describing: false,
            binds,
            outer: &[],
            config,
            slots: Some(slots),
        }
    }

    /// The expression an operator of this execution owns.
    pub(crate) fn expr(&self, expr: &BoundExpr) -> Result<BoundExpr, DbError> {
        if !has_slot(expr) {
            return Ok(expr.clone());
        }
        Ok(simplify::fold_constants(self.fill(expr.clone())?))
    }

    pub(crate) fn option(&self, expr: &Option<BoundExpr>) -> Result<Option<BoundExpr>, DbError> {
        expr.as_ref().map(|expr| self.expr(expr)).transpose()
    }

    /// The keys a compiled access takes from this execution, or `None` when a
    /// key guard fails and the filled predicate has to decide.
    pub(crate) fn bind_access(
        &self,
        access: &AccessTemplate,
        table: &TableDef,
    ) -> Result<Option<BoundAccess>, DbError> {
        access.bind(table, |key| {
            let mut value = self.expr(&key.operand)?;
            trixdb_frontend_support::expr_bind::normalize_literal(&key.side, &mut value);
            Ok(match value.node() {
                ExprKind::Literal(value) => Some(value.clone()),
                _ => None,
            })
        })
    }

    pub(crate) fn exprs(&self, exprs: &[BoundExpr]) -> Result<Vec<BoundExpr>, DbError> {
        exprs.iter().map(|expr| self.expr(expr)).collect()
    }

    pub(crate) fn sort_keys(&self, keys: &[SortKey]) -> Result<Vec<SortKey>, DbError> {
        keys.iter()
            .map(|key| {
                Ok(SortKey {
                    expr: self.expr(&key.expr)?,
                    desc: key.desc,
                    nulls_first: key.nulls_first,
                })
            })
            .collect()
    }

    pub(crate) fn aggregate(&self, spec: &AggregateSpec) -> Result<AggregateSpec, DbError> {
        let mut spec = spec.clone();
        if let Some(arg) = &mut spec.arg {
            **arg = self.expr(arg)?;
        }
        if let Some(ordered) = &mut spec.ordered {
            for key in &mut ordered.keys {
                key.expr = self.expr(&key.expr)?;
            }
        }
        Ok(spec)
    }

    pub(crate) fn window(&self, spec: &WindowSpec) -> Result<WindowSpec, DbError> {
        let mut spec = spec.clone();
        if let WindowFunc::Aggregate(aggregate) = &mut spec.func {
            **aggregate = self.aggregate(aggregate)?;
        }
        spec.args = self.exprs(&spec.args)?;
        spec.partition = self.exprs(&spec.partition)?;
        for key in &mut spec.order {
            key.expr = self.expr(&key.expr)?;
        }
        Ok(spec)
    }

    pub(crate) fn hierarchy(&self, extras: &HierarchyExtras) -> Result<HierarchyExtras, DbError> {
        let mut extras = extras.clone();
        for key in &mut extras.siblings {
            key.expr = self.expr(&key.expr)?;
        }
        for path in &mut extras.paths {
            match path {
                HierarchyPath::Root(expr) | HierarchyPath::Path(expr, _) => {
                    *expr = self.expr(expr)?;
                }
            }
        }
        Ok(extras)
    }

    fn fill(&self, expr: BoundExpr) -> Result<BoundExpr, DbError> {
        if let ExprKind::BindSlot { index, data_type } = expr.node() {
            let Some(raw) = self.binds.get(*index) else {
                return Err(DbError::TypeMismatch(format!(
                    "bind requires value at index {index}, but only {} values were supplied",
                    self.binds.len()
                )));
            };
            let normalized = match raw {
                Value::Varchar(s) if self.config.empty_string_as_null() && s.is_empty() => {
                    Value::Null
                }
                other => other.clone(),
            };
            // A slot carries a type only when the caller declared one.
            let declared = (*data_type != (trixdb_core::DataType::Varchar { max_len: None }))
                .then_some(data_type);
            return Ok(trixdb_frontend_support::expr_bind::typed_bind(normalized, declared));
        }
        if let ExprKind::Outer { index, .. } = expr.node() {
            let value =
                self.outer.get(*index).cloned().ok_or_else(|| {
                    DbError::Internal(format!("outer column {index} has no value"))
                })?;
            return Ok(BoundExpr::literal(value));
        }
        if let ExprKind::RuntimeSlot { slot, .. } = expr.node() {
            let captured;
            let slots = match self.slots {
                Some(slots) => slots,
                None => {
                    captured = self.config.capture_runtime_frame();
                    &captured
                }
            };
            let value = match slot {
                trixdb_ir::RuntimeSlot::SystemVariable(name)
                    if !slots.system_variables.contains_key(name) =>
                {
                    self.config.system_variable(name)?
                }
                _ => trixdb_ir::EvalCtx::EMPTY.with_slots(slots).slot(slot)?,
            };
            return Ok(BoundExpr::literal(value));
        }
        let mapped = map_bound_children(&expr, |child| self.fill(child.to_expr()))?;
        Ok(match mapped.node() {
            ExprKind::Binary { left, op, right }
                if matches!(
                    op,
                    trixdb_ir::BinaryOp::Eq
                        | trixdb_ir::BinaryOp::NotEq
                        | trixdb_ir::BinaryOp::Lt
                        | trixdb_ir::BinaryOp::LtEq
                        | trixdb_ir::BinaryOp::Gt
                        | trixdb_ir::BinaryOp::GtEq
                ) =>
            {
                let (mut left, mut right) = (left.to_expr(), right.to_expr());
                trixdb_frontend_support::expr_bind::normalize_literal(&left, &mut right);
                trixdb_frontend_support::expr_bind::normalize_literal(&right, &mut left);
                BoundExpr::binary(left, *op, right)
            }
            ExprKind::InList {
                expr: probe,
                list,
                negated,
            } => {
                let probe = probe.to_expr();
                let mut list = list.to_vec();
                for item in &mut list {
                    trixdb_frontend_support::expr_bind::normalize_literal(&probe, item);
                }
                BoundExpr::in_list(probe, list, *negated)
            }
            _ => mapped,
        })
    }
}

fn outer_values<'a>(ctx: &'a ReadContext<'_, '_>) -> &'a [Value] {
    match &ctx.subquery_outer {
        Some((_, Some(values))) => values,
        _ => &[],
    }
}

fn has_slot<'a>(expr: impl Into<ExprRef<'a>>) -> bool {
    let expr = expr.into();
    matches!(
        expr.node(),
        ExprKind::BindSlot { .. } | ExprKind::Outer { .. } | ExprKind::RuntimeSlot { .. }
    ) || child_exprs(expr).into_iter().any(has_slot)
}
