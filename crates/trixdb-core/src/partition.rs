//! Dialect-neutral partition model.
//!
//! Ownership is deliberately split in two:
//!
//! - [`PartitionSpec`] is the table-definition scheme: which resolved column
//!   slots form the key and how rows are assigned in principle.
//! - [`PartitionMeta`] is one physical partition's catalog membership record:
//!   its id, name, declaration ordinal and concrete bounds.
//!
//! Static range/list/hash definitions therefore live only in `PartitionMeta`
//! catalog rows, never duplicated inside `PartitionSpec`. Interval partitions
//! use the same metadata rows for explicit anchors and lazily created buckets;
//! the spec carries only the interval rule needed to derive absent buckets.

use std::cmp::Ordering;

use chrono::{DateTime, Datelike, Utc};

use crate::{DbError, Value};

/// Partition identifier. Partition zero is the catalog/default unpartitioned store.
pub type PartitionId = u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum IntervalUnit {
    Hour,
    Day,
    Month,
    Year,
}

/// A temporal field extracted from a column to form a partition expression
/// value (`YEAR(d)`, `MONTH(d)`, `DAY(d)`, `TO_DAYS(d)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum PartitionKeyFunction {
    None,
    Year,
    Month,
    Day,
    ToDays,
}

impl PartitionKeyFunction {
    /// Lower-case MySQL spelling used by `information_schema.partitions`.
    pub fn mysql_name(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Year => "year",
            Self::Month => "month",
            Self::Day => "dayofmonth",
            Self::ToDays => "to_days",
        }
    }

    pub fn is_temporal(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// One resolved component of a partition key.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PartitionKeyComponent {
    pub column_idx: usize,
    pub function: PartitionKeyFunction,
}

/// A fixed partitioning method.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum PartitionMethod {
    Range,
    RangeColumns,
    List,
    ListColumns,
    Hash,
    LinearHash,
    Key,
    LinearKey,
}

impl PartitionMethod {
    /// The `information_schema.partitions.PARTITION_METHOD` spelling.
    pub fn name(self) -> &'static str {
        match self {
            Self::Range => "RANGE",
            Self::RangeColumns => "RANGE COLUMNS",
            Self::List => "LIST",
            Self::ListColumns => "LIST COLUMNS",
            Self::Hash => "HASH",
            Self::LinearHash => "LINEAR HASH",
            Self::Key => "KEY",
            Self::LinearKey => "LINEAR KEY",
        }
    }

    /// Recover the method from the `information_schema.partitions` spelling.
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "RANGE" => Self::Range,
            "RANGE COLUMNS" => Self::RangeColumns,
            "LIST" => Self::List,
            "LIST COLUMNS" => Self::ListColumns,
            "HASH" => Self::Hash,
            "LINEAR HASH" => Self::LinearHash,
            "KEY" => Self::Key,
            "LINEAR KEY" => Self::LinearKey,
            _ => return None,
        })
    }

    pub fn is_range(self) -> bool {
        matches!(self, Self::Range | Self::RangeColumns)
    }

    pub fn is_list(self) -> bool {
        matches!(self, Self::List | Self::ListColumns)
    }

    pub fn is_hash(self) -> bool {
        matches!(
            self,
            Self::Hash | Self::LinearHash | Self::Key | Self::LinearKey
        )
    }

    pub fn is_key(self) -> bool {
        matches!(self, Self::Key | Self::LinearKey)
    }

    pub fn is_linear(self) -> bool {
        matches!(self, Self::LinearHash | Self::LinearKey)
    }

    /// `COLUMNS` variants compare tuples of columns rather than one expression.
    pub fn is_columns(self) -> bool {
        matches!(self, Self::RangeColumns | Self::ListColumns)
    }
}

/// Vendor ordering of NULL in a RANGE partitioning key comparison. MySQL
/// treats NULL as below every finite bound; Oracle treats it as above every
/// finite bound. The ordering is a property of the table's creation dialect,
/// not of the session querying the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum PartitionNullOrder {
    Low,
    High,
}

/// The persisted partitioning scheme of a table. Individual partition
/// definitions (names, ordinals and bounds) are [`PartitionMeta`] rows.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum PartitionSpec {
    /// Automatic timestamp interval buckets (Oracle interval partitioning).
    /// Explicit initial anchor partitions are ordinary [`PartitionMeta`] rows
    /// with timestamp bounds.
    Interval {
        column_idx: usize,
        interval_unit: IntervalUnit,
        interval_count: u32,
        retention: Option<(IntervalUnit, u32)>,
        /// Exclusive upper bound of the last explicit range partition. When
        /// present, automatic interval buckets are anchored to this transition
        /// point instead of the epoch/calendar grid.
        transition_bound: Option<i64>,
    },
    /// Explicit fixed scheme. `key` holds one component for MySQL expression
    /// schemes (`RANGE`, `LIST`, `HASH`) and one or more resolved columns for
    /// tuple schemes (`RANGE COLUMNS`, `LIST COLUMNS`, Oracle's column-tuple
    /// use of plain `RANGE`/`LIST`/`HASH`, and `KEY`).
    Fixed {
        method: PartitionMethod,
        key: Vec<PartitionKeyComponent>,
        /// Number of generated partitions for hash-like methods; zero for
        /// range and list schemes.
        partition_count: u32,
        /// NULL ordering for RANGE/RANGE COLUMNS membership comparison.
        null_order: PartitionNullOrder,
        /// Bucket function of HASH/KEY methods; [`PartitionHashing::Stable`]
        /// for range and list schemes, which never hash.
        hashing: PartitionHashing,
    },
}

/// How a hash or key scheme turns a key tuple into a bucket number. Decided
/// once when the table is created, from the creating dialect and the key
/// columns' storage domains, and persisted with the scheme: rows land where
/// the creating vendor would put them, which `PARTITION (p)` selection and
/// partition metadata make observable.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum PartitionHashing {
    /// TrixDB's stable tuple hash. Used for Oracle hash partitioning and for
    /// MySQL `KEY` over non-integer columns, whose vendor placement comes
    /// from internal hash functions applications do not rely on.
    Stable,
    /// MySQL `[LINEAR] HASH(expr)`: the integer value itself, NULL as
    /// `LLONG_MIN`, reduced by a non-negative `MOD` or the linear mask.
    MysqlValue,
    /// MySQL `[LINEAR] KEY` over integer columns: MySQL's numeric-field hash
    /// over each column's stored little-endian bytes, `widths[i]` bytes wide.
    MysqlKey { widths: Vec<u8> },
}

/// `latin1_swedish_ci` sort weights. MySQL hashes numeric fields through the
/// latin1 collation, so each stored byte is folded through this table. Read
/// from MySQL 8.4 `WEIGHT_STRING` for every byte.
const LATIN1_SWEDISH_WEIGHTS: [u8; 256] = [
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x0F,
    0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1A, 0x1B, 0x1C, 0x1D, 0x1E, 0x1F,
    0x20, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2A, 0x2B, 0x2C, 0x2D, 0x2E, 0x2F,
    0x30, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x3B, 0x3C, 0x3D, 0x3E, 0x3F,
    0x40, 0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x4B, 0x4C, 0x4D, 0x4E, 0x4F,
    0x50, 0x51, 0x52, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x5B, 0x5C, 0x5D, 0x5E, 0x5F,
    0x60, 0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x4B, 0x4C, 0x4D, 0x4E, 0x4F,
    0x50, 0x51, 0x52, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x7B, 0x7C, 0x7D, 0x7E, 0x7F,
    0x80, 0x81, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8A, 0x8B, 0x8C, 0x8D, 0x8E, 0x8F,
    0x90, 0x91, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0x9B, 0x9C, 0x9D, 0x9E, 0x9F,
    0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xAB, 0xAC, 0xAD, 0xAE, 0xAF,
    0xB0, 0xB1, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xBB, 0xBC, 0xBD, 0xBE, 0xBF,
    0x41, 0x41, 0x41, 0x41, 0x5C, 0x5B, 0x5C, 0x43, 0x45, 0x45, 0x45, 0x45, 0x49, 0x49, 0x49, 0x49,
    0x44, 0x4E, 0x4F, 0x4F, 0x4F, 0x4F, 0x5D, 0xD7, 0xD8, 0x55, 0x55, 0x55, 0x59, 0x59, 0xDE, 0xDF,
    0x41, 0x41, 0x41, 0x41, 0x5C, 0x5B, 0x5C, 0x43, 0x45, 0x45, 0x45, 0x45, 0x49, 0x49, 0x49, 0x49,
    0x44, 0x4E, 0x4F, 0x4F, 0x4F, 0x4F, 0x5D, 0xF7, 0xD8, 0x55, 0x55, 0x55, 0x59, 0x59, 0xDE, 0xFF,
];

