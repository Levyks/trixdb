//! Time-partition boundary, pruning, naming, and retention utilities.
//!
//! All timestamps are microseconds since the Unix epoch in UTC. Interval
//! buckets are aligned to the Unix epoch for fixed-width units and to the
//! epoch month/year for calendar units. Calendar month arithmetic deliberately
//! follows [`chrono::Months`], including its end-of-month clamping behavior.

use chrono::{DateTime, Datelike, Months, Utc};
use sqlparser::ast::{
    BinaryOperator, DataType as SqlDataType, Expr, UnaryOperator, Value as SqlValue,
};
use trixdb_core::{DbError, IntervalUnit, PartitionMeta};

/// Microseconds in one hour.
pub const MICROS_PER_HOUR: i64 = 3_600_000_000;
/// Microseconds in one UTC day. TrixDB timestamps do not model leap seconds.
pub const MICROS_PER_DAY: i64 = 86_400_000_000;
const MICROS_PER_MINUTE: i64 = 60_000_000;
const MICROS_PER_SECOND: i64 = 1_000_000;
const EPOCH_YEAR: i64 = 1970;

fn partition_error(message: impl Into<String>) -> DbError {
    DbError::Partition(message.into())
}

fn validate_count(count: u32, operation: &str) -> Result<(), DbError> {
    if count == 0 {
        Err(partition_error(format!(
            "{operation} interval count must be greater than zero"
        )))
    } else {
        Ok(())
    }
}

fn utc_datetime(ts_micros: i64) -> Result<DateTime<Utc>, DbError> {
    DateTime::<Utc>::from_timestamp_micros(ts_micros).ok_or_else(|| {
        partition_error(format!(
            "timestamp {ts_micros} is outside the supported UTC calendar range"
        ))
    })
}

/// Returns the `[low, high)` UTC-microsecond bounds of the interval bucket
/// containing `ts_micros`.
///
/// Hour and day buckets are fixed-width divisions of the Unix epoch. Month
/// buckets contain `count` whole calendar months and year buckets contain
/// `12 * count` whole calendar months; calendar bucket indexes are floored
/// relative to January 1970. Euclidean division is used throughout, so
/// negative timestamps are assigned to the bucket floor rather than being
/// truncated toward zero.
///
/// Returns a partition error if `count` is zero or if a mathematically valid
/// boundary cannot be represented as an `i64` UTC microsecond timestamp.
pub fn bucket_bounds(
    ts_micros: i64,
    unit: IntervalUnit,
    count: u32,
) -> Result<(i64, i64), DbError> {
    validate_count(count, "partition bucket")?;
    match unit {
        IntervalUnit::Hour => fixed_bucket_bounds(ts_micros, MICROS_PER_HOUR, count),
        IntervalUnit::Day => fixed_bucket_bounds(ts_micros, MICROS_PER_DAY, count),
        IntervalUnit::Month | IntervalUnit::Year => calendar_bucket_bounds(ts_micros, unit, count),
    }
}

/// Returns the `[low, high)` bounds of the automatic interval bucket
/// containing `ts_micros`, anchored at an optional Oracle transition point.
///
/// With no transition point this is exactly [`bucket_bounds`]. With a
/// transition point, fixed-width buckets are offset from that timestamp. Month
/// and year buckets use calendar addition directly from the anchor, preserving
/// chrono/Oracle-style end-of-month clamping while keeping each boundary in
/// the calendar month implied by its interval index.
pub fn anchored_bucket_bounds(
    ts_micros: i64,
    unit: IntervalUnit,
    count: u32,
    transition_bound: Option<i64>,
) -> Result<(i64, i64), DbError> {
    let Some(anchor) = transition_bound else {
        return bucket_bounds(ts_micros, unit, count);
    };
    validate_count(count, "partition bucket")?;
    match unit {
        IntervalUnit::Hour => {
            anchored_fixed_bucket_bounds(ts_micros, anchor, MICROS_PER_HOUR, count)
        }
        IntervalUnit::Day => anchored_fixed_bucket_bounds(ts_micros, anchor, MICROS_PER_DAY, count),
        IntervalUnit::Month | IntervalUnit::Year => {
            anchored_calendar_bucket_bounds(ts_micros, anchor, unit, count)
        }
    }
}

