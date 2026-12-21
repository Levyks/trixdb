//! Time-partition boundary, pruning, naming, and retention utilities.
//!
//! All timestamps are microseconds since the Unix epoch in UTC. Interval
//! buckets are aligned to the Unix epoch for fixed-width units and to the
//! epoch month/year for calendar units. Calendar month arithmetic deliberately
//! follows [`chrono::Months`], including its end-of-month clamping behavior.

use chrono::{DateTime, Datelike, Months, Utc};
use trixdb_core::{
    DbError, IntervalUnit, PartitionBoundValue, PartitionBounds, PartitionKeyFunction,
    PartitionMeta, PartitionSpec, Value,
};
use trixdb_ir::CompareOp;

/// Microseconds in one hour.
pub const MICROS_PER_HOUR: i64 = 3_600_000_000;
/// Microseconds in one UTC day. TrixDB timestamps do not model leap seconds.
pub const MICROS_PER_DAY: i64 = 86_400_000_000;
pub const MICROS_PER_MINUTE: i64 = 60_000_000;
pub const MICROS_PER_SECOND: i64 = 1_000_000;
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
pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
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
        CompareOp::NotEq => {}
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
    let mut expired: Vec<(i64, i64, PartitionMeta)> = parts
        .iter()
        .filter_map(|part| {
            let (low, high) = part.timestamp_bounds()?;
            (high <= cutoff_micros).then_some((high, low, part.clone()))
        })
        .collect();
    expired.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then_with(|| left.1.cmp(&right.1))
            .then_with(|| left.2.id.cmp(&right.2.id))
    });
    expired.into_iter().map(|(_, _, part)| part).collect()
}

/// Returns the timestamp partitions whose `[low_bound, high_bound)` intervals
/// overlap the inclusive/exclusive query bounds. Non-timestamp partitions do
/// not participate in timestamp pruning and are retained: callers that mix
/// physical shapes must scan them for correctness.
///
/// The input order is preserved. This function never partitions by partition
/// name; it uses only the numeric bounds in [`PartitionMeta`].
pub fn prune_partitions(parts: &[PartitionMeta], bounds: &RangeBounds) -> Vec<PartitionMeta> {
    parts
        .iter()
        .filter(|part| match part.timestamp_bounds() {
            Some((low, high)) => !bounds.is_empty() && bounds.overlaps_partition(low, high),
            None => true,
        })
        .cloned()
        .collect()
}

/// Prune a catalog-ordered interval directory with two boundary seeks.
/// Retain the conservative general path if the directory contains other shapes.
pub fn prune_sorted_timestamp_partitions(
    parts: &[PartitionMeta],
    bounds: &RangeBounds,
) -> Vec<PartitionMeta> {
    if parts
        .last()
        .is_some_and(|part| part.timestamp_bounds().is_none())
    {
        return prune_partitions(parts, bounds);
    }
    if bounds.is_empty() {
        return Vec::new();
    }
    let start = bounds.min_incl.map_or(0, |low| {
        parts.partition_point(|part| part.timestamp_bounds().is_some_and(|(_, high)| high <= low))
    });
    let end = bounds.max_excl.map_or(parts.len(), |high| {
        parts.partition_point(|part| part.timestamp_bounds().is_some_and(|(low, _)| low < high))
    });
    parts.get(start..end).unwrap_or(&[]).to_vec()
}

#[derive(Debug, Clone)]
struct QueryBound {
    value: Value,
    inclusive: bool,
}

fn compare_values(left: &Value, right: &Value) -> Option<std::cmp::Ordering> {
    left.cmp_sql(right)
}

fn stronger_lower(current: &mut Option<QueryBound>, candidate: QueryBound) -> bool {
    let Some(existing) = current else {
        *current = Some(candidate);
        return true;
    };
    let Some(ordering) = compare_values(&candidate.value, &existing.value) else {
        return false;
    };
    let replace = match ordering {
        std::cmp::Ordering::Greater => true,
        std::cmp::Ordering::Equal => existing.inclusive && !candidate.inclusive,
        std::cmp::Ordering::Less => false,
    };
    if replace {
        *existing = candidate;
    }
    true
}

fn stronger_upper(current: &mut Option<QueryBound>, candidate: QueryBound) -> bool {
    let Some(existing) = current else {
        *current = Some(candidate);
        return true;
    };
    let Some(ordering) = compare_values(&candidate.value, &existing.value) else {
        return false;
    };
    let replace = match ordering {
        std::cmp::Ordering::Less => true,
        std::cmp::Ordering::Equal => existing.inclusive && !candidate.inclusive,
        std::cmp::Ordering::Greater => false,
    };
    if replace {
        *existing = candidate;
    }
    true
}

fn first_bound_value(bound: Option<&PartitionBoundValue>) -> Option<Value> {
    match bound {
        Some(PartitionBoundValue::Value(value)) => Some(value.clone()),
        _ => None,
    }
}