/// The integer a MySQL hash or key function sees for one key value.
fn partition_integer(value: &Value) -> Result<i128, DbError> {
    match value {
        Value::Int64(v) => Ok(i128::from(*v)),
        Value::Bool(v) => Ok(i128::from(*v)),
        Value::Decimal(v) => v.to_i128().ok_or_else(|| {
            partition_error(format!("partition function value {v} is not an integer"))
        }),
        other => Err(partition_error(format!(
            "partition function requires an integer value, got {other:?}"
        ))),
    }
}

/// MySQL's `KEY` partition hash (`ha_partition::calculate_key_hash_value`,
/// default algorithm 2): per column, NULL folds `nr1`; otherwise the stored
/// bytes run through `my_hash_sort_simple` with trailing spaces stripped and
/// each byte mapped through the collation weights. Truncated to 32 bits.
fn mysql_key_hash(key: &[Value], widths: &[u8]) -> Result<u64, DbError> {
    if key.len() != widths.len() {
        return Err(DbError::Internal(
            "KEY partition widths do not match the key".into(),
        ));
    }
    let mut nr1: u64 = 1;
    let mut nr2: u64 = 4;
    for (value, width) in key.iter().zip(widths) {
        if value.is_null() {
            nr1 ^= (nr1 << 1) | 1;
            continue;
        }
        let stored = partition_integer(value)?.to_le_bytes();
        let mut bytes = &stored[..usize::from(*width).min(stored.len())];
        while let [rest @ .., b' '] = bytes {
            bytes = rest;
        }
        for byte in bytes {
            let weight = u64::from(LATIN1_SWEDISH_WEIGHTS[usize::from(*byte)]);
            nr1 ^= ((nr1 & 63).wrapping_add(nr2))
                .wrapping_mul(weight)
                .wrapping_add(nr1 << 8);
            nr2 = nr2.wrapping_add(3);
        }
    }
    Ok(nr1 & 0xFFFF_FFFF)
}

/// MySQL's linear reduction: mask with the next power of two, then once with
/// half of it when the first mask lands past the last partition.
fn mysql_linear_index(hash: u64, count: u64) -> u64 {
    let mask = count.next_power_of_two() - 1;
    let index = hash & mask;
    if index < count {
        index
    } else {
        hash & (((mask + 1) >> 1) - 1)
    }
}

fn partition_error(message: impl Into<String>) -> DbError {
    DbError::Partition(message.into())
}