fn anchored_fixed_bucket_bounds(
    ts_micros: i64,
    anchor: i64,
    unit_micros: i64,
    count: u32,
) -> Result<(i64, i64), DbError> {
    let width = i128::from(unit_micros) * i128::from(count);
    let delta = i128::from(ts_micros) - i128::from(anchor);
    let low = i128::from(anchor) + delta.div_euclid(width) * width;
    let high = low + width;
    let low = i64::try_from(low).map_err(|_| {
        partition_error("anchored partition bucket lower bound is outside the i64 timestamp range")
    })?;
    let high = i64::try_from(high).map_err(|_| {
        partition_error("anchored partition bucket upper bound is outside the i64 timestamp range")
    })?;
    Ok((low, high))
}

fn month_index(ts_micros: i64) -> Result<i64, DbError> {
    let datetime = utc_datetime(ts_micros)?;
    Ok((i64::from(datetime.year()) - EPOCH_YEAR) * 12 + i64::from(datetime.month()) - 1)
}

fn add_signed_months(ts_micros: i64, months: i64) -> Result<i64, DbError> {
    let datetime = utc_datetime(ts_micros)?;
    let magnitude = u32::try_from(months.unsigned_abs())
        .map_err(|_| partition_error("anchored interval bucket is outside chrono's month range"))?;
    let result = if months >= 0 {
        datetime.checked_add_months(Months::new(magnitude))
    } else {
        datetime.checked_sub_months(Months::new(magnitude))
    };
    result
        .map(|value| value.timestamp_micros())
        .ok_or_else(|| partition_error("anchored interval bucket is outside the calendar range"))
}

fn anchored_calendar_bucket_bounds(
    ts_micros: i64,
    anchor: i64,
    unit: IntervalUnit,
    count: u32,
) -> Result<(i64, i64), DbError> {
    let step_months = match unit {
        IntervalUnit::Month => i64::from(count),
        IntervalUnit::Year => i64::from(count)
            .checked_mul(12)
            .ok_or_else(|| partition_error("year interval count overflows chrono::Months"))?,
        IntervalUnit::Hour | IntervalUnit::Day => {
            return Err(partition_error(
                "internal error: fixed-width unit passed to anchored calendar bucket calculation",
            ));
        }
    };
    let anchor_month = month_index(anchor)?;
    let timestamp_month = month_index(ts_micros)?;
    let mut bucket_index = (timestamp_month - anchor_month).div_euclid(step_months);
    let mut month_offset = bucket_index
        .checked_mul(step_months)
        .ok_or_else(|| partition_error("anchored interval bucket month calculation overflowed"))?;
    let mut low = add_signed_months(anchor, month_offset)?;
    if ts_micros < low {
        bucket_index -= 1;
        month_offset = bucket_index.checked_mul(step_months).ok_or_else(|| {
            partition_error("anchored interval bucket month calculation overflowed")
        })?;
        low = add_signed_months(anchor, month_offset)?;
    }
    let high_offset = (bucket_index + 1)
        .checked_mul(step_months)
        .ok_or_else(|| partition_error("anchored interval bucket month calculation overflowed"))?;
    let high = add_signed_months(anchor, high_offset)?;
    if !(low <= ts_micros && ts_micros < high) {
        return Err(partition_error(
            "anchored calendar bucket calculation did not contain the input timestamp",
        ));
    }
    Ok((low, high))
}

fn fixed_bucket_bounds(
    ts_micros: i64,
    unit_micros: i64,
    count: u32,
) -> Result<(i64, i64), DbError> {
    let width = i128::from(unit_micros) * i128::from(count);
    let timestamp = i128::from(ts_micros);
    let low = timestamp.div_euclid(width) * width;
    let high = low + width;

    let low = i64::try_from(low).map_err(|_| {
        partition_error("partition bucket lower bound is outside the i64 timestamp range")
    })?;
    let high = i64::try_from(high).map_err(|_| {
        partition_error("partition bucket upper bound is outside the i64 timestamp range")
    })?;
    Ok((low, high))
}

