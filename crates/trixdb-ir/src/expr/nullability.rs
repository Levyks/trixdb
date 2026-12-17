//! Whether a result column is described as `NOT NULL`.
//!
//! Vendors answer this from the shape of the expression, not from its values,
//! and clients read the answer back through the driver. The two products
//! disagree on how far they look: Oracle describes every computed value as
//! nullable, MySQL follows the operands.

use super::arena::{ExprKind, ExprRef};
use super::mysql::MySqlFunc;
use super::mysql_basic::Basic;
use super::{BoundExpr, ScalarFunc};
use crate::spec::{AggregateFunc, AggregateSpec, KeepInner, WindowFunc, WindowSpec};
use crate::{BinaryOp, RuntimeSlot};
use trixdb_core::{DataType, Value};

/// How a dialect describes computed values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NullabilityRule {
    /// Only a column reference can be `NOT NULL`.
    Columns,
    /// A computed value is `NOT NULL` when its operands are and the operation
    /// cannot produce NULL from them.
    Operands,
}

/// What an expression may refer to.
pub struct NullabilityInput<'a> {
    pub rule: NullabilityRule,
    /// Whether the input column at a position may be NULL.
    pub column: &'a dyn Fn(usize) -> bool,
    /// The aggregates `AggregateRef` points into.
    pub aggregates: &'a [AggregateSpec<BoundExpr>],
    /// Whether the input column at a position is itself a grouping key.
    pub group_key: &'a dyn Fn(usize) -> bool,
}

