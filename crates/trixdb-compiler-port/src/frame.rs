//! The values one execution supplies to compiled expressions.

use std::borrow::Cow;
use std::cell::OnceCell;

use trixdb_core::{DataType, DbError, Dialect, Value};
use trixdb_ir::expr::{
    AggregateSpec, BoundExpr, ExprKind, Filled, HierarchyExtras, HierarchyPath, SlotValues,
    SortKey, WindowFunc, WindowSpec, bind_is_plain, bind_literal, normalize_literal,
    normalize_value,
};
use trixdb_ir::{EvalCtx, RuntimeSlot, RuntimeSlotFrame};

use crate::bind_config::BindConfig;

/// Completes an expression after an execution has filled its bind slots. The
/// SQL frontend supplies this for dialects whose implicit conversions depend on
/// the runtime operand values. It leaves a lone literal as it is: a key that is
/// one bind is read without completing it.
pub type ExprCompleter = fn(&dyn BindConfig, BoundExpr) -> Result<BoundExpr, DbError>;

/// Binds, session values and the enclosing row of one execution. Opening a
/// compiled plan asks it for the expressions its operators own.
pub struct Frame<'a> {
    binds: &'a [Value],
    /// The enclosing block's row, for a correlated program.
    outer: &'a [Value],
    config: &'a dyn BindConfig,
    slots: Option<&'a RuntimeSlotFrame>,
    /// Captured on first use when the caller brought no frame of its own.
    captured: OnceCell<RuntimeSlotFrame>,
    /// The plan is opened for its result description only: values that must be
    /// supplied, such as a row limit, are not read.
    describing: bool,
    completer: Option<ExprCompleter>,
}

impl<'a> Frame<'a> {
    pub fn new(
        binds: &'a [Value],
        config: &'a dyn BindConfig,
        slots: Option<&'a RuntimeSlotFrame>,
    ) -> Self {
        Self {
            binds,
            outer: &[],
            config,
            slots,
            captured: OnceCell::new(),
            describing: false,
            completer: None,
        }
    }

    /// Complete expressions after filling their slots with this frontend's
    /// implicit conversions.
    pub fn with_completer(mut self, completer: ExprCompleter) -> Self {
        self.completer = Some(completer);
        self
    }

    pub fn with_outer(mut self, outer: &'a [Value]) -> Self {
        self.outer = outer;
        self
    }

    pub fn describing(mut self) -> Self {
        self.describing = true;
        self
    }

    pub fn is_describing(&self) -> bool {
        self.describing
    }

    fn slots(&self) -> &RuntimeSlotFrame {
        match self.slots {
            Some(slots) => slots,
            None => self
                .captured
                .get_or_init(|| self.config.capture_runtime_frame()),
        }
    }

    /// The expression an operator of this execution owns.
    pub fn expr(&self, expr: &BoundExpr) -> Result<BoundExpr, DbError> {
        if self.unchanged(expr) {
            return Ok(expr.clone());
        }
        if self.config.dialect() != Dialect::MySql {
            let filled = expr.fill_slots(&mut &*self)?;
            return match self.completer {
                Some(complete) => complete(self.config, filled),
                None => Ok(filled),
            };
        }
        expr.clone()
            .with_env(self.slots().env.clone())
            .fill_slots(&mut &*self)
    }

    /// The value of an expression that is only a bind needing no conversion,
    /// read without building the filled expression; `None` for any other
    /// expression. Evaluating [`Self::expr`] of it gives the same value.
    pub fn bind_value(&self, expr: &BoundExpr) -> Result<Option<Value>, DbError> {
        if self.completer.is_some() {
            return Ok(None);
        }
        let Some((index, declared)) = expr.lone_bind_slot() else {
            return Ok(None);
        };
        let value = self.bind_input(index)?;
        Ok(bind_is_plain(&value, declared).then_some(value))
    }

    /// The bind at `index` as an expression receives it.
    fn bind_input(&self, index: usize) -> Result<Value, DbError> {
        let Some(value) = self.binds.get(index) else {
            return Err(DbError::TypeMismatch(format!(
                "bind requires value at index {index}, but only {} values were supplied",
                self.binds.len()
            )));
        };
        Ok(match value {
            Value::Varchar(text) if text.is_empty() && self.config.empty_string_as_null() => {
                Value::Null
            }
            other => other.clone(),
        })
    }

    /// Whether [`Self::expr`] returns `expr` as it is.
    fn unchanged(&self, expr: &BoundExpr) -> bool {
        !expr.has_slots() && (self.config.dialect() != Dialect::MySql || !expr.needs_env())
    }