fn calendar_bucket_bounds(
    ts_micros: i64,
    unit: IntervalUnit,
    count: u32,
) -> Result<(i64, i64), DbError> {
    let months_per_step = match unit {
        IntervalUnit::Month => count,
        IntervalUnit::Year => count
            .checked_mul(12)
            .ok_or_else(|| partition_error("year interval count overflows chrono::Months"))?,
        IntervalUnit::Hour | IntervalUnit::Day => {
            return Err(partition_error(
                "internal error: fixed-width unit passed to calendar bucket calculation",
            ));
        }
    };

    let datetime = utc_datetime(ts_micros)?;
    let month_index =
        (i64::from(datetime.year()) - EPOCH_YEAR) * 12 + i64::from(datetime.month()) - 1;
    let width = i128::from(months_per_step);
    let bucket_index = i128::from(month_index).div_euclid(width) * width;

    let year = EPOCH_YEAR as i128 + bucket_index.div_euclid(12);
    let month_zero_based = bucket_index.rem_euclid(12);
    let year = i32::try_from(year).map_err(|_| {
        partition_error("partition bucket year is outside the supported calendar range")
    })?;
    let month = u32::try_from(month_zero_based + 1).map_err(|_| {
        partition_error("partition bucket month is outside the supported calendar range")
    })?;

    let lower_date = chrono::NaiveDate::from_ymd_opt(year, month, 1).ok_or_else(|| {
        partition_error("partition bucket lower bound is outside the chrono calendar range")
    })?;
    let lower_naive = lower_date
        .and_hms_opt(0, 0, 0)
        .ok_or_else(|| partition_error("partition bucket lower bound has an invalid UTC time"))?;
    let lower = lower_naive.and_utc();
    let upper = lower
        .checked_add_months(Months::new(months_per_step))
        .ok_or_else(|| {
            partition_error("partition bucket upper bound is outside the chrono calendar range")
        })?;

    Ok((lower.timestamp_micros(), upper.timestamp_micros()))
}

/// Adds `count` units to a UTC microsecond timestamp.
///
/// Month and year addition use [`chrono::Months`] semantics: if the resulting
/// month has fewer days, the day is clamped to that month's last day. Count
/// must be greater than zero. Overflow or an out-of-range calendar result is
/// reported as a [`DbError::Partition`] rather than wrapping or panicking.
pub fn add_interval(ts_micros: i64, unit: IntervalUnit, count: u32) -> Result<i64, DbError> {
    validate_count(count, "add interval")?;
    match unit {
        IntervalUnit::Hour => add_fixed_interval(ts_micros, MICROS_PER_HOUR, count),
        IntervalUnit::Day => add_fixed_interval(ts_micros, MICROS_PER_DAY, count),
        IntervalUnit::Month => add_month_interval(ts_micros, count),
        IntervalUnit::Year => {
            let months = count
                .checked_mul(12)
                .ok_or_else(|| partition_error("year interval count overflows chrono::Months"))?;
            add_month_interval(ts_micros, months)
        }
    }
}

/// Subtracts `count` units from a UTC microsecond timestamp.
///
/// This uses the same calendar and overflow semantics as [`add_interval`].
pub fn subtract_interval(ts_micros: i64, unit: IntervalUnit, count: u32) -> Result<i64, DbError> {
    validate_count(count, "subtract interval")?;
    match unit {
        IntervalUnit::Hour => subtract_fixed_interval(ts_micros, MICROS_PER_HOUR, count),
        IntervalUnit::Day => subtract_fixed_interval(ts_micros, MICROS_PER_DAY, count),
        IntervalUnit::Month => subtract_month_interval(ts_micros, count),
        IntervalUnit::Year => {
            let months = count
                .checked_mul(12)
                .ok_or_else(|| partition_error("year interval count overflows chrono::Months"))?;
            subtract_month_interval(ts_micros, months)
        }
    }
}

fn add_fixed_interval(ts_micros: i64, unit_micros: i64, count: u32) -> Result<i64, DbError> {
    let result = i128::from(ts_micros) + i128::from(unit_micros) * i128::from(count);
    i64::try_from(result)
        .map_err(|_| partition_error("interval addition overflowed the i64 timestamp range"))
}

fn subtract_fixed_interval(ts_micros: i64, unit_micros: i64, count: u32) -> Result<i64, DbError> {
    let result = i128::from(ts_micros) - i128::from(unit_micros) * i128::from(count);
    i64::try_from(result)
        .map_err(|_| partition_error("interval subtraction overflowed the i64 timestamp range"))
}

fn add_month_interval(ts_micros: i64, months: u32) -> Result<i64, DbError> {
    let datetime = utc_datetime(ts_micros)?;
    datetime
        .checked_add_months(Months::new(months))
        .map(|result| result.timestamp_micros())
        .ok_or_else(|| partition_error("month interval addition is outside the calendar range"))
}

fn subtract_month_interval(ts_micros: i64, months: u32) -> Result<i64, DbError> {
    let datetime = utc_datetime(ts_micros)?;
    datetime
        .checked_sub_months(Months::new(months))
        .map(|result| result.timestamp_micros())
        .ok_or_else(|| partition_error("month interval subtraction is outside the calendar range"))
}

