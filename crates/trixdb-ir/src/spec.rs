//! Join, sort-window, aggregate, analytic and hierarchy descriptors shared by
//! the planner and the operators.

use trixdb_core::{DataType, DbError, Decimal, Value};

/// The count a `LIMIT` names: a non-negative whole number, nothing else.
pub fn row_count(value: &Value, clause: &str) -> Result<u64, DbError> {
    let invalid = || DbError::TypeMismatch(format!("{clause} must be a non-negative integer"));
    match value {
        Value::Int64(count) => u64::try_from(*count).map_err(|_| invalid()),
        Value::Decimal(count) if *count >= Decimal::ZERO && count.fract().is_zero() => {
            count.to_string().parse().map_err(|_| invalid())
        }
        _ => Err(invalid()),
    }
}

/// The count an Oracle `OFFSET` or `FETCH` names: a negative number counts as
/// zero, a fraction is cut off and a number past every row means all of them.
/// `None` is `NULL`, with which the clause returns no rows.
pub fn row_bound(value: &Value, clause: &str) -> Result<Option<u64>, DbError> {
    let invalid = || DbError::TypeMismatch(format!("{clause} must be a number"));
    Ok(Some(match value {
        Value::Null => return Ok(None),
        Value::Int64(count) => u64::try_from(*count).unwrap_or(0),
        Value::Decimal(count) if *count <= Decimal::ZERO => 0,
        Value::Decimal(count) => count.trunc().to_string().parse().unwrap_or(u64::MAX),
        // Casting saturates, so neither infinities nor NaN wrap around.
        Value::Float64(count) => *count as u64,
        Value::Varchar(text) => {
            let number: Decimal = text.trim().parse().map_err(|_| invalid())?;
            return row_bound(&Value::Decimal(number), clause);
        }
        _ => return Err(invalid()),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decimal(text: &str) -> Value {
        Value::Decimal(text.parse().expect("a decimal"))
    }

    #[test]
    fn a_limit_is_a_whole_non_negative_number() {
        assert_eq!(row_count(&Value::Int64(0), "LIMIT").unwrap(), 0);
        assert_eq!(row_count(&decimal("3.00"), "LIMIT").unwrap(), 3);
        for refused in [
            Value::Null,
            Value::Int64(-1),
            decimal("1.5"),
            decimal("99999999999999999999"),
        ] {
            assert!(row_count(&refused, "LIMIT").is_err(), "{refused:?}");
        }
    }

    #[test]
    fn a_fetch_clamps_truncates_and_returns_nothing_for_null() {
        assert_eq!(row_bound(&Value::Null, "FETCH").unwrap(), None);
        assert_eq!(row_bound(&Value::Int64(-5), "FETCH").unwrap(), Some(0));
        assert_eq!(row_bound(&decimal("2.9"), "FETCH").unwrap(), Some(2));
        assert_eq!(
            row_bound(&decimal("99999999999999999999"), "FETCH").unwrap(),
            Some(u64::MAX)
        );
        assert!(row_bound(&Value::Bool(true), "FETCH").is_err());
    }
}

/// One analytic function call: what to compute and over which window.
#[derive(Debug, Clone)]
pub struct WindowSpec<E> {
    pub func: WindowFunc<E>,
    pub args: Vec<E>,
    pub partition: Vec<E>,
    pub order: Vec<WindowOrderKey<E>>,
    /// `None` is Oracle's default: the whole partition without ORDER BY,
    /// otherwise the start of the partition through the last peer.
    pub frame: Option<WindowFrame<E>>,
    /// `IGNORE NULLS`: a value function skips the rows where its argument is
    /// NULL.
    pub ignore_nulls: bool,
    /// Type of the appended column.
    pub data_type: DataType,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WindowOrderKey<E> {
    pub expr: E,
    pub desc: bool,
    pub nulls_first: bool,
}

/// What a frame bound counts. `CURRENT ROW` means the row itself for `Rows` and
/// all its peers otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameUnits {
    Rows,
    Range,
    /// Sets of peers.
    Groups,
}

#[derive(Debug, Clone)]
pub struct WindowFrame<E> {
    pub units: FrameUnits,
    pub start: FrameBound<E>,
    pub end: FrameBound<E>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FrameBound<E> {
    UnboundedPreceding,
    Preceding(u64),
    /// `RANGE` with an offset: the order key that bounds the frame, computed
    /// from the current row. It must not move backwards from one row to the
    /// next, which a constant offset guarantees.
    Key(Box<E>),
    CurrentRow,
    Following(u64),
    UnboundedFollowing,
}

impl<E> FrameBound<E> {
    pub fn key(&self) -> Option<&E> {
        match self {
            Self::Key(key) => Some(key),
            _ => None,
        }
    }

    pub fn key_mut(&mut self) -> Option<&mut E> {
        match self {
            Self::Key(key) => Some(key),
            _ => None,
        }
    }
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
    /// An aggregate with MySQL's arithmetic, and the type of its result.
    MySql(crate::mysql::AggregateKind, crate::mysql::Ty),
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
    /// MySQL `GROUP_CONCAT` takes equal ordering keys in reverse input order.
    pub reverse_ties: bool,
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

/// A row limiting clause as written. Its operands are expressions, because a
/// parameter has a value only when the query runs.
#[derive(Debug, Clone)]
pub struct RowLimit<E> {
    pub offset: Option<E>,
    /// `None` keeps every row past the offset.
    pub count: Option<E>,
    /// `count` is a percentage of the sorted result.
    pub percent: bool,
    /// Also keep the rows whose sort keys equal those of the last one.
    pub ties: bool,
    /// Operands follow [`row_bound`] rather than [`row_count`].
    pub clamped: bool,
}

/// The rows one execution keeps.
#[derive(Debug, Clone, Copy)]
pub struct RowWindow {
    pub offset: u64,
    pub count: Option<FetchCount>,
}

impl RowWindow {
    /// Whether no row can be kept.
    pub fn keeps_none(&self) -> bool {
        matches!(self.count, Some(FetchCount::Rows(0)))
    }

    /// Rows needed from the start of the input, when their number is known.
    pub fn reach(&self) -> Option<u64> {
        match self.count {
            Some(FetchCount::Rows(count)) => Some(count.saturating_add(self.offset)),
            _ => None,
        }
    }
}

impl<E> RowLimit<E> {
    /// Whether the clause can only be applied to the sorted result.
    pub fn needs_sorted_input(&self) -> bool {
        self.percent || self.ties
    }

    /// The window of one execution, whose operand values `eval` supplies.
    pub fn resolve(
        &self,
        mut eval: impl FnMut(&E) -> Result<Value, DbError>,
    ) -> Result<RowWindow, DbError> {
        let nothing = RowWindow {
            offset: 0,
            count: Some(FetchCount::Rows(0)),
        };
        let mut bound = |operand: &E, clause: &str| -> Result<Option<u64>, DbError> {
            let value = eval(operand)?;
            if self.clamped {
                row_bound(&value, clause)
            } else {
                row_count(&value, clause).map(Some)
            }
        };
        let offset = match &self.offset {
            Some(operand) => match bound(operand, "OFFSET")? {
                Some(offset) => offset,
                None => return Ok(nothing),
            },
            None => 0,
        };
        let count = match &self.count {
            None => None,
            Some(operand) if self.percent => {
                let percent = match eval(operand)? {
                    Value::Null => Decimal::ZERO,
                    Value::Int64(value) => Decimal::from(value),
                    Value::Decimal(value) => value,
                    _ => {
                        return Err(DbError::TypeMismatch(
                            "FETCH FIRST percentage must be a number".into(),
                        ));
                    }
                };
                Some(FetchCount::Percent(
                    percent.clamp(Decimal::ZERO, Decimal::from(100)),
                ))
            }
            Some(operand) => Some(FetchCount::Rows(
                bound(operand, if self.clamped { "FETCH" } else { "LIMIT" })?.unwrap_or(0),
            )),
        };
        Ok(RowWindow { offset, count })
    }
}

/// The set operation combining two query blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetOperator {
    UnionAll,
    Intersect,
    Except,
    /// A row as often as both sides have it.
    IntersectAll,
    /// A row as often as the left side has it more than the right.
    ExceptAll,
}
