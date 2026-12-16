//! The compiled form of an `UPDATE` or `DELETE`, kept with the parsed
//! statement so re-execution does not bind it again.
//!
//! Parameters and dynamic session values stay as slots and are filled per
//! execution. A statement whose binding reads something that moves between
//! executions (a zoned clock, a user variable) is remembered as such and bound
//! on every execution.
//!
//! The executor owns the compiled write artifacts and its ports; this engine
//! module owns the generation-tagged cache that remembers them per statement.
//! It also attaches the planner-side subquery capture cache and expression
//! instantiation helpers that need the engine frame.

use std::borrow::Cow;
use std::sync::{Arc, Mutex};

use trixdb_core::{DbError, Value};
use trixdb_planner::access::{choose_access, partition_bounds};

use crate::catalog::CatalogState;
use crate::dialect::BindConfig;
use crate::dml::{
    CandidateAccess, CompiledWriteProgram, DmlWriteProgram, DmlWriteProgramSlot, WriteExprs,
};
use crate::frontend_compiler::subquery::PlannedSubqueryCapture;
use trixdb_ir::expr::{BoundExpr, ExprKind, ExprRef, child_exprs};

/// The compiled program the session cache stores: executor-owned artifacts
/// plus the planner captures that were converted from the binder's raw ones.
pub(crate) struct WriteProgram {
    compiled: CompiledWriteProgram,
    captures: Vec<PlannedSubqueryCapture>,
}

impl WriteProgram {
    fn new(mut compiled: CompiledWriteProgram) -> Self {
        let captures = std::mem::take(&mut compiled.captures)
            .into_iter()
            .map(Into::into)
            .collect();
        Self { compiled, captures }
    }

    pub(crate) fn captures(&self) -> &[PlannedSubqueryCapture] {
        &self.captures
    }
}

impl DmlWriteProgram for WriteProgram {
    fn target(&self) -> &crate::dml::CompiledTarget {
        &self.compiled.target
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn has_subqueries(&self) -> bool {
        !self.captures.is_empty()
    }

    fn access(
        &self,
        filled: Option<&BoundExpr>,
        binds: &[Value],
        config: &dyn BindConfig,
        slots: &trixdb_ir::RuntimeSlotFrame,
    ) -> Result<CandidateAccess, DbError> {
        let table = &self.compiled.target.table;
        let frame = crate::frontend_compiler::program::Frame::with_values(binds, config, slots);
        Ok(match frame.bind_access(&self.compiled.access, table)? {
            Some(bound) => CandidateAccess {
                path: bound.path,
                partition_bounds: bound.partition_bounds,
            },
            None => {
                let predicate = filled.and_then(crate::dml::strip_subquery_conjuncts);
                CandidateAccess {
                    path: choose_access(table, predicate.as_ref(), false),
                    partition_bounds: partition_bounds(table, predicate.as_ref()),
                }
            }
        })
    }

    fn instantiate<'a>(
        &'a self,
        binds: &[Value],
        config: &dyn BindConfig,
        slots: &trixdb_ir::RuntimeSlotFrame,
    ) -> Result<Cow<'a, WriteExprs>, DbError> {
        let _span = trixdb_core::stage::enter(trixdb_core::stage::Stage::Instantiation);
        let exprs = &self.compiled.exprs;
        let slotted = exprs
            .assignments
            .iter()
            .map(|(_, expr)| expr)
            .chain(&exprs.predicate)
            .chain(exprs.order_keys.iter().map(|(expr, _)| expr))
            .chain(&exprs.limit)
            .chain(&exprs.returning)
            .any(has_slot);
        if !slotted {
            return Ok(Cow::Borrowed(exprs));
        }
        let frame = crate::frontend_compiler::program::Frame::with_values(binds, config, slots);
        let fill = |expr: &BoundExpr| frame.expr(expr);
        Ok(Cow::Owned(WriteExprs {
            assignments: exprs
                .assignments
                .iter()
                .map(|(column, expr)| Ok((*column, fill(expr)?)))
                .collect::<Result<_, DbError>>()?,
            predicate: exprs.predicate.as_ref().map(&fill).transpose()?,
            order_keys: exprs
                .order_keys
                .iter()
                .map(|(expr, descending)| Ok((fill(expr)?, *descending)))
                .collect::<Result<_, DbError>>()?,
            limit: exprs.limit.as_ref().map(&fill).transpose()?,
            returning: exprs
                .returning
                .iter()
                .map(&fill)
                .collect::<Result<_, _>>()?,
            returning_names: exprs.returning_names.clone(),
        }))
    }
}

