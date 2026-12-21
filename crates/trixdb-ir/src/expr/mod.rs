//! Bound expressions: the parser-free, executor-free expression tree, its type
//! inference and its SQL three-valued evaluation.

mod arena;
mod builtin;
mod coerce;
mod eval;
mod fold;
mod functions;
pub(crate) mod json;
mod nullability;
mod oracle;
mod transform;

pub use arena::*;
pub use builtin::*;
pub use coerce::*;
pub use eval::*;
pub use fold::{fold_constants, normalize_literal, normalize_value, typed_bind};
pub use functions::scalar_data_type;
pub use json::{CONSTRUCTOR_MARK, JsonFunc};
pub use nullability::{NullabilityInput, NullabilityRule, Produces};
pub use oracle::{
    IntervalField, Language, MathFunc, OracleFunc, Territory, check_datetime_model,
    datetime_literal, interval_literal, language, numeric_characters, territory,
};
pub use transform::*;

use std::sync::Arc;

use trixdb_core::{DbError, Row, Value};

use crate::SortSpec;
pub use crate::spec::{AggregateFunc, FrameUnits, KeepInner};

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

pub type WindowSpec = crate::spec::WindowSpec<BoundExpr>;
pub type WindowFrame = crate::spec::WindowFrame<BoundExpr>;
pub type FrameBound = crate::spec::FrameBound<BoundExpr>;
pub type WindowOrderKey = crate::spec::WindowOrderKey<BoundExpr>;
pub type WindowFunc = crate::spec::WindowFunc<BoundExpr>;
pub type AggregateSpec = crate::spec::AggregateSpec<BoundExpr>;
pub type OrderedAggregate = crate::spec::OrderedAggregate<BoundExpr>;
pub type HierarchyPath = crate::spec::HierarchyPath<BoundExpr>;
pub type HierarchyExtras = crate::spec::HierarchyExtras<BoundExpr>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScalarFunc {
    /// A MySQL operator or function, with the type of its result.
    MySql(crate::mysql::Call),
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
    AddMonths,
    LastDay {
        strip_time: bool,
    },
    Extract(ExtractField),
    DateAddDays,
    DateSubDays,
    DateDiffDays,
    /// `timestamp - timestamp`: a day-to-second interval.
    TimestampDiff,
    Oracle(OracleFunc),
    UuidV4,
    UuidV7,
    UuidV7Min,
    UuidV7Max,
    /// Bound `GROUPING(expr, ...)` before grouping input slots are assigned.
    /// Its arguments are literal ordinals into the query's GROUP BY list.
    Grouping,
    /// `GROUPING()` over per-group super-aggregate flags already materialized
    /// as row columns. Folds its arguments into the least-significant-right
    /// bitmask MySQL defines.
    GroupingBits,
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
pub fn collect_expr_columns<'a>(expr: impl Into<ExprRef<'a>>, out: &mut Vec<usize>) {
    let expr = expr.into();
    match expr.node() {
        ExprKind::Column { index, .. } => out.push(*index),
        // An IN list is a plan-time marker with no input columns of its own.
        ExprKind::InSubquery { expr, .. } => collect_expr_columns(expr, out),
        // Aggregate inputs are ordinarily replaced by ordinal references
        // before execution, but retaining their columns costs nothing.
        _ => {
            for child in child_exprs(expr) {
                collect_expr_columns(child, out);
            }
        }
    }
}

/// Work done on this thread, so a test can tell what an execution repeats from
/// what its compilation did once.
#[cfg(feature = "test-support")]
pub mod work {
    use std::cell::Cell;

    /// Work since the last [`take`].
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct Work {
        /// Texts parsed into syntax trees.
        pub parses: u64,
        /// Query blocks bound to the catalog.
        pub binds: u64,
        /// Expression nodes copied to fill in an execution's values.
        pub filled_nodes: u64,
    }

    thread_local! {
        static WORK: Cell<Work> = const {
            Cell::new(Work { parses: 0, binds: 0, filled_nodes: 0 })
        };
    }

    fn add(change: impl FnOnce(&mut Work)) {
        WORK.with(|cell| {
            let mut work = cell.get();
            change(&mut work);
            cell.set(work);
        });
    }

    pub fn parsed() {
        add(|work| work.parses += 1);
    }

    pub fn bound() {
        add(|work| work.binds += 1);
    }

    pub(super) fn filled(nodes: usize) {
        add(|work| work.filled_nodes += nodes as u64);
    }

    pub fn take() -> Work {
        WORK.with(Cell::take)
    }
}