/// Generates a stable partition name from the inclusive lower bound.
///
/// The formats are:
///
/// - year: `P_YYYY`
/// - month: `P_YYYY_MM` (for example, `P_2026_12`)
/// - day: `P_YYYY_MM_DD` (for example, `P_2026_12_11`)
/// - hour: `P_YYYY_MM_DD_HH` in UTC
///
/// The conversion is implemented directly from the microsecond timestamp, so
/// every representable `i64` timestamp produces a stable name, including
/// timestamps outside `chrono`'s calendar range.
pub fn partition_name(low_bound: i64, unit: IntervalUnit) -> String {
    let (year, month, day, hour) = civil_parts_from_micros(low_bound);
    match unit {
        IntervalUnit::Year => format!("P_{year:04}"),
        IntervalUnit::Month => format!("P_{year:04}_{month:02}"),
        IntervalUnit::Day => format!("P_{year:04}_{month:02}_{day:02}"),
        IntervalUnit::Hour => format!("P_{year:04}_{month:02}_{day:02}_{hour:02}"),
    }
}

fn civil_parts_from_micros(ts_micros: i64) -> (i64, u32, u32, u32) {
    let days = ts_micros.div_euclid(MICROS_PER_DAY);
    let micros_of_day = ts_micros.rem_euclid(MICROS_PER_DAY);
    let (year, month, day) = civil_from_days(days);
    let hour = (micros_of_day / MICROS_PER_HOUR) as u32;
    (year, month, day, hour)
}

/// Converts days since 1970-01-01 to a proleptic Gregorian civil date.
/// This is Howard Hinnant's `civil_from_days` algorithm, expressed with
/// Euclidean operations so negative days use floor semantics.
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let shifted = days_since_epoch + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }
    (year, month as u32, day as u32)
}

/// Converts a proleptic Gregorian civil date to days since 1970-01-01.
/// The caller is responsible for ensuring that the date is valid.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let adjusted_year = if month <= 2 { year - 1 } else { year };
    let era = adjusted_year.div_euclid(400);
    let year_of_era = adjusted_year - era * 400;
    let month_prime = (i64::from(month) + 9).rem_euclid(12);
    let day_of_year = (153 * month_prime + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// Inclusive-lower/exclusive-upper timestamp bounds used for partition
/// pruning. `None` means unbounded on that side.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RangeBounds {
    /// Inclusive lower bound on the partition column.
    pub min_incl: Option<i64>,
    /// Exclusive upper bound on the partition column.
    pub max_excl: Option<i64>,
}

impl RangeBounds {
    /// Returns completely unconstrained bounds.
    pub fn unbounded() -> Self {
        Self::default()
    }

    /// Returns true when neither side of the range is constrained.
    pub fn is_unbounded(&self) -> bool {
        self.min_incl.is_none() && self.max_excl.is_none()
    }

    /// Returns true when the bounds cannot contain any `i64` timestamp.
    pub fn is_empty(&self) -> bool {
        if self.max_excl == Some(i64::MIN) {
            return true;
        }
        match (self.min_incl, self.max_excl) {
            (Some(min), Some(max)) => min >= max,
            _ => false,
        }
    }

    /// Intersects this range with `other`.
    pub fn tighten(&mut self, other: &RangeBounds) {
        if let Some(min) = other.min_incl {
            self.tighten_min_incl(min);
        }
        if let Some(max) = other.max_excl {
            self.tighten_max_excl(max);
        }
    }

    /// Tightens the inclusive lower bound.
    pub fn tighten_min_incl(&mut self, bound: i64) {
        if self.is_empty() {
            return;
        }
        self.min_incl = Some(match self.min_incl {
            Some(existing) => existing.max(bound),
            None => bound,
        });
    }

    /// Tightens the lower bound with an exclusive SQL predicate (`col > x`).
    pub fn tighten_min_excl(&mut self, bound: i64) {
        if bound == i64::MAX {
            self.make_empty();
        } else {
            self.tighten_min_incl(bound + 1);
        }
    }

    /// Tightens the exclusive upper bound.
    pub fn tighten_max_excl(&mut self, bound: i64) {
        if self.is_empty() {
            return;
        }
        self.max_excl = Some(match self.max_excl {
            Some(existing) => existing.min(bound),
            None => bound,
        });
    }

    /// Tightens the upper bound with an inclusive SQL predicate (`col <= x`).
    pub fn tighten_max_incl(&mut self, bound: i64) {
        // Every i64 is <= i64::MAX, so this is not a constraint. Avoiding
        // `bound + 1` here also handles the only overflow case.
        if bound != i64::MAX {
            self.tighten_max_excl(bound + 1);
        }
    }

