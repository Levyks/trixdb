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

pub use trixdb_ir::{BinaryOp, UnaryOp};

/// The one resolved ORDER BY key shared by the planner and the executor.
pub type SortKey = trixdb_ir::SortSpec<BoundExpr>;
use trixdb_core::{DataType, DbError, Value};

/// A column visible to the binder. Column ordering is row ordering.
#[derive(Debug, Clone, PartialEq)]
pub struct ScopeColumn {
    pub name: String,
    pub qualifier: Option<String>,
    pub data_type: DataType,
    pub hidden: bool,
    /// Set on the common column a USING or NATURAL join exposes: a qualified
    /// reference to a key of such a join is an error. `true` for NATURAL.
    pub join_key: Option<bool>,
    /// The spelling the column was declared with, which MySQL shows as the
    /// heading of a `*` expansion. `name` stays the resolution key.
    pub spelling: Option<String>,
}

impl ScopeColumn {
    pub fn with_spelling(mut self, spelling: &str) -> Self {
        self.spelling = Some(spelling.to_string());
        self
    }

    pub fn new(
        name: impl Into<String>,
        qualifier: Option<String>,
        data_type: DataType,
        hidden: bool,
    ) -> Self {
        Self {
            name: name.into(),
            qualifier,
            data_type,
            hidden,
            join_key: None,
            spelling: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Scope {
    pub columns: Vec<ScopeColumn>,
}

impl Scope {
    pub fn empty_row() -> Self {
        Self::default()
    }

    pub fn merge(&self, other: &Self) -> Self {
        let mut columns = self.columns.clone();
        columns.extend(other.columns.iter().cloned());
        Self { columns }
    }

    pub fn resolve(&self, qualifier: Option<&str>, name: &str) -> Result<usize, DbError> {
        let mut matches = Vec::new();
        for (idx, column) in self.columns.iter().enumerate() {
            if column.name != name {
                continue;
            }
            if let Some(qualifier) = qualifier
                && column.qualifier.as_deref() != Some(qualifier)
            {
                continue;
            }
            matches.push(idx);
        }
        // Hidden columns (merged USING-key copies, internal identity) lose
        // ties against visible ones: the visible shape is what unqualified
        // resolution means. Several visible or several hidden matches stay
        // genuinely ambiguous.
        let visible: Vec<usize> = matches
            .iter()
            .copied()
            .filter(|index| !self.columns[*index].hidden)
            .collect();
        let effective = if visible.len() == 1 {
            &visible
        } else {
            &matches
        };
        if qualifier.is_some()
            && effective.len() == 1
            && self.columns[effective[0]].hidden
            && let Some(key) = self
                .columns
                .iter()
                .find(|c| c.name == name && !c.hidden && c.qualifier.is_none())
                .and_then(|c| c.join_key)
        {
            return Err(DbError::Rule(trixdb_core::Rule::JoinColumnQualifier { natural: key }));
        }
        match effective.len() {
            0 => Err(DbError::ColumnNotFound(match qualifier {
                Some(q) => format!("{q}.{name}"),
                None => name.to_string(),
            })),
            1 => Ok(effective[0]),
            _ if qualifier.is_none() => Err(DbError::Rule(trixdb_core::Rule::AmbiguousColumn(name.to_string()))),
            _ => Err(DbError::ColumnNotFound(format!(
                "ambiguous qualified column reference `{name}`"
            ))),
        }
    }

    pub fn column_meta(&self, include_hidden: bool) -> Vec<trixdb_core::ColumnMeta> {
        self.columns
            .iter()
            .filter(|column| include_hidden || !column.hidden)
            .map(|column| {
                trixdb_core::ColumnMeta::new(column.name.clone(), column.data_type.clone(), true)
            })
            .collect()
    }
}

/// One analytic function call: what to compute and over which window.
#[derive(Debug, Clone)]
pub struct WindowSpec {
    pub func: WindowFunc,
    pub args: Vec<BoundExpr>,
    pub partition: Vec<BoundExpr>,
    pub order: Vec<WindowOrderKey>,
    /// `None` is Oracle's default: the whole partition without ORDER BY,
    /// otherwise the start of the partition through the last peer.
    pub frame: Option<WindowFrame>,
    /// Type of the appended column.
    pub data_type: DataType,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WindowOrderKey {
    pub expr: BoundExpr,
    pub desc: bool,
    pub nulls_first: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct WindowFrame {
    /// `ROWS` counts rows; otherwise `RANGE`, where CURRENT ROW means peers.
    pub rows: bool,
    pub start: FrameBound,
    pub end: FrameBound,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameBound {
    UnboundedPreceding,
    Preceding(u64),
    CurrentRow,
    Following(u64),
    UnboundedFollowing,
}

#[derive(Debug, Clone)]
pub enum WindowFunc {
    RowNumber,
    Rank,
    DenseRank,
    PercentRank,
    CumeDist,
    Ntile,
    Lag,
    Lead,
    FirstValue,
    LastValue,
    NthValue,
    RatioToReport,
    Aggregate(Box<AggregateSpec>),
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggregateFunc {
    Count,
    Sum,
    Min,
    Max,
    Avg,
    /// Oracle `LISTAGG(x, sep) WITHIN GROUP (ORDER BY ...)`.
    ListAgg,
    /// `PERCENTILE_CONT` / `PERCENTILE_DISC`; `MEDIAN` is the continuous 0.5.
    Percentile { continuous: bool },
    /// Oracle `agg(x) KEEP (DENSE_RANK FIRST|LAST ORDER BY ...)`: `inner`
    /// over only the rows that rank first (or last) under the ordering.
    Keep { first: bool, inner: KeepInner },
}

/// The aggregates Oracle allows before a `KEEP` clause.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeepInner {
    Count,
    Sum,
    Min,
    Max,
    Avg,
}

impl KeepInner {
    pub fn aggregate(self) -> AggregateFunc {
        match self {
            Self::Count => AggregateFunc::Count,
            Self::Sum => AggregateFunc::Sum,
            Self::Min => AggregateFunc::Min,
            Self::Max => AggregateFunc::Max,
            Self::Avg => AggregateFunc::Avg,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AggregateSpec {
    pub func: AggregateFunc,
    /// `None` represents `COUNT(*)`.
    pub arg: Option<Box<BoundExpr>>,
    pub distinct: bool,
    /// Parameters of the order-sensitive aggregates.
    pub ordered: Option<Box<OrderedAggregate>>,
}

/// A column a hierarchical query computes from the path to each row.
#[derive(Debug, Clone, PartialEq)]
pub enum HierarchyPath {
    /// `CONNECT_BY_ROOT expr`: the expression on the row's root.
    Root(BoundExpr),
    /// `SYS_CONNECT_BY_PATH(expr, separator)`.
    Path(BoundExpr, String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct OrderedAggregate {
    /// `LISTAGG` delimiter.
    pub separator: String,
    /// Percentile position in `0..=1`.
    pub fraction: f64,
    /// `WITHIN GROUP` ordering. A percentile orders its argument, so only the
    /// direction of its single key is read.
    pub keys: Vec<WindowOrderKey>,
}

impl AggregateSpec {
    /// Every expression the aggregate evaluates per input row.
    pub fn inputs(&self) -> impl Iterator<Item = &BoundExpr> {
        self.arg
            .as_deref()
            .into_iter()
            .chain(self.ordered.iter().flat_map(|o| o.keys.iter().map(|k| &k.expr)))
    }
}

/// The parts of a hierarchical query beyond its connect condition.
#[derive(Debug, Clone)]
pub(crate) struct HierarchyExtras {
    pub siblings: Vec<WindowOrderKey>,
    pub paths: Vec<HierarchyPath>,
    /// Whether `CONNECT_BY_ISLEAF` or `CONNECT_BY_ISCYCLE` is referenced.
    pub wants_leaf: bool,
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