    /// [`Self::expr`] without a copy when nothing has to be filled in.
    pub fn expr_cow<'e>(&self, expr: &'e BoundExpr) -> Result<Cow<'e, BoundExpr>, DbError> {
        if self.unchanged(expr) {
            Ok(Cow::Borrowed(expr))
        } else {
            self.expr(expr).map(Cow::Owned)
        }
    }

    pub fn option(&self, expr: &Option<BoundExpr>) -> Result<Option<BoundExpr>, DbError> {
        expr.as_ref().map(|expr| self.expr(expr)).transpose()
    }

    pub fn exprs(&self, exprs: &[BoundExpr]) -> Result<Vec<BoundExpr>, DbError> {
        exprs.iter().map(|expr| self.expr(expr)).collect()
    }

    /// The value of an operand compared with `side`, in the spelling `side`
    /// stores. `None` when the values of this execution leave it an expression.
    pub fn key(&self, side: &BoundExpr, operand: &BoundExpr) -> Result<Option<Value>, DbError> {
        // A bind needing no conversion is its value, read without filling an
        // expression for it.
        let lone = operand.as_ref().typed_bind().unwrap_or(operand.as_ref());
        if let ExprKind::BindSlot { index, data_type } = lone.node() {
            let mut value = self.bind_input(*index)?;
            if bind_is_plain(&value, data_type) {
                normalize_value(side, &mut value);
                return Ok(Some(value));
            }
        }
        let mut operand = match operand.as_ref().typed_bind() {
            Some(bind) => self.expr(&bind.to_expr())?,
            None => self.expr(operand)?,
        };
        normalize_literal(side, &mut operand);
        Ok(match operand.node() {
            ExprKind::Literal(value) => Some(value.clone()),
            // A typed bind may fill to CAST(literal AS type). Evaluate only
            // this constant cast, and fall back to the predicate on failure.
            // In particular, an empty scan must not raise a conversion error.
            ExprKind::Cast { .. } => {
                // AccessTemplate admits only execution-constant operands. The
                // filled cast can therefore be tried without a row, and an
                // error leaves evaluation to the residual predicate.
                operand.eval(&trixdb_core::Row::new(Vec::new())).ok()
            }
            // UUID boundaries are deterministic and admitted as key operands
            // only when their input is execution-constant. A failed conversion
            // leaves evaluation to the residual predicate.
            ExprKind::Scalar {
                func:
                    trixdb_ir::expr::ScalarFunc::UuidV7Min | trixdb_ir::expr::ScalarFunc::UuidV7Max,
                ..
            } => operand.eval(&trixdb_core::Row::new(Vec::new())).ok(),
            // The access template admits only fixed, numeric calendar models.
            // A failed conversion stays in the residual predicate, preserving
            // the evaluation phase for empty scans and short circuits.
            ExprKind::Scalar {
                func:
                    trixdb_ir::expr::ScalarFunc::Oracle(
                        trixdb_ir::expr::OracleFunc::ToDate
                        | trixdb_ir::expr::OracleFunc::ToTimestamp,
                    ),
                args,
            } if trixdb_ir::expr::fixed_oracle_calendar_args(args) => {
                operand.eval(&trixdb_core::Row::new(Vec::new())).ok()
            }
            ExprKind::Scalar {
                func: trixdb_ir::expr::ScalarFunc::MySql(call),
                ..
            } if matches!(
                call.func,
                trixdb_ir::mysql::Func::Typed | trixdb_ir::mysql::Func::SystemVariable
            ) =>
            {
                operand.eval(&trixdb_core::Row::new(Vec::new())).ok()
            }
            _ => None,
        })
    }

    pub fn sort_keys(&self, keys: &[SortKey]) -> Result<Vec<SortKey>, DbError> {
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

    pub fn aggregate(&self, spec: &AggregateSpec) -> Result<AggregateSpec, DbError> {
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

    pub fn window(&self, spec: &WindowSpec) -> Result<WindowSpec, DbError> {
        let mut spec = spec.clone();
        if let WindowFunc::Aggregate(aggregate) = &mut spec.func {
            **aggregate = self.aggregate(aggregate)?;
        }
        spec.args = self.exprs(&spec.args)?;
        spec.partition = self.exprs(&spec.partition)?;
        for key in &mut spec.order {
            key.expr = self.expr(&key.expr)?;
        }
        if let Some(frame) = &mut spec.frame {
            for bound in [&mut frame.start, &mut frame.end] {
                if let Some(key) = bound.key_mut() {
                    *key = self.expr(&*key)?;
                }
            }
        }
        Ok(spec)
    }

    pub fn hierarchy(&self, extras: &HierarchyExtras) -> Result<HierarchyExtras, DbError> {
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
}

impl SlotValues for &Frame<'_> {
    fn bind(&mut self, index: usize, declared: &DataType) -> Result<BoundExpr, DbError> {
        Ok(bind_literal(self.bind_input(index)?, declared))
    }

    fn bind_filled(&mut self, index: usize, declared: &DataType) -> Result<Filled, DbError> {
        let value = self.bind_input(index)?;
        Ok(if bind_is_plain(&value, declared) {
            Filled::Value(value)
        } else {
            Filled::Expr(bind_literal(value, declared))
        })
    }

    fn outer(&mut self, index: usize) -> Result<Value, DbError> {
        self.outer
            .get(index)
            .cloned()
            .ok_or_else(|| DbError::Internal(format!("outer column {index} has no value")))
    }

    fn runtime(&mut self, slot: &RuntimeSlot) -> Result<Value, DbError> {
        let slots = self.slots();
        EvalCtx::EMPTY.with_slots(slots).slot(slot)
    }
}
