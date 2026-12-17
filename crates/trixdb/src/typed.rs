//! Typed parameters, borrowed cell views, `FromCell`, lending cursor, owned
//! iterator and cardinality-checked query helpers (G19).

#[allow(unused_imports)]
use trixdb_core::domain::Domain;
use trixdb_core::{ColumnMeta, DataType, DbError, Decimal, OwnedBind, Row, Value};
use trixdb_engine::cursor::{FetchLimits, FetchedBatch, QueryCursor};
use trixdb_engine::result::{BoundParam, Outcome};
use trixdb_sql::{Session, StatementRef};

/// Borrowed reference to one canonical cell value or bound value (G19.A).
///
/// Variants that the canonical [`Value`] cannot distinguish carry explicit
/// metadata: `Date` is Oracle DATE (never inferred from a midnight timestamp),
/// timestamp variants carry declared precision, `TimestampTz` carries the
/// stored offset, intervals carry their declared precisions, and `Unsigned`
/// carries the exact `u64`. `precision: None` means the caller supplied no
/// declared precision; no precision is fabricated.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ValueRef<'a> {
    Null,
    Bool(bool),
    Int64(i64),
    Unsigned(u64),
    Float64(f64),
    Decimal(&'a Decimal),
    Text(&'a str),
    Bytes(&'a [u8]),
    Uuid(trixdb_core::Uuid),
    /// Oracle DATE (microseconds since Unix epoch, whole-second precision).
    Date(i64),
    /// MySQL DATE (midnight-aligned microsecond representation).
    DateOnly(i64),
    /// Zone-less `TIMESTAMP(precision)`.
    Timestamp {
        micros: i64,
        precision: Option<u8>,
    },
    /// `TIMESTAMP(precision) WITH TIME ZONE` keeping its stored offset.
    TimestampTz {
        utc_micros: i64,
        offset_minutes: i16,
        precision: Option<u8>,
    },
    /// `TIMESTAMP(precision) WITH LOCAL TIME ZONE` (UTC instant).
    TimestampLtz {
        utc_micros: i64,
        precision: Option<u8>,
    },
    Time {
        micros: i64,
        precision: Option<u8>,
    },
    IntervalYm {
        months: i32,
        precision: Option<u8>,
    },
    IntervalDs {
        micros: i64,
        day_precision: Option<u8>,
        fraction_precision: Option<u8>,
    },
}

impl<'a> ValueRef<'a> {
    pub fn from_value(v: &'a Value) -> Self {
        match v {
            Value::Null => Self::Null,
            Value::Bool(b) => Self::Bool(*b),
            Value::Int64(i) => Self::Int64(*i),
            Value::Float64(f) => Self::Float64(*f),
            Value::Decimal(d) => Self::Decimal(d),
            Value::Varchar(s) => Self::Text(s.as_str()),
            Value::Uuid(id) => Self::Uuid(trixdb_core::Uuid::from_bytes(*id)),
            Value::Bytes(b) => Self::Bytes(b.as_slice()),
            // A canonical zone-less timestamp is never inferred to be an
            // Oracle DATE, even when its time-of-day is exactly midnight.
            Value::Timestamp(t) => Self::Timestamp {
                micros: *t,
                precision: None,
            },
            Value::TimestampTz {
                utc_micros,
                offset_minutes,
            } => Self::TimestampTz {
                utc_micros: *utc_micros,
                offset_minutes: *offset_minutes,
                precision: None,
            },
            Value::Time(micros) => Self::Time {
                micros: *micros,
                precision: None,
            },
            Value::IntervalYm(months) => Self::IntervalYm {
                months: *months,
                precision: None,
            },
            Value::IntervalDs(micros) => Self::IntervalDs {
                micros: *micros,
                day_precision: None,
                fraction_precision: None,
            },
        }
    }

    pub fn date(micros: i64) -> Self {
        Self::Date(micros)
    }

    pub fn timestamp(micros: i64, precision: u8) -> Self {
        Self::Timestamp {
            micros,
            precision: Some(precision),
        }
    }

    pub fn timestamp_tz(utc_micros: i64, offset_minutes: i16, precision: u8) -> Self {
        Self::TimestampTz {
            utc_micros,
            offset_minutes,
            precision: Some(precision),
        }
    }

    pub fn timestamp_ltz(utc_micros: i64, precision: u8) -> Self {
        Self::TimestampLtz {
            utc_micros,
            precision: Some(precision),
        }
    }

    pub fn time(micros: i64, precision: u8) -> Self {
        Self::Time {
            micros,
            precision: Some(precision),
        }
    }

    pub fn interval_ym(months: i32, precision: u8) -> Self {
        Self::IntervalYm {
            months,
            precision: Some(precision),
        }
    }

    pub fn interval_ds(micros: i64, day_precision: u8, fraction_precision: u8) -> Self {
        Self::IntervalDs {
            micros,
            day_precision: Some(day_precision),
            fraction_precision: Some(fraction_precision),
        }
    }

    /// Canonical cell value and preserved declared bind type, if any.
    pub fn to_bound_parts(&self) -> (Value, Option<DataType>) {
        match self {
            Self::Null => (Value::Null, None),
            Self::Bool(b) => (Value::Bool(*b), Some(DataType::Bool)),
            Self::Int64(i) => (Value::Int64(*i), Some(DataType::Int64)),
            Self::Unsigned(u) => {
                let value = match i64::try_from(*u) {
                    Ok(i) => Value::Int64(i),
                    Err(_) => Value::Decimal(Decimal::from(*u)),
                };
                (value, Some(DataType::Unsigned { bits: 64 }))
            }
            Self::Float64(f) => (Value::Float64(*f), Some(DataType::Float64)),
            Self::Decimal(d) => (
                Value::Decimal(**d),
                Some(DataType::Decimal {
                    precision: None,
                    scale: None,
                }),
            ),
            Self::Text(s) => (
                Value::Varchar((*s).to_string()),
                Some(DataType::Varchar { max_len: None }),
            ),
            Self::Uuid(id) => (Value::Uuid(id.into_bytes()), Some(DataType::Uuid)),
            Self::Bytes(b) => (Value::Bytes((*b).to_vec()), Some(DataType::Bytes)),
            Self::Date(micros) => (Value::Timestamp(*micros), Some(DataType::Date)),
            Self::DateOnly(micros) => (Value::Timestamp(*micros), Some(DataType::DateOnly)),
            Self::Timestamp { micros, precision } => (
                Value::Timestamp(*micros),
                precision.map(|precision| DataType::Timestamp { precision }),
            ),
            Self::TimestampTz {
                utc_micros,
                offset_minutes,
                precision,
            } => (
                Value::TimestampTz {
                    utc_micros: *utc_micros,
                    offset_minutes: *offset_minutes,
                },
                precision.map(|precision| DataType::TimestampTz { precision }),
            ),
            Self::TimestampLtz {
                utc_micros,
                precision,
            } => (
                Value::Timestamp(*utc_micros),
                precision.map(|precision| DataType::TimestampLtz { precision }),
            ),
            Self::Time { micros, precision } => (
                Value::Time(*micros),
                precision.map(|precision| DataType::Time { precision }),
            ),
            Self::IntervalYm { months, precision } => (
                Value::IntervalYm(*months),
                precision.map(|precision| DataType::IntervalYm { precision }),
            ),
            Self::IntervalDs {
                micros,
                day_precision,
                fraction_precision,
            } => (
                Value::IntervalDs(*micros),
                match (day_precision, fraction_precision) {
                    (Some(day_precision), Some(fraction_precision)) => Some(DataType::IntervalDs {
                        day_precision: *day_precision,
                        fraction_precision: *fraction_precision,
                    }),
                    _ => None,
                },
            ),
        }
    }
}

/// Typed bind parameter preserving domain on NULL, full u64 exactness,
/// declared metadata and borrowed slices without copying until retention
/// (G19.A/B).
#[derive(Debug, Clone)]
pub enum Param<'a> {
    Null(Domain),
    Text(&'a str),
    Bytes(&'a [u8]),
    U64(u64),
    Value(ValueRef<'a>),
}

impl Param<'_> {
    /// Retain this bind with explicit metadata (G19.A). Typed NULL keeps its
    /// domain; value variants keep their exact canonical cell and declared
    /// `DataType` where one is distinguishable.
    pub fn to_bound_param(&self) -> BoundParam {
        match self {
            Self::Null(domain) => BoundParam::null(domain.clone()),
            Self::Text(s) => BoundParam {
                value: Value::Varchar((*s).to_string()),
                null_domain: None,
                data_type: Some(DataType::Varchar { max_len: None }),
            },
            Self::Bytes(b) => BoundParam {
                value: Value::Bytes((*b).to_vec()),
                null_domain: None,
                data_type: Some(DataType::Bytes),
            },
            Self::U64(u) => {
                let value = match i64::try_from(*u) {
                    Ok(i) => Value::Int64(i),
                    Err(_) => Value::Decimal(Decimal::from(*u)),
                };
                BoundParam {
                    value,
                    null_domain: None,
                    data_type: Some(DataType::Unsigned { bits: 64 }),
                }
            }
            Self::Value(value_ref) => {
                let (value, data_type) = value_ref.to_bound_parts();
                BoundParam {
                    value,
                    null_domain: None,
                    data_type,
                }
            }
        }
    }

    /// Retain a bind for the [`OwnedBind`] prepared path, including the
    /// domain of a typed NULL (G19.B).
    pub fn to_owned_bind(&self) -> OwnedBind {
        match self {
            Self::Null(domain) => OwnedBind::null(domain.clone()),
            other => OwnedBind::value(other.to_owned_value()),
        }
    }

    /// Convert into an owned [`Value`]. Typed NULL domains and declared bind
    /// metadata are dropped; [`Self::to_bound_param`] is the metadata path.
    pub fn to_owned_value(&self) -> Value {
        match self {
            Self::Null(_) => Value::Null,
            Self::Text(s) => Value::Varchar((*s).to_string()),
            Self::Bytes(b) => Value::Bytes((*b).to_vec()),
            Self::U64(u) => match i64::try_from(*u) {
                Ok(i) => Value::Int64(i),
                Err(_) => Value::Decimal(Decimal::from(*u)),
            },
            Self::Value(value_ref) => value_ref.to_bound_parts().0,
        }
    }
}

/// Trait converting Rust values into [`Param`] (G19.B).
pub trait ToParam {
    fn to_param(&self) -> Param<'_>;
}

impl ToParam for i64 {
    fn to_param(&self) -> Param<'_> {
        Param::Value(ValueRef::Int64(*self))
    }
}
impl ToParam for i32 {
    fn to_param(&self) -> Param<'_> {
        Param::Value(ValueRef::Int64(i64::from(*self)))
    }
}
impl ToParam for i16 {
    fn to_param(&self) -> Param<'_> {
        Param::Value(ValueRef::Int64(i64::from(*self)))
    }
}
impl ToParam for i8 {
    fn to_param(&self) -> Param<'_> {
        Param::Value(ValueRef::Int64(i64::from(*self)))
    }
}
impl ToParam for u64 {
    fn to_param(&self) -> Param<'_> {
        Param::U64(*self)
    }
}
impl ToParam for u32 {
    fn to_param(&self) -> Param<'_> {
        Param::U64(u64::from(*self))
    }
}
impl ToParam for u16 {
    fn to_param(&self) -> Param<'_> {
        Param::U64(u64::from(*self))
    }
}
impl ToParam for u8 {
    fn to_param(&self) -> Param<'_> {
        Param::U64(u64::from(*self))
    }
}
impl ToParam for f64 {
    fn to_param(&self) -> Param<'_> {
        Param::Value(ValueRef::Float64(*self))
    }
}
impl ToParam for bool {
    fn to_param(&self) -> Param<'_> {
        Param::Value(ValueRef::Bool(*self))
    }
}
impl ToParam for &str {
    fn to_param(&self) -> Param<'_> {
        Param::Text(self)
    }
}
impl ToParam for String {
    fn to_param(&self) -> Param<'_> {
        Param::Text(self.as_str())
    }
}
impl ToParam for trixdb_core::Uuid {
    fn to_param(&self) -> Param<'_> {
        Param::Value(ValueRef::Uuid(*self))
    }
}
impl<'r> FromCell<'r> for trixdb_core::Uuid {
    fn from_cell(value: ValueRef<'r>, desc: &ColumnMeta) -> Result<Self, DbError> {
        match value {
            ValueRef::Uuid(id) => Ok(id),
            _ => Err(DbError::TypeMismatch(format!(
                "expected UUID for {}",
                desc.name
            ))),
        }
    }
}
impl ToParam for &[u8] {
    fn to_param(&self) -> Param<'_> {
        Param::Bytes(self)
    }
}
impl ToParam for Vec<u8> {
    fn to_param(&self) -> Param<'_> {
        Param::Bytes(self.as_slice())
    }
}
impl ToParam for Value {
    fn to_param(&self) -> Param<'_> {
        Param::Value(ValueRef::from_value(self))
    }
}
impl ToParam for Decimal {
    fn to_param(&self) -> Param<'_> {
        Param::Value(ValueRef::Decimal(self))
    }
}

