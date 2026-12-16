//! Bound expressions: the parser-free, executor-free expression tree, its type
//! inference and its SQL three-valued evaluation.

mod builtin;
mod coerce;
mod eval;
mod functions;
pub(crate) mod json;
mod mysql;
mod mysql_basic;
mod oracle;
mod transform;

pub use builtin::*;
pub use coerce::*;
pub use eval::*;
pub use functions::scalar_data_type;
pub use json::JsonFunc;
pub use mysql::{MySqlFunc, TimeUnit};
pub use mysql_basic::Basic as MySqlBasic;
pub use transform::*;

use std::sync::Arc;

use trixdb_core::{DataType, DbError, Row, Value};

use crate::{BinaryOp, SortSpec, UnaryOp};
pub use crate::spec::{AggregateFunc, FrameBound, KeepInner, WindowFrame};

/// The one resolved ORDER BY key shared by the planner and the executor.
pub type SortKey = SortSpec<BoundExpr>;

/// Demand-driven subquery results consumed by a planned expression. The
/// implementation owns caching, cancellation and budgets.
pub trait SubqueryValues: Send + Sync + std::fmt::Debug {
    /// The single value of slot `slot` for one outer row.
    fn eval_slot(&self, slot: usize, row: &Row) -> Result<Value, DbError>;
    /// The single-column result of an `IN` slot for one outer row.
    fn eval_list(&self, slot: usize, row: &Row) -> Result<Arc<Vec<Value>>, DbError>;
}

/// The evaluator shared by the planned subquery nodes of one expression set.
/// Equality is identity.
#[derive(Debug, Clone)]
pub struct SubqueryHandle(pub Arc<dyn SubqueryValues>);

impl PartialEq for SubqueryHandle {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::addr_eq(Arc::as_ptr(&self.0), Arc::as_ptr(&other.0))
    }
}

/// Whether a sequence reference allocates (`NEXTVAL`) or reads the current
/// session value (`CURRVAL`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceOp {
    Next,
    Current,
}

#[derive(Debug, Clone, PartialEq)]
pub enum BoundExpr {
    Literal(Value),
    /// Placeholder of a compiled query program; lowering fills in the
    /// execution's bind value before an operator owns the expression.
    BindSlot {
        index: usize,
        data_type: DataType,
    },
    /// Correlation: column `index` of the row of the enclosing query block.
    /// Only a compiled subquery program holds it; opening the program for
    /// one outer row fills in the value before an operator owns the
    /// expression.
    Outer {
        index: usize,
        data_type: DataType,
    },
    /// Dynamic session value slot resolved per execution from [`crate::RuntimeSlotFrame`]
    /// (G05.C, D10). Never folded into compiled literals, so prepared handles
    /// shared across sessions never inherit creator session state.
    RuntimeSlot {
        slot: crate::RuntimeSlot,
        data_type: DataType,
    },
    /// Unresolved-at-eval sequence pseudocolumn reference. Binding produces
    /// these only in legal positions; the execution pipeline resolves the
    /// catalog identity and materializes per-row values into literals before
    /// synchronous evaluation (Q2.2). Evaluating one directly is an internal
    /// error.
    SequenceRef {
        /// Catalog identity filled in by resolution; `None` until then.
        sequence_id: Option<u32>,
        schema: String,
        name: String,
        op: SequenceOp,
    },
    Column {
        index: usize,
        data_type: DataType,
        /// MySQL declaration captured from the binder scope. Empty when the
        /// column has no declaration domain beyond [`DataType`].
        declared: String,
    },
    /// Scalar subquery placeholder. Binding captures the subquery AST into
    /// the binder's side table and emits this marker; the planner probe-plans
    /// the capture, rewrites every marker into an ordinary column reference
    /// against the subquery-eval operator's appended values, and only then
    /// is the expression evaluable. Evaluating one directly is an internal
    /// error — exactly like SequenceRef.
    ScalarSubquery {
        slot: usize,
        data_type: DataType,
    },
    /// Demand-driven scalar subquery reference: self-contained expression
    /// node produced by the planner's rewrite pass. Carrying the shared
    /// evaluator inside the expression makes evaluation lazy by construction
    /// — the subquery runs exactly when a consuming expression demands the
    /// value, so CASE/COALESCE branches that are never selected never run
    /// their subquery (Oracle-verified short-circuit semantics). The
    /// appended-column machinery does not exist for these.
    ScalarSubqueryEval {
        slot: usize,
        data_type: DataType,
        evaluator: SubqueryHandle,
    },
    /// `expr IN (subquery)`. `list` is the subquery marker, rewritten to a
    /// [`BoundExpr::ScalarSubqueryEval`] whose capture collects every row.
    InSubquery {
        expr: Box<BoundExpr>,
        list: Box<BoundExpr>,
        negated: bool,
    },
    Unary {
        op: UnaryOp,
        expr: Box<BoundExpr>,
    },
    Binary {
        left: Box<BoundExpr>,
        op: BinaryOp,
        right: Box<BoundExpr>,
    },
    IsNull {
        expr: Box<BoundExpr>,
        negated: bool,
    },
    IsBool {
        expr: Box<BoundExpr>,
        value: bool,
        negated: bool,
    },
    Between {
        expr: Box<BoundExpr>,
        negated: bool,
        low: Box<BoundExpr>,
        high: Box<BoundExpr>,
    },
    InList {
        expr: Box<BoundExpr>,
        list: Vec<BoundExpr>,
        negated: bool,
    },
    Like {
        expr: Box<BoundExpr>,
        negated: bool,
        pattern: Box<BoundExpr>,
        case_insensitive: bool,
        escape_char: Option<char>,
    },
    Scalar {
        func: ScalarFunc,
        args: Vec<BoundExpr>,
    },
    Cast {
        expr: Box<BoundExpr>,
        data_type: DataType,
    },
    Case {
        operand: Option<Box<BoundExpr>>,
        conditions: Vec<(BoundExpr, BoundExpr)>,
        else_result: Option<Box<BoundExpr>>,
    },
    Aggregate(AggregateSpec),
    AggregateRef(usize),
}