    /// Returns true when these bounds overlap the partition interval
    /// `[low_incl, high_excl)`. Empty input partitions never overlap.
    pub fn overlaps_partition(&self, low_incl: i64, high_excl: i64) -> bool {
        if self.is_empty() || high_excl <= low_incl {
            return false;
        }
        if let Some(max_excl) = self.max_excl
            && low_incl >= max_excl
        {
            return false;
        }
        if let Some(min_incl) = self.min_incl
            && high_excl <= min_incl
        {
            return false;
        }
        true
    }

    fn make_empty(&mut self) {
        self.min_incl = Some(0);
        self.max_excl = Some(0);
    }
}

/// Comparison operators that can produce one contiguous timestamp range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompareOp {
    Eq,
    Gt,
    GtEq,
    Lt,
    LtEq,
}

/// A constant comparison against the partition timestamp column. The
/// operator is oriented as `partition_column OP micros`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimestampComparison {
    pub op: CompareOp,
    pub micros: i64,
}

impl TimestampComparison {
    pub fn new(op: CompareOp, micros: i64) -> Self {
        Self { op, micros }
    }
}

/// Applies one already-extracted timestamp comparison to `bounds`.
///
/// This lower-level API is intended for binders or literal coercion layers
/// that have already converted SQL values to UTC microseconds.
pub fn apply_comparison(bounds: &mut RangeBounds, comparison: TimestampComparison) {
    match comparison.op {
        CompareOp::Eq => {
            bounds.tighten_min_incl(comparison.micros);
            bounds.tighten_max_incl(comparison.micros);
        }
        CompareOp::Gt => bounds.tighten_min_excl(comparison.micros),
        CompareOp::GtEq => bounds.tighten_min_incl(comparison.micros),
        CompareOp::Lt => bounds.tighten_max_excl(comparison.micros),
        CompareOp::LtEq => bounds.tighten_max_incl(comparison.micros),
    }
}

/// Builds range bounds from already-extracted `(operator, micros)` comparisons.
pub fn bounds_from_comparisons(comparisons: &[TimestampComparison]) -> RangeBounds {
    let mut bounds = RangeBounds::unbounded();
    for &comparison in comparisons {
        apply_comparison(&mut bounds, comparison);
    }
    bounds
}

/// Extracts safe partition-pruning bounds from a complete WHERE expression.
///
/// Only top-level `AND` conjuncts are considered. `OR` expressions,
/// nonconstant predicates, unrelated columns, and unsupported predicates are
/// ignored. Ignoring a conjunct can only widen the result, never narrow it,
/// so the returned bounds are safe for pruning. Both `column OP literal` and
/// `literal OP column` forms are supported, as is non-negated `BETWEEN`.
pub fn extract_partition_bounds(expr: &Expr, partition_column: &str) -> RangeBounds {
    let comparisons = extract_timestamp_comparisons(expr, partition_column);
    bounds_from_comparisons(&comparisons)
}

/// Extracts safe partition-pruning bounds from already-split top-level WHERE
/// conjuncts.
///
/// Each conjunct is still inspected for nested parentheses and additional
/// top-level `AND` nodes, but `OR` branches are never descended into.
pub fn extract_partition_bounds_from_conjuncts<'a, I>(
    conjuncts: I,
    partition_column: &str,
) -> RangeBounds
where
    I: IntoIterator<Item = &'a Expr>,
{
    let mut comparisons = Vec::new();
    for conjunct in conjuncts {
        collect_comparisons(conjunct, partition_column, &mut comparisons);
    }
    bounds_from_comparisons(&comparisons)
}

/// Best-effort extraction of constant timestamp comparisons from a WHERE AST.
/// The returned operators are normalized so the partition column is always
/// the left-hand side of the comparison.
pub fn extract_timestamp_comparisons(
    expr: &Expr,
    partition_column: &str,
) -> Vec<TimestampComparison> {
    let mut comparisons = Vec::new();
    collect_comparisons(expr, partition_column, &mut comparisons);
    comparisons
}

