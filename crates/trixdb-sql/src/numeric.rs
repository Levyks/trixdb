//! One comparison domain per bound operation.
//!
//! SQL numeric equality promotes mixed `Int64`/`Decimal`/`Float64` operands
//! pairwise (see `Value::cmp_sql`). A pairwise promotion is not a transitive
//! relation across an operation — near 2^53 an integer can equal a float
//! while a neighboring integer does not — so grouping, hashing, distinct and
//! join operations must instead pick a single domain for the operation and
//! coerce every input key into it exactly once. Within one domain, equality
//! is ordinary representation equality and therefore transitive, and the
//! domain hash below agrees with it.
//!
//! Domains are chosen from the *static* types of the key expressions. When a
//! runtime value disagrees with its static type family, coercion fails with a
//! structured error rather than silently producing wrong answers.

use std::cmp::Ordering;
use std::hash::{Hash, Hasher};

use rust_decimal::Decimal;
use trixdb_core::{DataType, DbError, Value};

/// Parse a decimal input exactly, including scientific notation.
///
/// `Decimal::from_str_exact` rejects any input whose nonzero digits do not
/// fit the exact 96-bit domain — but it does not understand exponents, and
/// the plain parser silently rounds both high-precision input and exponent
/// shifts. Exactness is structural here: the exponent is applied by moving
/// the decimal point within the digit string itself, so no arithmetic can
/// ever round, and any nonzero digit that would fall outside the exact
/// domain fails in `from_str_exact` afterwards (finding D).
pub fn parse_exact_decimal(text: &str) -> Result<Decimal, DbError> {
    let text = text.trim();
    let (mantissa, exponent) = match text.find(['e', 'E']) {
        Some(at) => {
            let (mantissa, exp_text) = text.split_at(at);
            let exp_text = &exp_text[1..];
            let exponent: i64 = exp_text
                .parse()
                .map_err(|_| DbError::Syntax(format!("invalid decimal exponent in `{text}`")))?;
            if exponent.abs() > 10_000 {
                return Err(DbError::Syntax(format!(
                    "decimal exponent in `{text}` is outside the supported range"
                )));
            }
            (mantissa, exponent)
        }
        None => (text, 0),
    };
    if exponent == 0 {
        return Decimal::from_str_exact(mantissa).map_err(|_| {
            DbError::Syntax(format!(
                "decimal input `{text}` has nonzero digits outside the exact domain"
            ))
        });
    }
    // Split the mantissa into sign, integer digits and fraction digits with
    // strict validation — no arithmetic happens on the value itself.
    let (sign, unsigned) = match mantissa.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", mantissa.strip_prefix('+').unwrap_or(mantissa)),
    };
    let (int_part, frac_part) = match unsigned.split_once('.') {
        Some((int_part, frac_part)) => (int_part, frac_part),
        None => (unsigned, ""),
    };
    if int_part.len() + frac_part.len() == 0
        || !int_part.bytes().all(|b| b.is_ascii_digit())
        || !frac_part.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(DbError::Syntax(format!("invalid decimal input `{text}`")));
    }
    let digits: String = format!("{int_part}{frac_part}");
    // Decimal point sits after `int_part.len()` digits; shifting it by the
    // exponent is exact digit movement.
    let point = int_part.len() as i64 + exponent;
    let plain = if point <= 0 {
        format!("0.{}{}", "0".repeat((-point) as usize), digits)
    } else if point as usize >= digits.len() {
        format!("{}{}", digits, "0".repeat(point as usize - digits.len()))
    } else {
        format!(
            "{}.{}",
            &digits[..point as usize],
            &digits[point as usize..]
        )
    };
    Decimal::from_str_exact(&format!("{sign}{plain}")).map_err(|_| {
        DbError::Syntax(format!(
            "decimal input `{text}` has nonzero digits outside the exact domain"
        ))
    })
}

/// Numeric comparison domain for one operation key position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum NumericDomain {
    /// Pure integers: exact `i64` arithmetic.
    Int,
    /// Exact decimal: integers widen exactly, scale is normalized away.
    Decimal,
    /// Float promotion: every numeric input converts to finite `f64`.
    Float,
}

impl NumericDomain {
    /// Domain for one statically numeric data type, if any.
    pub fn for_type(data_type: &DataType) -> Option<Self> {
        match data_type {
            DataType::Int64 => Some(Self::Int),
            DataType::Decimal { .. } => Some(Self::Decimal),
            DataType::Float64 => Some(Self::Float),
            _ => None,
        }
    }

