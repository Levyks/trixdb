//! Logical column domains, checked constructors, compiled coercion plans, and
//! unified comparison/hash semantics (G10).
//!
//! Keeps declaration domains separate from physical `Value` storage and from
//! display strings so hot write paths enforce typed domain constraints without
//! re-parsing `COLUMN_TYPE` strings.

use serde::{Deserialize, Serialize};

use crate::{DataType, DbError, LengthUnit, RangeDomain, Value};

/// Binary floating-point width.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FloatWidth {
    F32,
    F64,
}

/// Policy for IEEE special float values (`NaN`, `±Infinity`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SpecialPolicy {
    Reject,
    AllowIeee,
}

/// Fixed-width padding policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Pad {
    None,
    SpaceRight,
    ZeroRight,
}

/// Collation identifier shared by equality, sorting, grouping, and indexes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CollationId {
    Binary,
    Utf8mb4GeneralCi,
    Utf8mb4Bin,
}

/// Temporal zone policy separating Oracle DATE, MySQL DATE, local timestamps,
/// stored offsets, and UTC instants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ZonePolicy {
    Local,
    Instant,
    StoredOffset,
}

/// Interval specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum IntervalSpec {
    YearToMonth { year_precision: u8 },
    DayToSecond { day_precision: u8, frac_precision: u8 },
}

/// Canonical logical domain of a column or expression (G10.A).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Domain {
    Signed {
        bits: u8,
    },
    Unsigned {
        bits: u8,
    },
    Decimal {
        precision: Option<u8>,
        scale: Option<i16>,
    },
    BinaryFloat {
        width: FloatWidth,
        specials: SpecialPolicy,
    },
    Text {
        limit: Option<u32>,
        unit: LengthUnit,
        padding: Pad,
        collation: CollationId,
    },
    Binary {
        limit: Option<u32>,
        padding: Pad,
    },
    CalendarDate,
    DateTime {
        precision: u8,
        zone: ZonePolicy,
    },
    Time {
        precision: u8,
    },
    Year {
        min: u16,
        max: u16,
        zero: bool,
    },
    Enum(Vec<String>),
    Json,
    Uuid,
    Bool,
    Interval(IntervalSpec),
}

impl Domain {
    /// Checked constructor for signed integer widths (8, 16, 24, 32, 64 bits).
    pub fn signed(bits: u8) -> Result<Self, DbError> {
        match bits {
            8 | 16 | 24 | 32 | 64 => Ok(Self::Signed { bits }),
            _ => Err(DbError::TypeMismatch(format!(
                "invalid signed integer width: {bits}"
            ))),
        }
    }

    /// Checked constructor for unsigned integer widths (8, 16, 24, 32, 64 bits).
    pub fn unsigned(bits: u8) -> Result<Self, DbError> {
        match bits {
            8 | 16 | 24 | 32 | 64 => Ok(Self::Unsigned { bits }),
            _ => Err(DbError::TypeMismatch(format!(
                "invalid unsigned integer width: {bits}"
            ))),
        }
    }

    /// Checked constructor for exact decimal precision and scale.
    pub fn decimal(precision: Option<u8>, scale: Option<i16>) -> Result<Self, DbError> {
        if let Some(p) = precision
            && (p == 0 || p > 65)
        {
            return Err(DbError::TypeMismatch(format!(
                "decimal precision {p} out of range (1..=65)"
            )));
        }
        if let Some(s) = scale
            && !(-84..=127).contains(&s)
        {
            return Err(DbError::TypeMismatch(format!(
                "decimal scale {s} out of range (-84..=127)"
            )));
        }
        Ok(Self::Decimal { precision, scale })
    }

    /// Checked signed integer bounds without shifting by the type width (G10.A).
    #[inline]
    pub const fn signed_bounds(bits: u8) -> Option<(i128, i128)> {
        match bits {
            8 => Some((i8::MIN as i128, i8::MAX as i128)),
            16 => Some((i16::MIN as i128, i16::MAX as i128)),
            24 => Some((-(1i128 << 23), (1i128 << 23) - 1)),
            32 => Some((i32::MIN as i128, i32::MAX as i128)),
            64 => Some((i64::MIN as i128, i64::MAX as i128)),
            _ => None,
        }
    }