/// Whether a first-key-component partition interval can overlap the query's
/// first-component lower/upper bounds. Tuple comparisons make the exact upper
/// bound exclusive only for a single-component key; for tuple keys, equality
/// of the first component can still belong to the partition through later
/// components, so that edge is retained conservatively.
fn first_component_overlaps(
    partition_low: Option<&Value>,
    partition_high: Option<&Value>,
    tuple_len: usize,
    lower: Option<&QueryBound>,
    upper: Option<&QueryBound>,
) -> bool {
    if let (Some(query_upper), Some(partition_low)) = (upper, partition_low)
        && let Some(ordering) = compare_values(&query_upper.value, partition_low)
        && (ordering == std::cmp::Ordering::Less
            || (ordering == std::cmp::Ordering::Equal && !query_upper.inclusive))
    {
        return false;
    }
    if let (Some(query_lower), Some(partition_high)) = (lower, partition_high)
        && let Some(ordering) = compare_values(&query_lower.value, partition_high)
        && (ordering == std::cmp::Ordering::Greater
            || (ordering == std::cmp::Ordering::Equal
                && (!query_lower.inclusive || tuple_len == 1)))
    {
        return false;
    }
    true
}

fn direct_fixed_key(
    spec: &PartitionSpec,
    comparisons: &[(usize, CompareOp, Value)],
) -> Option<Vec<Value>> {
    let PartitionSpec::Fixed { key, .. } = spec else {
        return None;
    };
    let mut values = Vec::with_capacity(key.len());
    for component in key {
        if component.function != PartitionKeyFunction::None {
            return None;
        }
        let (_, _, value) = comparisons
            .iter()
            .find(|(column, op, _)| *column == component.column_idx && *op == CompareOp::Eq)?;
        values.push(value.clone());
    }
    Some(values)
}

/// Conservatively prune fixed partitions from typed literal comparisons on
/// stored key columns. Correctness is the priority: a partition is dropped
/// only when every row in it is outside the query range, or when a complete
/// non-null equality key routes to exactly one partition. Predicates involving
/// temporal key functions, incomplete tuples, NULLs, incomparable values or
/// non-equality list/hash comparisons keep all candidate partitions.
pub fn prune_fixed_partitions(
    spec: &PartitionSpec,
    parts: &[PartitionMeta],
    comparisons: &[(usize, CompareOp, Value)],
) -> Result<Vec<PartitionMeta>, DbError> {
    let PartitionSpec::Fixed { method, key, .. } = spec else {
        return Ok(parts.to_vec());
    };
    if let Some(key_values) = direct_fixed_key(spec, comparisons) {
        return Ok(match spec.route_sorted_fixed_key(&key_values, parts)? {
            Some(partition) => vec![partition.clone()],
            None => Vec::new(),
        });
    }
    if !method.is_range() {
        return Ok(parts.to_vec());
    }
    let Some(first) = key.first() else {
        return Ok(parts.to_vec());
    };
    if first.function != PartitionKeyFunction::None {
        return Ok(parts.to_vec());
    }
    let mut lower = None;
    let mut upper = None;
    for (column, op, value) in comparisons {
        if *column != first.column_idx {
            continue;
        }
        let (lower_candidate, upper_candidate) = match op {
            CompareOp::Eq => (
                Some(QueryBound {
                    value: value.clone(),
                    inclusive: true,
                }),
                Some(QueryBound {
                    value: value.clone(),
                    inclusive: true,
                }),
            ),
            CompareOp::Gt => (
                Some(QueryBound {
                    value: value.clone(),
                    inclusive: false,
                }),
                None,
            ),
            CompareOp::GtEq => (
                Some(QueryBound {
                    value: value.clone(),
                    inclusive: true,
                }),
                None,
            ),
            CompareOp::Lt => (
                None,
                Some(QueryBound {
                    value: value.clone(),
                    inclusive: false,
                }),
            ),
            CompareOp::LtEq => (
                None,
                Some(QueryBound {
                    value: value.clone(),
                    inclusive: true,
                }),
            ),
            CompareOp::NotEq => (None, None),
        };
        if let Some(candidate) = lower_candidate
            && !stronger_lower(&mut lower, candidate)
        {
            return Ok(parts.to_vec());
        }
        if let Some(candidate) = upper_candidate
            && !stronger_upper(&mut upper, candidate)
        {
            return Ok(parts.to_vec());
        }
    }
    if lower.is_none() && upper.is_none() {
        return Ok(parts.to_vec());
    }
    // Catalog directories are already in declaration order. Seek the first
    // possible overlap using the leading component, keeping tuple edge ties
    // conservatively when later components can still match.
    let mut start = 0usize;
    if let Some(lower) = &lower {
        let mut end = parts.len();
        while start < end {
            let mid = start + (end - start) / 2;
            let Some(PartitionBounds::RangeUpper(bound)) = parts.get(mid).map(|p| &p.bounds) else {
                start = 0;
                break;
            };
            let Some(high) = first_bound_value(bound.first()) else {
                end = mid;
                continue;
            };
            let Some(order) = compare_values(&lower.value, &high) else {
                start = 0;
                break;
            };
            if order == std::cmp::Ordering::Greater
                || (order == std::cmp::Ordering::Equal && (!lower.inclusive || bound.len() == 1))
            {
                start = mid + 1;
            } else {
                end = mid;
            }
        }
    }
    let mut out = Vec::new();
    let mut partition_low: Option<Value> = start
        .checked_sub(1)
        .and_then(|at| parts.get(at))
        .and_then(PartitionMeta::range_upper)
        .and_then(|bound| first_bound_value(bound.first()));
    for partition in &parts[start..] {
        if let (Some(query_upper), Some(low)) = (&upper, &partition_low)
            && let Some(order) = compare_values(&query_upper.value, low)
            && (order == std::cmp::Ordering::Less
                || (order == std::cmp::Ordering::Equal && !query_upper.inclusive))
        {
            break;
        }
        let PartitionBounds::RangeUpper(bound) = &partition.bounds else {
            return Err(DbError::Internal(
                "range partition has a non-range boundary".into(),
            ));
        };
        let partition_high = first_bound_value(bound.first());
        if first_component_overlaps(
            partition_low.as_ref(),
            partition_high.as_ref(),
            bound.len(),
            lower.as_ref(),
            upper.as_ref(),
        ) {
            out.push(partition.clone());
        }
        partition_low = partition_high;
    }
    Ok(out)
}

