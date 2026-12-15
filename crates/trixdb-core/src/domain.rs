//! Typed logical domains, checked constructors, coercion plans, and comparison
//! semantics (G10).
//!
//! Keeps declaration domains separate from physical storage representations
//! and comparison domains. No hot-path semantics depend on re-parsing display
//! strings.

use serde::{Deserialize, Serialize};

use crate::diagnostic::{Condition, DomainId, Fault, LengthUnit, Phase};
use crate::Value;

/// Binary floating-point width.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FloatWidth {
    F32,
    F64,
}

/// Policy for NaN / ±Infinity in floating-point domains.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SpecialPolicy {
    Reject,
    AllowIeee,
}

/// Padding policy for fixed-width character or binary types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Pad {
    None,
    SpaceRight,
    ZeroRight,
}

/// Collation identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CollationId {
    Binary,
    Utf8mb4GeneralCi,
    Utf8mb4Bin,
}

/// Timezone handling policy for temporal domains.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ZonePolicy {
    /// Local wall-clock timestamp without timezone (e.g. Oracle TIMESTAMP, MySQL DATETIME).
    Local,
    /// Instant stored in UTC (e.g. MySQL TIMESTAMP, Oracle TIMESTAMP WITH LOCAL TIME ZONE).
    Instant,
    /// Timestamp paired with an explicit stored offset (Oracle TIMESTAMP WITH TIME ZONE).
    StoredOffset,
}

/// Interval specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum IntervalSpec {
    YearToMonth { year_precision: u8 },
    DayToSecond { day_precision: u8, frac_precision: u8 },
}

/// Canonical logical domain of a column or expression.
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
    Enum(u32),
    Json,
    Uuid,
    Bool,
    Interval(IntervalSpec),
}

impl Domain {
    /// Checked constructor for signed integer domains (8, 16, 24, 32, 64 bits).
    pub fn signed(bits: u8) -> Result<Self, Fault> {
        match bits {
            8 | 16 | 24 | 32 | 64 => Ok(Self::Signed { bits }),
            _ => Err(Fault::new(
                Condition::Syntax {
                    detail: format!("invalid signed integer width: {bits}"),
                },
                Phase::Bind,
            )),
        }
    }

    /// Checked constructor for unsigned integer domains (8, 16, 24, 32, 64 bits).
    pub fn unsigned(bits: u8) -> Result<Self, Fault> {
        match bits {
            8 | 16 | 24 | 32 | 64 => Ok(Self::Unsigned { bits }),
            _ => Err(Fault::new(
                Condition::Syntax {
                    detail: format!("invalid unsigned integer width: {bits}"),
                },
                Phase::Bind,
            )),
        }
    }

    /// Checked constructor for exact decimal domains.
    pub fn decimal(precision: Option<u8>, scale: Option<i16>) -> Result<Self, Fault> {
        if let Some(p) = precision
            && (p == 0 || p > 65)
        {
            return Err(Fault::new(
                Condition::Syntax {
                    detail: format!("decimal precision out of range: {p}"),
                },
                Phase::Bind,
            ));
        }
        if let Some(s) = scale
            && !(-84..=127).contains(&s)
        {
            return Err(Fault::new(
                Condition::Syntax {
                    detail: format!("decimal scale out of range: {s}"),
                },
                Phase::Bind,
            ));
        }
        Ok(Self::Decimal { precision, scale })
    }

    /// Checked bounds `(min, max)` for signed integer domains without shifting by type width.
    pub fn signed_bounds(bits: u8) -> Option<(i128, i128)> {
        match bits {
            8 => Some((i8::MIN as i128, i8::MAX as i128)),
            16 => Some((i16::MIN as i128, i16::MAX as i128)),
            24 => Some((-(1i128 << 23), (1i128 << 23) - 1)),
            32 => Some((i32::MIN as i128, i32::MAX as i128)),
            64 => Some((i64::MIN as i128, i64::MAX as i128)),
            _ => None,
        }
    }

    /// Checked upper bound for unsigned integer domains without shifting by type width.
    pub fn unsigned_max(bits: u8) -> Option<u128> {
        match bits {
            8 => Some(u8::MAX as u128),
            16 => Some(u16::MAX as u128),
            24 => Some((1u128 << 24) - 1),
            32 => Some(u32::MAX as u128),
            64 => Some(u64::MAX as u128),
            _ => None,
        }
    }

    /// Validate a canonical [`Value`] against this stored domain.
    pub fn validate_value(&self, domain_id: DomainId, value: &Value) -> Result<(), Fault> {
        if matches!(value, Value::Null) {
            return Ok(());
        }
        match (self, value) {
            (Domain::Signed { bits }, Value::Int(v)) => {
                if let Some((min, max)) = Self::signed_bounds(*bits) {
                    let v128 = *v as i128;
                    if v128 < min || v128 > max {
                        return Err(Fault::new(
                            Condition::Range {
                                domain: domain_id,
                                column: None,
                                detail: format!("value {v} out of range for signed({bits})"),
                            },
                            Phase::Execute,
                        ));
                    }
                }
                Ok(())
            }
            (Domain::Unsigned { bits }, Value::Int(v)) => {
                if *v < 0 {
                    return Err(Fault::new(
                        Condition::Range {
                            domain: domain_id,
                            column: None,
                            detail: format!("negative value {v} out of range for unsigned({bits})"),
                        },
                        Phase::Execute,
                    ));
                }
                if let Some(max) = Self::unsigned_max(*bits)
                    && (*v as u128) > max
                {
                    return Err(Fault::new(
                        Condition::Range {
                            domain: domain_id,
                            column: None,
                            detail: format!("value {v} out of range for unsigned({bits})"),
                        },
                        Phase::Execute,
                    ));
                }
                Ok(())
            }
            (
                Domain::Text {
                    limit: Some(limit),
                    unit,
                    ..
                },
                Value::String(s),
            ) => {
                let actual = match unit {
                    LengthUnit::Bytes => s.len() as u64,
                    LengthUnit::Chars => s.chars().count() as u64,
                };
                if actual > *limit as u64 {
                    return Err(Fault::new(
                        Condition::Length {
                            actual,
                            limit: *limit as u64,
                            unit: *unit,
                            column: None,
                        },
                        Phase::Execute,
                    ));
                }
                Ok(())
            }
            (Domain::Binary { limit: Some(limit), .. }, Value::Bytes(b)) => {
                let actual = b.len() as u64;
                if actual > *limit as u64 {
                    return Err(Fault::new(
                        Condition::Length {
                            actual,
                            limit: *limit as u64,
                            unit: LengthUnit::Bytes,
                            column: None,
                        },
                        Phase::Execute,
                    ));
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

/// Column type pairing a validated domain with optional declaration provenance.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ColumnType {
    pub domain: DomainId,
    pub source_declaration: Option<String>,
}

/// Comparison domain chosen for equality, sorting, grouping, and join keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ComparisonDomain {
    ExactNumeric,
    BinaryFloat,
    Text,
    Binary,
    Temporal,
    Bool,
}

/// NULL ordering policy in sorts and indexes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NullPolicy {
    NullsFirst,
    NullsLast,
}

/// Resolved comparison specification shared by predicates, sorts, joins, and indexes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Comparison {
    pub domain: ComparisonDomain,
    pub collation: CollationId,
    pub nulls: NullPolicy,
}