/// Lets an explicit [`Param`], typed NULL included, appear in `params!`.
impl ToParam for Param<'_> {
    fn to_param(&self) -> Param<'_> {
        self.clone()
    }
}

/// Build an owned parameter vector from heterogeneous typed arguments (G19.B).
#[macro_export]
macro_rules! params {
    () => {
        Vec::<$crate::OwnedBind>::new()
    };
    ($($arg:expr),+ $(,)?) => {
        vec![$($crate::ToParam::to_param(&$arg).to_owned_bind()),+]
    };
}

/// Build a metadata-preserving bound parameter vector (G19.A). Typed NULL
/// domains and exact declared types survive into the execution frame.
#[macro_export]
macro_rules! params_bound {
    () => {
        Vec::<$crate::BoundParam>::new()
    };
    ($($arg:expr),+ $(,)?) => {
        vec![$($crate::ToParam::to_param(&$arg).to_bound_param()),+]
    };
}

/// Input accepted by the typed statement and query helpers (G19.A/B/C).
///
/// Positional parameters come as a tuple (`(1_i64, "a")`), an array of one
/// Rust type (`[1_i64, 2]`), a slice or `Vec` of one Rust type, the `params!`
/// and `params_bound!` vectors, or canonical [`Value`]s. Only `Value` has an
/// array-reference implementation, so the empty literal `&[]` infers without
/// annotation; pass other references as a slice (`&ids[..]`). Borrowed input
/// is copied once into the execution frame.
pub trait BindParams {
    fn into_bound_params(self) -> Vec<BoundParam>;
}