    /// Combined domain of two positions: the wider of the two numeric
    /// domains, or `None` when either side is not numeric.
    pub fn join(a: Option<Self>, b: Option<Self>) -> Option<Self> {
        match (a, b) {
            (Some(a), Some(b)) => Some(a.max(b)),
            _ => None,
        }
    }

    /// Domain needed to cover every type in a list (single-sided operation
    /// such as GROUP BY). `None` when any input is non-numeric.
    pub fn covering(types: impl IntoIterator<Item = DataType>) -> Option<Self> {
        let mut domain = Some(Self::Int);
        for data_type in types {
            domain = Self::join(domain, Self::for_type(&data_type));
            domain?;
        }
        domain
    }
}

/// Normalize a decimal to a canonical representation: numerically equal
/// decimals normalize identically, so representation equality and hashing
/// can be used inside the exact decimal domain.
pub fn normalize_decimal(value: Decimal) -> Decimal {
    value.normalize()
}

/// Coerce one runtime numeric value into the operation domain.
///
/// - `Int` accepts only `Int64` (the static type promised integers).
/// - `Decimal` accepts `Int64` (exact widening) and `Decimal` (normalized).
/// - `Float` accepts every numeric value, converting through `f64`; NaN and
///   infinities are rejected because they cannot participate in a finite
///   comparison domain.
///
/// Any other combination means the static type inference lied about the
/// value family; failing loudly is strictly better than a wrong answer.
pub fn coerce_numeric(value: &Value, domain: NumericDomain) -> Result<Value, DbError> {
    if value.is_null() {
        return Ok(Value::Null);
    }
    match domain {
        NumericDomain::Int => match value {
            Value::Int64(v) => Ok(Value::Int64(*v)),
            other => Err(DbError::TypeMismatch(format!(
                "comparison domain integer input got {other:?}"
            ))),
        },
        NumericDomain::Decimal => match value {
            Value::Int64(v) => Ok(Value::Decimal(normalize_decimal(Decimal::from(*v)))),
            Value::Decimal(v) => Ok(Value::Decimal(normalize_decimal(*v))),
            other => Err(DbError::TypeMismatch(format!(
                "comparison domain decimal input got {other:?}"
            ))),
        },
        NumericDomain::Float => match value {
            Value::Int64(v) => finite_float(*v as f64).map(Value::Float64),
            Value::Decimal(v) => finite_float(decimal_to_f64(*v)?).map(Value::Float64),
            Value::Float64(v) => finite_float(*v).map(Value::Float64),
            other => Err(DbError::TypeMismatch(format!(
                "comparison domain float input got {other:?}"
            ))),
        },
    }
}

/// Reject NaN and infinities from the finite comparison domain.
pub fn finite_float(value: f64) -> Result<f64, DbError> {
    if value.is_finite() {
        Ok(value)
    } else {
        Err(DbError::TypeMismatch(
            "non-finite float cannot participate in SQL comparison domains".to_string(),
        ))
    }
}

fn decimal_to_f64(value: Decimal) -> Result<f64, DbError> {
    use std::str::FromStr;
    // `Decimal: ToString` always renders a finite decimal, and finite decimals
    // parse into finite-or-overflowing f64. Overflow produces an infinity,
    // which the finite-domain check rejects explicitly.
    f64::from_str(&value.to_string())
        .map_err(|_| DbError::TypeMismatch(format!("decimal {value} is not representable as f64")))
}

/// Canonical zero-collapsed bit pattern of a finite f64. SQL equality treats
/// `+0.0` and `-0.0` as equal, so they must share one hash bucket.
pub fn finite_hash_bits(value: f64) -> u64 {
    debug_assert!(value.is_finite());
    if value == 0.0 {
        0.0f64.to_bits()
    } else {
        value.to_bits()
    }
}

/// SQL equality inside the float domain: IEEE equality (NaN never enters the
/// domain), which already equates the signed zeros.
pub fn float_domain_eq(a: f64, b: f64) -> bool {
    a == b
}

/// Total ordering inside the float domain for sorting, with signed zeros
/// equal. Inputs must be finite.
pub fn float_domain_cmp(a: f64, b: f64) -> Ordering {
    a.partial_cmp(&b).unwrap_or(Ordering::Equal)
}

