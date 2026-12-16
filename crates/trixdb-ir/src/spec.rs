//! Join, sort-window, aggregate, analytic and hierarchy descriptors shared by
//! the planner and the operators.

use trixdb_core::{DataType, Decimal};

/// One analytic function call: what to compute and over which window.
#[derive(Debug, Clone)]
pub struct WindowSpec<E> {
    pub func: WindowFunc<E>,
    pub args: Vec<E>,
    pub partition: Vec<E>,
    pub order: Vec<WindowOrderKey<E>>,
    /// `None` is Oracle's default: the whole partition without ORDER BY,
    /// otherwise the start of the partition through the last peer.
    pub frame: Option<WindowFrame>,
    /// Type of the appended column.
    pub data_type: DataType,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WindowOrderKey<E> {
    pub expr: E,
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
pub enum WindowFunc<E> {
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
    Aggregate(Box<AggregateSpec<E>>),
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
    Percentile {
        continuous: bool,
    },
    /// Oracle `agg(x) KEEP (DENSE_RANK FIRST|LAST ORDER BY ...)`: `inner`
    /// over only the rows that rank first (or last) under the ordering.
    Keep {
        first: bool,
        inner: KeepInner,
    },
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
pub struct AggregateSpec<E> {
    pub func: AggregateFunc,
    /// `None` represents `COUNT(*)`.
    pub arg: Option<Box<E>>,
    pub distinct: bool,
    /// Parameters of the order-sensitive aggregates.
    pub ordered: Option<Box<OrderedAggregate<E>>>,
}

/// A column a hierarchical query computes from the path to each row.
#[derive(Debug, Clone, PartialEq)]
pub enum HierarchyPath<E> {
    /// `CONNECT_BY_ROOT expr`: the expression on the row's root.
    Root(E),
    /// `SYS_CONNECT_BY_PATH(expr, separator)`.
    Path(E, String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct OrderedAggregate<E> {
    /// `LISTAGG` delimiter.
    pub separator: String,
    /// Percentile position in `0..=1`.
    pub fraction: f64,
    /// `WITHIN GROUP` ordering. A percentile orders its argument, so only the
    /// direction of its single key is read.
    pub keys: Vec<WindowOrderKey<E>>,
}

impl<E> AggregateSpec<E> {
    /// Every expression the aggregate evaluates per input row.
    pub fn inputs(&self) -> impl Iterator<Item = &E> {
        self.arg.as_deref().into_iter().chain(
            self.ordered
                .iter()
                .flat_map(|o| o.keys.iter().map(|k| &k.expr)),
        )
    }
}

/// The parts of a hierarchical query beyond its connect condition.
#[derive(Debug, Clone)]
pub struct HierarchyExtras<E> {
    pub siblings: Vec<WindowOrderKey<E>>,
    pub paths: Vec<HierarchyPath<E>>,
    /// Whether `CONNECT_BY_ISLEAF` or `CONNECT_BY_ISCYCLE` is referenced.
    pub wants_leaf: bool,
}

/// The join flavor an operator implements.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinType {
    Inner,
    Left,
    Right,
    Full,
    Cross,
}

/// How many rows of a sorted result `FETCH FIRST` keeps.
#[derive(Debug, Clone, Copy)]
pub enum FetchCount {
    Rows(u64),
    Percent(Decimal),
}

#[derive(Debug, Clone, Copy)]
pub struct FetchWindow {
    pub count: FetchCount,
    pub offset: u64,
    /// Also keep the rows whose sort keys equal those of the last one.
    pub ties: bool,
}

/// The set operation combining two query blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetOperator {
    UnionAll,
    Intersect,
    Except,
}