impl BindParams for Vec<OwnedBind> {
    fn into_bound_params(self) -> Vec<BoundParam> {
        self.into_iter().map(BoundParam::from_owned_bind).collect()
    }
}

impl BindParams for &[OwnedBind] {
    fn into_bound_params(self) -> Vec<BoundParam> {
        self.iter()
            .cloned()
            .map(BoundParam::from_owned_bind)
            .collect()
    }
}

impl BindParams for &Vec<OwnedBind> {
    fn into_bound_params(self) -> Vec<BoundParam> {
        self.as_slice().into_bound_params()
    }
}

impl BindParams for Vec<BoundParam> {
    fn into_bound_params(self) -> Vec<BoundParam> {
        self
    }
}

impl BindParams for &[BoundParam] {
    fn into_bound_params(self) -> Vec<BoundParam> {
        self.to_vec()
    }
}

impl BindParams for &Vec<BoundParam> {
    fn into_bound_params(self) -> Vec<BoundParam> {
        self.clone()
    }
}

impl BindParams for Vec<Value> {
    fn into_bound_params(self) -> Vec<BoundParam> {
        self.into_iter()
            .map(|value| BoundParam {
                value,
                null_domain: None,
                data_type: None,
            })
            .collect()
    }
}

impl BindParams for &[Value] {
    fn into_bound_params(self) -> Vec<BoundParam> {
        self.iter()
            .map(|value| BoundParam {
                value: value.clone(),
                null_domain: None,
                data_type: None,
            })
            .collect()
    }
}