/// Hash one already-coerced value for a grouping/join key position. Values
/// equal inside the domain hash identically; distinct values may collide
/// freely because bucket occupants are always re-checked with
/// `domain_value_eq`.
pub fn domain_value_hash(value: &Value, domain: NumericDomain) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    match (value, domain) {
        (Value::Int64(v), NumericDomain::Int) => {
            1u8.hash(&mut hasher);
            v.hash(&mut hasher);
        }
        (Value::Decimal(v), NumericDomain::Decimal) => {
            // Input is normalized at coercion time; hash mantissa+scale of
            // the canonical form.
            2u8.hash(&mut hasher);
            v.mantissa().hash(&mut hasher);
            v.scale().hash(&mut hasher);
        }
        (Value::Float64(v), NumericDomain::Float) => {
            3u8.hash(&mut hasher);
            finite_hash_bits(*v).hash(&mut hasher);
        }
        _ => unreachable!("domain_value_hash requires a coerced numeric value"),
    }
    hasher.finish()
}

/// Equality inside one domain for already-coerced values.
pub fn domain_value_eq(a: &Value, b: &Value, domain: NumericDomain) -> bool {
    match domain {
        NumericDomain::Int => matches!((a, b), (Value::Int64(x), Value::Int64(y)) if x == y),
        NumericDomain::Decimal => {
            matches!((a, b), (Value::Decimal(x), Value::Decimal(y)) if x == y)
        }
        NumericDomain::Float => {
            matches!((a, b), (Value::Float64(x), Value::Float64(y)) if float_domain_eq(*x, *y))
        }
    }
}

/// Ordering inside one domain: both values coerce into canonical domain
/// form first, so mixed representations (an Int64 against a Decimal in one
/// NUMBER-column comparison) order exactly as their values do. The order
/// must agree with the order-preserving key encoding — canonical integers
/// and decimals encode in value order — because merge joins compare scan
/// outputs whose physical arrival order the encoding defined.
pub fn domain_value_cmp(
    a: &Value,
    b: &Value,
    domain: NumericDomain,
) -> Result<std::cmp::Ordering, DbError> {
    let a = coerce_numeric(a, domain)?;
    let b = coerce_numeric(b, domain)?;
    match (&a, &b) {
        (Value::Int64(x), Value::Int64(y)) => Ok(x.cmp(y)),
        (Value::Decimal(x), Value::Decimal(y)) => Ok(x.cmp(y)),
        (Value::Float64(x), Value::Float64(y)) => Ok(float_domain_cmp(*x, *y)),
        (a, b) => Err(DbError::TypeMismatch(format!(
            "comparison domain {domain:?} inputs coerced to incomparable {a:?} vs {b:?}"
        ))),
    }
}

/// Coerce one key position if it is numeric-domain-bound; non-numeric and
/// NULL values pass through untouched.
pub fn coerce_key_value(value: Value, domain: Option<NumericDomain>) -> Result<Value, DbError> {
    match domain {
        Some(domain) => coerce_numeric(&value, domain),
        None => Ok(value),
    }
}

