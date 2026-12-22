//! Compiled query programs.
//!
//! A [`QueryProgram`] is bound and rewritten once from a parsed query, and its
//! physical plan is compiled once per set of plan controls. Each execution
//! opens that plan with its own [`Frame`] (bind values and captured session
//! slots) and builds fresh operators, which own copies of the expressions with
//! the frame's values filled in.

use std::sync::{Arc, Mutex};

use trixdb_compiler_port::Frame;
use trixdb_core::{ColumnMeta, DbError, Value};
use trixdb_executor::PlannedQuery;
use trixdb_planner::access::{AccessTemplate, BoundAccess};
use trixdb_planner::simplify;
use trixdb_syntax::ast::{Query, TableWithJoins};

use crate::catalog::TableDef;

use super::compiled::{CompiledQuery, open_query};
use super::direct::DirectPlan;
use super::{LogicalQuery, QueryColumnUsage, ReadContext, access_path, bind, build_operators};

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

    /// Compile the joined row source of a multi-table write, keeping parameter
    /// and session slots deferred until each execution.
    pub(crate) fn compile_write_source(
        from: &[TableWithJoins],
        selection: Option<&trixdb_syntax::ast::Expr>,
        ctx: &ReadContext<'_, '_>,
        usage: &QueryColumnUsage,
    ) -> Result<Option<Self>, DbError> {
        let logical = bind::bind_write_source(from, selection, ctx, usage, true)?;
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
        let physical = self.lower(ctx, &frame_of(ctx).describing())?;
        Ok(super::described(physical).0)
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
        self.logical.outer_reach > 0
    }

    pub(crate) fn outer_reach(&self) -> usize {
        self.logical.outer_reach
    }

    pub(crate) fn is_current(&self, catalog_generation: u64) -> bool {
        self.catalog_generation == catalog_generation
    }

    /// Build the operators of one execution.
    pub(crate) fn open(&self, ctx: &ReadContext<'_, '_>) -> Result<PlannedQuery, DbError> {
        let frame = frame_of(ctx);
        if let Some(instr) = &ctx.instr {
            instr.stats.count(&instr.stats.program_opens, 1);
        }
        let physical = self.lower(ctx, &frame)?;
        build_operators(physical, ctx)
    }
}

/// The values of this execution.
pub(crate) fn frame_of<'a>(ctx: &'a ReadContext<'_, '_>) -> Frame<'a> {
    let frame = Frame::new(ctx.binds, ctx.config, ctx.slots).with_outer(outer_values(ctx));
    if ctx.config.dialect() == trixdb_core::Dialect::Oracle {
        frame.with_completer(crate::dialect::oracle::typing::complete_runtime)
    } else {
        frame
    }
}

/// The keys a compiled access takes from this execution, or `None` when a key
/// guard fails and the filled predicate has to decide.
pub(crate) fn bind_access(
    frame: &Frame<'_>,
    access: &AccessTemplate,
    table: &TableDef,
) -> Result<Option<BoundAccess>, DbError> {
    access.bind(table, |key| frame.key(&key.side, &key.operand))
}

pub(crate) fn outer_values<'a>(ctx: &'a ReadContext<'_, '_>) -> &'a [Value] {
    match &ctx.subquery_outer {
        Some((_, Some(values))) => values,
        _ => &[],
    }
}
