//! [`VolcanoExpr`] for the IR's bound expression.

use std::borrow::Cow;

use trixdb_core::{DataType, DbError, Row, Value};
use trixdb_ir::expr::{
    self as coerce, BoundExpr, ExprKind, ExprRef, collect_expr_columns, compare_sql_values,
};
use trixdb_ir::value::{NumericOp, numeric_binary, value_to_display_string};
use trixdb_ir::{BinaryOp, CompareOp, EvalCtx};

use super::{VolcanoExpr, VolcanoShape};

impl VolcanoExpr for BoundExpr {
    fn eval_row(&self, row: &Row) -> Result<Value, DbError> {
        self.eval(row)
    }

    fn eval_group(&self, row: &Row, aggregates: &[Value]) -> Result<Value, DbError> {
        self.eval_ctx(row, &EvalCtx::from_aggregates(Some(aggregates)))
    }

    fn eval_borrow<'a>(&'a self, row: &'a Row) -> Result<Cow<'a, Value>, DbError> {
        self.eval_ref(row)
    }

    fn convert_probe(value: &Value, data_type: &DataType) -> Option<Value> {
        let domain = trixdb_core::Domain::from_data_type(data_type).ok()?;
        trixdb_core::probe_domain_key(data_type, &domain, value)
    }

    fn expr_type(&self) -> DataType {
        BoundExpr::data_type(self)
    }

    fn env(&self) -> Option<std::sync::Arc<trixdb_ir::mysql::Env>> {
        self.as_ref().env().cloned()
    }

    type Shape<'a> = ExprRef<'a>;

    fn shape(&self) -> ExprRef<'_> {
        self.as_ref()
    }

    fn is_aggregate_ref(&self) -> bool {
        matches!(self.node(), ExprKind::AggregateRef(_))
    }

    fn collect_columns(&self, out: &mut Vec<usize>) {
        collect_expr_columns(self, out);
    }

    fn compare_sql(left: &Value, right: &Value) -> Result<Option<std::cmp::Ordering>, DbError> {
        compare_sql_values(left, right)
    }

    fn value_to_i64(value: &Value, fn_name: &str) -> Result<i64, DbError> {
        coerce::value_to_i64(value, fn_name)
    }

    fn value_to_f64(value: &Value, fn_name: &str) -> Result<f64, DbError> {
        coerce::value_to_f64(value, fn_name)
    }

    fn display(value: &Value) -> String {
        value_to_display_string(value)
    }

    fn num_add(left: &Value, right: &Value) -> Result<Value, DbError> {
        numeric_binary(left, right, NumericOp::Add)
    }

    fn num_sub(left: &Value, right: &Value) -> Result<Value, DbError> {
        numeric_binary(left, right, NumericOp::Sub)
    }

    fn num_mul(left: &Value, right: &Value) -> Result<Value, DbError> {
        numeric_binary(left, right, NumericOp::Mul)
    }

    fn num_div(left: &Value, right: &Value) -> Result<Value, DbError> {
        numeric_binary(left, right, NumericOp::Div)
    }
}

impl<'a> VolcanoShape<'a> for ExprRef<'a> {
    fn column_index(self) -> Option<usize> {
        match self.node() {
            ExprKind::Column { index, .. } => Some(*index),
            _ => None,
        }
    }

    fn literal_value(self) -> Option<&'a Value> {
        match self.node() {
            ExprKind::Literal(value) => Some(value),
            _ => None,
        }
    }

    fn null_test(self) -> Option<(Self, bool)> {
        match self.node() {
            ExprKind::IsNull { expr, negated } => Some((expr, *negated)),
            _ => None,
        }
    }

    fn logical_and(self) -> Option<(Self, Self)> {
        match self.node() {
            ExprKind::Binary {
                left,
                op: BinaryOp::And,
                right,
            } => Some((left, right)),
            _ => None,
        }
    }

    fn logical_or(self) -> Option<(Self, Self)> {
        match self.node() {
            ExprKind::Binary {
                left,
                op: BinaryOp::Or,
                right,
            } => Some((left, right)),
            _ => None,
        }
    }

    fn comparison(self) -> Option<(Self, CompareOp, Self)> {
        match self.node() {
            ExprKind::Binary { left, op, right } => Some((left, op.comparison()?, right)),
            _ => None,
        }
    }
}