fn temporal_datetime(value: &Value) -> Result<Option<DateTime<Utc>>, DbError> {
    let micros = match value {
        Value::Null => return Ok(None),
        Value::Timestamp(micros) => *micros,
        Value::TimestampTz { utc_micros, .. } => *utc_micros,
        other => {
            return Err(partition_error(format!(
                "partition function requires a DATE/TIMESTAMP column, got {other:?}"
            )));
        }
    };
    DateTime::<Utc>::from_timestamp_micros(micros)
        .map(Some)
        .ok_or_else(|| partition_error(format!("timestamp {micros} is outside the calendar range")))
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

impl PartitionKeyComponent {
    /// Evaluate this key component against one stored row.
    pub fn eval(&self, row: &[Value]) -> Result<Value, DbError> {
        let value = row
            .get(self.column_idx)
            .cloned()
            .ok_or_else(|| DbError::Internal("partition column index outside row".into()))?;
        match self.function {
            PartitionKeyFunction::None => Ok(value),
            PartitionKeyFunction::Year => Ok(match temporal_datetime(&value)? {
                Some(dt) => Value::Int64(i64::from(dt.year())),
                None => Value::Null,
            }),
            PartitionKeyFunction::Month => Ok(match temporal_datetime(&value)? {
                Some(dt) => Value::Int64(i64::from(dt.month())),
                None => Value::Null,
            }),
            PartitionKeyFunction::Day => Ok(match temporal_datetime(&value)? {
                Some(dt) => Value::Int64(i64::from(dt.day())),
                None => Value::Null,
            }),
            PartitionKeyFunction::ToDays => Ok(match temporal_datetime(&value)? {
                Some(dt) => Value::Int64(
                    days_from_civil(i64::from(dt.year()), dt.month(), dt.day()) + 719_528,
                ),
                None => Value::Null,
            }),
        }
    }
}

impl PartitionSpec {
    pub fn interval(
        column_idx: usize,
        interval_unit: IntervalUnit,
        interval_count: u32,
        retention: Option<(IntervalUnit, u32)>,
        transition_bound: Option<i64>,
    ) -> Self {
        Self::Interval {
            column_idx,
            interval_unit,
            interval_count,
            retention,
            transition_bound,
        }
    }

    pub fn is_interval(&self) -> bool {
        matches!(self, Self::Interval { .. })
    }

    pub fn method(&self) -> Option<PartitionMethod> {
        match self {
            Self::Interval { .. } => None,
            Self::Fixed { method, .. } => Some(*method),
        }
    }

    /// The timestamp column of an automatic interval scheme, the only scheme
    /// that creates physical buckets lazily.
    pub fn interval_column(&self) -> Option<usize> {
        match self {
            Self::Interval { column_idx, .. } => Some(*column_idx),
            Self::Fixed { .. } => None,
        }
    }

    pub fn retention(&self) -> Option<(IntervalUnit, u32)> {
        match self {
            Self::Interval { retention, .. } => *retention,
            Self::Fixed { .. } => None,
        }
    }

    /// Column slots referenced by the partitioning key, in declaration order,
    /// with duplicates removed.
    pub fn key_columns(&self) -> Vec<usize> {
        match self {
            Self::Interval { column_idx, .. } => vec![*column_idx],
            Self::Fixed { key, .. } => {
                let mut out = Vec::with_capacity(key.len());
                for component in key {
                    if !out.contains(&component.column_idx) {
                        out.push(component.column_idx);
                    }
                }
                out
            }
        }
    }

    /// The leading column slot, for dependency and compatibility checks.
    pub fn primary_column(&self) -> usize {
        self.key_columns().first().copied().unwrap_or(0)
    }

    /// Whether the partitioning key reads `slot`.
    pub fn contains_column(&self, slot: usize) -> bool {
        self.key_columns().contains(&slot)
    }

    /// Rewrite key column slots after a column reorder or drop.
    pub fn remap_columns(&mut self, mut map: impl FnMut(usize) -> usize) {
        match self {
            Self::Interval { column_idx, .. } => *column_idx = map(*column_idx),
            Self::Fixed { key, .. } => {
                for component in key {
                    component.column_idx = map(component.column_idx);
                }
            }
        }
    }

    /// Key columns whose stored value is the key component directly, without
    /// a temporal extraction function. Scan pruning may compare predicates
    /// against these columns; extracted functions require expression-aware
    /// reasoning and are deliberately absent here.
    pub fn direct_key_columns(&self) -> Vec<usize> {
        match self {
            Self::Interval { column_idx, .. } => vec![*column_idx],
            Self::Fixed { key, .. } => {
                let mut out = Vec::new();
                for component in key {
                    if component.function == PartitionKeyFunction::None
                        && !out.contains(&component.column_idx)
                    {
                        out.push(component.column_idx);
                    }
                }
                out
            }
        }
    }

    /// Evaluate the complete partitioning key of one row. For interval
    /// partitioning this is the single timestamp column value.
    pub fn key_values(&self, row: &[Value]) -> Result<Vec<Value>, DbError> {
        match self {
            Self::Interval { column_idx, .. } => {
                Ok(vec![row.get(*column_idx).cloned().ok_or_else(|| {
                    DbError::Internal("partition column index outside row".into())
                })?])
            }
            Self::Fixed { key, .. } => key.iter().map(|part| part.eval(row)).collect(),
        }
    }

    /// Stable partition hash of one already evaluated key tuple.
    ///
    /// This is a TrixDB routing hash, not a vendor bit-for-bit internal hash:
    /// it is explicitly typed, platform-independent and stable across reopen.
    /// Numeric integers and decimals with the same numeric value deliberately
    /// hash alike through the canonical decimal spelling.
    pub fn hash_key(key: &[Value]) -> u64 {
        let mut hash = 0u64;
        for value in key {
            hash = hash
                .wrapping_mul(1_000_003)
                .wrapping_add(partition_hash_value(value));
        }
        hash
    }

    /// Bucket of `key` among `count` hash partitions under `hashing`. Linear
    /// methods use MySQL's power-of-two mask; the others a non-negative
    /// remainder.
    pub fn hash_index(
        hashing: &PartitionHashing,
        key: &[Value],
        count: u32,
        linear: bool,
    ) -> Result<u32, DbError> {
        if count == 0 {
            return Err(partition_error(
                "hash partition count must be greater than zero",
            ));
        }
        let count = u64::from(count);
        let index = match hashing {
            PartitionHashing::Stable => {
                let hash = Self::hash_key(key);
                if linear {
                    mysql_linear_index(hash, count)
                } else {
                    hash % count
                }
            }
            PartitionHashing::MysqlValue => {
                let [value] = key else {
                    return Err(DbError::Internal(
                        "HASH partitioning takes one expression".into(),
                    ));
                };
                // The partition expression is a signed 64-bit integer; NULL
                // takes LLONG_MIN and wider unsigned values wrap.
                let value = if value.is_null() {
                    i64::MIN
                } else {
                    partition_integer(value)? as i64
                };
                if linear {
                    mysql_linear_index(value as u64, count)
                } else {
                    (value % count as i64).unsigned_abs()
                }
            }
            PartitionHashing::MysqlKey { widths } => {
                let hash = mysql_key_hash(key, widths)?;
                if linear {
                    mysql_linear_index(hash, count)
                } else {
                    hash % count
                }
            }
        };
        u32::try_from(index).map_err(|_| DbError::Internal("partition index overflow".into()))
    }

    /// Route one row among the physical partitions of a fixed scheme.
    ///
    /// Range and list input metadata are considered in `(ordinal, id)` order;
    /// hash metadata is selected by its stored bucket index. `Ok(None)` means
    /// no existing partition accepts the key. Interval partitioning is dynamic
    /// and is routed by the rowstore because it may need to create a bucket.
    pub fn route_fixed_partition<'a>(
        &self,
        row: &[Value],
        partitions: &'a [PartitionMeta],
    ) -> Result<Option<&'a PartitionMeta>, DbError> {
        let Self::Fixed { .. } = self else {
            return Err(DbError::Internal(
                "interval partitions are routed by timestamp bucket".into(),
            ));
        };
        let key = self.key_values(row)?;
        self.route_fixed_key(&key, partitions)
    }

    /// Route against catalog scan order. Fixed range bounds and hash ordinals
    /// are validated when the table is created; callers must supply the sorted
    /// catalog directory, including after partition drops.
    pub fn route_sorted_fixed_key<'a>(
        &self,
        key: &[Value],
        partitions: &'a [PartitionMeta],
    ) -> Result<Option<&'a PartitionMeta>, DbError> {
        let Self::Fixed {
            method,
            partition_count,
            null_order,
            hashing,
            ..
        } = self
        else {
            return Err(DbError::Internal(
                "interval partitions use timestamp routing".into(),
            ));
        };
        if method.is_range() {
            let (mut low, mut high) = (0, partitions.len());
            while low < high {
                let mid = low + (high - low) / 2;
                let PartitionBounds::RangeUpper(bounds) = &partitions[mid].bounds else {
                    return Err(DbError::Internal(
                        "range partition has a non-range boundary".into(),
                    ));
                };
                if key_less_than(key, bounds, *null_order)? {
                    high = mid;
                } else {
                    low = mid + 1;
                }
            }
            return Ok(partitions.get(low));
        }
        if method.is_hash() {
            let index = Self::hash_index(hashing, key, *partition_count, method.is_linear())?;
            if let Some(part) = partitions.get(index as usize)
                && part.hash_index() == Some(index)
            {
                return Ok(Some(part));
            }
            // A dropped hash partition can leave holes in ordinal positions.
            let found = partitions
                .binary_search_by_key(&index, |part| part.ordinal)
                .ok()
                .and_then(|at| partitions.get(at))
                .filter(|part| part.hash_index() == Some(index));
            return Ok(found.or_else(|| {
                partitions
                    .iter()
                    .find(|part| part.hash_index() == Some(index))
            }));
        }
        let mut default = None;
        for part in partitions {
            let PartitionBounds::List {
                values,
                default: is_default,
            } = &part.bounds
            else {
                return Err(DbError::Internal(
                    "list partition has a non-list boundary".into(),
                ));
            };
            if key_in_list(key, values)? {
                return Ok(Some(part));
            }
            if *is_default {
                default = Some(part);
            }
        }
        Ok(default)
    }

    /// Route one already evaluated key tuple among the physical partitions of
    /// a fixed scheme. This is shared by row writes and scan pruning; it does
    /// not apply column functions itself.
    pub fn route_fixed_key<'a>(
        &self,
        key: &[Value],
        partitions: &'a [PartitionMeta],
    ) -> Result<Option<&'a PartitionMeta>, DbError> {
        let Self::Fixed {
            method,
            partition_count,
            null_order,
            hashing,
            ..
        } = self
        else {
            return Err(DbError::Internal(
                "interval partitions are routed by timestamp bucket".into(),
            ));
        };
        let mut ordered: Vec<&PartitionMeta> = partitions.iter().collect();
        ordered.sort_by(|left, right| {
            left.ordinal
                .cmp(&right.ordinal)
                .then_with(|| left.id.cmp(&right.id))
        });
        match method {
            PartitionMethod::Range | PartitionMethod::RangeColumns => {
                for partition in ordered {
                    let PartitionBounds::RangeUpper(bounds) = &partition.bounds else {
                        return Err(DbError::Internal(
                            "range partition has a non-range boundary".into(),
                        ));
                    };
                    if key_less_than(key, bounds, *null_order)? {
                        return Ok(Some(partition));
                    }
                }
                Ok(None)
            }
            PartitionMethod::List | PartitionMethod::ListColumns => {
                let mut default = None;
                for partition in ordered {
                    let PartitionBounds::List {
                        values,
                        default: is_default,
                    } = &partition.bounds
                    else {
                        return Err(DbError::Internal(
                            "list partition has a non-list boundary".into(),
                        ));
                    };
                    if key_in_list(key, values)? {
                        return Ok(Some(partition));
                    }
                    if *is_default {
                        default = Some(partition);
                    }
                }
                Ok(default)
            }
            PartitionMethod::Hash
            | PartitionMethod::LinearHash
            | PartitionMethod::Key
            | PartitionMethod::LinearKey => {
                let index = Self::hash_index(hashing, key, *partition_count, method.is_linear())?;
                Ok(partitions.iter().find(|partition| {
                    matches!(&partition.bounds, PartitionBounds::Hash { index: stored } if *stored == index)
                }))
            }
        }
    }
}

/// A stable typed hash of one partition key value.
pub fn partition_hash_value(value: &Value) -> u64 {
    fn mix(mut hash: u64, bytes: &[u8]) -> u64 {
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash
    }
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    let hash = OFFSET;
    match value {
        Value::Null => mix(hash, &[0]),
        Value::Bool(v) => mix(mix(hash, &[1]), &[u8::from(*v)]),
        Value::Int64(v) => {
            let text = crate::Number::from(*v).normalize().to_string();
            mix(mix(hash, &[2]), text.as_bytes())
        }
        Value::Decimal(v) => {
            let text = v.normalize().to_string();
            mix(mix(hash, &[2]), text.as_bytes())
        }
        Value::Float64(v) => mix(mix(hash, &[3]), &v.to_bits().to_be_bytes()),
        Value::Varchar(v) => mix(mix(hash, &[4]), v.as_bytes()),
        Value::Timestamp(v) => mix(mix(hash, &[5]), &v.to_be_bytes()),
        Value::TimestampTz { utc_micros, .. } => mix(mix(hash, &[5]), &utc_micros.to_be_bytes()),
        Value::Bytes(v) => mix(mix(hash, &[6]), v),
        Value::Time(v) => mix(mix(hash, &[7]), &v.to_be_bytes()),
        Value::IntervalYm(v) => mix(mix(hash, &[8]), &v.to_be_bytes()),
        Value::IntervalDs(v) => mix(mix(hash, &[9]), &v.to_be_bytes()),
        Value::Uuid(v) => mix(mix(hash, &[10]), v),
    }
}

fn compare_partition_values(left: &Value, right: &Value) -> Result<Ordering, DbError> {
    if left.is_null() && right.is_null() {
        return Ok(Ordering::Equal);
    }
    left.cmp_sql(right).ok_or_else(|| {
        partition_error(format!(
            "partition key value {left:?} is incompatible with bound {right:?}"
        ))
    })
}