fn has_slot<'a>(expr: impl Into<ExprRef<'a>>) -> bool {
    let expr = expr.into();
    matches!(
        expr.node(),
        ExprKind::BindSlot { .. } | ExprKind::RuntimeSlot { .. }
    ) || child_exprs(expr).into_iter().any(has_slot)
}

/// What a program was compiled against.
struct ProgramKey {
    engine_id: u64,
    generation: u64,
    bind: trixdb_ir::BindKey,
}

/// `None`: the statement binds on every execution.
type Cached = (ProgramKey, Option<Arc<WriteProgram>>);

/// Owns the compiled write program for one statement and bind context. The
/// session text-cache entry or prepared handle owns this slot; the parser
/// carries no engine compilation state.
#[derive(Default)]
pub(crate) struct WriteProgramSlot(Mutex<Option<Cached>>);

impl WriteProgramSlot {
    fn resolve_inner(
        &self,
        engine_id: u64,
        catalog: &CatalogState,
        config: &dyn BindConfig,
        compile: &mut dyn FnMut(bool) -> Result<(CompiledWriteProgram, bool), DbError>,
    ) -> Result<Arc<WriteProgram>, DbError> {
        let bind = crate::prepared::ContextFingerprint::from_parts(
            config.dialect(),
            config.schema().to_string(),
            config.empty_string_as_null(),
            config.date_format().map(str::to_string),
            config.timestamp_format().map(str::to_string),
            config.time_zone_minutes(),
            config.time_zone_region().map(str::to_string),
            config.routine_package().map(str::to_string),
        )
        .to_bind_key();
        let generation = catalog.generation();
        let known = {
            let cached = self.0.lock().unwrap_or_else(|e| e.into_inner());
            cached.as_ref().and_then(|(key, program)| {
                (key.engine_id == engine_id
                    && key.generation == generation
                    && key.bind.same_context(&bind))
                .then(|| program.clone())
            })
        };
        match known {
            Some(Some(program)) => return Ok(program),
            Some(None) => return Ok(Arc::new(WriteProgram::new(compile(false)?.0))),
            None => {}
        }
        // A deferred bind that fails is retried with values, which reports the
        // error the statement really has.
        let reusable = match compile(true) {
            Ok((program, true)) => Some(Arc::new(WriteProgram::new(program))),
            _ => None,
        };
        let key = ProgramKey {
            engine_id,
            generation,
            bind,
        };
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some((key, reusable.clone()));
        match reusable {
            Some(program) => Ok(program),
            None => Ok(Arc::new(WriteProgram::new(compile(false)?.0))),
        }
    }
}

impl DmlWriteProgramSlot for WriteProgramSlot {
    fn resolve(
        &self,
        engine_id: u64,
        catalog: &CatalogState,
        config: &dyn BindConfig,
        compile: &mut dyn FnMut(bool) -> Result<(CompiledWriteProgram, bool), DbError>,
    ) -> Result<Arc<dyn DmlWriteProgram>, DbError> {
        let program = self.resolve_inner(engine_id, catalog, config, compile)?;
        let port: Arc<dyn DmlWriteProgram> = program;
        Ok(port)
    }
}
