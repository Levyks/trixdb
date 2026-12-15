//! Expression binding, type inference, and SQL three-valued evaluation.

mod bind;
mod coerce;
mod eval;
mod functions;
mod json;
pub use json::JsonFunc;
pub(crate) use json::canonical as canonical_json;
mod mysql;
mod mysql_basic;
pub use mysql::{MySqlFunc, TimeUnit};
pub use mysql_basic::Basic as MySqlBasic;
mod oracle;

pub use bind::*;
pub use coerce::*;
pub use eval::*;

pub use trixdb_ir::{BinaryOp, Scope, ScopeColumn, UnaryOp};

/// The one resolved ORDER BY key shared by the planner and the executor.
pub type SortKey = trixdb_ir::SortSpec<BoundExpr>;
use trixdb_core::{DataType, DbError, Value};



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
    /// Placeholder reference captured in a compiled `LogicalQuery` template and
    /// instantiated with the caller's runtime bind value before physical lowering.
    BindSlot {
        index: usize,
        data_type: DataType,
    },
    /// Dynamic session value slot resolved per execution from [`trixdb_ir::RuntimeSlotFrame`]
    /// (G05.C, D10). Never folded into compiled literals, so prepared handles
    /// shared across sessions never inherit creator session state.
    RuntimeSlot {
        slot: trixdb_ir::RuntimeSlot,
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
        evaluator: std::sync::Arc<crate::executor::ScalarSubqueryEvaluator>,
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

pub use trixdb_executor::volcano::{AggregateFunc, FrameBound, KeepInner, WindowFrame};
pub type WindowSpec = trixdb_executor::volcano::WindowSpec<BoundExpr>;
pub type WindowOrderKey = trixdb_executor::volcano::WindowOrderKey<BoundExpr>;
pub type WindowFunc = trixdb_executor::volcano::WindowFunc<BoundExpr>;
pub type AggregateSpec = trixdb_executor::volcano::AggregateSpec<BoundExpr>;
pub type OrderedAggregate = trixdb_executor::volcano::OrderedAggregate<BoundExpr>;
pub type HierarchyPath = trixdb_executor::volcano::HierarchyPath<BoundExpr>;
pub(crate) type HierarchyExtras = trixdb_executor::volcano::HierarchyExtras<BoundExpr>;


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

/// A scalar subquery captured during binding: the raw query AST plus the
/// column scope visible at the capture position. Correlated references
/// inside the subquery resolve against this scope when the subquery is
/// planned; per-row evaluation substitutes the row's own values.
#[derive(Debug, Clone)]
pub struct ScalarSubqueryCapture {
    pub query: Box<sqlparser::ast::Query>,
    pub outer_scope: Scope,
    /// EXISTS evaluation: row presence is the whole semantics, so per-row
    /// evaluation stops at the first row instead of raising the multi-row
    /// single-row-subquery error. Set when the capture comes from an
    /// `EXISTS` predicate whose projection was rewritten to a constant.
    pub first_row_only: bool,
    /// `IN` evaluation: every row of the single output column is wanted.
    pub list: bool,
}

/// Collect every input-column index an expression tree references. Used to
/// retain only the representative-row columns grouping output actually
/// reads; `AggregateRef` ordinals are not input columns and are skipped.
pub(crate) fn collect_expr_columns(expr: &BoundExpr, out: &mut Vec<usize>) {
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
        | BoundExpr::SequenceRef { .. }
        | BoundExpr::AggregateRef(_) => {}
    }
}