    /// Checked unsigned integer upper bound without shifting by the type width (G10.A).
    #[inline]
    pub const fn unsigned_max(bits: u8) -> Option<u128> {
        match bits {
            8 => Some(u8::MAX as u128),
            16 => Some(u16::MAX as u128),
            24 => Some((1u128 << 24) - 1),
            32 => Some(u32::MAX as u128),
            64 => Some(u64::MAX as u128),
            _ => None,
        }
    }

    /// Parse a legacy MySQL declaration string ONCE (at DDL or catalog load)
    /// into a validated [`Domain`] so hot-path writes never re-parse strings.
    pub fn from_data_type_and_declared(data_type: &DataType, declared: &str) -> Self {
        let lower = declared.trim().to_ascii_lowercase();
        let unsigned = lower.contains("unsigned");
        let base = lower.split(['(', ' ']).next().unwrap_or("");
        match base {
            "tinyint" => {
                if unsigned {
                    Self::Unsigned { bits: 8 }
                } else {
                    Self::Signed { bits: 8 }
                }
            }
            "smallint" => {
                if unsigned {
                    Self::Unsigned { bits: 16 }
                } else {
                    Self::Signed { bits: 16 }
                }
            }
            "mediumint" => {
                if unsigned {
                    Self::Unsigned { bits: 24 }
                } else {
                    Self::Signed { bits: 24 }
                }
            }
            "int" | "integer" => {
                if unsigned {
                    Self::Unsigned { bits: 32 }
                } else {
                    Self::Signed { bits: 32 }
                }
            }
            "bigint" => {
                if unsigned {
                    Self::Unsigned { bits: 64 }
                } else {
                    Self::Signed { bits: 64 }
                }
            }
            "float" => Self::BinaryFloat {
                width: FloatWidth::F32,
                specials: SpecialPolicy::Reject,
            },
            "year" => Self::Year {
                min: 1901,
                max: 2155,
                zero: true,
            },
            _ => Self::from_data_type(data_type),
        }
    }

    /// Derive a canonical [`Domain`] from a [`DataType`].
    pub fn from_data_type(data_type: &DataType) -> Self {
        match data_type {
            DataType::Int64 => Self::Signed { bits: 64 },
            DataType::Float64 => Self::BinaryFloat {
                width: FloatWidth::F64,
                specials: SpecialPolicy::AllowIeee,
            },
            DataType::Decimal { precision, scale } => Self::Decimal {
                precision: *precision,
                scale: scale.map(i16::from),
            },
            DataType::Varchar { max_len } => Self::Text {
                limit: *max_len,
                unit: LengthUnit::Chars,
                padding: Pad::None,
                collation: CollationId::Binary,
            },
            DataType::Bytes => Self::Binary {
                limit: None,
                padding: Pad::None,
            },
            DataType::Bool => Self::Bool,
            DataType::Date | DataType::Timestamp { .. } => Self::DateTime {
                precision: match data_type {
                    DataType::Timestamp { precision } => *precision,
                    _ => 0,
                },
                zone: ZonePolicy::Local,
            },
            DataType::DateOnly => Self::CalendarDate,
            DataType::TimestampTz { precision } => Self::DateTime {
                precision: *precision,
                zone: ZonePolicy::StoredOffset,
            },
            DataType::TimestampLtz { precision } => Self::DateTime {
                precision: *precision,
                zone: ZonePolicy::Instant,
            },
            DataType::Time { precision } => Self::Time {
                precision: *precision,
            },
            DataType::IntervalYm { precision } => Self::Interval(IntervalSpec::YearToMonth {
                year_precision: *precision,
            }),
            DataType::IntervalDs {
                day_precision,
                fraction_precision,
            } => Self::Interval(IntervalSpec::DayToSecond {
                day_precision: *day_precision,
                frac_precision: *fraction_precision,
            }),
            DataType::Unsigned { bits } => Self::Unsigned { bits: *bits },
            DataType::Enum { members } => Self::Enum(members.clone()),
            DataType::Json => Self::Json,
            DataType::Uuid => Self::Uuid,
        }
    }