fn collect_comparisons(
    expr: &Expr,
    partition_column: &str,
    comparisons: &mut Vec<TimestampComparison>,
) {
    match expr {
        Expr::Nested(inner) => collect_comparisons(inner, partition_column, comparisons),
        Expr::BinaryOp {
            left,
            op: BinaryOperator::And,
            right,
        } => {
            collect_comparisons(left, partition_column, comparisons);
            collect_comparisons(right, partition_column, comparisons);
        }
        Expr::BinaryOp { left, op, right } => {
            if let Some(comparison) = comparison_from_binary(left, op, right, partition_column) {
                comparisons.push(comparison);
            }
        }
        Expr::Between {
            expr: subject,
            negated: false,
            low,
            high,
        } if is_partition_column(subject, partition_column) => {
            if let Some(low) = constant_timestamp_micros(low) {
                comparisons.push(TimestampComparison::new(CompareOp::GtEq, low));
            }
            if let Some(high) = constant_timestamp_micros(high) {
                comparisons.push(TimestampComparison::new(CompareOp::LtEq, high));
            }
        }
        _ => {}
    }
}

fn comparison_from_binary(
    left: &Expr,
    op: &BinaryOperator,
    right: &Expr,
    partition_column: &str,
) -> Option<TimestampComparison> {
    let comparison_op = match op {
        BinaryOperator::Eq => CompareOp::Eq,
        BinaryOperator::Gt => CompareOp::Gt,
        BinaryOperator::GtEq => CompareOp::GtEq,
        BinaryOperator::Lt => CompareOp::Lt,
        BinaryOperator::LtEq => CompareOp::LtEq,
        _ => return None,
    };

    if is_partition_column(left, partition_column) {
        let micros = constant_timestamp_micros(right)?;
        return Some(TimestampComparison::new(comparison_op, micros));
    }
    if is_partition_column(right, partition_column) {
        let micros = constant_timestamp_micros(left)?;
        return Some(TimestampComparison::new(
            flip_comparison(comparison_op),
            micros,
        ));
    }
    None
}

fn flip_comparison(op: CompareOp) -> CompareOp {
    match op {
        CompareOp::Eq => CompareOp::Eq,
        CompareOp::Gt => CompareOp::Lt,
        CompareOp::GtEq => CompareOp::LtEq,
        CompareOp::Lt => CompareOp::Gt,
        CompareOp::LtEq => CompareOp::GtEq,
    }
}

fn is_partition_column(expr: &Expr, partition_column: &str) -> bool {
    match expr {
        Expr::Identifier(ident) => ident_matches(ident, partition_column),
        Expr::CompoundIdentifier(idents) => idents
            .last()
            .is_some_and(|ident| ident_matches(ident, partition_column)),
        Expr::Nested(inner) => is_partition_column(inner, partition_column),
        _ => false,
    }
}

fn ident_matches(ident: &sqlparser::ast::Ident, wanted: &str) -> bool {
    if ident.quote_style.is_some() {
        ident.value == wanted
    } else {
        ident.value.eq_ignore_ascii_case(wanted)
    }
}

fn constant_timestamp_micros(expr: &Expr) -> Option<i64> {
    match expr {
        Expr::Nested(inner) => constant_timestamp_micros(inner),
        Expr::Value(value) => sql_value_timestamp_micros(&value.value),
        Expr::TypedString(typed) if is_timestamp_data_type(&typed.data_type) => {
            sql_value_timestamp_micros(&typed.value.value)
        }
        Expr::Cast {
            expr: inner,
            data_type,
            ..
        } if is_timestamp_data_type(data_type) => constant_timestamp_micros(inner),
        Expr::UnaryOp {
            op: UnaryOperator::Minus,
            expr: inner,
        } => numeric_literal_micros(inner)?.checked_neg(),
        Expr::UnaryOp {
            op: UnaryOperator::Plus,
            expr: inner,
        } => numeric_literal_micros(inner),
        _ => None,
    }
}

fn numeric_literal_micros(expr: &Expr) -> Option<i64> {
    match expr {
        Expr::Nested(inner) => numeric_literal_micros(inner),
        Expr::Value(value) => match &value.value {
            SqlValue::Number(number, _) => number.parse::<i64>().ok(),
            _ => None,
        },
        Expr::UnaryOp {
            op: UnaryOperator::Minus,
            expr: inner,
        } => numeric_literal_micros(inner)?.checked_neg(),
        Expr::UnaryOp {
            op: UnaryOperator::Plus,
            expr: inner,
        } => numeric_literal_micros(inner),
        _ => None,
    }
}