pub type WindowSpec = crate::spec::WindowSpec<BoundExpr>;
pub type WindowOrderKey = crate::spec::WindowOrderKey<BoundExpr>;
pub type WindowFunc = crate::spec::WindowFunc<BoundExpr>;
pub type AggregateSpec = crate::spec::AggregateSpec<BoundExpr>;
pub type OrderedAggregate = crate::spec::OrderedAggregate<BoundExpr>;
pub type HierarchyPath = crate::spec::HierarchyPath<BoundExpr>;
pub type HierarchyExtras = crate::spec::HierarchyExtras<BoundExpr>;


#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScalarFunc {
    MySql(MySqlFunc),
    Json(JsonFunc),
    /// A `WITH LOCAL TIME ZONE` instant read `minutes` east of UTC.
    LocalTimestamp(i16),
    /// The 1-based declaration position of an `ENUM` value.
    EnumOrdinal,
    Nvl,
    Coalesce,
    Upper,
    Lower,
    Length,
    ToDate,
    ToChar,
    Concat(ConcatMode),
    Substr,
    Decode,
    Trunc,
    Trim(TrimSide),
    Replace(ReplaceMode),
    Lpad,
    Rpad,
    Left,
    Right,
    Initcap,
    Chr,
    Char,
    Ascii,
    Reverse,
    Instr,
    Round,
    Floor,
    Ceil,
    Abs,
    Mod(ModZeroMode),
    Power,
    Sqrt(SqrtNegativeMode),
    Sign,
    Greatest(ExtremumNullMode),
    Least(ExtremumNullMode),
    NullIf,
    ToNumber,
    ToTimestamp,
    AddMonths,
    LastDay { strip_time: bool },
    Extract(ExtractField),
    DateAddDays,
    DateSubDays,
    DateDiffDays,
    /// `timestamp - timestamp`: a day-to-second interval.
    TimestampDiff,
    Oracle(OracleFunc),
}

/// Oracle-only builtins evaluated by the `oracle` module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OracleFunc {
    SysGuid,
    MonthsBetween,
    NextDay,
    Translate,
    RegexpLike,
    RegexpReplace,
    RegexpSubstr,
    RegexpInstr,
    RegexpCount,
    BitAnd,
    Remainder,
    Nanvl,
    Lnnvl,
    HexToRaw,
    RawToHex,
    NumToDsInterval,
    NumToYmInterval,
    ToClob,
    RowidEnc,
    RowidDec,
    AtTimeZone,
}