    /// Whether a typed NULL of `self` may be bound to a value of `expected`.
    /// NULL has no magnitude, so integer width and decimal scale are not
    /// distinguished. Text, binary, boolean, calendar, and interval domains
    /// stay distinct.
    pub fn accepts_null_from(&self, supplied: &Domain) -> bool {
        match (self.null_family(), supplied.null_family()) {
            (NullFamily::Numeric, NullFamily::Numeric) => true,
            (left, right) => left == right,
        }
    }

    fn null_family(&self) -> NullFamily {
        match self {
            Self::Signed { .. }
            | Self::Unsigned { .. }
            | Self::Decimal { .. }
            | Self::BinaryFloat { .. } => NullFamily::Numeric,
            Self::Text { .. } => NullFamily::Text,
            Self::Binary { .. } => NullFamily::Binary,
            Self::Bool => NullFamily::Bool,
            Self::CalendarDate => NullFamily::Calendar,
            Self::DateTime { .. } | Self::Time { .. } | Self::Year { .. } => NullFamily::DateTime,
            Self::Interval(_) => NullFamily::Interval,
            Self::Enum(_) => NullFamily::Enum,
            Self::Json => NullFamily::Json,
            Self::Uuid => NullFamily::Uuid,
        }
    }

    /// Enforce this stored domain's bounds and invariants on an already coerced
    /// [`Value`] (G10.B). Session dialect changes cannot weaken stored domains.
    pub fn enforce(&self, column: &str, value: Value) -> Result<Value, DbError> {
        if value.is_null() {
            return Ok(value);
        }
        match (self, &value) {
            (Self::Signed { bits }, Value::Int64(v)) => {
                if let Some((min, max)) = Self::signed_bounds(*bits) {
                    let v128 = i128::from(*v);
                    if v128 < min || v128 > max {
                        return Err(self.out_of_range(column));
                    }
                }
                Ok(value)
            }
            (Self::Unsigned { bits }, Value::Int64(v)) => {
                if *v < 0
                    || Self::unsigned_max(*bits).is_some_and(|max| (*v as u128) > max)
                {
                    return Err(self.out_of_range(column));
                }
                Ok(value)
            }
            (Self::BinaryFloat { width: FloatWidth::F32, specials }, Value::Float64(f)) => {
                if matches!(specials, SpecialPolicy::Reject) && !f.is_finite() {
                    return Err(self.out_of_range(column));
                }
                let narrowed = *f as f32;
                if narrowed.is_infinite() && f.is_finite() {
                    return Err(self.out_of_range(column));
                }
                Ok(Value::Float64(f64::from(narrowed)))
            }
            (Self::Year { min, max, zero }, Value::Int64(v)) => {
                let normalized = match *v {
                    0 if *zero => 0,
                    0..=69 => 2000 + *v,
                    70..=99 => 1900 + *v,
                    other => other,
                };
                if normalized != 0
                    && (normalized < i64::from(*min) || normalized > i64::from(*max))
                {
                    return Err(self.out_of_range(column));
                }
                Ok(Value::Int64(normalized))
            }
            (
                Self::Text {
                    limit: Some(limit),
                    unit,
                    ..
                },
                Value::Varchar(s),
            ) => {
                let actual = match unit {
                    LengthUnit::Bytes => s.len(),
                    LengthUnit::Chars => s.chars().count(),
                };
                if actual > *limit as usize {
                    return Err(DbError::ValueTooLong {
                        column: Some(column.to_string()),
                        actual,
                        max: *limit as usize,
                        unit: *unit,
                    });
                }
                Ok(value)
            }
            _ => Ok(value),
        }
    }

    fn out_of_range(&self, column: &str) -> DbError {
        let domain = match self {
            Self::Unsigned { .. } => RangeDomain::Unsigned,
            Self::Signed { bits } => RangeDomain::DeclaredType {
                declared: format!("signed({bits})"),
            },
            Self::BinaryFloat { width: FloatWidth::F32, .. } => RangeDomain::DeclaredType {
                declared: "float".into(),
            },
            Self::Year { .. } => RangeDomain::DeclaredType {
                declared: "year".into(),
            },
            _ => RangeDomain::DeclaredType {
                declared: "domain".into(),
            },
        };
        DbError::OutOfRange {
            domain,
            column: Some(column.to_string()),
        }
    }