fn sql_value_timestamp_micros(value: &SqlValue) -> Option<i64> {
    match value {
        SqlValue::Number(number, _) => number.parse::<i64>().ok(),
        SqlValue::SingleQuotedString(text)
        | SqlValue::EscapedStringLiteral(text)
        | SqlValue::UnicodeStringLiteral(text)
        | SqlValue::NationalStringLiteral(text) => parse_timestamp_literal_micros(text),
        _ => None,
    }
}

fn is_timestamp_data_type(data_type: &SqlDataType) -> bool {
    matches!(
        data_type,
        SqlDataType::Date
            | SqlDataType::Date32
            | SqlDataType::Datetime(_)
            | SqlDataType::Timestamp(..)
            | SqlDataType::TimestampNtz(_)
    )
}

/// Parses a best-effort SQL date/timestamp literal into UTC microseconds.
///
/// Accepted forms include `YYYY-MM-DD`, `YYYY-MM-DD HH:MM:SS[.ffffff]`, the
/// same forms with a `T` separator, and an optional trailing `Z` or numeric
/// `+HH[:MM]` / `-HH[:MM]` UTC offset. Fractional seconds must be exactly
/// representable at microsecond precision; otherwise `None` is returned.
///
/// This helper intentionally does not implement every database-specific
/// coercion rule. Full type coercion can layer on top of the lower-level
/// [`bounds_from_comparisons`] API.
pub fn parse_timestamp_literal_micros(text: &str) -> Option<i64> {
    let bytes = text.trim().as_bytes();
    if bytes.is_empty() {
        return None;
    }

    let mut pos = 0;
    let (year, next) = parse_fixed_digits(bytes, pos, 4)?;
    pos = next;
    pos = consume_byte(bytes, pos, b'-')?;
    let (month, next) = parse_fixed_digits(bytes, pos, 2)?;
    pos = next;
    pos = consume_byte(bytes, pos, b'-')?;
    let (day, next) = parse_fixed_digits(bytes, pos, 2)?;
    pos = next;

    let year = i64::try_from(year).ok()?;
    let month = u32::try_from(month).ok()?;
    let day = u32::try_from(day).ok()?;
    if !valid_date(year, month, day) {
        return None;
    }

    let mut hour = 0_u32;
    let mut minute = 0_u32;
    let mut second = 0_u32;
    let mut fraction_micros = 0_u32;

    if pos < bytes.len() {
        match bytes.get(pos) {
            Some(b'T') | Some(b't') => pos += 1,
            Some(b' ') => {
                pos = skip_ascii_whitespace(bytes, pos);
            }
            _ => return None,
        }

        let (parsed_hour, next) = parse_fixed_digits(bytes, pos, 2)?;
        pos = next;
        pos = consume_byte(bytes, pos, b':')?;
        let (parsed_minute, next) = parse_fixed_digits(bytes, pos, 2)?;
        pos = next;
        hour = u32::try_from(parsed_hour).ok()?;
        minute = u32::try_from(parsed_minute).ok()?;

        if bytes.get(pos) == Some(&b':') {
            pos += 1;
            let (parsed_second, next) = parse_fixed_digits(bytes, pos, 2)?;
            pos = next;
            second = u32::try_from(parsed_second).ok()?;
        }

        if bytes.get(pos) == Some(&b'.') {
            pos += 1;
            let mut digits_seen = 0_usize;
            let mut trailing_nonzero = false;
            while let Some(digit) = bytes.get(pos).and_then(|byte| digit_value(*byte)) {
                digits_seen += 1;
                if digits_seen <= 6 {
                    fraction_micros = fraction_micros * 10 + digit;
                } else if digit != 0 {
                    trailing_nonzero = true;
                }
                pos += 1;
            }
            if digits_seen == 0 || trailing_nonzero {
                return None;
            }
            while digits_seen < 6 {
                fraction_micros *= 10;
                digits_seen += 1;
            }
        }

        if hour > 23 || minute > 59 || second > 59 {
            return None;
        }
    }

    pos = skip_ascii_whitespace(bytes, pos);
    let mut offset_seconds = 0_i64;
    if pos < bytes.len() {
        match bytes.get(pos) {
            Some(b'Z') | Some(b'z') => {
                pos += 1;
                if pos != bytes.len() {
                    return None;
                }
            }
            Some(b'+') | Some(b'-') => {
                let negative = bytes.get(pos) == Some(&b'-');
                pos += 1;
                let (offset_hour, next) = parse_fixed_digits(bytes, pos, 2)?;
                pos = next;
                let mut offset_minute = 0_u64;
                if bytes.get(pos) == Some(&b':') {
                    pos += 1;
                    let (parsed_minute, next) = parse_fixed_digits(bytes, pos, 2)?;
                    offset_minute = parsed_minute;
                    pos = next;
                } else if bytes.len().saturating_sub(pos) == 2
                    && bytes.get(pos).is_some_and(|byte| byte.is_ascii_digit())
                {
                    let (parsed_minute, next) = parse_fixed_digits(bytes, pos, 2)?;
                    offset_minute = parsed_minute;
                    pos = next;
                }
                if pos != bytes.len() || offset_hour > 23 || offset_minute > 59 {
                    return None;
                }
                offset_seconds = (i64::try_from(offset_hour).ok()? * 3_600)
                    + i64::try_from(offset_minute).ok()? * 60;
                if negative {
                    offset_seconds = -offset_seconds;
                }
            }
            _ => return None,
        }
    }

    let days = days_from_civil(year, month, day);
    let micros_of_day = i64::from(hour) * MICROS_PER_HOUR
        + i64::from(minute) * MICROS_PER_MINUTE
        + i64::from(second) * MICROS_PER_SECOND
        + i64::from(fraction_micros);
    let local_micros = days
        .checked_mul(MICROS_PER_DAY)?
        .checked_add(micros_of_day)?;
    local_micros.checked_sub(offset_seconds * MICROS_PER_SECOND)
}

