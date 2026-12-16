//! Compiled query programs.
//!
//! A [`QueryProgram`] is bound and rewritten once from a parsed query and is
//! never changed afterwards. Each execution opens it with its own [`Frame`]
//! (bind values and captured session slots): lowering reads the program,
//! chooses access paths for the values at hand and builds fresh operators,
//! which own copies of the expressions with the frame's values filled in.

use sqlparser::ast::Query;
use trixdb_core::{ColumnMeta, DbError, Value};
use trixdb_executor::PlannedQuery;
use trixdb_planner::simplify;

use crate::config::LanguageState;
use trixdb_ir::expr::{
    AggregateSpec, BoundExpr, HierarchyExtras, HierarchyPath, SortKey, WindowFunc, WindowSpec,
    child_exprs,
};

use super::{
    LogicalQuery, QueryColumnUsage, ReadContext, access_path, bind,
    build_operators, map_bound_children,
};

pub(crate) struct QueryProgram {
    catalog_generation: u64,
    logical: LogicalQuery,
    usage: QueryColumnUsage,
}

impl QueryProgram {
    /// Compile `query`. `None` means its shape depends on the execution it was
    /// bound in, so every execution has to plan it from the syntax tree.
    pub(crate) fn compile(
        query: &Query,
        ctx: &ReadContext<'_, '_>,
        usage: &QueryColumnUsage,
    ) -> Result<Option<Self>, DbError> {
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
            usage: usage.clone(),
        }))
    }

    /// The physical plan of one execution inside an enclosing block's plan.
    pub(crate) fn lower(
        &self,
        ctx: &ReadContext<'_, '_>,
        frame: &Frame<'_>,
    ) -> Result<trixdb_executor::PhysicalQuery, DbError> {
        access_path::lower_query(&self.logical, ctx, &self.usage, frame)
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
    pub(crate) fn open(&self, ctx: &ReadContext<'_, '_>) -> Result<DbError> {
        let captured;
        let slots = match ctx.slots {
            Some(slots) => slots,
            None => {
                captured = crate::session::execute::capture_runtime_frame(ctx.config);
                &captured
            }
        };
        let frame = Frame {
            binds: ctx.binds,
            outer: outer_values(ctx),
            config: ctx.config,
            slots: Some(slots),
        };
        if let Some(instr) = &ctx.instr {
            instr.stats.count(&instr.stats.program_opens, 1);
        }
        let physical = access_path::lower_query(&self.logical, ctx, &self.usage, &frame)?;
        build_operators(physical, ctx)
    }
}

/// The per-execution values lowering fills into a program's expressions.
pub(crate) struct Frame<'a> {
    binds: &'a [Value],
    /// The enclosing block's row, for a correlated program.
    outer: &'a [Value],
    config: &'a LanguageState,
    slots: Option<&'a trixdb_ir::RuntimeSlotFrame>,
}

impl<'a> Frame<'a> {
    pub(crate) fn new<'c: 'a>(ctx: &ReadContext<'c, '_>) -> Self {
        Self {
            binds: ctx.binds,
            outer: outer_values(ctx),
            config: ctx.config,
            slots: ctx.slots,
        }
    }

    /// A frame over values the caller captured itself.
    pub(crate) fn with_values(
        binds: &'a [Value],
        config: &'a LanguageState,
        slots: &'a trixdb_ir::RuntimeSlotFrame,
    ) -> Self {
        Self {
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
        if let BoundExpr::BindSlot { index, .. } = expr {
            let Some(raw) = self.binds.get(index) else {
                return Err(DbError::TypeMismatch(format!(
                    "bind requires value at index {index}, but only {} values were supplied",
                    self.binds.len()
                )));
            };
            let normalized = match raw {
                Value::Varchar(s) if self.config.empty_string_as_null && s.is_empty() => {
                    Value::Null
                }
                other => other.clone(),
            };
            return Ok(BoundExpr::Literal(normalized));
        }
        if let BoundExpr::Outer { index, .. } = expr {
            let value = self.outer.get(index).cloned().ok_or_else(|| {
                DbError::Internal(format!("outer column {index} has no value"))
            })?;
            return Ok(BoundExpr::Literal(value));
        }
        if let BoundExpr::RuntimeSlot { slot, .. } = &expr {
            let captured;
            let slots = match self.slots {
                Some(slots) => slots,
                None => {
                    captured = crate::session::execute::capture_runtime_frame(self.config);
                    &captured
                }
            };
            let value = match slot {
                trixdb_ir::RuntimeSlot::SystemVariable(name)
                    if !slots.system_variables.contains_key(name) =>
                {
                    crate::mysql_vars::system_variable(self.config, name)?
                }
                _ => trixdb_ir::EvalCtx::EMPTY.with_slots(slots).slot(slot)?,
            };
            return Ok(BoundExpr::Literal(value));
        }
        let mapped = map_bound_children(expr, |child| self.fill(child))?;
        Ok(match mapped {
            BoundExpr::Binary {
                mut left,
                op,
                mut right,
            } => {
                if matches!(
                    op,
                    trixdb_ir::BinaryOp::Eq
                        | trixdb_ir::BinaryOp::NotEq
                        | trixdb_ir::BinaryOp::Lt
                        | trixdb_ir::BinaryOp::LtEq
                        | trixdb_ir::BinaryOp::Gt
                        | trixdb_ir::BinaryOp::GtEq
                ) {
                    crate::expr::normalize_literal(&left, &mut right);
                    crate::expr::normalize_literal(&right, &mut left);
                }
                BoundExpr::Binary { left, op, right }
            }
            BoundExpr::InList {
                expr: probe,
                mut list,
                negated,
            } => {
                for item in &mut list {
                    crate::expr::normalize_literal(&probe, item);
                }
                BoundExpr::InList {
                    expr: probe,
                    list,
                    negated,
                }
            }
            other => other,
        })
    }
}

fn outer_values<'a>(ctx: &'a ReadContext<'_, '_>) -> &'a [Value] {
    match &ctx.subquery_outer {
        Some((_, Some(values))) => values,
        _ => &[],
    }
}

fn has_slot(expr: &BoundExpr) -> bool {
    matches!(
        expr,
        BoundExpr::BindSlot { .. } | BoundExpr::Outer { .. } | BoundExpr::RuntimeSlot { .. }
    ) || child_exprs(expr).into_iter().any(has_slot)
}