/// Representation-tagged hash for non-numeric key values (and NULL markers).
/// Numeric values outside a domain are hashed by their own representation,
/// which is exact and transitive — used only for keys whose static type is
/// not statically numeric.
pub fn opaque_key_hash(value: &Value) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    match value {
        Value::Null => {
            0u8.hash(&mut hasher);
        }
        Value::Bool(v) => {
            1u8.hash(&mut hasher);
            v.hash(&mut hasher);
        }
        Value::Int64(v) => {
            2u8.hash(&mut hasher);
            v.hash(&mut hasher);
        }
        // Outside a numeric domain there is no cross-type promotion, so hash
        // the exact representation: decimals normalized, floats with the
        // signed zeros collapsed to keep hash consistent with equality.
        Value::Decimal(v) => {
            3u8.hash(&mut hasher);
            let normalized = normalize_decimal(*v);
            normalized.mantissa().hash(&mut hasher);
            normalized.scale().hash(&mut hasher);
        }
        Value::Float64(v) => {
            4u8.hash(&mut hasher);
            if v.is_finite() {
                finite_hash_bits(*v).hash(&mut hasher);
            } else {
                v.to_bits().hash(&mut hasher);
            }
        }
        Value::Varchar(v) => {
            5u8.hash(&mut hasher);
            v.hash(&mut hasher);
        }
        Value::Timestamp(v) => {
            6u8.hash(&mut hasher);
            v.hash(&mut hasher);
        }
        Value::Bytes(v) => {
            7u8.hash(&mut hasher);
            v.hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// Representation equality for non-domain (opaque) key values: same-family
/// exact equality, numerically exact within one representation, signed zeros
/// equal, NULL equal to NULL (grouping semantics), distinct families unequal.
/// This relation is transitive by construction.
pub fn opaque_key_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Int64(x), Value::Int64(y)) => x == y,
        (Value::Decimal(x), Value::Decimal(y)) => normalize_decimal(*x) == normalize_decimal(*y),
        (Value::Float64(x), Value::Float64(y)) => x == y,
        (Value::Varchar(x), Value::Varchar(y)) => x == y,
        (Value::Timestamp(x), Value::Timestamp(y)) => x == y,
        (Value::Bytes(x), Value::Bytes(y)) => x == y,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dec(text: &str) -> Value {
        Value::Decimal(Decimal::from_str_exact(text).unwrap())
    }

    use std::str::FromStr;

    #[test]
    fn decimal_normalization_unifies_scale() {
        let a = normalize_decimal(Decimal::from_str_exact("1.0").unwrap());
        let b = normalize_decimal(Decimal::from_str_exact("1.00").unwrap());
        assert_eq!(a, b);
        assert_eq!(a.scale(), b.scale());
    }

    #[test]
    fn coercion_widens_within_domain() {
        assert_eq!(
            coerce_numeric(&Value::Int64(7), NumericDomain::Decimal).unwrap(),
            dec("7")
        );
        assert_eq!(
            coerce_numeric(&dec("2.50"), NumericDomain::Decimal).unwrap(),
            dec("2.5")
        );
        assert_eq!(
            coerce_numeric(&Value::Int64(7), NumericDomain::Float).unwrap(),
            Value::Float64(7.0)
        );
    }

    #[test]
    fn coercion_rejects_non_finite_and_wrong_family() {
        assert!(coerce_numeric(&Value::Float64(f64::NAN), NumericDomain::Float).is_err());
        assert!(coerce_numeric(&Value::Float64(f64::INFINITY), NumericDomain::Float).is_err());
        assert!(coerce_numeric(&dec("1"), NumericDomain::Int).is_err());
        assert!(coerce_numeric(&Value::Varchar("x".into()), NumericDomain::Float).is_err());
    }

    #[test]
    fn signed_zero_shares_hash_and_equality() {
        let pos = coerce_numeric(&Value::Float64(0.0), NumericDomain::Float).unwrap();
        let neg = coerce_numeric(&Value::Float64(-0.0), NumericDomain::Float).unwrap();
        assert!(domain_value_eq(&pos, &neg, NumericDomain::Float));
        assert_eq!(
            domain_value_hash(&pos, NumericDomain::Float),
            domain_value_hash(&neg, NumericDomain::Float)
        );
    }

    #[test]
    fn float_domain_transitivity_near_two_pow_53() {
        // Inside one operation the domain is Float for every input, so
        // integers convert the same way on both sides and equality stays
        // transitive: 2^53 and 2^53+1 both coerce to the same f64 and are
        // one group, consistently for build and probe.
        let a = coerce_numeric(&Value::Int64(1 << 53), NumericDomain::Float).unwrap();
        let b = coerce_numeric(&Value::Int64((1 << 53) + 1), NumericDomain::Float).unwrap();
        let c = coerce_numeric(&Value::Float64((1u64 << 53) as f64), NumericDomain::Float).unwrap();
        assert!(domain_value_eq(&a, &b, NumericDomain::Float));
        assert!(domain_value_eq(&b, &c, NumericDomain::Float));
        assert!(domain_value_eq(&a, &c, NumericDomain::Float));
    }

    #[test]
    fn int_domain_stays_exact_near_two_pow_53() {
        let a = coerce_numeric(&Value::Int64(1 << 53), NumericDomain::Int).unwrap();
        let b = coerce_numeric(&Value::Int64((1 << 53) + 1), NumericDomain::Int).unwrap();
        assert!(!domain_value_eq(&a, &b, NumericDomain::Int));
        assert_ne!(
            domain_value_hash(&a, NumericDomain::Int),
            domain_value_hash(&b, NumericDomain::Int)
        );
    }

    #[test]
    fn opaque_equality_is_exact_and_signed_zero_aware() {
        assert!(opaque_key_eq(&Value::Float64(0.0), &Value::Float64(-0.0)));
        assert!(!opaque_key_eq(&Value::Int64(1), &Value::Float64(1.0)));
        assert!(opaque_key_eq(&dec("1.0"), &dec("1.00")));
        assert!(!opaque_key_eq(&Value::Null, &Value::Int64(0)));
        assert!(opaque_key_eq(&Value::Null, &Value::Null));
        let _ = Decimal::from_str("1").unwrap();
    }
}