    /// Stored key form of `value` under this domain.
    ///
    /// Applies the same rewrites as [`Self::enforce`] (YEAR two-digit years,
    /// FLOAT32 narrowing, integer bounds), then the representation indexes
    /// and uniqueness guards encode. Decimal and unsigned integers become
    /// `Decimal` without a second rounding. Non-finite floats are rejected:
    /// they have no order-preserving key.
    pub fn canonical_key(&self, value: &Value) -> Result<Value, DbError> {
        if value.is_null() {
            return Ok(Value::Null);
        }
        let value = self.enforce("", value.clone())?;
        match (self, &value) {
            (_, Value::Null) => Ok(Value::Null),
            (Self::Decimal { .. } | Self::Unsigned { .. }, Value::Int64(n)) => {
                Ok(Value::Decimal(crate::Decimal::from(*n)))
            }
            (Self::Decimal { .. } | Self::Unsigned { .. }, Value::Decimal(_))
            | (Self::Uuid | Self::Enum(_), Value::Varchar(_))
            | (Self::Signed { .. } | Self::Year { .. }, Value::Int64(_))
            | (Self::Bool, Value::Bool(_))
            | (Self::Text { .. }, Value::Varchar(_))
            | (Self::Binary { .. }, Value::Bytes(_))
            | (
                Self::DateTime {
                    zone: ZonePolicy::Local | ZonePolicy::Instant,
                    ..
                }
                | Self::CalendarDate,
                Value::Timestamp(_),
            )
            | (
                Self::DateTime {
                    zone: ZonePolicy::StoredOffset,
                    ..
                },
                Value::TimestampTz { .. },
            )
            | (Self::Time { .. }, Value::Time(_))
            | (Self::Interval(IntervalSpec::YearToMonth { .. }), Value::IntervalYm(_))
            | (Self::Interval(IntervalSpec::DayToSecond { .. }), Value::IntervalDs(_)) => {
                Ok(value)
            }
            (Self::BinaryFloat { .. }, Value::Float64(x)) if x.is_finite() => Ok(value),
            _ => Err(DbError::TypeMismatch(format!(
                "key domain mismatch: value {value:?} is not in the domain of {self:?}"
            ))),
        }
    }

    /// Transitive numeric comparison domain for grouping, distinct, and joins.
    ///
    /// Declaration domains stay distinct from this operation domain. Mixed
    /// `Int64` / `Decimal` / `Float64` keys still widen through
    /// [`crate::numeric::NumericDomain`] so equality near 2^53 stays inside
    /// one domain. Non-numeric domains return `None` and hash as opaque keys.
    pub fn comparison_numeric(&self) -> Option<crate::numeric::NumericDomain> {
        use crate::numeric::NumericDomain;
        match self {
            // Bool stays opaque. Coercing it into the integer domain would
            // reject `Value::Bool`, which `coerce_numeric` does not accept.
            Self::Signed { .. } | Self::Year { .. } => Some(NumericDomain::Int),
            Self::Unsigned { .. } | Self::Decimal { .. } => Some(NumericDomain::Decimal),
            Self::BinaryFloat { .. } => Some(NumericDomain::Float),
            _ => None,
        }
    }

    /// Declaration domain that carries one numeric comparison domain.
    pub fn from_numeric_comparison(domain: crate::numeric::NumericDomain) -> Self {
        use crate::numeric::NumericDomain;
        match domain {
            NumericDomain::Int => Self::Signed { bits: 64 },
            NumericDomain::Decimal => Self::Decimal {
                precision: None,
                scale: None,
            },
            NumericDomain::Float => Self::BinaryFloat {
                width: FloatWidth::F64,
                specials: SpecialPolicy::Reject,
            },
        }
    }

    /// Wider numeric comparison of two expression domains.
    ///
    /// `None` when either side is not numeric. Join and grouping then use the
    /// opaque key hash, which does not promote across families.
    pub fn join_comparison(left: &Self, right: &Self) -> Option<Self> {
        match (left.comparison_numeric(), right.comparison_numeric()) {
            (Some(left), Some(right)) => Some(Self::from_numeric_comparison(left.max(right))),
            _ => None,
        }
    }

