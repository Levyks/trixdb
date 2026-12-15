//! Typed parameters, borrowed cell views, `FromCell`, lending cursor, and
//! cardinality-checked scalar query helpers (G19).

use trixdb_core::domain::Domain;
use trixdb_core::{ColumnMeta, DbError, Decimal, Row, Value};
use trixdb_engine::{FetchLimits, FetchedBatch, Prepared, QueryCursor, Session};

/// Borrowed reference to one canonical cell value (G19.A).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ValueRef<'a> {
    Null,
    Bool(bool),
    Int64(i64),
    Float64(f64),
    Decimal(&'a Decimal),
    Text(&'a str),
    Bytes(&'a [u8]),
    Timestamp(i64),
    TimestampTz {
        utc_micros: i64,
        offset_minutes: i16,
    },
    Other(&'a Value),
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
            Value::Bytes(b) => Self::Bytes(b.as_slice()),
            Value::Timestamp(t) => Self::Timestamp(*t),
            Value::TimestampTz {
                utc_micros,
                offset_minutes,
            } => Self::TimestampTz {
                utc_micros: *utc_micros,
                offset_minutes: *offset_minutes,
            },
            other => Self::Other(other),
        }
    }
}

/// Typed bind parameter preserving domain on NULL, full u64 exactness, and
/// borrowed slices without copying until retention (G19.A/B).
#[derive(Debug, Clone)]
pub enum Param<'a> {
    Null(Domain),
    Text(&'a str),
    Bytes(&'a [u8]),
    U64(u64),
    Value(ValueRef<'a>),
}

impl Param<'_> {
    /// Retain a bind, including the domain of a typed NULL (G19.B).
    pub fn to_owned_bind(&self) -> trixdb_core::OwnedBind {
        match self {
            Self::Null(domain) => trixdb_core::OwnedBind::null(domain.clone()),
            other => trixdb_core::OwnedBind::value(other.to_owned_value()),
        }
    }

    /// Convert into an owned [`Value`]. Typed NULL domains are dropped;
    /// [`Self::to_owned_bind`] is the retention path.
    pub fn to_owned_value(&self) -> Value {
        match self {
            Self::Null(_) => Value::Null,
            Self::Text(s) => Value::Varchar((*s).to_string()),
            Self::Bytes(b) => Value::Bytes((*b).to_vec()),
            Self::U64(u) => match i64::try_from(*u) {
                Ok(i) => Value::Int64(i),
                Err(_) => Value::Decimal(Decimal::from(*u)),
            },
            Self::Value(vr) => match vr {
                ValueRef::Null => Value::Null,
                ValueRef::Bool(b) => Value::Bool(*b),
                ValueRef::Int64(i) => Value::Int64(*i),
                ValueRef::Float64(f) => Value::Float64(*f),
                ValueRef::Decimal(d) => Value::Decimal((*d).clone()),
                ValueRef::Text(s) => Value::Varchar((*s).to_string()),
                ValueRef::Bytes(b) => Value::Bytes((*b).to_vec()),
                ValueRef::Timestamp(t) => Value::Timestamp(*t),
                ValueRef::TimestampTz {
                    utc_micros,
                    offset_minutes,
                } => Value::TimestampTz {
                    utc_micros: *utc_micros,
                    offset_minutes: *offset_minutes,
                },
                ValueRef::Other(v) => (*v).clone(),
            },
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
impl ToParam for u64 {
    fn to_param(&self) -> Param<'_> {
        Param::U64(*self)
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

/// Statement reference accepting either raw SQL text or a [`Prepared`] handle (G19.A).
pub enum StatementRef<'a> {
    Sql(&'a str),
    Prepared(&'a Prepared),
}

/// Typed extraction from a borrowed cell value (G19.A/B).
pub trait FromCell<'r>: Sized {
    fn from_cell(value: ValueRef<'r>, desc: &ColumnMeta) -> Result<Self, DbError>;
}

impl<'r> FromCell<'r> for i64 {
    fn from_cell(value: ValueRef<'r>, desc: &ColumnMeta) -> Result<Self, DbError> {
        match value {
            ValueRef::Int64(i) => Ok(i),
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
            ValueRef::Int64(i) => u64::try_from(i).map_err(|_| {
                DbError::TypeMismatch(format!("column '{}' negative value {i} cannot convert to u64", desc.name))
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

    pub fn get_idx<T: FromCell<'r>>(&self, idx: usize) -> Result<T, DbError> {
        let desc = self
            .schema
            .get(idx)
            .ok_or_else(|| DbError::ColumnNotFound(format!("column ordinal {idx} out of bounds")))?;
        let val = self
            .values
            .get(idx)
            .ok_or_else(|| DbError::ColumnNotFound(format!("row value ordinal {idx} out of bounds")))?;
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

/// Lending cursor returning borrowed [`RowRef`] values without allocating per
/// cell and without unsafely implementing `Iterator` over a mutable buffer (G19.C/D).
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

/// Cardinality-checked scalar query helper: expects exactly 1 row and 1 column (G19.C).
pub fn query_scalar<T>(session: &mut Session, sql: &str, params: &[Value]) -> Result<T, DbError>
where
    for<'r> T: FromCell<'r>,
{
    let (schema, row) = crate::query_one(session, sql, params)?;
    if schema.len() != 1 {
        return Err(DbError::TypeMismatch(format!(
            "query_scalar expected 1 column, got {}",
            schema.len()
        )));
    }
    RowRef::new(&schema, &row.values).get_idx(0)
}

/// Cardinality-checked optional scalar helper: expects 0 or 1 row with 1 column (G19.C).
pub fn query_optional_scalar<T>(
    session: &mut Session,
    sql: &str,
    params: &[Value],
) -> Result<Option<T>, DbError>
where
    for<'r> T: FromCell<'r>,
{
    let (schema, row) = crate::query_optional(session, sql, params)?;
    let Some(row) = row else {
        return Ok(None);
    };
    if schema.len() != 1 {
        return Err(DbError::TypeMismatch(format!(
            "query_optional_scalar expected 1 column, got {}",
            schema.len()
        )));
    }
    RowRef::new(&schema, &row.values).get_idx(0).map(Some)
}
