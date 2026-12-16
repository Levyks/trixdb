//! The compiled form of an `UPDATE` or `DELETE`, kept with the parsed
//! statement so re-execution does not bind it again.
//!
//! Parameters and dynamic session values stay as slots and are filled per
//! execution. A statement whose binding reads something that moves between
//! executions (a zoned clock, a user variable) is remembered as such and bound
//! on every execution.

use std::borrow::Cow;
use std::fmt;
use std::sync::{Arc, Mutex};

use trixdb_core::{DbError, Value};
use trixdb_ir::access::AccessPath;
use trixdb_planner::access::{AccessTemplate, choose_access, partition_bounds};

use crate::catalog::CatalogState;
use crate::config::LanguageState;
use crate::dml::CompiledTarget;
use crate::expr::ScalarSubqueryCapture;
use trixdb_ir::expr::{BoundExpr, ExprKind, ExprRef, child_exprs};

/// The expressions one execution evaluates.
#[derive(Clone)]
pub(crate) struct WriteExprs {
    pub(crate) assignments: Vec<(usize, BoundExpr)>,
    pub(crate) predicate: Option<BoundExpr>,
    pub(crate) order_keys: Vec<(BoundExpr, bool)>,
    pub(crate) limit: Option<BoundExpr>,
    /// `RETURNING` items over the stored row image.
    pub(crate) returning: Vec<BoundExpr>,
}

pub(crate) struct WriteProgram {
    pub(crate) target: CompiledTarget,
    pub(crate) captures: Vec<ScalarSubqueryCapture>,
    pub(crate) exprs: WriteExprs,
    /// How candidate rows are read, decided with the program from the
    /// predicate's subquery-free conjuncts.
    pub(crate) access: AccessTemplate,
}

/// The candidate read of one execution. It narrows the rows visited; the whole
/// predicate is still evaluated on each.
pub(crate) struct CandidateAccess {
    pub(crate) path: AccessPath,
    pub(crate) partition_bounds: Vec<(trixdb_ir::CompareOp, i64)>,
}

impl WriteProgram {
    /// The compiled access with this execution's keys. `filled` is the
    /// predicate of [`Self::instantiate`], which decides only when a key guard
    /// fails (NULL, or a value that is not exactly a key).
    pub(crate) fn access(
        &self,
        filled: Option<&BoundExpr>,
        binds: &[Value],
        config: &LanguageState,
        slots: &trixdb_ir::RuntimeSlotFrame,
    ) -> Result<CandidateAccess, DbError> {
        let table = &self.target.table;
        let frame = crate::planner::program::Frame::with_values(binds, config, slots);
        Ok(match frame.bind_access(&self.access, table)? {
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

    /// The expressions with this execution's parameters and session values in
    /// place of their slots.
    pub(crate) fn instantiate<'a>(
        &'a self,
        binds: &[Value],
        config: &LanguageState,
        slots: &trixdb_ir::RuntimeSlotFrame,
    ) -> Result<Cow<'a, WriteExprs>, DbError> {
        let _span = trixdb_core::stage::enter(trixdb_core::stage::Stage::Instantiation);
        let exprs = &self.exprs;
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
        let frame = crate::planner::program::Frame::with_values(binds, config, slots);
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

/// One compiled program per parsed statement. A clone of the statement starts
/// empty.
#[derive(Default)]
pub(crate) struct ProgramSlot(Mutex<Option<Cached>>);

impl ProgramSlot {
    /// The program for this cut and these settings. `compile(true)` binds with
    /// deferred slots and reports whether the result may be kept;
    /// `compile(false)` binds this execution's values.
    pub(crate) fn resolve(
        &self,
        engine_id: u64,
        catalog: &CatalogState,
        config: &LanguageState,
        compile: impl Fn(bool) -> Result<(WriteProgram, bool), DbError>,
    ) -> Result<Arc<WriteProgram>, DbError> {
        let bind = crate::prepared::ContextFingerprint::from_config(config).to_bind_key();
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
            Some(None) => return Ok(Arc::new(compile(false)?.0)),
            None => {}
        }
        // A deferred bind that fails is retried with values, which reports the
        // error the statement really has.
        let reusable = match compile(true) {
            Ok((program, true)) => Some(Arc::new(program)),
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
            None => Ok(Arc::new(compile(false)?.0)),
        }
    }
}

impl Clone for ProgramSlot {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl fmt::Debug for ProgramSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProgramSlot")
    }
}