impl<const N: usize> BindParams for &[Value; N] {
    fn into_bound_params(self) -> Vec<BoundParam> {
        self.as_slice().into_bound_params()
    }
}

impl BindParams for &Vec<Value> {
    fn into_bound_params(self) -> Vec<BoundParam> {
        self.as_slice().into_bound_params()
    }
}

/// Rust element types of typed arrays, slices and vectors. `Value`,
/// `OwnedBind` and `BoundParam` collections have their own implementations.
pub trait TypedBind: ToParam {}

macro_rules! typed_binds {
    ($($ty:ty),+ $(,)?) => {
        $(impl TypedBind for $ty {})+
    };
}
typed_binds!(
    i8,
    i16,
    i32,
    i64,
    u8,
    u16,
    u32,
    u64,
    f64,
    bool,
    &str,
    String,
    &[u8],
    Vec<u8>,
    Decimal,
);
impl TypedBind for Param<'_> {}

impl<T: TypedBind> BindParams for &[T] {
    fn into_bound_params(self) -> Vec<BoundParam> {
        self.iter()
            .map(|value| value.to_param().to_bound_param())
            .collect()
    }
}

impl<T: TypedBind, const N: usize> BindParams for [T; N] {
    fn into_bound_params(self) -> Vec<BoundParam> {
        self.as_slice().into_bound_params()
    }
}

impl<T: TypedBind> BindParams for Vec<T> {
    fn into_bound_params(self) -> Vec<BoundParam> {
        self.as_slice().into_bound_params()
    }
}

impl BindParams for () {
    fn into_bound_params(self) -> Vec<BoundParam> {
        Vec::new()
    }
}