/// Where one row belongs under a table partitioning scheme.
#[derive(Debug, Clone, PartialEq)]
pub enum PartitionRoute {
    /// An existing physical partition owns the row.
    Existing(PartitionMeta),
    /// No existing interval bucket covers the row; create this bucket.
    IntervalBucket { low: i64, high: i64, name: String },
    /// No partition accepts the row's key.
    Missing,
}

/// Locate the partition for a complete stored row. Interval routing may ask
/// the caller to create a bucket; fixed schemes route only to metadata that
/// already exists. Static key functions are evaluated through
/// [`PartitionSpec::key_values`], so callers never reimplement expression
/// semantics.
pub fn locate_partition(
    spec: &PartitionSpec,
    parts: &[PartitionMeta],
    row: &[Value],
) -> Result<PartitionRoute, DbError> {
    match spec {
        PartitionSpec::Interval {
            interval_unit,
            interval_count,
            transition_bound,
            ..
        } => {
            let key = spec.key_values(row)?;
            let ts = trixdb_core::uuid_v7::interval_micros(
                key.first()
                    .ok_or_else(|| DbError::Internal("missing interval key".into()))?,
            )?;
            if let Some(part) = PartitionMeta::containing_timestamp(parts, ts) {
                return Ok(PartitionRoute::Existing(part.clone()));
            }
            let (low, high) =
                anchored_bucket_bounds(ts, *interval_unit, *interval_count, *transition_bound)?;
            Ok(PartitionRoute::IntervalBucket {
                low,
                high,
                name: partition_name(low, *interval_unit),
            })
        }
        PartitionSpec::Fixed { .. } => Ok(
            match spec.route_sorted_fixed_key(&spec.key_values(row)?, parts)? {
                Some(part) => PartitionRoute::Existing(part.clone()),
                None => PartitionRoute::Missing,
            },
        ),
    }
}

/// Convert UUID comparisons into conservative UTC bucket bounds. Stored keys
/// are validated UUIDv7 values, but comparison operands need not be v7.
/// A partial millisecond remains selected whenever any valid v7 can match.
pub fn bounds_from_uuid_comparisons(comparisons: &[(CompareOp, [u8; 16])]) -> RangeBounds {
    let mut bounds = RangeBounds::unbounded();
    for (op, value) in comparisons {
        let ms = trixdb_core::uuid_v7::prefix_millis(value);
        let start = ms * 1_000;
        let next = (ms + 1) * 1_000;
        // Prefix is necessarily within the 48-bit field.
        let min = trixdb_core::uuid_v7::boundary(start, false).expect("48-bit prefix");
        let max = trixdb_core::uuid_v7::boundary(start, true).expect("48-bit prefix");
        match op {
            CompareOp::Eq => {
                if *value < min || *value > max {
                    bounds.make_empty();
                } else {
                    bounds.tighten_min_incl(start);
                    bounds.tighten_max_excl(next);
                }
            }
            CompareOp::Gt => bounds.tighten_min_incl(if *value >= max { next } else { start }),
            CompareOp::GtEq => bounds.tighten_min_incl(if *value > max { next } else { start }),
            CompareOp::Lt => bounds.tighten_max_excl(if *value > min { next } else { start }),
            CompareOp::LtEq => bounds.tighten_max_excl(if *value >= min { next } else { start }),
            CompareOp::NotEq => {}
        }
    }
    bounds
}
