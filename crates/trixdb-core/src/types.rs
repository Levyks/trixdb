use std::cmp::Ordering;

use rust_decimal::Decimal;

/// Canonical internal type system. Protocol adapters convert only at the edge.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DataType {
    /// Exact decimal (Oracle NUMBER). Optional `(precision, scale)`.
    Decimal {
        precision: Option<u8>,
        scale: Option<i8>,
    },
    /// 64-bit signed integer fast path.
    Int64,
    /// 64-bit IEEE-754 float.
    Float64,
    /// UTF-8 string.
    Varchar { max_len: Option<u32> },
    /// Microseconds since the Unix epoch, UTC.
    Timestamp,
    /// Raw binary bytes.
    Bytes,
    /// Boolean, mainly for predicates and modern SQL clients.
    Bool,
}

impl DataType {
    pub fn number() -> Self {
        Self::Decimal {
            precision: None,
            scale: None,
        }
    }
}

/// Canonical SQL value representation.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Value {
    Null,
    Bool(bool),
    Int64(i64),
    Float64(f64),
    Decimal(Decimal),
    Varchar(String),
    /// Microseconds since Unix epoch (UTC).
    Timestamp(i64),
    Bytes(Vec<u8>),
}

impl Value {
    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    /// SQL equality/comparison ordering. Returns `None` when either input is
    /// NULL, mirroring three-valued logic. Numeric values are compared across
    /// Int64/Decimal/Float64 with the promotion rules fixed by the spec.
    pub fn cmp_sql(&self, other: &Self) -> Option<Ordering> {
        if self.is_null() || other.is_null() {
            return None;
        }
        if let Some((a, b)) = numeric_pair(self, other) {
            return match (a, b) {
                (Numeric::Int(a), Numeric::Int(b)) => Some(a.cmp(&b)),
                (Numeric::Float(a), Numeric::Float(b)) => match (a.is_nan(), b.is_nan()) {
                    // IEEE/Oracle NaN never compares equal, including to
                    // itself. Ordering it above ordinary numbers (and below no
                    // number) keeps range comparisons deterministic without
                    // turning NaN into an equality hit.
                    (true, true) => Some(Ordering::Greater),
                    (true, false) => Some(Ordering::Greater),
                    (false, true) => Some(Ordering::Less),
                    (false, false) => a.partial_cmp(&b),
                },
                (Numeric::Decimal(a), Numeric::Decimal(b)) => Some(a.cmp(&b)),
                _ => unreachable!(),
            };
        }
        match (self, other) {
            (Self::Bool(a), Self::Bool(b)) => Some(a.cmp(b)),
            (Self::Varchar(a), Self::Varchar(b)) => Some(a.cmp(b)),
            (Self::Timestamp(a), Self::Timestamp(b)) => Some(a.cmp(b)),
            (Self::Bytes(a), Self::Bytes(b)) => Some(a.cmp(b)),
            _ => None,
        }
    }

    /// Deterministic total order for indexes and ORDER BY. Unlike SQL boolean
    /// comparisons this must always order values; non-comparable types are
    /// ordered by a stable type tag after all compatible comparisons.
    pub fn cmp_sort(&self, other: &Self, nulls_first: bool) -> Ordering {
        if self.is_null() || other.is_null() {
            return match (self.is_null(), other.is_null()) {
                (true, true) => Ordering::Equal,
                (true, false) if nulls_first => Ordering::Less,
                (true, false) => Ordering::Greater,
                (false, true) if nulls_first => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => unreachable!("null check already excluded non-null pair"),
            };
        }
        if let Some(ord) = self.cmp_sql(other) {
            return ord;
        }
        type_rank(self).cmp(&type_rank(other))
    }

    pub fn truthy(&self) -> Option<bool> {
        match self {
            Self::Null => None,
            Self::Bool(v) => Some(*v),
            Self::Int64(v) => Some(*v != 0),
            Self::Float64(v) => Some(*v != 0.0),
            Self::Decimal(v) => Some(!v.is_zero()),
            _ => None,
        }
    }

    pub fn as_i64_lossless(&self) -> Option<i64> {
        match self {
            Self::Int64(v) => Some(*v),
            Self::Decimal(v) if v.scale() == 0 => v.to_string().parse().ok(),
            Self::Timestamp(v) => Some(*v),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ColumnMeta {
    pub name: String,
    pub data_type: DataType,
    pub nullable: bool,
}

impl ColumnMeta {
    pub fn new(name: impl Into<String>, data_type: DataType, nullable: bool) -> Self {
        Self {
            name: name.into(),
            data_type,
            nullable,
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Row {
    pub values: Vec<Value>,
}

impl Row {
    pub fn new(values: Vec<Value>) -> Self {
        Self { values }
    }
}

enum Numeric {
    Int(i64),
    Decimal(Decimal),
    Float(f64),
}

fn numeric_pair(a: &Value, b: &Value) -> Option<(Numeric, Numeric)> {
    let is_num = |v: &Value| matches!(v, Value::Int64(_) | Value::Decimal(_) | Value::Float64(_));
    if !is_num(a) || !is_num(b) {
        return None;
    }
    if matches!(a, Value::Float64(_)) || matches!(b, Value::Float64(_)) {
        return Some((Numeric::Float(to_f64(a)?), Numeric::Float(to_f64(b)?)));
    }
    if matches!(a, Value::Decimal(_)) || matches!(b, Value::Decimal(_)) {
        return Some((
            Numeric::Decimal(to_decimal(a)?),
            Numeric::Decimal(to_decimal(b)?),
        ));
    }
    match (a, b) {
        (Value::Int64(x), Value::Int64(y)) => Some((Numeric::Int(*x), Numeric::Int(*y))),
        _ => unreachable!(),
    }
}

fn to_decimal(v: &Value) -> Option<Decimal> {
    match v {
        Value::Int64(v) => Some(Decimal::from(*v)),
        Value::Decimal(v) => Some(*v),
        _ => None,
    }
}

fn to_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Int64(v) => Some(*v as f64),
        Value::Decimal(v) => v.to_string().parse().ok(),
        Value::Float64(v) => Some(*v),
        _ => None,
    }
}

fn type_rank(v: &Value) -> u8 {
    match v {
        Value::Null => 0,
        Value::Bool(_) => 1,
        Value::Int64(_) | Value::Decimal(_) | Value::Float64(_) => 2,
        Value::Varchar(_) => 3,
        Value::Timestamp(_) => 4,
        Value::Bytes(_) => 5,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;

    #[test]
    fn cross_numeric_ordering() {
        assert_eq!(
            Value::Int64(2).cmp_sql(&Value::Decimal(Decimal::new(20, 1))),
            Some(Ordering::Equal)
        );
        assert_eq!(
            Value::Decimal(Decimal::new(25, 1)).cmp_sql(&Value::Float64(2.4)),
            Some(Ordering::Greater)
        );
    }

    #[test]
    fn null_sort_is_configurable() {
        assert_eq!(Value::Null.cmp_sort(&Value::Int64(1), true), Ordering::Less);
        assert_eq!(
            Value::Null.cmp_sort(&Value::Int64(1), false),
            Ordering::Greater
        );
    }
}