    /// Hash one already-coerced grouping or join key.
    ///
    /// Values that compare equal under the key policy share this hash.
    /// Collisions are rechecked with [`Self::eq_grouped`]. NULL is its own
    /// bucket so grouping can coalesce NULL keys.
    pub fn hash_grouped(&self, value: &Value) -> u64 {
        if value.is_null() {
            return 0;
        }
        if let Some(numeric) = self.comparison_numeric() {
            return crate::numeric::domain_value_hash(value, numeric);
        }
        crate::numeric::opaque_key_hash(value)
    }

    /// Equality of two already-coerced grouping or join keys in this domain.
    pub fn eq_grouped(&self, left: &Value, right: &Value) -> bool {
        match (left.is_null(), right.is_null()) {
            (true, true) => true,
            (false, false) => {}
            _ => return false,
        }
        if let Some(numeric) = self.comparison_numeric() {
            return crate::numeric::domain_value_eq(left, right, numeric);
        }
        crate::numeric::opaque_key_eq(left, right)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NullFamily {
    Numeric,
    Text,
    Binary,
    Bool,
    Calendar,
    DateTime,
    Interval,
    Enum,
    Json,
    Uuid,
}

/// One owned bind value. A typed NULL keeps its [`Domain`] through layout
/// checks; the stored cell is still [`Value::Null`].
#[derive(Debug, Clone, PartialEq)]
pub struct OwnedBind {
    pub value: Value,
    pub null_domain: Option<Domain>,
}

impl OwnedBind {
    pub fn value(value: Value) -> Self {
        Self {
            value,
            null_domain: None,
        }
    }

    pub fn null(domain: Domain) -> Self {
        Self {
            value: Value::Null,
            null_domain: Some(domain),
        }
    }
}

/// Column type pairing a validated domain with optional source declaration provenance.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ColumnType {
    pub domain: Domain,
    pub source_declaration: Option<String>,
}

/// Comparison domain chosen once at bind/plan time (G10.C).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ComparisonDomain {
    ExactNumeric,
    BinaryFloat,
    Text,
    Binary,
    Temporal,
    Bool,
}

/// Resolved comparison policy shared by predicates, sorts, joins, hashing, and indexes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Comparison {
    pub domain: ComparisonDomain,
    pub collation: CollationId,
    pub nulls_first: bool,
}

/// Compiled assignment coercion plan applied uniformly across literal, bind,
/// default, generated column, CTAS, backfill, trigger NEW, cascade, upsert, and ALTER (G10.B).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoercionPlan {
    pub target_data_type: DataType,
    pub target_domain: Domain,
    pub column_name: String,
    /// MySQL `COLUMN_TYPE` spelling. Empty for columns with no declaration.
    /// Range failures keep [`crate::RangeDomain::DeclaredType`] so client
    /// diagnostics stay on the declared type.
    pub declared: String,
    pub empty_string_is_null: bool,
}

impl CoercionPlan {
    pub fn compile(
        column_name: impl Into<String>,
        target_data_type: DataType,
        target_domain: Domain,
        declared: impl Into<String>,
        empty_string_is_null: bool,
    ) -> Self {
        Self {
            target_data_type,
            target_domain,
            column_name: column_name.into(),
            declared: declared.into(),
            empty_string_is_null,
        }
    }

    /// Normalize empty text according to input policy, then validate against
    /// the stored domain. This is the assignment path used by `coerce_column`.
    pub fn validate(&self, value: Value) -> Result<Value, DbError> {
        let value = match value {
            Value::Varchar(s) if self.empty_string_is_null && s.is_empty() => Value::Null,
            other => other,
        };
        match self.target_domain.enforce(&self.column_name, value) {
            Ok(value) => Ok(value),
            Err(DbError::OutOfRange { column, .. }) if !self.declared.is_empty() => {
                Err(DbError::OutOfRange {
                    domain: crate::RangeDomain::DeclaredType {
                        declared: self.declared.clone(),
                    },
                    column,
                })
            }
            Err(error) => Err(error),
        }
    }
}