impl NullabilityInput<'_> {
    /// Whether the result column `expr` produces is described as nullable.
    pub fn nullable<'e>(&self, expr: impl Into<ExprRef<'e>>) -> bool {
        let expr = expr.into();
        match self.rule {
            NullabilityRule::Columns => match expr.node() {
                ExprKind::Column { index, .. } => (self.column)(*index),
                ExprKind::AggregateRef(index) => self
                    .aggregates
                    .get(*index)
                    .is_none_or(|spec| self.aggregate(spec)),
                ExprKind::Aggregate(spec) => self.aggregate(spec),
                _ => true,
            },
            NullabilityRule::Operands => self.operands(expr),
        }
    }

    pub fn window(&self, spec: &WindowSpec<BoundExpr>) -> bool {
        if self.rule == NullabilityRule::Columns {
            return true;
        }
        match &spec.func {
            WindowFunc::RowNumber
            | WindowFunc::Rank
            | WindowFunc::DenseRank
            | WindowFunc::PercentRank
            | WindowFunc::CumeDist
            | WindowFunc::Ntile => false,
            // Without a default, a row outside the partition is NULL.
            WindowFunc::Lag | WindowFunc::Lead => {
                spec.args
                    .first()
                    .is_none_or(|value| self.operands(value.as_ref()))
                    || spec
                        .args
                        .get(2)
                        .is_none_or(|value| self.operands(value.as_ref()))
            }
            WindowFunc::Aggregate(spec) => spec.func != AggregateFunc::Count,
            _ => true,
        }
    }

    fn aggregate(&self, spec: &AggregateSpec<BoundExpr>) -> bool {
        match self.rule {
            NullabilityRule::Columns => {
                // The extreme of a grouping key is the key.
                !matches!(spec.func, AggregateFunc::Min | AggregateFunc::Max)
                    || spec.arg.as_ref().is_none_or(|arg| match arg.node() {
                        ExprKind::Column { index, .. } => {
                            !(self.group_key)(*index) || (self.column)(*index)
                        }
                        _ => true,
                    })
            }
            NullabilityRule::Operands => !matches!(
                spec.func,
                AggregateFunc::Count
                    | AggregateFunc::Keep {
                        inner: KeepInner::Count,
                        ..
                    }
            ),
        }
    }

    fn operands(&self, expr: ExprRef<'_>) -> bool {
        match expr.node() {
            ExprKind::Literal(value) => matches!(value, Value::Null),
            ExprKind::Column { index, .. } => (self.column)(*index),
            ExprKind::RuntimeSlot { slot, .. } => matches!(
                slot,
                RuntimeSlot::User
                    | RuntimeSlot::CurrentSchema
                    | RuntimeSlot::UserVariable(_)
                    | RuntimeSlot::SystemVariable(_)
            ),
            ExprKind::Unary { expr, .. } => self.operands(expr),
            ExprKind::Binary { left, op, right } => match op {
                // Division by zero is NULL; a string result may outgrow the
                // largest packet, which is NULL too.
                BinaryOp::Divide | BinaryOp::Modulo | BinaryOp::StringConcat => true,
                _ => self.operands(left) || self.operands(right),
            },
            ExprKind::IsNull { .. } | ExprKind::IsBool { .. } => false,
            ExprKind::Between {
                expr, low, high, ..
            } => self.operands(expr) || self.operands(low) || self.operands(high),
            ExprKind::InList { expr, list, .. } => {
                self.operands(expr) || list.iter().any(|item| self.operands(item))
            }
            ExprKind::Like { expr, pattern, .. } => self.operands(expr) || self.operands(pattern),
            ExprKind::Cast { expr, data_type } => {
                !matches!(
                    data_type,
                    DataType::Int64 | DataType::Float64 | DataType::Decimal { .. }
                ) || self.operands(expr)
            }
            ExprKind::Case {
                conditions,
                else_result,
                ..
            } => {
                else_result.is_none_or(|result| self.operands(result))
                    || conditions.iter().any(|(_, result)| self.operands(result))
            }
            ExprKind::Scalar { func, args } => match result_of(func) {
                Produces::NeverNull => false,
                Produces::NullFromAny => args.iter().any(|arg| self.operands(arg)),
                Produces::NullFromAll => args.iter().all(|arg| self.operands(arg)),
                Produces::Nullable => true,
            },
            ExprKind::Aggregate(spec) => self.aggregate(spec),
            ExprKind::AggregateRef(index) => self
                .aggregates
                .get(*index)
                .is_none_or(|spec| self.aggregate(spec)),
            ExprKind::BindSlot { .. }
            | ExprKind::Outer { .. }
            | ExprKind::SequenceRef { .. }
            | ExprKind::ScalarSubquery { .. }
            | ExprKind::ScalarSubqueryEval { .. }
            | ExprKind::InSubquery { .. } => true,
        }
    }
}

enum Produces {
    NeverNull,
    NullFromAny,
    NullFromAll,
    Nullable,
}

/// Every function that can be NULL for non-NULL arguments is `Nullable`.
/// That includes all string results, which are NULL past the packet limit.
fn result_of(func: &ScalarFunc) -> Produces {
    match func {
        ScalarFunc::Coalesce | ScalarFunc::Nvl => Produces::NullFromAll,
        ScalarFunc::Abs
        | ScalarFunc::Sign
        | ScalarFunc::Round
        | ScalarFunc::Trunc
        | ScalarFunc::Floor
        | ScalarFunc::Ceil
        | ScalarFunc::Length
        | ScalarFunc::Ascii
        | ScalarFunc::Instr
        | ScalarFunc::Greatest(_)
        | ScalarFunc::Least(_)
        | ScalarFunc::EnumOrdinal => Produces::NullFromAny,
        ScalarFunc::MySql(MySqlFunc::Basic(basic)) => match basic {
            Basic::Pi => Produces::NeverNull,
            Basic::CharLength
            | Basic::Ord
            | Basic::Locate
            | Basic::Strcmp
            | Basic::Field
            | Basic::FindInSet
            | Basic::Truncate => Produces::NullFromAny,
            _ => Produces::Nullable,
        },
        ScalarFunc::MySql(MySqlFunc::UnixTimestamp) => Produces::NullFromAny,
        _ => Produces::Nullable,
    }
}