macro_rules! tuple_binds {
    ($($name:ident : $index:tt),+) => {
        impl<$($name: ToParam),+> BindParams for ($($name,)+) {
            fn into_bound_params(self) -> Vec<BoundParam> {
                vec![$(self.$index.to_param().to_bound_param()),+]
            }
        }
    };
}
tuple_binds!(A: 0);
tuple_binds!(A: 0, B: 1);
tuple_binds!(A: 0, B: 1, C: 2);
tuple_binds!(A: 0, B: 1, C: 2, D: 3);
tuple_binds!(A: 0, B: 1, C: 2, D: 3, E: 4);
tuple_binds!(A: 0, B: 1, C: 2, D: 3, E: 4, F: 5);
tuple_binds!(A: 0, B: 1, C: 2, D: 3, E: 4, F: 5, G: 6);
tuple_binds!(A: 0, B: 1, C: 2, D: 3, E: 4, F: 5, G: 6, H: 7);
tuple_binds!(A: 0, B: 1, C: 2, D: 3, E: 4, F: 5, G: 6, H: 7, I: 8);
tuple_binds!(A: 0, B: 1, C: 2, D: 3, E: 4, F: 5, G: 6, H: 7, I: 8, J: 9);
tuple_binds!(A: 0, B: 1, C: 2, D: 3, E: 4, F: 5, G: 6, H: 7, I: 8, J: 9, K: 10);
tuple_binds!(A: 0, B: 1, C: 2, D: 3, E: 4, F: 5, G: 6, H: 7, I: 8, J: 9, K: 10, L: 11);

/// Typed extraction from a borrowed cell value (G19.A/B).
pub trait FromCell<'r>: Sized {
    fn from_cell(value: ValueRef<'r>, desc: &ColumnMeta) -> Result<Self, DbError>;
}

impl<'r> FromCell<'r> for i64 {
    fn from_cell(value: ValueRef<'r>, desc: &ColumnMeta) -> Result<Self, DbError> {
        match value {
            ValueRef::Int64(i) => Ok(i),
            ValueRef::Unsigned(u) => i64::try_from(u).map_err(|_| {
                DbError::TypeMismatch(format!(
                    "column '{}' unsigned value {u} overflows i64",
                    desc.name
                ))
            }),
            ValueRef::Decimal(d) if d.is_integer() => d.to_i64().ok_or_else(|| {
                DbError::TypeMismatch(format!("column '{}' decimal overflows i64", desc.name))
            }),
            ValueRef::Null => Err(DbError::TypeMismatch(format!(
                "column '{}' is NULL; use Option<i64>",
                desc.name
            ))),
            other => Err(DbError::TypeMismatch(format!(
                "column '{}' cannot convert {other:?} to i64",
                desc.name
            ))),
        }
    }
}

impl<'r> FromCell<'r> for i32 {
    fn from_cell(value: ValueRef<'r>, desc: &ColumnMeta) -> Result<Self, DbError> {
        let v = i64::from_cell(value, desc)?;
        i32::try_from(v).map_err(|_| {
            DbError::TypeMismatch(format!("column '{}' value {v} overflows i32", desc.name))
        })
    }
}

impl<'r> FromCell<'r> for u64 {
    fn from_cell(value: ValueRef<'r>, desc: &ColumnMeta) -> Result<Self, DbError> {
        match value {
            ValueRef::Unsigned(u) => Ok(u),
            ValueRef::Int64(i) => u64::try_from(i).map_err(|_| {
                DbError::TypeMismatch(format!(
                    "column '{}' negative value {i} cannot convert to u64",
                    desc.name
                ))
            }),
            ValueRef::Decimal(d) if d.is_integer() => d.to_string().parse::<u64>().map_err(|_| {
                DbError::TypeMismatch(format!("column '{}' decimal overflows u64", desc.name))
            }),
            ValueRef::Null => Err(DbError::TypeMismatch(format!(
                "column '{}' is NULL; use Option<u64>",
                desc.name
            ))),
            other => Err(DbError::TypeMismatch(format!(
                "column '{}' cannot convert {other:?} to u64",
                desc.name
            ))),
        }
    }
}

impl<'r> FromCell<'r> for f64 {
    fn from_cell(value: ValueRef<'r>, desc: &ColumnMeta) -> Result<Self, DbError> {
        match value {
            ValueRef::Float64(f) => Ok(f),
            ValueRef::Int64(i) => Ok(i as f64),
            ValueRef::Unsigned(u) => Ok(u as f64),
            ValueRef::Null => Err(DbError::TypeMismatch(format!(
                "column '{}' is NULL; use Option<f64>",
                desc.name
            ))),
            other => Err(DbError::TypeMismatch(format!(
                "column '{}' cannot convert {other:?} to f64",
                desc.name
            ))),
        }
    }
}

impl<'r> FromCell<'r> for bool {
    fn from_cell(value: ValueRef<'r>, desc: &ColumnMeta) -> Result<Self, DbError> {
        match value {
            ValueRef::Bool(b) => Ok(b),
            ValueRef::Int64(i) => Ok(i != 0),
            ValueRef::Unsigned(u) => Ok(u != 0),
            ValueRef::Null => Err(DbError::TypeMismatch(format!(
                "column '{}' is NULL; use Option<bool>",
                desc.name
            ))),
            other => Err(DbError::TypeMismatch(format!(
                "column '{}' cannot convert {other:?} to bool",
                desc.name
            ))),
        }
    }
}

