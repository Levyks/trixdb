//! Time-partition boundary, pruning, naming, and retention utilities.
//!
//! All timestamps are microseconds since the Unix epoch in UTC. Interval
//! buckets are aligned to the Unix epoch for fixed-width units and to the
//! epoch month/year for calendar units. Calendar month arithmetic deliberately
//! follows [`chrono::Months`], including its end-of-month clamping behavior.

use chrono::{DateTime, Datelike, Months, Utc};
use trixdb_core::{DbError, IntervalUnit, PartitionMeta, PartitionSpec, Value};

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

/// Comparison operators; `<>` never produces a contiguous timestamp range.
use trixdb_ir::CompareOp;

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

fn timestamp_part_contains(part: &PartitionMeta, ts: i64) -> bool {
    part.timestamp_bounds()
        .is_some_and(|(low, high)| low <= ts && ts < high)
}

fn timestamp_part_is(part: &PartitionMeta, low: i64, high: i64) -> bool {
    part.timestamp_bounds()
        .is_some_and(|bounds| bounds == (low, high))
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
            let ts = match key.first() {
                Some(Value::Timestamp(ts)) => *ts,
                other => {
                    return Err(DbError::Partition(format!(
                        "interval partition key requires a non-null TIMESTAMP/DATE value, got {other:?}"
                    )));
                }
            };
            if let Some(part) = parts
                .iter()
                .find(|part| timestamp_part_contains(part, ts))
            {
                return Ok(PartitionRoute::Existing(part.clone()));
            }
            let (low, high) =
                anchored_bucket_bounds(ts, *interval_unit, *interval_count, *transition_bound)?;
            if let Some(part) = parts
                .iter()
                .find(|part| timestamp_part_is(part, low, high))
            {
                return Ok(PartitionRoute::Existing(part.clone()));
            }
            Ok(PartitionRoute::IntervalBucket {
                low,
                high,
                name: partition_name(low, *interval_unit),
            })
        }
        PartitionSpec::Fixed { .. } => Ok(match spec.route_fixed_partition(row, parts)? {
            Some(part) => PartitionRoute::Existing(part.clone()),
            None => PartitionRoute::Missing,
        }),
    }
}