/// NULL propagation for the CONCAT builtin, fixed at bind time from the
/// session dialect (D3.3): Oracle treats one NULL operand as the empty
/// string and yields NULL only when every operand is NULL, while MySQL
/// propagates any NULL to the result. The evaluator itself is dialect-free.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConcatMode {
    OracleNullAsEmpty,
    MysqlPropagateNull,
}

/// Which ends of a string `TRIM`/`LTRIM`/`RTRIM` removes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrimSide {
    Both,
    Leading,
    Trailing,
}

/// NULL-replacement handling for `REPLACE`: Oracle treats an omitted or NULL
/// replacement as deleting matches (`""`), whereas MySQL propagates NULL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplaceMode {
    OracleNullToEmpty,
    MysqlPropagateNull,
}

/// Zero-divisor handling for `MOD(a, 0)`: Oracle returns `a`, MySQL returns NULL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModZeroMode {
    ReturnDividend,
    ReturnNull,
}

/// Negative-input handling for `SQRT(x)`: Oracle errors, MySQL returns NULL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SqrtNegativeMode {
    Error,
    ReturnNull,
}

/// NULL handling for `GREATEST` / `LEAST`, fixed at bind time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtremumNullMode {
    ReturnNullIfAnyNull,
    IgnoreNulls,
}

/// Calendar/time field extracted by `EXTRACT(field FROM expr)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtractField {
    Year,
    Month,
    Day,
    Hour,
    Minute,
    Second,
    Quarter,
    DayOfWeek,
    DayOfYear,
    Microsecond,
    Epoch,
}

/// Collect every input-column index an expression tree references. Used to
/// retain only the representative-row columns grouping output actually
/// reads; `AggregateRef` ordinals are not input columns and are skipped.
pub fn collect_expr_columns(expr: &BoundExpr, out: &mut Vec<usize>) {
    match expr {
        BoundExpr::Column { index, .. } => out.push(*index),
        // Plan-time placeholder rewritten into ordinary column references
        // before execution; no input columns of its own.
        BoundExpr::ScalarSubquery { .. } | BoundExpr::ScalarSubqueryEval { .. } => {}
        BoundExpr::Unary { expr, .. } => collect_expr_columns(expr, out),
        BoundExpr::Binary { left, right, .. } => {
            collect_expr_columns(left, out);
            collect_expr_columns(right, out);
        }
        BoundExpr::IsNull { expr, .. } | BoundExpr::IsBool { expr, .. } => {
            collect_expr_columns(expr, out)
        }
        BoundExpr::Between {
            expr, low, high, ..
        } => {
            collect_expr_columns(expr, out);
            collect_expr_columns(low, out);
            collect_expr_columns(high, out);
        }
        BoundExpr::InList { expr, list, .. } => {
            collect_expr_columns(expr, out);
            for item in list {
                collect_expr_columns(item, out);
            }
        }
        BoundExpr::InSubquery { expr, .. } => collect_expr_columns(expr, out),
        BoundExpr::Like { expr, pattern, .. } => {
            collect_expr_columns(expr, out);
            collect_expr_columns(pattern, out);
        }
        BoundExpr::Scalar { args, .. } => {
            for arg in args {
                collect_expr_columns(arg, out);
            }
        }
        BoundExpr::Cast { expr, .. } => collect_expr_columns(expr, out),
        BoundExpr::Case {
            operand,
            conditions,
            else_result,
        } => {
            if let Some(operand) = operand {
                collect_expr_columns(operand, out);
            }
            for (condition, result) in conditions {
                collect_expr_columns(condition, out);
                collect_expr_columns(result, out);
            }
            if let Some(else_result) = else_result {
                collect_expr_columns(else_result, out);
            }
        }
        BoundExpr::Aggregate(spec) => {
            // Ordinarily replaced by ordinal references before execution, but
            // retaining the argument columns costs nothing and keeps a stray
            // aggregate correct.
            for input in spec.inputs() {
                collect_expr_columns(input, out);
            }
        }
        BoundExpr::Literal(_)
        | BoundExpr::BindSlot { .. }
        | BoundExpr::RuntimeSlot { .. }
        | BoundExpr::Outer { .. }
        | BoundExpr::SequenceRef { .. }
        | BoundExpr::AggregateRef(_) => {}
    }
}