impl<'r> FromCell<'r> for &'r str {
    fn from_cell(value: ValueRef<'r>, desc: &ColumnMeta) -> Result<Self, DbError> {
        match value {
            ValueRef::Text(s) => Ok(s),
            ValueRef::Null => Err(DbError::TypeMismatch(format!(
                "column '{}' is NULL; use Option<&str>",
                desc.name
            ))),
            other => Err(DbError::TypeMismatch(format!(
                "column '{}' cannot convert {other:?} to &str",
                desc.name
            ))),
        }
    }
}

impl<'r> FromCell<'r> for String {
    fn from_cell(value: ValueRef<'r>, desc: &ColumnMeta) -> Result<Self, DbError> {
        <&'r str>::from_cell(value, desc).map(str::to_string)
    }
}

impl<'r> FromCell<'r> for &'r [u8] {
    fn from_cell(value: ValueRef<'r>, desc: &ColumnMeta) -> Result<Self, DbError> {
        match value {
            ValueRef::Bytes(b) => Ok(b),
            ValueRef::Null => Err(DbError::TypeMismatch(format!(
                "column '{}' is NULL; use Option<&[u8]>",
                desc.name
            ))),
            other => Err(DbError::TypeMismatch(format!(
                "column '{}' cannot convert {other:?} to &[u8]",
                desc.name
            ))),
        }
    }
}

impl<'r> FromCell<'r> for Vec<u8> {
    fn from_cell(value: ValueRef<'r>, desc: &ColumnMeta) -> Result<Self, DbError> {
        <&'r [u8]>::from_cell(value, desc).map(|b| b.to_vec())
    }
}

impl<'r> FromCell<'r> for Decimal {
    fn from_cell(value: ValueRef<'r>, desc: &ColumnMeta) -> Result<Self, DbError> {
        match value {
            ValueRef::Decimal(d) => Ok(*d),
            ValueRef::Int64(i) => Ok(Decimal::from(i)),
            ValueRef::Unsigned(u) => Ok(Decimal::from(u)),
            ValueRef::Null => Err(DbError::TypeMismatch(format!(
                "column '{}' is NULL; use Option<Decimal>",
                desc.name
            ))),
            other => Err(DbError::TypeMismatch(format!(
                "column '{}' cannot convert {other:?} to Decimal",
                desc.name
            ))),
        }
    }
}

impl<'r, T: FromCell<'r>> FromCell<'r> for Option<T> {
    fn from_cell(value: ValueRef<'r>, desc: &ColumnMeta) -> Result<Self, DbError> {
        match value {
            ValueRef::Null => Ok(None),
            other => T::from_cell(other, desc).map(Some),
        }
    }
}

/// Borrowed view over one result row supporting typed ordinal and name access (G19.B).
#[derive(Debug, Clone, Copy)]
pub struct RowRef<'r> {
    schema: &'r [ColumnMeta],
    values: &'r [Value],
}

impl<'r> RowRef<'r> {
    pub fn new(schema: &'r [ColumnMeta], values: &'r [Value]) -> Self {
        Self { schema, values }
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn schema(&self) -> &'r [ColumnMeta] {
        self.schema
    }

    pub fn get_idx<T: FromCell<'r>>(&self, idx: usize) -> Result<T, DbError> {
        let desc = self.schema.get(idx).ok_or_else(|| {
            DbError::ColumnNotFound(format!("column ordinal {idx} out of bounds"))
        })?;
        let val = self.values.get(idx).ok_or_else(|| {
            DbError::ColumnNotFound(format!("row value ordinal {idx} out of bounds"))
        })?;
        T::from_cell(ValueRef::from_value(val), desc)
    }

    /// Resolve column by name, rejecting ambiguous duplicate headings and unknown names (G19.B).
    pub fn get<T: FromCell<'r>>(&self, name: &str) -> Result<T, DbError> {
        let mut matched = None;
        for (i, col) in self.schema.iter().enumerate() {
            if col.name.eq_ignore_ascii_case(name) {
                if matched.is_some() {
                    return Err(DbError::Rule(trixdb_core::Rule::AmbiguousColumn(
                        name.to_string(),
                    )));
                }
                matched = Some(i);
            }
        }
        let idx = matched.ok_or_else(|| DbError::ColumnNotFound(name.to_string()))?;
        self.get_idx(idx)
    }
}

