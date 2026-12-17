//! Logical column domains, checked constructors, compiled coercion plans, and
//! unified comparison/hash semantics (G10).
//!
//! Keeps declaration domains separate from physical `Value` storage and from
//! display strings so hot write paths enforce typed domain constraints without
//! re-parsing `COLUMN_TYPE` strings.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

pub use crate::collation::CollationId;
use crate::{
    DataType, DbError, Decimal, LengthUnit, MAX_PRECISION, RangeDomain, RoundingStrategy, Value,
};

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

/// Fixed-width padding policy. Padding is a presentation/input policy: stored
/// text keeps the characters supplied by the user, while comparison uses the
/// collation's padding rules explicitly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Pad {
    None,
    SpaceRight,
    ZeroRight,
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
    YearToMonth {
        year_precision: u8,
    },
    DayToSecond {
        day_precision: u8,
        frac_precision: u8,
    },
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
    /// An unsigned integer of `bits` binary digits.
    Bit {
        bits: u8,
    },
    Set(Vec<String>),
    Geometry,
}

/// How a column's resolved domain was obtained from legacy persisted metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DomainProvenance {
    /// Derived directly from the canonical `DataType`.
    CanonicalType,
    /// Parsed from the captured declaration during definition or migration.
    Declaration,
    /// Legacy record whose declaration could not be reconstructed; the old
    /// effective canonical domain is preserved without inventing a width.
    LegacyUnknown,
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
            && (p == 0 || p > MAX_PRECISION as u8)
        {
            return Err(DbError::TypeMismatch(format!(
                "decimal precision {p} out of range (1..={MAX_PRECISION})"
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

    /// Checked constructor for a binary floating-point domain.
    pub fn binary_float(width: FloatWidth, specials: SpecialPolicy) -> Self {
        Self::BinaryFloat { width, specials }
    }

    /// Checked constructor for a text domain. `limit` is counted in `unit`
    /// (characters or UTF-8 bytes); exceeding it is rejected, never truncated.
    pub fn text(
        limit: Option<u32>,
        unit: LengthUnit,
        padding: Pad,
        collation: CollationId,
    ) -> Result<Self, DbError> {
        if padding == Pad::ZeroRight {
            return Err(DbError::TypeMismatch(
                "text domains cannot pad with zero bytes".into(),
            ));
        }
        Ok(Self::Text {
            limit,
            unit,
            padding,
            collation,
        })
    }

    /// Checked constructor for a binary domain.
    pub fn binary(limit: Option<u32>, padding: Pad) -> Result<Self, DbError> {
        if padding == Pad::SpaceRight {
            return Err(DbError::TypeMismatch(
                "binary domains cannot pad with spaces".into(),
            ));
        }
        Ok(Self::Binary { limit, padding })
    }

    /// Checked constructor for MySQL calendar DATE (no time component).
    pub fn calendar_date() -> Self {
        Self::CalendarDate
    }

    /// Checked constructor for a datetime domain. Precision is declared
    /// fractional digits (0..=9); stored values carry at most six.
    pub fn date_time(precision: u8, zone: ZonePolicy) -> Result<Self, DbError> {
        if precision > 9 {
            return Err(DbError::TypeMismatch(format!(
                "datetime precision {precision} is out of range (0 to 9)"
            )));
        }
        Ok(Self::DateTime { precision, zone })
    }

    /// Checked constructor for a TIME domain. MySQL TIME precision is 0..=6.
    pub fn time(precision: u8) -> Result<Self, DbError> {
        if precision > 6 {
            return Err(DbError::TypeMismatch(format!(
                "time precision {precision} is out of range (0 to 6)"
            )));
        }
        Ok(Self::Time { precision })
    }

    /// Checked constructor for MySQL YEAR stored range and zero policy.
    pub fn year(min: u16, max: u16, zero: bool) -> Result<Self, DbError> {
        if min > max {
            return Err(DbError::TypeMismatch(format!(
                "YEAR minimum {min} is above maximum {max}"
            )));
        }
        Ok(Self::Year { min, max, zero })
    }

    /// Checked constructor for an ENUM member list.
    pub fn enum_domain(members: Vec<String>) -> Result<Self, DbError> {
        if members.is_empty() {
            return Err(DbError::TypeMismatch(
                "ENUM domain requires at least one member".into(),
            ));
        }
        // Input matches members ignoring case and trailing spaces, so two
        // members equal under that rule would be indistinguishable.
        let mut seen = std::collections::HashSet::with_capacity(members.len());
        for member in &members {
            if !seen.insert(member.trim_end_matches(' ').to_lowercase()) {
                return Err(DbError::TypeMismatch(format!(
                    "ENUM member `{member}` is declared more than once"
                )));
            }
        }
        Ok(Self::Enum(members))
    }

    /// Checked constructor for a SET member list.
    pub fn set_domain(members: Vec<String>) -> Result<Self, DbError> {
        if members.len() > 64 {
            return Err(DbError::TypeMismatch("a SET has at most 64 members".into()));
        }
        match Self::enum_domain(members)? {
            Self::Enum(members) => Ok(Self::Set(members)),
            other => Ok(other),
        }
    }

    /// Checked constructor for a bit-field domain.
    pub fn bit(bits: u8) -> Result<Self, DbError> {
        if (1..=64).contains(&bits) {
            Ok(Self::Bit { bits })
        } else {
            Err(DbError::TypeMismatch(format!(
                "BIT width {bits} is out of range (1 to 64)"
            )))
        }
    }

    /// The number a SET or ENUM value stands for: the bits of its members, or
    /// the position of its member from one. Unknown text is zero.
    pub fn member_number(&self, value: &Value) -> Option<u64> {
        let Value::Varchar(text) = value else {
            return None;
        };
        Some(match self {
            Self::Enum(members) => members
                .iter()
                .position(|member| member == text)
                .map_or(0, |at| at as u64 + 1),
            Self::Set(members) => text
                .split(',')
                .filter_map(|name| members.iter().position(|member| member == name))
                .fold(0, |bits, at| bits | 1 << at),
            _ => return None,
        })
    }

    /// Checked constructor for an interval domain.
    pub fn interval(spec: IntervalSpec) -> Result<Self, DbError> {
        match spec {
            IntervalSpec::YearToMonth { year_precision } if year_precision > 9 => {
                Err(DbError::TypeMismatch(format!(
                    "interval year precision {year_precision} is out of range (0..=9)"
                )))
            }
            IntervalSpec::DayToSecond {
                day_precision,
                frac_precision,
            } if day_precision > 9 || frac_precision > 9 => Err(DbError::TypeMismatch(format!(
                "interval precision out of range: day={day_precision}, fraction={frac_precision}"
            ))),
            spec => Ok(Self::Interval(spec)),
        }
    }

    /// Validate an already-constructed domain (used by decoded catalog records).
    pub fn validate(&self) -> Result<(), DbError> {
        match self {
            Self::Signed { bits } => Self::signed(*bits).map(|_| ()),
            Self::Unsigned { bits } => Self::unsigned(*bits).map(|_| ()),
            Self::Decimal { precision, scale } => Self::decimal(*precision, *scale).map(|_| ()),
            Self::BinaryFloat { .. } => Ok(()),
            Self::Text {
                limit,
                unit,
                padding,
                collation,
            } => Self::text(*limit, *unit, *padding, *collation).map(|_| ()),
            Self::Binary { limit, padding } => Self::binary(*limit, *padding).map(|_| ()),
            Self::CalendarDate | Self::Json | Self::Uuid | Self::Bool => Ok(()),
            Self::DateTime { precision, zone } => Self::date_time(*precision, *zone).map(|_| ()),
            Self::Time { precision } => Self::time(*precision).map(|_| ()),
            Self::Year { min, max, zero } => Self::year(*min, *max, *zero).map(|_| ()),
            Self::Enum(members) => Self::enum_domain(members.clone()).map(|_| ()),
            Self::Set(members) => Self::set_domain(members.clone()).map(|_| ()),
            Self::Bit { bits } => Self::bit(*bits).map(|_| ()),
            Self::Geometry => Ok(()),
            Self::Interval(spec) => Self::interval(*spec).map(|_| ()),
        }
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

    /// Checked conversion from a canonical [`DataType`] (G10.A).
    pub fn from_data_type(data_type: &DataType) -> Result<Self, DbError> {
        match data_type {
            DataType::Int64 => Self::signed(64),
            DataType::Text(text) => Self::text(
                text.max_len,
                if text.bytes {
                    LengthUnit::Bytes
                } else {
                    LengthUnit::Characters
                },
                Pad::None,
                CollationId::CODE_POINT,
            ),
            DataType::Float32 => Ok(Self::binary_float(
                FloatWidth::F32,
                SpecialPolicy::AllowIeee,
            )),
            DataType::BinaryDecimal { .. } => Self::decimal(None, None),
            DataType::Raw { max_len } => Self::binary(Some(*max_len), Pad::None),
            DataType::LongRaw => Self::binary(None, Pad::None),
            DataType::RowId { .. } => {
                Self::text(None, LengthUnit::Characters, Pad::None, CollationId::CODE_POINT)
            }
            DataType::Float64 => Ok(Self::binary_float(
                FloatWidth::F64,
                SpecialPolicy::AllowIeee,
            )),
            DataType::Decimal { precision, scale } => {
                Self::decimal(*precision, (*scale).map(i16::from))
            }
            DataType::Varchar { max_len } => Self::text(
                *max_len,
                LengthUnit::Characters,
                Pad::None,
                CollationId::CODE_POINT,
            ),
            DataType::Bytes | DataType::Blob => Self::binary(None, Pad::None),
            DataType::Bool => Ok(Self::Bool),
            // Oracle DATE and TIMESTAMP share the microsecond value domain;
            // Oracle DATE is whole-second precision. MySQL DATE maps to the
            // distinct CalendarDate domain.
            DataType::Date => Self::date_time(0, ZonePolicy::Local),
            DataType::Timestamp { precision } => Self::date_time(*precision, ZonePolicy::Local),
            DataType::DateOnly => Ok(Self::calendar_date()),
            DataType::TimestampTz { precision } => {
                Self::date_time(*precision, ZonePolicy::StoredOffset)
            }
            DataType::TimestampLtz { precision } => {
                Self::date_time(*precision, ZonePolicy::Instant)
            }
            DataType::Time { precision } => Self::time(*precision),
            DataType::IntervalYm { precision } => Self::interval(IntervalSpec::YearToMonth {
                year_precision: *precision,
            }),
            DataType::IntervalDs {
                day_precision,
                fraction_precision,
            } => Self::interval(IntervalSpec::DayToSecond {
                day_precision: *day_precision,
                frac_precision: *fraction_precision,
            }),
            DataType::Unsigned { bits } => Self::unsigned(*bits),
            DataType::Enum { members } => Self::enum_domain(members.clone()),
            DataType::Json => Ok(Self::Json),
            DataType::Uuid => Ok(Self::Uuid),
            DataType::Collated { max_len, collation } => {
                Self::text(*max_len, LengthUnit::Characters, Pad::None, *collation)
            }
            DataType::Float32 => Ok(Self::binary_float(FloatWidth::F32, SpecialPolicy::Reject)),
            DataType::Year => Self::year(1901, 2155, true),
            DataType::Bit { bits } => Self::bit(*bits),
            DataType::Set { members } => Self::set_domain(members.clone()),
            DataType::Geometry { .. } => Ok(Self::Geometry),
        }
    }

    /// Resolve a canonical type plus its captured declaration once at
    /// definition or catalog-load time. `declared` is MySQL `COLUMN_TYPE`
    /// spelling; it is never re-parsed in hot assignment paths.
    pub fn from_data_type_and_declared(
        data_type: &DataType,
        declared: &str,
    ) -> Result<Self, DbError> {
        let trimmed = declared.trim();
        if trimmed.is_empty() {
            return Self::from_data_type(data_type);
        }
        // These carry everything their declaration says.
        if matches!(
            data_type,
            DataType::Enum { .. }
                | DataType::Set { .. }
                | DataType::Bit { .. }
                | DataType::Year
                | DataType::Float32
                | DataType::Geometry { .. }
        ) {
            return Self::from_data_type(data_type);
        }
        let lower = trimmed.to_ascii_lowercase();
        let unsigned = lower
            .split(|c: char| c.is_ascii_whitespace() || c == '(')
            .any(|word| word == "unsigned");
        let base = lower.split(['(', ' ']).next().unwrap_or("");
        let int_width = |width: u8| {
            if unsigned {
                Self::unsigned(width)
            } else {
                Self::signed(width)
            }
        };
        match base {
            "tinyint" => int_width(8),
            "smallint" => int_width(16),
            "mediumint" => int_width(24),
            "int" | "integer" => int_width(32),
            "bigint" => int_width(64),
            "float" => Ok(Self::binary_float(FloatWidth::F32, SpecialPolicy::Reject)),
            "double" | "real" => Ok(Self::binary_float(
                FloatWidth::F64,
                SpecialPolicy::AllowIeee,
            )),
            "year" => Self::year(1901, 2155, true),
            "decimal" | "numeric" | "dec" => match data_type {
                DataType::Decimal { precision, scale } => {
                    Self::decimal(*precision, (*scale).map(i16::from))
                }
                _ => {
                    let (precision, scale) = parse_declared_decimal(&lower);
                    Self::decimal(precision, scale)
                }
            },
            "date" | "datetime" | "timestamp" | "time" | "json" | "uuid" | "enum" | "boolean"
            | "bool" => {
                if base == "bool" || base == "boolean" {
                    Ok(Self::Bool)
                } else {
                    Self::from_data_type(data_type)
                }
            }
            // The TEXT and BLOB families cap the stored byte length.
            "tinytext" | "text" | "mediumtext" | "longtext" if data_type.is_text() => {
                let collation = match data_type {
                    DataType::Collated { collation, .. } => *collation,
                    _ => CollationId::CODE_POINT,
                };
                Self::text(
                    lob_family_limit(base),
                    LengthUnit::Bytes,
                    Pad::None,
                    collation,
                )
            }
            "tinyblob" | "blob" | "mediumblob" | "longblob" if *data_type == DataType::Bytes => {
                Self::binary(lob_family_limit(base), Pad::None)
            }
            "char" | "varchar" | "nvarchar" | "nchar" => match data_type {
                DataType::Varchar { max_len } => Self::text(
                    *max_len,
                    LengthUnit::Characters,
                    Pad::None,
                    CollationId::CODE_POINT,
                ),
                DataType::Collated { .. } => Self::from_data_type(data_type),
                _ => {
                    let limit = parse_declared_u32(&lower).or(Some(1));
                    Self::text(
                        limit,
                        LengthUnit::Characters,
                        Pad::None,
                        CollationId::CODE_POINT,
                    )
                }
            },
            // `BINARY(n)` / `VARBINARY(n)` limits are byte counts and are
            // enforced on assignment. A shorter `BINARY(n)` value is stored
            // zero-filled to `n` bytes.
            "binary" if *data_type == DataType::Bytes => {
                Self::binary(parse_declared_u32(&lower).or(Some(1)), Pad::ZeroRight)
            }
            "varbinary" if *data_type == DataType::Bytes => {
                Self::binary(parse_declared_u32(&lower), Pad::None)
            }
            // Unknown vendor spelling: preserve the validated canonical type
            // rather than inventing a width from the current caller.
            _ => Self::from_data_type(data_type),
        }
    }

    /// Resolve a declaration for migration/provenance. Distinguished from the
    /// definition-time helper so legacy records without a declaration keep
    /// their old canonical effective domain and are marked unknown.
    pub fn migrate_declared(
        data_type: &DataType,
        declared: Option<&str>,
    ) -> Result<(Self, DomainProvenance), DbError> {
        match declared.map(str::trim).filter(|text| !text.is_empty()) {
            Some(declared) => {
                let resolved = Self::from_data_type_and_declared(data_type, declared)?;
                Ok((resolved, DomainProvenance::Declaration))
            }
            None => Ok((
                Self::from_data_type(data_type)?,
                DomainProvenance::LegacyUnknown,
            )),
        }
    }

    /// Whether a typed NULL of `supplied` may be bound to a value of `self`.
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
            Self::Enum(_) | Self::Set(_) => NullFamily::Enum,
            Self::Bit { .. } => NullFamily::Numeric,
            Self::Geometry => NullFamily::Binary,
            Self::Json => NullFamily::Json,
            Self::Uuid => NullFamily::Uuid,
        }
    }

    /// Normalize an input value at an assignment boundary (bool into integer,
    /// two-digit YEAR conversion, UUID/ENUM spelling), then enforce the stored
    /// domain. Stored-domain validation ([`Self::enforce`]) never performs
    /// input conversion.
    pub fn normalize_input(&self, column: &str, value: Value) -> Result<Value, DbError> {
        if value.is_null() {
            return Ok(Value::Null);
        }
        let normalized = match (self, value) {
            (Self::Signed { .. } | Self::Unsigned { .. }, Value::Bool(flag)) => {
                Value::Int64(i64::from(flag))
            }
            (Self::Year { .. }, Value::Decimal(v)) => {
                if !v.is_integer() {
                    return Err(self.out_of_range(column));
                }
                let integer = v.to_i64().ok_or_else(|| self.out_of_range(column))?;
                Value::Int64(integer)
            }
            (Self::Year { .. }, Value::Int64(v)) => {
                let normalized = match v {
                    // Numeric zero is the zero year, not two-digit 2000. A
                    // domain without it rejects the value in `enforce`.
                    0 => 0,
                    1..=69 => 2000 + v,
                    70..=99 => 1900 + v,
                    other => other,
                };
                Value::Int64(normalized)
            }
            (Self::Uuid, Value::Varchar(text)) => Value::Uuid(
                crate::Uuid::try_parse(&text)
                    .map_err(|_| DbError::TypeMismatch(format!("invalid UUID for {column}")))?
                    .into_bytes(),
            ),
            (Self::Uuid, Value::Bytes(bytes)) => Value::Uuid(
                bytes
                    .try_into()
                    .map_err(|_| DbError::TypeMismatch(format!("invalid UUID for {column}")))?,
            ),
            (Self::Enum(members), Value::Varchar(text)) => {
                match members
                    .iter()
                    .find(|member| member.eq_ignore_ascii_case(&text))
                {
                    Some(member) => Value::Varchar(member.clone()),
                    None => Value::Varchar(text),
                }
            }
            (
                Self::Binary {
                    limit: Some(limit),
                    padding: Pad::ZeroRight,
                },
                Value::Bytes(mut bytes),
            ) => {
                if bytes.len() < *limit as usize {
                    bytes.resize(*limit as usize, 0);
                }
                Value::Bytes(bytes)
            }
            (_, value) => value,
        };
        self.enforce(column, normalized)
    }

    /// Enforce this stored domain's bounds and invariants on an already coerced
    /// [`Value`] (G10.B). Input normalization is separate; session dialect
    /// changes cannot weaken stored domains.
    pub fn enforce(&self, column: &str, value: Value) -> Result<Value, DbError> {
        if value.is_null() {
            return Ok(value);
        }
        match (self, &value) {
            (Self::Signed { bits }, Value::Int64(v)) => {
                let Some((min, max)) = Self::signed_bounds(*bits) else {
                    return Err(self.out_of_range(column));
                };
                let v128 = i128::from(*v);
                if v128 < min || v128 > max {
                    return Err(self.out_of_range(column));
                }
                Ok(value)
            }
            (Self::Unsigned { bits }, Value::Int64(v)) => {
                if *v < 0 || Self::unsigned_max(*bits).is_none_or(|max| (*v as u128) > max) {
                    return Err(self.out_of_range(column));
                }
                Ok(value)
            }
            (Self::Unsigned { bits }, Value::Decimal(number)) => {
                let Some(max) = Self::unsigned_max(*bits) else {
                    return Err(self.out_of_range(column));
                };
                let max_decimal = Decimal::from(max as u64);
                if !number.is_integer() || number.is_sign_negative() || *number > max_decimal {
                    return Err(self.out_of_range(column));
                }
                Ok(value)
            }
            (Self::Decimal { precision, scale }, Value::Int64(v)) => {
                let number = Decimal::from(*v);
                self.validate_decimal(column, *precision, *scale, number)?;
                Ok(value)
            }
            (Self::Decimal { precision, scale }, Value::Decimal(number)) => {
                self.validate_decimal(column, *precision, *scale, *number)?;
                Ok(value)
            }
            (
                Self::BinaryFloat {
                    width: FloatWidth::F32,
                    specials,
                },
                Value::Float64(f),
            ) => {
                if matches!(specials, SpecialPolicy::Reject) && !f.is_finite() {
                    return Err(self.out_of_range(column));
                }
                let narrowed = *f as f32;
                if narrowed.is_infinite() && f.is_finite() {
                    return Err(self.out_of_range(column));
                }
                Ok(Value::Float64(f64::from(narrowed)))
            }
            (
                Self::BinaryFloat {
                    width: FloatWidth::F64,
                    specials,
                },
                Value::Float64(f),
            ) => {
                if matches!(specials, SpecialPolicy::Reject) && !f.is_finite() {
                    return Err(self.out_of_range(column));
                }
                Ok(value)
            }
            (Self::Year { min, max, zero }, Value::Int64(v)) => {
                if *v == 0 {
                    if *zero {
                        return Ok(value);
                    }
                    return Err(self.out_of_range(column));
                }
                if *v < i64::from(*min) || *v > i64::from(*max) {
                    return Err(self.out_of_range(column));
                }
                Ok(value)
            }
            (
                Self::Text {
                    limit: Some(limit),
                    unit,
                    collation,
                    ..
                },
                Value::Varchar(s),
            ) => {
                let actual = match unit {
                    LengthUnit::Bytes => collation.charset().byte_len(s),
                    LengthUnit::Characters => s.chars().count(),
                };
                if actual > *limit as usize {
                    return Err(DbError::ValueTooLong {
                        column: Some(column.to_string()),
                        actual: actual as u64,
                        limit: u64::from(*limit),
                        unit: *unit,
                    });
                }
                Ok(value)
            }
            (Self::Text { limit: None, .. }, Value::Varchar(_)) => Ok(value),
            (
                Self::Binary {
                    limit: Some(limit), ..
                },
                Value::Bytes(bytes),
            ) => {
                if bytes.len() > *limit as usize {
                    return Err(DbError::ValueTooLong {
                        column: Some(column.to_string()),
                        actual: bytes.len() as u64,
                        limit: u64::from(*limit),
                        unit: LengthUnit::Bytes,
                    });
                }
                Ok(value)
            }
            (Self::Binary { limit: None, .. }, Value::Bytes(_)) => Ok(value),
            (Self::CalendarDate, Value::Timestamp(_))
            | (
                Self::DateTime {
                    zone: ZonePolicy::Local | ZonePolicy::Instant,
                    ..
                },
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
            | (Self::Interval(IntervalSpec::DayToSecond { .. }), Value::IntervalDs(_))
            | (Self::Json, Value::Varchar(_))
            | (Self::Bool, Value::Bool(_)) => Ok(value),
            (Self::Uuid, Value::Uuid(_)) => Ok(value),
            // The empty string is the error value of both.
            (Self::Enum(members), Value::Varchar(text))
                if text.is_empty() || members.iter().any(|member| member == text) =>
            {
                Ok(value)
            }
            (Self::Set(members), Value::Varchar(text))
                if text.is_empty()
                    || text
                        .split(',')
                        .all(|name| members.iter().any(|member| member == name)) =>
            {
                Ok(value)
            }
            (Self::Bit { bits }, Value::Int64(v))
                if *v >= 0 && (*bits >= 63 || *v >> bits == 0) =>
            {
                Ok(value)
            }
            (Self::Bit { bits: 64 }, Value::Decimal(v))
                if v.is_integer() && !v.is_sign_negative() && *v <= Decimal::from(u64::MAX) =>
            {
                Ok(value)
            }
            (Self::Bit { .. }, Value::Int64(_) | Value::Decimal(_)) => {
                Err(self.out_of_range(column))
            }
            (Self::Geometry, Value::Bytes(_)) => Ok(value),
            _ => Err(DbError::TypeMismatch(format!(
                "value {value:?} does not belong to stored domain {self:?}"
            ))),
        }
    }

    fn validate_decimal(
        &self,
        column: &str,
        precision: Option<u8>,
        scale: Option<i16>,
        number: Decimal,
    ) -> Result<(), DbError> {
        let effective_scale = scale.or(precision.map(|_| 0));
        if let Some(scale) = effective_scale {
            let rounded = number
                .round_to_scale(i32::from(scale), RoundingStrategy::ToZero)
                .ok_or_else(|| self.out_of_range(column))?;
            if rounded != number {
                return Err(self.out_of_range(column));
            }
        }
        if let Some(precision) = precision {
            let scale = i32::from(effective_scale.unwrap_or(0));
            if !number.is_zero() && number.adjusted() > i32::from(precision) - scale {
                return Err(self.out_of_range(column));
            }
        }
        Ok(())
    }

    fn out_of_range(&self, column: &str) -> DbError {
        let domain = match self {
            Self::Unsigned { .. } => RangeDomain::Unsigned,
            Self::Signed { bits } => RangeDomain::DeclaredType {
                declared: format!("signed({bits})"),
            },
            Self::Decimal { precision, scale } => match precision {
                Some(precision) => RangeDomain::Decimal {
                    precision: *precision,
                    scale: (*scale).map(|s| s as i8),
                },
                None => RangeDomain::DeclaredType {
                    declared: "decimal".into(),
                },
            },
            Self::BinaryFloat {
                width: FloatWidth::F32,
                ..
            } => RangeDomain::DeclaredType {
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
    /// Applies the same stored-domain checks as [`Self::enforce`] (YEAR range,
    /// FLOAT32 narrowing, integer bounds, decimal scale/precision), then the
    /// representation indexes and uniqueness guards encode. Decimal and
    /// unsigned integers become `Decimal` without a second rounding. Text with
    /// a case-insensitive collation canonicalizes to its comparison key. Non-
    /// finite floats are rejected: they have no order-preserving key.
    pub fn canonical_key(&self, value: &Value) -> Result<Value, DbError> {
        if value.is_null() {
            return Ok(Value::Null);
        }
        let value = self.enforce("", value.clone())?;
        match (self, &value) {
            (_, Value::Null) => Ok(Value::Null),
            (Self::Decimal { .. } | Self::Unsigned { .. } | Self::Bit { .. }, Value::Int64(n)) => {
                Ok(Value::Decimal(Decimal::from(*n)))
            }
            (Self::Enum(_) | Self::Set(_), Value::Varchar(_)) => Ok(Value::Decimal(Decimal::from(
                self.member_number(&value).unwrap_or(0),
            ))),
            (
                Self::Decimal { .. } | Self::Unsigned { .. } | Self::Bit { .. },
                Value::Decimal(_),
            )
            | (Self::Uuid, Value::Uuid(_))
            | (Self::Signed { .. } | Self::Year { .. }, Value::Int64(_))
            | (Self::Bool, Value::Bool(_))
            | (Self::Binary { .. } | Self::Geometry, Value::Bytes(_))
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
            | (Self::Interval(IntervalSpec::DayToSecond { .. }), Value::IntervalDs(_)) => Ok(value),
            (Self::Json, Value::Varchar(_)) => Ok(value),
            // Weights take the place of the text, so an index key of such a
            // column cannot give the value back.
            (Self::Text { collation, .. }, Value::Varchar(text)) if !collation.key_is_text() => {
                Ok(Value::Bytes(collation.sort_key(text)))
            }
            (Self::Text { .. }, Value::Varchar(_)) => Ok(value),
            (Self::BinaryFloat { .. }, Value::Float64(x)) if x.is_finite() => Ok(value),
            _ => Err(DbError::TypeMismatch(format!(
                "key domain mismatch: value {value:?} is not in the domain of {self:?}"
            ))),
        }
    }

    /// SQL three-valued comparison inside the resolved declaration domain.
    /// `None` when either side is NULL. Numeric cases keep the existing exact
    /// decimal promotion; floating promotion occurs only when one operand is a
    /// float. Text respects the declared collation.
    pub fn compare_sql(&self, left: &Value, right: &Value) -> Result<Option<Ordering>, DbError> {
        if left.is_null() || right.is_null() {
            return Ok(None);
        }
        match (self, left, right) {
            (Self::Text { collation, .. }, Value::Varchar(a), Value::Varchar(b)) => {
                Ok(Some(collation.compare(a, b)))
            }
            (
                Self::Signed { .. }
                | Self::Unsigned { .. }
                | Self::Decimal { .. }
                | Self::BinaryFloat { .. }
                | Self::Year { .. },
                _,
                _,
            ) => {
                if let Some(ordering) = left.cmp_sql(right) {
                    return Ok(Some(ordering));
                }
                Err(DbError::TypeMismatch(format!(
                    "cannot compare {left:?} with {right:?} in domain {self:?}"
                )))
            }
            _ => left.cmp_sql(right).map(Some).ok_or_else(|| {
                DbError::TypeMismatch(format!(
                    "cannot compare {left:?} with {right:?} in domain {self:?}"
                ))
            }),
        }
    }

    /// Deterministic total order for ORDER BY / index order inside this domain.
    pub fn cmp_sort(&self, left: &Value, right: &Value, nulls_first: bool) -> Ordering {
        if left.is_null() || right.is_null() {
            return match (left.is_null(), right.is_null()) {
                (true, true) => Ordering::Equal,
                (true, false) if nulls_first => Ordering::Less,
                (true, false) => Ordering::Greater,
                (false, true) if nulls_first => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => unreachable!(),
            };
        }
        match self {
            Self::Signed { .. } | Self::Year { .. } => match (left, right) {
                (Value::Int64(a), Value::Int64(b)) => a.cmp(b),
                _ => left.cmp_sort(right, nulls_first),
            },
            Self::Decimal { .. } | Self::Unsigned { .. } => match (left, right) {
                (Value::Int64(a), Value::Int64(b)) => a.cmp(b),
                (Value::Int64(a), Value::Decimal(b)) => Decimal::from(*a).cmp(b),
                (Value::Decimal(a), Value::Int64(b)) => a.cmp(&Decimal::from(*b)),
                (Value::Decimal(a), Value::Decimal(b)) => a.cmp(b),
                _ => left.cmp_sort(right, nulls_first),
            },
            Self::BinaryFloat { .. } => match (left, right) {
                (Value::Float64(a), Value::Float64(b)) => total_float_cmp(*a, *b),
                _ => left.cmp_sort(right, nulls_first),
            },
            Self::Text { collation, .. } => match (left, right) {
                (Value::Varchar(a), Value::Varchar(b)) => collation.compare(a, b),
                _ => left.cmp_sort(right, nulls_first),
            },
            Self::Enum(_) | Self::Set(_) => {
                match (self.member_number(left), self.member_number(right)) {
                    (Some(a), Some(b)) => a.cmp(&b),
                    _ => left.cmp_sort(right, nulls_first),
                }
            }
            _ => left.cmp_sort(right, nulls_first),
        }
    }

    /// Whether `left` and `right` are both values this domain orders itself,
    /// so [`Self::compare_sql`] applies. Mixed families (a string against a
    /// NUMBER column, say) follow the SQL conversion rules instead.
    pub fn orders(&self, left: &Value, right: &Value) -> bool {
        let member = |value: &Value| match self {
            Self::Signed { .. }
            | Self::Unsigned { .. }
            | Self::Decimal { .. }
            | Self::BinaryFloat { .. }
            | Self::Bit { .. }
            | Self::Year { .. } => matches!(
                value,
                Value::Int64(_) | Value::Decimal(_) | Value::Float64(_)
            ),
            Self::Uuid => matches!(value, Value::Uuid(_)),
            Self::Text { .. } => matches!(value, Value::Varchar(_)),
            Self::Binary { .. } | Self::Geometry => matches!(value, Value::Bytes(_)),
            Self::CalendarDate | Self::DateTime { .. } => {
                matches!(value, Value::Timestamp(_) | Value::TimestampTz { .. })
            }
            Self::Time { .. } => matches!(value, Value::Time(_)),
            Self::Interval(IntervalSpec::YearToMonth { .. }) => {
                matches!(value, Value::IntervalYm(_))
            }
            Self::Interval(IntervalSpec::DayToSecond { .. }) => {
                matches!(value, Value::IntervalDs(_))
            }
            Self::Bool => matches!(value, Value::Bool(_)),
            // Declaration order and document text are not value order.
            Self::Enum(_) | Self::Set(_) | Self::Json => false,
        };
        member(left) && member(right)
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
            Self::Unsigned { .. } | Self::Decimal { .. } | Self::Bit { .. } => {
                Some(NumericDomain::Decimal)
            }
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
        use std::hash::{Hash, Hasher};
        if value.is_null() {
            return 0;
        }
        if let Some(numeric) = self.comparison_numeric() {
            if let Ok(canonical) = crate::numeric::coerce_numeric(value, numeric) {
                return crate::numeric::domain_value_hash(&canonical, numeric);
            }
            return crate::numeric::opaque_key_hash(value);
        }
        if let Self::Text { collation, .. } = self
            && let Value::Varchar(text) = value
        {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            12u8.hash(&mut hasher);
            collation.group_key(text).hash(&mut hasher);
            return hasher.finish();
        }
        crate::numeric::opaque_key_hash(value)
    }

    /// Equality of two already-coerced grouping or join keys in this domain.
    pub fn eq_grouped(&self, left: &Value, right: &Value) -> bool {
        match (left.is_null(), right.is_null()) {
            (true, true) => return true,
            (false, false) => {}
            _ => return false,
        }
        if let Some(numeric) = self.comparison_numeric() {
            let Ok(a) = crate::numeric::coerce_numeric(left, numeric) else {
                return false;
            };
            let Ok(b) = crate::numeric::coerce_numeric(right, numeric) else {
                return false;
            };
            return crate::numeric::domain_value_eq(&a, &b, numeric);
        }
        if let Self::Text { collation, .. } = self
            && let (Value::Varchar(a), Value::Varchar(b)) = (left, right)
        {
            return collation.compare(a, b) == Ordering::Equal;
        }
        crate::numeric::opaque_key_eq(left, right)
    }
}

/// Byte cap of a MySQL TEXT or BLOB family member.
fn lob_family_limit(base: &str) -> Option<u32> {
    match base {
        "tinytext" | "tinyblob" => Some(u8::MAX as u32),
        "text" | "blob" => Some(u16::MAX as u32),
        "mediumtext" | "mediumblob" => Some((1 << 24) - 1),
        "longtext" | "longblob" => Some(u32::MAX),
        _ => None,
    }
}

fn parse_declared_u32(lower: &str) -> Option<u32> {
    let open = lower.find('(')?;
    let rest = &lower[open + 1..];
    let end = rest.find([',', ')'])?;
    rest[..end].trim().parse::<u32>().ok()
}

fn parse_declared_decimal(lower: &str) -> (Option<u8>, Option<i16>) {
    let Some(open) = lower.find('(') else {
        return (None, None);
    };
    let Some(close) = lower[open + 1..].find(')') else {
        return (None, None);
    };
    let body = &lower[open + 1..open + 1 + close];
    let mut parts = body.split(',');
    let precision = parts.next().and_then(|text| text.trim().parse::<u8>().ok());
    let scale = parts
        .next()
        .and_then(|text| text.trim().parse::<i16>().ok());
    (precision, scale)
}

fn total_float_cmp(a: f64, b: f64) -> Ordering {
    match (a.is_nan(), b.is_nan()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => a.partial_cmp(&b).unwrap_or(Ordering::Equal),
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

/// Stored-domain half of one assignment, applied uniformly across literal,
/// bind, default, generated column, CTAS, backfill, trigger NEW, cascade,
/// upsert and ALTER (G10.B). It borrows the column's already validated
/// [`Domain`], so building one allocates nothing and parses nothing.
#[derive(Debug, Clone, Copy)]
pub struct CoercionPlan<'a> {
    domain: &'a Domain,
    column_name: &'a str,
    /// MySQL `COLUMN_TYPE` spelling, for diagnostics only. Empty for columns
    /// with no declaration.
    declared: &'a str,
    empty_string_is_null: bool,
}

impl<'a> CoercionPlan<'a> {
    pub const fn new(
        column_name: &'a str,
        domain: &'a Domain,
        declared: &'a str,
        empty_string_is_null: bool,
    ) -> Self {
        Self {
            domain,
            column_name,
            declared,
            empty_string_is_null,
        }
    }

    /// Normalize empty text according to input policy, then normalize and
    /// validate against the stored domain exactly once. Range failures keep
    /// [`RangeDomain::DeclaredType`] so client diagnostics stay on the
    /// declared type.
    pub fn validate(&self, value: Value) -> Result<Value, DbError> {
        let value = match value {
            Value::Varchar(s) if self.empty_string_is_null && s.is_empty() => Value::Null,
            other => other,
        };
        match self.domain.normalize_input(self.column_name, value) {
            Err(DbError::OutOfRange { column, .. }) if !self.declared.is_empty() => {
                Err(DbError::OutOfRange {
                    domain: RangeDomain::DeclaredType {
                        declared: self.declared.to_string(),
                    },
                    column,
                })
            }
            other => other,
        }
    }
}

/// Whether a literal probe can be used as an exact key constraint for the
/// column: the SQL comparison domain for the pair must coincide with key
/// equality of the type-directed conversion.
fn probe_exactly_comparable(column_type: &DataType, probe: &Value) -> bool {
    match column_type {
        DataType::Unsigned { .. } => matches!(probe, Value::Int64(_) | Value::Decimal(_)),
        DataType::Uuid => matches!(
            probe,
            Value::Uuid(_) | Value::Varchar(_) | Value::Bytes(_)
        ),
        // Compared through their text forms, never probed.
        DataType::Json
        | DataType::Enum { .. }
        | DataType::Set { .. }
        | DataType::Geometry { .. }
        | DataType::TimestampLtz { .. } => false,
        DataType::Collated { .. } => matches!(probe, Value::Varchar(_)),
        DataType::Year | DataType::Bit { .. } => {
            matches!(probe, Value::Int64(_) | Value::Decimal(_))
        }
        DataType::Int64 | DataType::Decimal { .. } | DataType::BinaryDecimal { .. } => {
            matches!(probe, Value::Int64(_) | Value::Decimal(_))
        }
        DataType::Float64 | DataType::Float32 => matches!(
            probe,
            Value::Int64(_) | Value::Decimal(_) | Value::Float64(_)
        ),
        DataType::Varchar { .. } | DataType::Text(_) | DataType::RowId { .. } => {
            matches!(probe, Value::Varchar(_))
        }
        DataType::Timestamp { .. } | DataType::Date | DataType::DateOnly => {
            matches!(probe, Value::Timestamp(_))
        }
        DataType::TimestampTz { .. } => matches!(probe, Value::TimestampTz { .. }),
        DataType::Time { .. } => matches!(probe, Value::Time(_)),
        DataType::IntervalYm { .. } => matches!(probe, Value::IntervalYm(_)),
        DataType::IntervalDs { .. } => matches!(probe, Value::IntervalDs(_)),
        DataType::Bool => matches!(probe, Value::Bool(_)),
        DataType::Bytes | DataType::Blob | DataType::Raw { .. } | DataType::LongRaw => {
            matches!(probe, Value::Bytes(_))
        }
    }
}

/// Exact key conversion of a comparison probe, without assignment rounding.
/// Every access path (point, range, unique and join probes) converts through
/// this, so its keys match the row write codec while preserving comparison
/// semantics. `None` when the probe is not exactly representable and the
/// caller must read without the key.
pub fn probe_domain_key(data_type: &DataType, domain: &Domain, probe: &Value) -> Option<Value> {
    // MySQL `BOOLEAN` is typed `Bool` but stores integers under `tinyint(1)`.
    let data_type = match (data_type, domain, probe) {
        (DataType::Bool, Domain::Signed { .. }, Value::Int64(_) | Value::Decimal(_)) => {
            &DataType::Int64
        }
        _ => data_type,
    };
    if probe.is_null() || !probe_exactly_comparable(data_type, probe) {
        return None;
    }
    // Exact lifts that are probe-only. Stored rows are already in the
    // physical representation; a non-integral decimal is not an integer key.
    let prepared = match (domain, probe) {
        (Domain::Signed { .. } | Domain::Year { .. }, Value::Decimal(v)) => {
            if !v.fract().is_zero() {
                return None;
            }
            Value::Int64(v.to_i64()?)
        }
        (Domain::Uuid, Value::Varchar(_) | Value::Bytes(_)) => {
            domain.normalize_input("", probe.clone()).ok()?
        }
        (Domain::BinaryFloat { .. }, Value::Int64(v)) => Value::Float64(*v as f64),
        (Domain::BinaryFloat { .. }, Value::Decimal(v)) => {
            let converted = v.to_f64();
            if !converted.is_finite() {
                return None;
            }
            Value::Float64(converted)
        }
        _ => probe.clone(),
    };
    // A probe compares as written: padding it, or narrowing it to FLOAT32,
    // would match rows the SQL comparison does not.
    match (domain, &prepared) {
        (
            Domain::Binary {
                limit: Some(limit),
                padding: Pad::ZeroRight,
            },
            Value::Bytes(bytes),
        ) if bytes.len() != *limit as usize => return None,
        (
            Domain::BinaryFloat {
                width: FloatWidth::F32,
                ..
            },
            Value::Float64(float),
        ) if float.is_finite() && f64::from(*float as f32) != *float => return None,
        _ => {}
    }
    let prepared = domain.normalize_input("", prepared).ok()?;
    domain
        .canonical_key(&prepared)
        .ok()
        .filter(|value| !value.is_null())
}

#[cfg(test)]
mod domain_tests {
    use super::*;

    #[test]
    fn checked_constructors_reject_invalid_widths_and_precisions() {
        assert!(Domain::signed(7).is_err());
        assert!(Domain::unsigned(65).is_err());
        assert!(Domain::decimal(Some(0), None).is_err());
        assert!(Domain::decimal(Some(39), None).is_err());
        assert!(Domain::decimal(Some(10), Some(128)).is_err());
        assert!(Domain::date_time(10, ZonePolicy::Local).is_err());
        assert!(Domain::time(7).is_err());
        assert!(Domain::year(2155, 1901, true).is_err());
        assert!(Domain::enum_domain(Vec::new()).is_err());
    }

    #[test]
    fn bounds_do_not_shift_by_width() {
        assert_eq!(
            Domain::signed_bounds(64),
            Some((i64::MIN as i128, i64::MAX as i128))
        );
        assert_eq!(Domain::unsigned_max(64), Some(u64::MAX as u128));
        assert_eq!(Domain::unsigned_max(24), Some((1 << 24) - 1));
        assert_eq!(
            Domain::signed_bounds(24),
            Some((-(1i128 << 23), (1i128 << 23) - 1))
        );
    }

    #[test]
    fn year_input_conversion_is_isolated_from_stored_range() {
        let domain = Domain::Year {
            min: 1901,
            max: 2155,
            zero: true,
        };
        assert_eq!(
            domain.normalize_input("yr", Value::Int64(99)).unwrap(),
            Value::Int64(1999)
        );
        assert_eq!(
            domain.normalize_input("yr", Value::Int64(1)).unwrap(),
            Value::Int64(2001)
        );
        assert!(domain.enforce("yr", Value::Int64(99)).is_err());
        assert_eq!(
            domain.enforce("yr", Value::Int64(1999)).unwrap(),
            Value::Int64(1999)
        );
        assert_eq!(
            domain.enforce("yr", Value::Int64(0)).unwrap(),
            Value::Int64(0)
        );
    }

    #[test]
    fn unsigned_full_u64_range_is_preserved_exactly() {
        let domain = Domain::unsigned(64).unwrap();
        let max = Value::Decimal(Decimal::from(u64::MAX));
        assert_eq!(domain.enforce("u", max.clone()).unwrap(), max);
        let over = Value::Decimal("18446744073709551616".parse().unwrap());
        assert!(domain.enforce("u", over).is_err());
        assert!(domain.enforce("u", Value::Int64(-1)).is_err());
    }

    #[test]
    fn decimal_integral_int64_retains_metadata_and_check_after_rounding() {
        let domain = Domain::decimal(Some(5), Some(2)).unwrap();
        assert_eq!(
            domain.enforce("n", Value::Int64(12)).unwrap(),
            Value::Int64(12)
        );
        assert!(
            domain
                .enforce("n", Value::Varchar("1.234".parse().unwrap()))
                .is_err()
        );
        let over = Value::Decimal("1000".parse().unwrap());
        assert!(domain.enforce("n", over).is_err());
    }

    #[test]
    fn numeric_zero_year_stays_zero() {
        let domain = Domain::year(1901, 2155, true).unwrap();
        assert_eq!(
            domain.normalize_input("yr", Value::Int64(0)).unwrap(),
            Value::Int64(0)
        );
        let no_zero = Domain::year(1901, 2155, false).unwrap();
        assert!(no_zero.normalize_input("yr", Value::Int64(0)).is_err());
    }

    #[test]
    fn declared_binary_width_is_a_byte_limit() {
        let domain = Domain::from_data_type_and_declared(&DataType::Bytes, "varbinary(2)").unwrap();
        assert!(domain.enforce("b", Value::Bytes(vec![0, 1])).is_ok());
        assert!(domain.enforce("b", Value::Bytes(vec![0, 1, 2])).is_err());
        assert!(Domain::binary(None, Pad::SpaceRight).is_err());
    }

    #[test]
    fn duplicate_enum_members_are_refused_at_definition() {
        assert!(Domain::enum_domain(vec!["a".into(), "b".into()]).is_ok());
        assert!(Domain::enum_domain(vec!["a".into(), "a".into()]).is_err());
        assert!(Domain::enum_domain(vec!["a".into(), "A ".into()]).is_err());
    }

    #[test]
    fn binary_n_zero_fills_input_but_never_probes() {
        let domain = Domain::from_data_type_and_declared(&DataType::Bytes, "binary(4)").unwrap();
        assert_eq!(
            domain.normalize_input("b", Value::Bytes(vec![7])).unwrap(),
            Value::Bytes(vec![7, 0, 0, 0])
        );
        assert!(
            domain
                .normalize_input("b", Value::Bytes(vec![0; 5]))
                .is_err()
        );
        assert_eq!(
            probe_domain_key(&DataType::Bytes, &domain, &Value::Bytes(vec![7])),
            None
        );
        assert_eq!(
            probe_domain_key(&DataType::Bytes, &domain, &Value::Bytes(vec![7, 0, 0, 0])),
            Some(Value::Bytes(vec![7, 0, 0, 0]))
        );
    }

    #[test]
    fn text_and_blob_families_cap_bytes() {
        let text = |declared: &str| {
            Domain::from_data_type_and_declared(&DataType::Varchar { max_len: None }, declared)
                .unwrap()
        };
        let tiny = text("tinytext");
        assert!(tiny.enforce("t", Value::Varchar("x".repeat(255))).is_ok());
        assert!(tiny.enforce("t", Value::Varchar("x".repeat(256))).is_err());
        // Bytes, not characters.
        assert!(tiny.enforce("t", Value::Varchar("é".repeat(128))).is_err());
        let plain = text("text");
        assert!(
            plain
                .enforce("t", Value::Varchar("x".repeat(65_535)))
                .is_ok()
        );
        assert!(
            plain
                .enforce("t", Value::Varchar("x".repeat(65_536)))
                .is_err()
        );
        let blob = Domain::from_data_type_and_declared(&DataType::Bytes, "tinyblob").unwrap();
        assert!(blob.enforce("b", Value::Bytes(vec![0; 255])).is_ok());
        assert!(blob.enforce("b", Value::Bytes(vec![0; 256])).is_err());
    }

    #[test]
    fn coercion_plan_reports_the_declared_type() {
        let domain = Domain::signed(8).unwrap();
        let plan = CoercionPlan::new("c", &domain, "tinyint", false);
        assert_eq!(plan.validate(Value::Bool(true)).unwrap(), Value::Int64(1));
        assert!(matches!(
            plan.validate(Value::Int64(128)),
            Err(DbError::OutOfRange {
                domain: RangeDomain::DeclaredType { .. },
                ..
            })
        ));
    }

    #[test]
    fn collation_defines_equality_hash_and_order_together() {
        let domain = Domain::Text {
            limit: None,
            unit: LengthUnit::Characters,
            padding: Pad::None,
            collation: CollationId::UTF8MB4_GENERAL_CI,
        };
        let a = Value::Varchar("Alpha".into());
        let b = Value::Varchar("alpha   ".into());
        assert_eq!(domain.compare_sql(&a, &b).unwrap(), Some(Ordering::Equal));
        assert!(domain.eq_grouped(&a, &b));
        assert_eq!(domain.hash_grouped(&a), domain.hash_grouped(&b));
        assert_eq!(domain.cmp_sort(&a, &b, true), Ordering::Equal);
        assert_eq!(
            domain.canonical_key(&a).unwrap(),
            domain.canonical_key(&b).unwrap()
        );
    }
}