fn parse_fixed_digits(bytes: &[u8], pos: usize, len: usize) -> Option<(u64, usize)> {
    if pos.checked_add(len)? > bytes.len() {
        return None;
    }
    let mut value = 0_u64;
    for offset in 0..len {
        let byte = *bytes.get(pos + offset)?;
        let digit = digit_value(byte)?;
        value = value.checked_mul(10)?.checked_add(u64::from(digit))?;
    }
    Some((value, pos + len))
}

fn consume_byte(bytes: &[u8], pos: usize, expected: u8) -> Option<usize> {
    if bytes.get(pos) == Some(&expected) {
        pos.checked_add(1)
    } else {
        None
    }
}

fn digit_value(byte: u8) -> Option<u32> {
    if byte.is_ascii_digit() {
        Some(u32::from(byte - b'0'))
    } else {
        None
    }
}

fn skip_ascii_whitespace(bytes: &[u8], mut pos: usize) -> usize {
    while bytes.get(pos).is_some_and(u8::is_ascii_whitespace) {
        pos += 1;
    }
    pos
}

fn valid_date(year: i64, month: u32, day: u32) -> bool {
    if !(1..=9_999).contains(&year) || !(1..=12).contains(&month) || day == 0 {
        return false;
    }
    day <= days_in_month(year, month)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

fn is_leap_year(year: i64) -> bool {
    (year.rem_euclid(4) == 0 && year.rem_euclid(100) != 0) || year.rem_euclid(400) == 0
}

/// Returns the exclusive retention cutoff corresponding to
/// `now_micros - count units`.
///
/// A partition is expired when its exclusive upper bound is less than or
/// equal to the returned cutoff.
pub fn retention_cutoff(now_micros: i64, unit: IntervalUnit, count: u32) -> Result<i64, DbError> {
    subtract_interval(now_micros, unit, count)
}

/// Returns partitions whose entire `[low_bound, high_bound)` interval lies at
/// or before `cutoff_micros`.
///
/// The result is ordered oldest-expiring first by `(high_bound, low_bound, id)`
/// so retention jobs can drop partitions deterministically.
pub fn expired_partitions(parts: &[PartitionMeta], cutoff_micros: i64) -> Vec<PartitionMeta> {
    let mut expired: Vec<PartitionMeta> = parts
        .iter()
        .filter(|part| part.high_bound <= cutoff_micros)
        .cloned()
        .collect();
    expired.sort_by(|left, right| {
        left.high_bound
            .cmp(&right.high_bound)
            .then_with(|| left.low_bound.cmp(&right.low_bound))
            .then_with(|| left.id.cmp(&right.id))
    });
    expired
}

/// Returns the partitions whose `[low_bound, high_bound)` intervals overlap
/// the inclusive/exclusive query bounds.
///
/// The input order is preserved. This function never partitions by partition
/// name; it uses only the numeric bounds in [`PartitionMeta`].
pub fn prune_partitions(parts: &[PartitionMeta], bounds: &RangeBounds) -> Vec<PartitionMeta> {
    if bounds.is_empty() {
        return Vec::new();
    }
    parts
        .iter()
        .filter(|part| bounds.overlaps_partition(part.low_bound, part.high_bound))
        .cloned()
        .collect()
}
