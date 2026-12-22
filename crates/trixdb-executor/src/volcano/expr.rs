//! Expression and probe contracts the SQL frontend implements.
//! Operators monomorphize over these traits so this crate never names
//! `BoundExpr`, `LazyScan`, or a dialect helper.

use std::any::Any;
use std::borrow::Cow;

use trixdb_core::{DataType, DbError, Row, Value};
use trixdb_ir::CompareOp;

/// What a volcano operator may do with a bound expression.
///
/// Structural accessors cover only the shapes the join residual fast-path and
/// the aggregate column fast-path already matched. Everything else evaluates.
pub trait VolcanoExpr: Clone + Send + 'static {
    fn eval_row(&self, row: &Row) -> Result<Value, DbError>;
    /// Evaluate over a group's representative row and its aggregate values.
    fn eval_group(&self, row: &Row, aggregates: &[Value]) -> Result<Value, DbError>;
    /// Borrow literals and column slots; every other expression is owned.
    fn eval_borrow<'a>(&'a self, row: &'a Row) -> Result<Cow<'a, Value>, DbError>;
    /// Type-directed probe conversion used by indexed joins and semi-joins.
    fn convert_probe(value: &Value, data_type: &DataType) -> Option<Value>;
    fn expr_type(&self) -> DataType;
    /// The statement a MySQL expression is evaluated for.
    fn env(&self) -> Option<std::sync::Arc<trixdb_ir::mysql::Env>>;
    /// The borrowed view the structural accessors walk.
    type Shape<'a>: VolcanoShape<'a>
    where
        Self: 'a;
    fn shape(&self) -> Self::Shape<'_>;
    fn column_index(&self) -> Option<usize> {
        self.shape().column_index()
    }
    fn is_aggregate_ref(&self) -> bool;
    fn collect_columns(&self, out: &mut Vec<usize>);

    fn compare_sql(left: &Value, right: &Value) -> Result<Option<std::cmp::Ordering>, DbError>;
    fn value_to_i64(value: &Value, fn_name: &str) -> Result<i64, DbError>;
    fn value_to_f64(value: &Value, fn_name: &str) -> Result<f64, DbError>;
    fn display(value: &Value) -> String;
    fn num_add(left: &Value, right: &Value) -> Result<Value, DbError>;
    fn num_sub(left: &Value, right: &Value) -> Result<Value, DbError>;
    fn num_mul(left: &Value, right: &Value) -> Result<Value, DbError>;
    fn num_div(left: &Value, right: &Value) -> Result<Value, DbError>;
}

/// The shapes of a borrowed expression an operator recognizes.
pub trait VolcanoShape<'a>: Copy {
    fn column_index(self) -> Option<usize>;
    fn literal_value(self) -> Option<&'a Value>;
    fn null_test(self) -> Option<(Self, bool)>;
    fn logical_and(self) -> Option<(Self, Self)>;
    fn logical_or(self) -> Option<(Self, Self)>;
    fn comparison(self) -> Option<(Self, CompareOp, Self)>;
}

/// One probed inner row. The SQL scan adapter converts located rows.
pub trait RowProbe: Send {
    /// Decode the next probed row into `out`, reusing its values; `false`
    /// once the probe is exhausted.
    fn next_row_into(&mut self, out: &mut Vec<Value>) -> Result<bool, DbError>;
    fn into_any(self: Box<Self>) -> Box<dyn Any + Send>;
}

/// Indexed nested-loop access: probe construction, scan reuse, and the
/// index-only count sweep. The join loop itself lives in `IndexedNestedLoopExec`.
pub trait InlAccess: Send {
    fn open(&mut self, key_values: &[Value]) -> Result<Box<dyn RowProbe>, DbError>;
    fn recycle(&mut self, probe: Box<dyn RowProbe>);
    fn count_index_groups(
        &mut self,
        groups: &mut std::collections::VecDeque<(Vec<Value>, Vec<Value>, Vec<usize>)>,
        cancel: &trixdb_core::cancel::Cancel,
    ) -> Result<u64, DbError>;
    /// Whether the keys come so nearly in the order of the inner rows that
    /// probes hardly ever seek. No other join does better then.
    fn runs_ahead(&self) -> bool;
}

/// Primary-key / unique-index lookup used by `LookupJoinExec`.
pub trait UniqueLookup: Send {
    fn encode_key(&self, values: &[&Value], out: &mut Vec<u8>) -> bool;
    fn fetch_row(&mut self, key: &[u8], out: &mut Vec<Value>) -> Result<bool, DbError>;
}