/// Owned row returned by the cardinality helpers (G19.C). It owns its descriptor
/// slice and values; [`Self::as_ref`] lends a [`RowRef`] for zero-copy cell
/// decoding and [`Self::get`]/[`Self::get_idx`] decode typed values.
#[derive(Debug, Clone, PartialEq)]
pub struct OwnedRow {
    pub schema: Vec<ColumnMeta>,
    pub values: Vec<Value>,
}

impl OwnedRow {
    pub fn new(schema: Vec<ColumnMeta>, row: Row) -> Self {
        Self {
            schema,
            values: row.values,
        }
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn as_ref(&self) -> RowRef<'_> {
        RowRef::new(&self.schema, &self.values)
    }

    pub fn get_idx<'a, T: FromCell<'a>>(&'a self, idx: usize) -> Result<T, DbError> {
        self.as_ref().get_idx(idx)
    }

    pub fn get<'a, T: FromCell<'a>>(&'a self, name: &str) -> Result<T, DbError> {
        self.as_ref().get(name)
    }

    pub fn into_row(self) -> Row {
        Row {
            values: self.values,
        }
    }
}

/// Lending cursor returning borrowed [`RowRef`] values without allocating per
/// cell and without unsafely implementing `Iterator` over a mutable buffer
/// (G19.C/D). Each call to [`Self::next_ref`] invalidates the previous
/// borrow; copy or convert values before advancing.
pub struct LendingCursor {
    inner: QueryCursor,
    current: Option<Row>,
}

impl LendingCursor {
    pub fn new(inner: QueryCursor) -> Self {
        Self {
            inner,
            current: None,
        }
    }

    pub fn schema(&self) -> &[ColumnMeta] {
        self.inner.schema()
    }

    pub fn next_ref(&mut self) -> Result<Option<RowRef<'_>>, DbError> {
        self.current = self.inner.next_row()?;
        Ok(self
            .current
            .as_ref()
            .map(|row| RowRef::new(self.inner.schema(), &row.values)))
    }

    pub fn fetch_bounded(&mut self, limits: FetchLimits) -> Result<FetchedBatch, DbError> {
        self.inner.fetch_bounded(limits)
    }

    pub fn close(self) -> Result<(), DbError> {
        self.inner.close()
    }
}

/// Run one `INSERT`, `UPDATE`, `DELETE` or `MERGE` with a `RETURNING` clause and
/// return its rows, one per written row. The Oracle OUT bind form
/// `RETURNING a, b INTO :x, :y` is accepted: pass values for the input binds
/// only, and read the OUT binds as the columns of each row, in order.
pub fn execute_returning<'a, S, P>(
    session: &mut Session,
    statement: S,
    params: P,
) -> Result<Vec<OwnedRow>, DbError>
where
    S: Into<StatementRef<'a>>,
    P: BindParams,
{
    let binds = params.into_bound_params();
    match session
        .execute_statement_ref(statement.into(), &binds)?
        .outcome
    {
        Outcome::Rows(cursor) => {
            let schema = cursor.schema().to_vec();
            Ok(cursor
                .into_rows()?
                .into_iter()
                .map(|row| OwnedRow::new(schema.clone(), row))
                .collect())
        }
        _ => Err(DbError::TypeMismatch(
            "execute_returning requires a statement with RETURNING".into(),
        )),
    }
}

fn open_query_cursor<'a, S, P>(
    session: &mut Session,
    statement: S,
    params: P,
) -> Result<QueryCursor, DbError>
where
    S: Into<StatementRef<'a>>,
    P: BindParams,
{
    let binds = params.into_bound_params();
    session.query_statement_ref(statement.into(), &binds)
}

/// Cardinality-checked query helper: exactly one row (G19.C). Pulls one extra
/// row to distinguish one row from many and propagates late streaming errors.
/// Use [`OwnedRow::get`] or [`OwnedRow::get_idx`] to decode typed cells.
pub fn query_one<'a, S, P>(
    session: &mut Session,
    statement: S,
    params: P,
) -> Result<OwnedRow, DbError>
where
    S: Into<StatementRef<'a>>,
    P: BindParams,
{
    let mut cursor = open_query_cursor(session, statement, params)?;
    let schema = cursor.schema().to_vec();
    let first = match cursor.next_row() {
        Ok(Some(row)) => row,
        Ok(None) => {
            let _ = cursor.close();
            return Err(DbError::TypeMismatch("query_one returned 0 rows".into()));
        }
        Err(error) => {
            let _ = cursor.close();
            return Err(error);
        }
    };
    match cursor.next_row() {
        Ok(None) => {
            cursor.close()?;
            Ok(OwnedRow::new(schema, first))
        }
        Ok(Some(_)) => {
            let _ = cursor.close();
            Err(DbError::TypeMismatch(
                "query_one returned more than 1 row".into(),
            ))
        }
        Err(error) => {
            let _ = cursor.close();
            Err(error)
        }
    }
}