/// Lexicographic `key < bound` test for RANGE bounds. `MAXVALUE` is above
/// every key, including NULL. Finite NULL ordering is dialect-dependent:
/// MySQL partitions NULL low and Oracle partitions NULL high.
pub fn key_less_than(
    key: &[Value],
    bound: &[PartitionBoundValue],
    null_order: PartitionNullOrder,
) -> Result<bool, DbError> {
    for (index, limit) in bound.iter().enumerate() {
        let value = key.get(index).unwrap_or(&Value::Null);
        let PartitionBoundValue::Value(limit) = limit else {
            return Ok(true);
        };
        if value.is_null() {
            return Ok(match null_order {
                PartitionNullOrder::Low => true,
                PartitionNullOrder::High => false,
            });
        }
        match compare_partition_values(value, limit)? {
            Ordering::Less => return Ok(true),
            Ordering::Greater => return Ok(false),
            Ordering::Equal => {}
        }
    }
    Ok(false)
}

/// Whether an evaluated key tuple is explicitly listed. NULL equals NULL in
/// this physical membership test; incompatible non-null types are corruption
/// or a coercion defect, not a miss.
pub fn key_in_list(key: &[Value], values: &[Vec<Value>]) -> Result<bool, DbError> {
    for tuple in values {
        if tuple.len() != key.len() {
            continue;
        }
        let mut equal = true;
        for (bound, value) in tuple.iter().zip(key) {
            if bound.is_null() || value.is_null() {
                if bound.is_null() != value.is_null() {
                    equal = false;
                    break;
                }
                continue;
            }
            if compare_partition_values(bound, value)? != Ordering::Equal {
                equal = false;
                break;
            }
        }
        if equal {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A range boundary value: an explicit typed value or `MAXVALUE`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum PartitionBoundValue {
    Value(Value),
    MaxValue,
}

impl PartitionBoundValue {
    pub fn is_max(&self) -> bool {
        matches!(self, Self::MaxValue)
    }
}

/// The stored membership rule of one physical partition.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum PartitionBounds {
    /// Timestamp interval bucket `[low_bound, high_bound)` in UTC microseconds.
    Timestamp { low_bound: i64, high_bound: i64 },
    /// RANGE / RANGE COLUMNS upper bound tuple (exclusive); `MaxValue` is
    /// unbounded above. The lower bound is the preceding declaration's upper
    /// bound, or unbounded for ordinal zero.
    RangeUpper(Vec<PartitionBoundValue>),
    /// LIST / LIST COLUMNS allowed value tuples. A tuple has one value per key
    /// component. `default` admits every key not admitted by an explicit list
    /// partition (including Oracle `DEFAULT`).
    List {
        values: Vec<Vec<Value>>,
        default: bool,
    },
    /// HASH / KEY assignment index within the scheme's partition count.
    Hash { index: u32 },
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PartitionMeta {
    pub id: PartitionId,
    pub name: String,
    /// Zero-based declaration ordinal for fixed schemes. Timestamp interval
    /// partitions order by their timestamp bounds instead; legacy interval
    /// catalogs decode with zero here.
    pub ordinal: u32,
    pub bounds: PartitionBounds,
}

impl PartitionMeta {
    /// The single implicit store of an unpartitioned table.
    pub fn unpartitioned() -> Self {
        Self::timestamp(0, "P0", 0, i64::MIN, i64::MAX)
    }

    pub fn timestamp(
        id: PartitionId,
        name: impl Into<String>,
        ordinal: u32,
        low_bound: i64,
        high_bound: i64,
    ) -> Self {
        Self {
            id,
            name: name.into(),
            ordinal,
            bounds: PartitionBounds::Timestamp {
                low_bound,
                high_bound,
            },
        }
    }

    pub fn timestamp_bounds(&self) -> Option<(i64, i64)> {
        match &self.bounds {
            PartitionBounds::Timestamp {
                low_bound,
                high_bound,
            } => Some((*low_bound, *high_bound)),
            _ => None,
        }
    }

    /// Find the interval containing an instant in catalog scan order. Gaps
    /// are permitted after retention or manual partition drops.
    pub fn containing_timestamp(parts: &[Self], timestamp: i64) -> Option<&Self> {
        let end = parts.partition_point(|part| {
            part.timestamp_bounds()
                .is_some_and(|(low, _)| low <= timestamp)
        });
        let part = parts.get(end.checked_sub(1)?)?;
        part.timestamp_bounds()
            .filter(|(low, high)| *low <= timestamp && timestamp < *high)
            .map(|_| part)
    }

    pub fn range_upper(&self) -> Option<&[PartitionBoundValue]> {
        match &self.bounds {
            PartitionBounds::RangeUpper(values) => Some(values),
            _ => None,
        }
    }

    pub fn list_values(&self) -> Option<(&[Vec<Value>], bool)> {
        match &self.bounds {
            PartitionBounds::List { values, default } => Some((values, *default)),
            _ => None,
        }
    }

    pub fn hash_index(&self) -> Option<u32> {
        match &self.bounds {
            PartitionBounds::Hash { index } => Some(*index),
            _ => None,
        }
    }

    /// Deterministic physical scan/catalog order. Timestamp partitions sort
    /// by their interval bounds and static partitions by declaration ordinal;
    /// ids are only final tie-breakers, never a substitute for bounds.
    pub fn cmp_scan_order(&self, other: &Self) -> Ordering {
        match (self.timestamp_bounds(), other.timestamp_bounds()) {
            (Some((left_low, left_high)), Some((right_low, right_high))) => left_low
                .cmp(&right_low)
                .then_with(|| left_high.cmp(&right_high))
                .then_with(|| self.id.cmp(&other.id)),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => self
                .ordinal
                .cmp(&other.ordinal)
                .then_with(|| self.id.cmp(&other.id)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixed(method: PartitionMethod, key: Vec<usize>, count: u32) -> PartitionSpec {
        PartitionSpec::Fixed {
            method,
            key: key
                .into_iter()
                .map(|column_idx| PartitionKeyComponent {
                    column_idx,
                    function: PartitionKeyFunction::None,
                })
                .collect(),
            partition_count: count,
            null_order: PartitionNullOrder::Low,
            hashing: PartitionHashing::Stable,
        }
    }

    /// Placements observed on MySQL 8.4.13 for `HASH`, `LINEAR HASH`, `KEY` and
    /// `LINEAR KEY` partitioned tables over integer columns of each width.
    #[test]
    fn mysql_hash_and_key_placement_matches_mysql() {
        let int = |value: Option<i128>| match value {
            None => Value::Null,
            Some(v) => match i64::try_from(v) {
                Ok(v) => Value::Int64(v),
                Err(_) => Value::Decimal(v.to_string().parse::<crate::Number>().unwrap()),
            },
        };
        #[allow(clippy::type_complexity)]
        #[rustfmt::skip]
        let cases: Vec<(PartitionHashing, bool, u32, Vec<(Option<i128>, u32)>)> = vec![
        (PartitionHashing::MysqlValue, false, 5, vec![(None, 3), (Some(-129_i128), 4), (Some(-128_i128), 3), (Some(-100_i128), 0), (Some(-17_i128), 2), (Some(-5_i128), 0), (Some(-1_i128), 1), (Some(0_i128), 0), (Some(1_i128), 1), (Some(2_i128), 2), (Some(3_i128), 3), (Some(4_i128), 4), (Some(5_i128), 0), (Some(6_i128), 1), (Some(7_i128), 2), (Some(8_i128), 3), (Some(9_i128), 4), (Some(10_i128), 0), (Some(11_i128), 1), (Some(12_i128), 2), (Some(13_i128), 3), (Some(15_i128), 0), (Some(16_i128), 1), (Some(17_i128), 2), (Some(31_i128), 1), (Some(100_i128), 0), (Some(127_i128), 2), (Some(255_i128), 0), (Some(1000_i128), 0), (Some(65535_i128), 0), (Some(123456_i128), 1), (Some(2147483647_i128), 2)]),
        (PartitionHashing::MysqlValue, false, 7, vec![(None, 1), (Some(-129_i128), 3), (Some(-128_i128), 2), (Some(-100_i128), 2), (Some(-17_i128), 3), (Some(-5_i128), 5), (Some(-1_i128), 1), (Some(0_i128), 0), (Some(1_i128), 1), (Some(2_i128), 2), (Some(3_i128), 3), (Some(4_i128), 4), (Some(5_i128), 5), (Some(6_i128), 6), (Some(7_i128), 0), (Some(8_i128), 1), (Some(9_i128), 2), (Some(10_i128), 3), (Some(11_i128), 4), (Some(12_i128), 5), (Some(13_i128), 6), (Some(15_i128), 1), (Some(16_i128), 2), (Some(17_i128), 3), (Some(31_i128), 3), (Some(100_i128), 2), (Some(127_i128), 1), (Some(255_i128), 3), (Some(1000_i128), 6), (Some(65535_i128), 1), (Some(123456_i128), 4), (Some(2147483647_i128), 1)]),
        (PartitionHashing::MysqlKey { widths: vec![8] }, false, 5, vec![(None, 2), (Some(-9223372036854775808_i128), 1), (Some(-129_i128), 0), (Some(-128_i128), 0), (Some(-100_i128), 1), (Some(-17_i128), 2), (Some(-5_i128), 3), (Some(-1_i128), 4), (Some(0_i128), 1), (Some(1_i128), 4), (Some(2_i128), 1), (Some(3_i128), 4), (Some(4_i128), 1), (Some(5_i128), 4), (Some(6_i128), 1), (Some(7_i128), 4), (Some(8_i128), 1), (Some(9_i128), 4), (Some(10_i128), 1), (Some(11_i128), 4), (Some(12_i128), 1), (Some(13_i128), 4), (Some(15_i128), 4), (Some(16_i128), 1), (Some(17_i128), 4), (Some(31_i128), 4), (Some(100_i128), 1), (Some(127_i128), 0), (Some(255_i128), 0), (Some(1000_i128), 2), (Some(65535_i128), 2), (Some(123456_i128), 2), (Some(2147483647_i128), 1), (Some(9223372036854775807_i128), 0)]),
        (PartitionHashing::MysqlKey { widths: vec![8] }, false, 7, vec![(None, 2), (Some(-9223372036854775808_i128), 5), (Some(-129_i128), 5), (Some(-128_i128), 1), (Some(-100_i128), 2), (Some(-17_i128), 5), (Some(-5_i128), 4), (Some(-1_i128), 3), (Some(0_i128), 1), (Some(1_i128), 4), (Some(2_i128), 4), (Some(3_i128), 0), (Some(4_i128), 0), (Some(5_i128), 3), (Some(6_i128), 3), (Some(7_i128), 6), (Some(8_i128), 6), (Some(9_i128), 2), (Some(10_i128), 2), (Some(11_i128), 5), (Some(12_i128), 5), (Some(13_i128), 1), (Some(15_i128), 4), (Some(16_i128), 4), (Some(17_i128), 0), (Some(31_i128), 0), (Some(100_i128), 1), (Some(127_i128), 3), (Some(255_i128), 5), (Some(1000_i128), 0), (Some(65535_i128), 0), (Some(123456_i128), 3), (Some(2147483647_i128), 2), (Some(9223372036854775807_i128), 1)]),
        (PartitionHashing::MysqlKey { widths: vec![4] }, false, 5, vec![(None, 2), (Some(-129_i128), 2), (Some(-128_i128), 4), (Some(-100_i128), 1), (Some(-17_i128), 2), (Some(-5_i128), 2), (Some(-1_i128), 1), (Some(0_i128), 1), (Some(1_i128), 4), (Some(2_i128), 1), (Some(3_i128), 4), (Some(4_i128), 1), (Some(5_i128), 4), (Some(6_i128), 1), (Some(7_i128), 4), (Some(8_i128), 1), (Some(9_i128), 4), (Some(10_i128), 1), (Some(11_i128), 4), (Some(12_i128), 1), (Some(13_i128), 4), (Some(15_i128), 4), (Some(16_i128), 1), (Some(17_i128), 4), (Some(31_i128), 4), (Some(100_i128), 1), (Some(127_i128), 0), (Some(255_i128), 0), (Some(1000_i128), 2), (Some(65535_i128), 2), (Some(123456_i128), 2), (Some(2147483647_i128), 1)]),
        (PartitionHashing::MysqlKey { widths: vec![4] }, false, 7, vec![(None, 2), (Some(-129_i128), 6), (Some(-128_i128), 6), (Some(-100_i128), 1), (Some(-17_i128), 3), (Some(-5_i128), 1), (Some(-1_i128), 5), (Some(0_i128), 1), (Some(1_i128), 4), (Some(2_i128), 4), (Some(3_i128), 0), (Some(4_i128), 0), (Some(5_i128), 3), (Some(6_i128), 3), (Some(7_i128), 6), (Some(8_i128), 6), (Some(9_i128), 2), (Some(10_i128), 2), (Some(11_i128), 5), (Some(12_i128), 5), (Some(13_i128), 1), (Some(15_i128), 4), (Some(16_i128), 4), (Some(17_i128), 0), (Some(31_i128), 0), (Some(100_i128), 1), (Some(127_i128), 3), (Some(255_i128), 5), (Some(1000_i128), 0), (Some(65535_i128), 0), (Some(123456_i128), 3), (Some(2147483647_i128), 2)]),
        (PartitionHashing::MysqlKey { widths: vec![3] }, false, 5, vec![(None, 2), (Some(-129_i128), 2), (Some(-128_i128), 3), (Some(-100_i128), 1), (Some(-17_i128), 3), (Some(-5_i128), 3), (Some(-1_i128), 1), (Some(0_i128), 4), (Some(1_i128), 0), (Some(2_i128), 4), (Some(3_i128), 0), (Some(4_i128), 4), (Some(5_i128), 0), (Some(6_i128), 4), (Some(7_i128), 0), (Some(8_i128), 4), (Some(9_i128), 0), (Some(10_i128), 4), (Some(11_i128), 0), (Some(12_i128), 4), (Some(13_i128), 0), (Some(15_i128), 0), (Some(16_i128), 4), (Some(17_i128), 0), (Some(31_i128), 0), (Some(100_i128), 4), (Some(127_i128), 0), (Some(255_i128), 0), (Some(1000_i128), 0), (Some(65535_i128), 4), (Some(123456_i128), 2)]),
        (PartitionHashing::MysqlKey { widths: vec![3] }, false, 7, vec![(None, 2), (Some(-129_i128), 4), (Some(-128_i128), 5), (Some(-100_i128), 2), (Some(-17_i128), 5), (Some(-5_i128), 6), (Some(-1_i128), 4), (Some(0_i128), 1), (Some(1_i128), 3), (Some(2_i128), 3), (Some(3_i128), 5), (Some(4_i128), 5), (Some(5_i128), 0), (Some(6_i128), 0), (Some(7_i128), 2), (Some(8_i128), 2), (Some(9_i128), 4), (Some(10_i128), 4), (Some(11_i128), 6), (Some(12_i128), 6), (Some(13_i128), 1), (Some(15_i128), 3), (Some(16_i128), 3), (Some(17_i128), 5), (Some(31_i128), 5), (Some(100_i128), 6), (Some(127_i128), 3), (Some(255_i128), 5), (Some(1000_i128), 3), (Some(65535_i128), 5), (Some(123456_i128), 6)]),
        (PartitionHashing::MysqlKey { widths: vec![2] }, false, 5, vec![(None, 2), (Some(-129_i128), 0), (Some(-128_i128), 3), (Some(-100_i128), 0), (Some(-17_i128), 4), (Some(-5_i128), 0), (Some(-1_i128), 3), (Some(0_i128), 2), (Some(1_i128), 0), (Some(2_i128), 2), (Some(3_i128), 0), (Some(4_i128), 2), (Some(5_i128), 0), (Some(6_i128), 2), (Some(7_i128), 0), (Some(8_i128), 2), (Some(9_i128), 0), (Some(10_i128), 2), (Some(11_i128), 0), (Some(12_i128), 2), (Some(13_i128), 0), (Some(15_i128), 0), (Some(16_i128), 2), (Some(17_i128), 0), (Some(31_i128), 0), (Some(100_i128), 4), (Some(127_i128), 1), (Some(255_i128), 0), (Some(1000_i128), 2)]),
        (PartitionHashing::MysqlKey { widths: vec![2] }, false, 7, vec![(None, 2), (Some(-129_i128), 5), (Some(-128_i128), 4), (Some(-100_i128), 6), (Some(-17_i128), 5), (Some(-5_i128), 0), (Some(-1_i128), 4), (Some(0_i128), 3), (Some(1_i128), 5), (Some(2_i128), 4), (Some(3_i128), 6), (Some(4_i128), 5), (Some(5_i128), 0), (Some(6_i128), 6), (Some(7_i128), 1), (Some(8_i128), 0), (Some(9_i128), 2), (Some(10_i128), 1), (Some(11_i128), 3), (Some(12_i128), 2), (Some(13_i128), 4), (Some(15_i128), 5), (Some(16_i128), 4), (Some(17_i128), 6), (Some(31_i128), 6), (Some(100_i128), 3), (Some(127_i128), 3), (Some(255_i128), 6), (Some(1000_i128), 5)]),
        (PartitionHashing::MysqlKey { widths: vec![1] }, false, 5, vec![(None, 2), (Some(-128_i128), 2), (Some(-100_i128), 2), (Some(-17_i128), 0), (Some(-5_i128), 0), (Some(-1_i128), 0), (Some(0_i128), 2), (Some(1_i128), 0), (Some(2_i128), 2), (Some(3_i128), 0), (Some(4_i128), 2), (Some(5_i128), 0), (Some(6_i128), 2), (Some(7_i128), 0), (Some(8_i128), 2), (Some(9_i128), 0), (Some(10_i128), 2), (Some(11_i128), 0), (Some(12_i128), 2), (Some(13_i128), 0), (Some(15_i128), 0), (Some(16_i128), 2), (Some(17_i128), 0), (Some(31_i128), 0), (Some(100_i128), 2), (Some(127_i128), 0)]),
        (PartitionHashing::MysqlKey { widths: vec![1] }, false, 7, vec![(None, 2), (Some(-128_i128), 1), (Some(-100_i128), 1), (Some(-17_i128), 4), (Some(-5_i128), 1), (Some(-1_i128), 4), (Some(0_i128), 5), (Some(1_i128), 1), (Some(2_i128), 1), (Some(3_i128), 4), (Some(4_i128), 4), (Some(5_i128), 0), (Some(6_i128), 0), (Some(7_i128), 3), (Some(8_i128), 3), (Some(9_i128), 6), (Some(10_i128), 6), (Some(11_i128), 2), (Some(12_i128), 2), (Some(13_i128), 5), (Some(15_i128), 1), (Some(16_i128), 1), (Some(17_i128), 4), (Some(31_i128), 4), (Some(100_i128), 2), (Some(127_i128), 1)]),
        (PartitionHashing::MysqlKey { widths: vec![8] }, false, 5, vec![(None, 2), (Some(0_i128), 1), (Some(1_i128), 4), (Some(2_i128), 1), (Some(3_i128), 4), (Some(4_i128), 1), (Some(5_i128), 4), (Some(6_i128), 1), (Some(7_i128), 4), (Some(8_i128), 1), (Some(9_i128), 4), (Some(10_i128), 1), (Some(11_i128), 4), (Some(12_i128), 1), (Some(13_i128), 4), (Some(15_i128), 4), (Some(16_i128), 1), (Some(17_i128), 4), (Some(31_i128), 4), (Some(100_i128), 1), (Some(127_i128), 0), (Some(255_i128), 0), (Some(1000_i128), 2), (Some(65535_i128), 2), (Some(123456_i128), 2), (Some(2147483647_i128), 1), (Some(18446744073709551615_i128), 4)]),
        (PartitionHashing::MysqlKey { widths: vec![8] }, false, 7, vec![(None, 2), (Some(0_i128), 1), (Some(1_i128), 4), (Some(2_i128), 4), (Some(3_i128), 0), (Some(4_i128), 0), (Some(5_i128), 3), (Some(6_i128), 3), (Some(7_i128), 6), (Some(8_i128), 6), (Some(9_i128), 2), (Some(10_i128), 2), (Some(11_i128), 5), (Some(12_i128), 5), (Some(13_i128), 1), (Some(15_i128), 4), (Some(16_i128), 4), (Some(17_i128), 0), (Some(31_i128), 0), (Some(100_i128), 1), (Some(127_i128), 3), (Some(255_i128), 5), (Some(1000_i128), 0), (Some(65535_i128), 0), (Some(123456_i128), 3), (Some(2147483647_i128), 2), (Some(18446744073709551615_i128), 3)]),
        (PartitionHashing::MysqlValue, true, 5, vec![(None, 0), (Some(-129_i128), 3), (Some(-128_i128), 0), (Some(-100_i128), 4), (Some(-17_i128), 3), (Some(-5_i128), 3), (Some(-1_i128), 3), (Some(0_i128), 0), (Some(1_i128), 1), (Some(2_i128), 2), (Some(3_i128), 3), (Some(4_i128), 4), (Some(5_i128), 1), (Some(6_i128), 2), (Some(7_i128), 3), (Some(8_i128), 0), (Some(9_i128), 1), (Some(10_i128), 2), (Some(11_i128), 3), (Some(12_i128), 4), (Some(13_i128), 1), (Some(15_i128), 3), (Some(16_i128), 0), (Some(17_i128), 1), (Some(31_i128), 3), (Some(100_i128), 4), (Some(127_i128), 3), (Some(255_i128), 3), (Some(1000_i128), 0), (Some(65535_i128), 3), (Some(123456_i128), 0), (Some(2147483647_i128), 3)]),
        (PartitionHashing::MysqlValue, true, 7, vec![(None, 0), (Some(-129_i128), 3), (Some(-128_i128), 0), (Some(-100_i128), 4), (Some(-17_i128), 3), (Some(-5_i128), 3), (Some(-1_i128), 3), (Some(0_i128), 0), (Some(1_i128), 1), (Some(2_i128), 2), (Some(3_i128), 3), (Some(4_i128), 4), (Some(5_i128), 5), (Some(6_i128), 6), (Some(7_i128), 3), (Some(8_i128), 0), (Some(9_i128), 1), (Some(10_i128), 2), (Some(11_i128), 3), (Some(12_i128), 4), (Some(13_i128), 5), (Some(15_i128), 3), (Some(16_i128), 0), (Some(17_i128), 1), (Some(31_i128), 3), (Some(100_i128), 4), (Some(127_i128), 3), (Some(255_i128), 3), (Some(1000_i128), 0), (Some(65535_i128), 3), (Some(123456_i128), 0), (Some(2147483647_i128), 3)]),
        (PartitionHashing::MysqlKey { widths: vec![8] }, true, 5, vec![(None, 2), (Some(-9223372036854775808_i128), 1), (Some(-129_i128), 3), (Some(-128_i128), 3), (Some(-100_i128), 3), (Some(-17_i128), 3), (Some(-5_i128), 3), (Some(-1_i128), 3), (Some(0_i128), 1), (Some(1_i128), 4), (Some(2_i128), 3), (Some(3_i128), 2), (Some(4_i128), 1), (Some(5_i128), 0), (Some(6_i128), 3), (Some(7_i128), 2), (Some(8_i128), 1), (Some(9_i128), 4), (Some(10_i128), 3), (Some(11_i128), 2), (Some(12_i128), 1), (Some(13_i128), 0), (Some(15_i128), 2), (Some(16_i128), 1), (Some(17_i128), 4), (Some(31_i128), 2), (Some(100_i128), 1), (Some(127_i128), 2), (Some(255_i128), 2), (Some(1000_i128), 1), (Some(65535_i128), 1), (Some(123456_i128), 2), (Some(2147483647_i128), 3), (Some(9223372036854775807_i128), 3)]),
        (PartitionHashing::MysqlKey { widths: vec![8] }, true, 7, vec![(None, 2), (Some(-9223372036854775808_i128), 1), (Some(-129_i128), 3), (Some(-128_i128), 3), (Some(-100_i128), 3), (Some(-17_i128), 3), (Some(-5_i128), 3), (Some(-1_i128), 3), (Some(0_i128), 1), (Some(1_i128), 4), (Some(2_i128), 3), (Some(3_i128), 6), (Some(4_i128), 5), (Some(5_i128), 0), (Some(6_i128), 3), (Some(7_i128), 2), (Some(8_i128), 1), (Some(9_i128), 4), (Some(10_i128), 3), (Some(11_i128), 6), (Some(12_i128), 5), (Some(13_i128), 0), (Some(15_i128), 2), (Some(16_i128), 1), (Some(17_i128), 4), (Some(31_i128), 2), (Some(100_i128), 5), (Some(127_i128), 2), (Some(255_i128), 2), (Some(1000_i128), 5), (Some(65535_i128), 5), (Some(123456_i128), 2), (Some(2147483647_i128), 3), (Some(9223372036854775807_i128), 3)]),
        (PartitionHashing::MysqlKey { widths: vec![4] }, true, 5, vec![(None, 2), (Some(-129_i128), 3), (Some(-128_i128), 3), (Some(-100_i128), 3), (Some(-17_i128), 3), (Some(-5_i128), 3), (Some(-1_i128), 3), (Some(0_i128), 1), (Some(1_i128), 4), (Some(2_i128), 3), (Some(3_i128), 2), (Some(4_i128), 1), (Some(5_i128), 0), (Some(6_i128), 3), (Some(7_i128), 2), (Some(8_i128), 1), (Some(9_i128), 4), (Some(10_i128), 3), (Some(11_i128), 2), (Some(12_i128), 1), (Some(13_i128), 0), (Some(15_i128), 2), (Some(16_i128), 1), (Some(17_i128), 4), (Some(31_i128), 2), (Some(100_i128), 1), (Some(127_i128), 2), (Some(255_i128), 2), (Some(1000_i128), 1), (Some(65535_i128), 1), (Some(123456_i128), 2), (Some(2147483647_i128), 3)]),
        (PartitionHashing::MysqlKey { widths: vec![4] }, true, 7, vec![(None, 2), (Some(-129_i128), 3), (Some(-128_i128), 3), (Some(-100_i128), 3), (Some(-17_i128), 3), (Some(-5_i128), 3), (Some(-1_i128), 3), (Some(0_i128), 1), (Some(1_i128), 4), (Some(2_i128), 3), (Some(3_i128), 6), (Some(4_i128), 5), (Some(5_i128), 0), (Some(6_i128), 3), (Some(7_i128), 2), (Some(8_i128), 1), (Some(9_i128), 4), (Some(10_i128), 3), (Some(11_i128), 6), (Some(12_i128), 5), (Some(13_i128), 0), (Some(15_i128), 2), (Some(16_i128), 1), (Some(17_i128), 4), (Some(31_i128), 2), (Some(100_i128), 5), (Some(127_i128), 2), (Some(255_i128), 2), (Some(1000_i128), 5), (Some(65535_i128), 5), (Some(123456_i128), 2), (Some(2147483647_i128), 3)]),
        (PartitionHashing::MysqlKey { widths: vec![3] }, true, 5, vec![(None, 2), (Some(-129_i128), 4), (Some(-128_i128), 4), (Some(-100_i128), 4), (Some(-17_i128), 4), (Some(-5_i128), 4), (Some(-1_i128), 4), (Some(0_i128), 1), (Some(1_i128), 4), (Some(2_i128), 3), (Some(3_i128), 2), (Some(4_i128), 1), (Some(5_i128), 0), (Some(6_i128), 3), (Some(7_i128), 2), (Some(8_i128), 1), (Some(9_i128), 4), (Some(10_i128), 3), (Some(11_i128), 2), (Some(12_i128), 1), (Some(13_i128), 0), (Some(15_i128), 2), (Some(16_i128), 1), (Some(17_i128), 4), (Some(31_i128), 2), (Some(100_i128), 1), (Some(127_i128), 2), (Some(255_i128), 2), (Some(1000_i128), 1), (Some(65535_i128), 1), (Some(123456_i128), 2)]),
        (PartitionHashing::MysqlKey { widths: vec![3] }, true, 7, vec![(None, 2), (Some(-129_i128), 4), (Some(-128_i128), 4), (Some(-100_i128), 4), (Some(-17_i128), 4), (Some(-5_i128), 4), (Some(-1_i128), 4), (Some(0_i128), 1), (Some(1_i128), 4), (Some(2_i128), 3), (Some(3_i128), 6), (Some(4_i128), 5), (Some(5_i128), 0), (Some(6_i128), 3), (Some(7_i128), 2), (Some(8_i128), 1), (Some(9_i128), 4), (Some(10_i128), 3), (Some(11_i128), 6), (Some(12_i128), 5), (Some(13_i128), 0), (Some(15_i128), 2), (Some(16_i128), 1), (Some(17_i128), 4), (Some(31_i128), 2), (Some(100_i128), 5), (Some(127_i128), 2), (Some(255_i128), 2), (Some(1000_i128), 5), (Some(65535_i128), 5), (Some(123456_i128), 2)]),
        (PartitionHashing::MysqlKey { widths: vec![2] }, true, 5, vec![(None, 2), (Some(-129_i128), 1), (Some(-128_i128), 1), (Some(-100_i128), 1), (Some(-17_i128), 1), (Some(-5_i128), 1), (Some(-1_i128), 1), (Some(0_i128), 1), (Some(1_i128), 4), (Some(2_i128), 3), (Some(3_i128), 2), (Some(4_i128), 1), (Some(5_i128), 0), (Some(6_i128), 3), (Some(7_i128), 2), (Some(8_i128), 1), (Some(9_i128), 4), (Some(10_i128), 3), (Some(11_i128), 2), (Some(12_i128), 1), (Some(13_i128), 0), (Some(15_i128), 2), (Some(16_i128), 1), (Some(17_i128), 4), (Some(31_i128), 2), (Some(100_i128), 1), (Some(127_i128), 2), (Some(255_i128), 2), (Some(1000_i128), 1)]),
        (PartitionHashing::MysqlKey { widths: vec![2] }, true, 7, vec![(None, 2), (Some(-129_i128), 5), (Some(-128_i128), 1), (Some(-100_i128), 1), (Some(-17_i128), 1), (Some(-5_i128), 1), (Some(-1_i128), 5), (Some(0_i128), 1), (Some(1_i128), 4), (Some(2_i128), 3), (Some(3_i128), 6), (Some(4_i128), 5), (Some(5_i128), 0), (Some(6_i128), 3), (Some(7_i128), 2), (Some(8_i128), 1), (Some(9_i128), 4), (Some(10_i128), 3), (Some(11_i128), 6), (Some(12_i128), 5), (Some(13_i128), 0), (Some(15_i128), 2), (Some(16_i128), 1), (Some(17_i128), 4), (Some(31_i128), 2), (Some(100_i128), 5), (Some(127_i128), 2), (Some(255_i128), 2), (Some(1000_i128), 5)]),
        (PartitionHashing::MysqlKey { widths: vec![1] }, true, 5, vec![(None, 2), (Some(-128_i128), 1), (Some(-100_i128), 1), (Some(-17_i128), 4), (Some(-5_i128), 0), (Some(-1_i128), 2), (Some(0_i128), 1), (Some(1_i128), 4), (Some(2_i128), 3), (Some(3_i128), 2), (Some(4_i128), 1), (Some(5_i128), 0), (Some(6_i128), 3), (Some(7_i128), 2), (Some(8_i128), 1), (Some(9_i128), 4), (Some(10_i128), 3), (Some(11_i128), 2), (Some(12_i128), 1), (Some(13_i128), 0), (Some(15_i128), 2), (Some(16_i128), 1), (Some(17_i128), 4), (Some(31_i128), 2), (Some(100_i128), 1), (Some(127_i128), 2)]),
        (PartitionHashing::MysqlKey { widths: vec![1] }, true, 7, vec![(None, 2), (Some(-128_i128), 1), (Some(-100_i128), 5), (Some(-17_i128), 4), (Some(-5_i128), 0), (Some(-1_i128), 2), (Some(0_i128), 1), (Some(1_i128), 4), (Some(2_i128), 3), (Some(3_i128), 6), (Some(4_i128), 5), (Some(5_i128), 0), (Some(6_i128), 3), (Some(7_i128), 2), (Some(8_i128), 1), (Some(9_i128), 4), (Some(10_i128), 3), (Some(11_i128), 6), (Some(12_i128), 5), (Some(13_i128), 0), (Some(15_i128), 2), (Some(16_i128), 1), (Some(17_i128), 4), (Some(31_i128), 2), (Some(100_i128), 5), (Some(127_i128), 2)]),
        (PartitionHashing::MysqlKey { widths: vec![8] }, true, 5, vec![(None, 2), (Some(0_i128), 1), (Some(1_i128), 4), (Some(2_i128), 3), (Some(3_i128), 2), (Some(4_i128), 1), (Some(5_i128), 0), (Some(6_i128), 3), (Some(7_i128), 2), (Some(8_i128), 1), (Some(9_i128), 4), (Some(10_i128), 3), (Some(11_i128), 2), (Some(12_i128), 1), (Some(13_i128), 0), (Some(15_i128), 2), (Some(16_i128), 1), (Some(17_i128), 4), (Some(31_i128), 2), (Some(100_i128), 1), (Some(127_i128), 2), (Some(255_i128), 2), (Some(1000_i128), 1), (Some(65535_i128), 1), (Some(123456_i128), 2), (Some(2147483647_i128), 3), (Some(18446744073709551615_i128), 3)]),
        (PartitionHashing::MysqlKey { widths: vec![8] }, true, 7, vec![(None, 2), (Some(0_i128), 1), (Some(1_i128), 4), (Some(2_i128), 3), (Some(3_i128), 6), (Some(4_i128), 5), (Some(5_i128), 0), (Some(6_i128), 3), (Some(7_i128), 2), (Some(8_i128), 1), (Some(9_i128), 4), (Some(10_i128), 3), (Some(11_i128), 6), (Some(12_i128), 5), (Some(13_i128), 0), (Some(15_i128), 2), (Some(16_i128), 1), (Some(17_i128), 4), (Some(31_i128), 2), (Some(100_i128), 5), (Some(127_i128), 2), (Some(255_i128), 2), (Some(1000_i128), 5), (Some(65535_i128), 5), (Some(123456_i128), 2), (Some(2147483647_i128), 3), (Some(18446744073709551615_i128), 3)]),
        ];
        for (hashing, linear, count, placements) in cases {
            for (value, expected) in placements {
                let got =
                    PartitionSpec::hash_index(&hashing, &[int(value)], count, linear).unwrap();
                assert_eq!(
                    got, expected,
                    "{hashing:?} linear={linear} count={count} value={value:?}"
                );
            }
        }
        let two_columns = PartitionHashing::MysqlKey { widths: vec![4, 8] };
        for ((a, b), expected) in [
            ((Some(-1_i128), Some(5_i128)), 0),
            ((None, Some(3_i128)), 0),
            ((Some(3_i128), None), 0),
            ((Some(100_i128), Some(-100_i128)), 0),
            ((Some(7_i128), Some(70000_i128)), 0),
            ((Some(0_i128), Some(0_i128)), 1),
            ((Some(1_i128), Some(1_i128)), 2),
            ((Some(2_i128), Some(1_i128)), 2),
            ((None, None), 2),
            ((Some(1_i128), Some(2_i128)), 4),
        ] {
            let got = PartitionSpec::hash_index(&two_columns, &[int(a), int(b)], 5, false).unwrap();
            assert_eq!(got, expected, "KEY(a, b) with ({a:?}, {b:?})");
        }
    }

    #[test]
    fn range_routing_uses_declaration_order_and_maxvalue() {
        let spec = fixed(PartitionMethod::Range, vec![0], 0);
        let partitions = vec![
            PartitionMeta {
                id: 10,
                name: "p1".into(),
                ordinal: 1,
                bounds: PartitionBounds::RangeUpper(vec![PartitionBoundValue::MaxValue]),
            },
            PartitionMeta {
                id: 11,
                name: "p0".into(),
                ordinal: 0,
                bounds: PartitionBounds::RangeUpper(vec![PartitionBoundValue::Value(
                    Value::Int64(10),
                )]),
            },
        ];
        let row = vec![Value::Int64(9)];
        assert_eq!(
            spec.route_fixed_partition(&row, &partitions)
                .unwrap()
                .unwrap()
                .id,
            11
        );
        let row = vec![Value::Int64(10)];
        assert_eq!(
            spec.route_fixed_partition(&row, &partitions)
                .unwrap()
                .unwrap()
                .id,
            10
        );
    }

    #[test]
    fn range_null_order_is_a_scheme_property() {
        let partitions = vec![
            PartitionMeta {
                id: 1,
                name: "finite".into(),
                ordinal: 0,
                bounds: PartitionBounds::RangeUpper(vec![PartitionBoundValue::Value(
                    Value::Int64(10),
                )]),
            },
            PartitionMeta {
                id: 2,
                name: "max".into(),
                ordinal: 1,
                bounds: PartitionBounds::RangeUpper(vec![PartitionBoundValue::MaxValue]),
            },
        ];
        let row = vec![Value::Null];
        let low = fixed(PartitionMethod::Range, vec![0], 0);
        assert_eq!(
            low.route_fixed_partition(&row, &partitions)
                .unwrap()
                .unwrap()
                .id,
            1
        );
        let PartitionSpec::Fixed {
            method,
            key,
            partition_count,
            ..
        } = low
        else {
            unreachable!()
        };
        let high = PartitionSpec::Fixed {
            method,
            key,
            partition_count,
            null_order: PartitionNullOrder::High,
            hashing: PartitionHashing::Stable,
        };
        assert_eq!(
            high.route_fixed_partition(&row, &partitions)
                .unwrap()
                .unwrap()
                .id,
            2
        );
    }

    #[test]
    fn list_routing_supports_tuple_null_and_default() {
        let spec = fixed(PartitionMethod::ListColumns, vec![0, 1], 0);
        let partitions = vec![
            PartitionMeta {
                id: 1,
                name: "pl".into(),
                ordinal: 0,
                bounds: PartitionBounds::List {
                    values: vec![vec![Value::Int64(1), Value::Null]],
                    default: false,
                },
            },
            PartitionMeta {
                id: 2,
                name: "pd".into(),
                ordinal: 1,
                bounds: PartitionBounds::List {
                    values: Vec::new(),
                    default: true,
                },
            },
        ];
        assert_eq!(
            spec.route_fixed_partition(&[Value::Int64(1), Value::Null], &partitions)
                .unwrap()
                .unwrap()
                .id,
            1
        );
        assert_eq!(
            spec.route_fixed_partition(&[Value::Int64(2), Value::Null], &partitions)
                .unwrap()
                .unwrap()
                .id,
            2
        );
        assert_eq!(
            spec.route_fixed_partition(&[Value::Int64(1), Value::Int64(2)], &partitions)
                .unwrap()
                .unwrap()
                .id,
            2
        );
    }

    #[test]
    fn list_null_key_misses_non_null_entries_and_reaches_null_partition() {
        let spec = fixed(PartitionMethod::List, vec![0], 0);
        let partitions = vec![
            PartitionMeta {
                id: 1,
                name: "explicit".into(),
                ordinal: 0,
                bounds: PartitionBounds::List {
                    values: vec![vec![Value::Varchar("NY".into())]],
                    default: false,
                },
            },
            PartitionMeta {
                id: 2,
                name: "nulls".into(),
                ordinal: 1,
                bounds: PartitionBounds::List {
                    values: vec![vec![Value::Null]],
                    default: false,
                },
            },
        ];
        assert_eq!(
            spec.route_fixed_partition(&[Value::Null], &partitions)
                .unwrap()
                .unwrap()
                .id,
            2
        );
    }

    #[test]
    fn hash_routing_is_stable_and_selects_stored_bucket() {
        let spec = fixed(PartitionMethod::Hash, vec![0], 5);
        let row = vec![Value::Varchar("abc".into())];
        let key = spec.key_values(&row).unwrap();
        let index = PartitionSpec::hash_index(&PartitionHashing::Stable, &key, 5, false).unwrap();
        let partitions: Vec<_> = (0..5)
            .map(|slot| PartitionMeta {
                id: u64::from(slot) + 1,
                name: format!("p{slot}"),
                ordinal: slot,
                bounds: PartitionBounds::Hash { index: slot },
            })
            .collect();
        assert_eq!(
            spec.route_fixed_partition(&row, &partitions)
                .unwrap()
                .unwrap()
                .hash_index(),
            Some(index)
        );
    }

    /// MySQL 8.4 routes a NULL `HASH` expression as `LLONG_MIN`: the
    /// non-negative remainder puts it in p3 of five partitions, not p0.
    #[test]
    fn mysql_hash_null_routes_like_llong_min() {
        let PartitionSpec::Fixed {
            method,
            key,
            partition_count,
            null_order,
            ..
        } = fixed(PartitionMethod::Hash, vec![0], 5)
        else {
            unreachable!()
        };
        let spec = PartitionSpec::Fixed {
            method,
            key,
            partition_count,
            null_order,
            hashing: PartitionHashing::MysqlValue,
        };
        let partitions: Vec<_> = (0..5)
            .map(|slot| PartitionMeta {
                id: slot + 1,
                name: format!("p{slot}"),
                ordinal: slot as u32,
                bounds: PartitionBounds::Hash { index: slot as u32 },
            })
            .collect();
        assert_eq!(
            spec.route_fixed_partition(&[Value::Null], &partitions)
                .unwrap()
                .unwrap()
                .name,
            "p3"
        );
    }

    #[test]
    fn temporal_key_functions_evaluate_dates() {
        let micros = 1_700_000_000_000_000;
        let row = [Value::Timestamp(micros)];
        for (function, expected) in [
            (PartitionKeyFunction::Year, 2023),
            (PartitionKeyFunction::Month, 11),
            (PartitionKeyFunction::Day, 14),
            (PartitionKeyFunction::ToDays, 739_203),
        ] {
            let component = PartitionKeyComponent {
                column_idx: 0,
                function,
            };
            assert_eq!(component.eval(&row).unwrap(), Value::Int64(expected));
        }
    }

    #[test]
    fn scan_order_uses_timestamp_bounds_before_id() {
        let mut parts = [
            PartitionMeta::timestamp(9, "b", 0, 20, 30),
            PartitionMeta::timestamp(1, "a", 0, 0, 10),
        ];
        parts.sort_by(PartitionMeta::cmp_scan_order);
        assert_eq!(parts.iter().map(|part| part.id).collect::<Vec<_>>(), [1, 9]);

        let mut fixed = [
            PartitionMeta {
                id: 2,
                name: "p2".into(),
                ordinal: 1,
                bounds: PartitionBounds::Hash { index: 1 },
            },
            PartitionMeta {
                id: 9,
                name: "p1".into(),
                ordinal: 0,
                bounds: PartitionBounds::Hash { index: 0 },
            },
        ];
        fixed.sort_by(PartitionMeta::cmp_scan_order);
        assert_eq!(fixed.iter().map(|part| part.id).collect::<Vec<_>>(), [9, 2]);
    }
}