/// Cardinality-checked query helper: zero or one row (G19.C). `Ok(None)` means
/// no row materialized; a present row whose column is SQL NULL is still
/// `Some(OwnedRow)` and decodes to `Option<T> = None` - absence and a nullable
/// value remain distinct.
pub fn query_optional<'a, S, P>(
    session: &mut Session,
    statement: S,
    params: P,
) -> Result<Option<OwnedRow>, DbError>
where
    S: Into<StatementRef<'a>>,
    P: BindParams,
{
    let mut cursor = open_query_cursor(session, statement, params)?;
    let schema = cursor.schema().to_vec();
    let first = match cursor.next_row() {
        Ok(Some(row)) => row,
        Ok(None) => {
            let _ = cursor.close();
            return Ok(None);
        }
        Err(error) => {
            let _ = cursor.close();
            return Err(error);
        }
    };
    match cursor.next_row() {
        Ok(None) => {
            cursor.close()?;
            Ok(Some(OwnedRow::new(schema, first)))
        }
        Ok(Some(_)) => {
            let _ = cursor.close();
            Err(DbError::TypeMismatch(
                "query_optional returned more than 1 row".into(),
            ))
        }
        Err(error) => {
            let _ = cursor.close();
            Err(error)
        }
    }
}

/// Cardinality-checked scalar query helper: exactly one row and one column
/// (G19.C). Column count is checked from the cursor descriptor before any row
/// is consumed; one extra row is pulled to reject many-row results and late
/// errors propagate.
pub fn query_scalar<'a, S, P, T>(
    session: &mut Session,
    statement: S,
    params: P,
) -> Result<T, DbError>
where
    S: Into<StatementRef<'a>>,
    P: BindParams,
    for<'r> T: FromCell<'r>,
{
    let mut cursor = open_query_cursor(session, statement, params)?;
    let schema = cursor.schema().to_vec();
    if schema.len() != 1 {
        let _ = cursor.close();
        return Err(DbError::TypeMismatch(format!(
            "query_scalar expected 1 column, got {}",
            schema.len()
        )));
    }
    let first = match cursor.next_row() {
        Ok(Some(row)) => row,
        Ok(None) => {
            let _ = cursor.close();
            return Err(DbError::TypeMismatch("query_scalar returned 0 rows".into()));
        }
        Err(error) => {
            let _ = cursor.close();
            return Err(error);
        }
    };
    match cursor.next_row() {
        Ok(None) => {
            cursor.close()?;
            let row = OwnedRow::new(schema, first);
            row.get_idx(0)
        }
        Ok(Some(_)) => {
            let _ = cursor.close();
            Err(DbError::TypeMismatch(
                "query_scalar returned more than 1 row".into(),
            ))
        }
        Err(error) => {
            let _ = cursor.close();
            Err(error)
        }
    }
}

/// Cardinality-checked optional scalar helper: zero or one row with exactly
/// one column (G19.C). Column metadata is checked even when zero rows match.
/// A present SQL NULL decodes to `Some(None)` for `T = Option<U>`, while an
/// absent row is the outer `None`.
pub fn query_optional_scalar<'a, S, P, T>(
    session: &mut Session,
    statement: S,
    params: P,
) -> Result<Option<T>, DbError>
where
    S: Into<StatementRef<'a>>,
    P: BindParams,
    for<'r> T: FromCell<'r>,
{
    let mut cursor = open_query_cursor(session, statement, params)?;
    let schema = cursor.schema().to_vec();
    if schema.len() != 1 {
        let _ = cursor.close();
        return Err(DbError::TypeMismatch(format!(
            "query_optional_scalar expected 1 column, got {}",
            schema.len()
        )));
    }
    let first = match cursor.next_row() {
        Ok(Some(row)) => row,
        Ok(None) => {
            let _ = cursor.close();
            return Ok(None);
        }
        Err(error) => {
            let _ = cursor.close();
            return Err(error);
        }
    };
    match cursor.next_row() {
        Ok(None) => {
            cursor.close()?;
            let row = OwnedRow::new(schema, first);
            row.get_idx::<T>(0).map(Some)
        }
        Ok(Some(_)) => {
            let _ = cursor.close();
            Err(DbError::TypeMismatch(
                "query_optional_scalar returned more than 1 row".into(),
            ))
        }
        Err(error) => {
            let _ = cursor.close();
            Err(error)
        }
    }
}
