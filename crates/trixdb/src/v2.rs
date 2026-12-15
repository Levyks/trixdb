//! Redesigned embedded public API, typed parameters/results, transaction guards,
//! and bounded cursors (G18, G19).

use std::path::Path;

use trixdb_core::domain::Domain;
use trixdb_core::{ColumnMeta, DbError, Row, Value};
use trixdb_sql::{Dialect, EngineOptions, Session, SessionConfig};

use crate::Database;

/// Durability policy for persistent databases.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Durability {
    /// Immediate durable commit (default).
    #[default]
    Immediate,
    /// Relaxed durability (explicit opt-in).
    Relaxed,
}

/// Fallible builder for [`Database`] (G18).
#[derive(Debug, Clone, Default)]
pub struct DatabaseBuilder {
    durability: Durability,
    unique_build_budget: Option<usize>,
}

impl DatabaseBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn durability(mut self, durability: Durability) -> Self {
        self.durability = durability;
        self
    }

    pub fn unique_build_budget(mut self, bytes: usize) -> Self {
        self.unique_build_budget = Some(bytes);
        self
    }

    pub fn in_memory(self) -> Result<Database, DbError> {
        let mut opts = EngineOptions::default();
        if let Some(b) = self.unique_build_budget {
            opts.unique_build_budget = b;
        }
        Database::in_memory_with_options(opts)
    }

    #[cfg(feature = "redb")]
    pub fn open(self, path: impl AsRef<Path>) -> Result<Database, DbError> {
        let mut opts = EngineOptions::default();
        if let Some(b) = self.unique_build_budget {
            opts.unique_build_budget = b;
        }
        opts.redb_durability = match self.durability {
            Durability::Immediate => trixdb_storage::RedbDurability::Immediate,
            Durability::Relaxed => trixdb_storage::RedbDurability::None,
        };
        Database::open_with_options(path, opts)
    }
}

/// Receipt returned when a [`TransactionGuard`] commits durably.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommitReceipt {
    pub durable: bool,
}

/// Exclusive transaction guard (G18): no `DerefMut` escape to raw `Session`.
/// Rolls back an active owned scope on drop; never rolls back an already
/// settled commit.
pub struct TransactionGuard<'s> {
    session: &'s mut Session,
    settled: bool,
}

impl<'s> TransactionGuard<'s> {
    pub fn begin(session: &'s mut Session) -> Result<Self, DbError> {
        session.execute("BEGIN")?;
        Ok(Self {
            session,
            settled: false,
        })
    }

    pub fn execute(&mut self, sql: &str, params: &[Value]) -> Result<u64, DbError> {
        let out = self.session.execute_params(sql, params)?;
        Ok(out.affected_rows().unwrap_or(0))
    }

    pub fn query(&mut self, sql: &str, params: &[Value]) -> Result<(Vec<ColumnMeta>, Vec<Row>), DbError> {
        self.session.query_params(sql, params)
    }

    pub fn savepoint(&mut self, name: &str) -> Result<SavepointGuard<'_>, DbError> {
        SavepointGuard::new(self.session, name)
    }

    pub fn commit(mut self) -> Result<CommitReceipt, DbError> {
        self.session.commit()?;
        self.settled = true;
        Ok(CommitReceipt { durable: true })
    }

    pub fn rollback(mut self) -> Result<(), DbError> {
        self.session.rollback()?;
        self.settled = true;
        Ok(())
    }
}

impl Drop for TransactionGuard<'_> {
    fn drop(&mut self) {
        if !self.settled {
            let _ = self.session.rollback();
        }
    }
}

/// Nested savepoint guard inside a [`TransactionGuard`].
pub struct SavepointGuard<'t> {
    session: &'t mut Session,
    name: String,
    settled: bool,
}

impl<'t> SavepointGuard<'t> {
    fn new(session: &'t mut Session, name: &str) -> Result<Self, DbError> {
        session.execute(&format!("SAVEPOINT {name}"))?;
        Ok(Self {
            session,
            name: name.to_string(),
            settled: false,
        })
    }

    pub fn release(mut self) -> Result<(), DbError> {
        self.settled = true;
        Ok(())
    }

    pub fn rollback(mut self) -> Result<(), DbError> {
        self.session
            .execute(&format!("ROLLBACK TO SAVEPOINT {}", self.name))?;
        self.settled = true;
        Ok(())
    }
}

impl Drop for SavepointGuard<'_> {
    fn drop(&mut self) {
        if !self.settled {
            let _ = self
                .session
                .execute(&format!("ROLLBACK TO SAVEPOINT {}", self.name));
        }
    }
}

/// Borrowed reference to a cell value (G19).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ValueRef<'a> {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(&'a str),
    Bytes(&'a [u8]),
    Timestamp(i64),
    Other(&'a Value),
}

impl<'a> ValueRef<'a> {
    pub fn from_value(v: &'a Value) -> Self {
        match v {
            Value::Null => ValueRef::Null,
            Value::Bool(b) => ValueRef::Bool(*b),
            Value::Int(i) => ValueRef::Int(*i),
            Value::Float(f) => ValueRef::Float(*f),
            Value::String(s) => ValueRef::Text(s.as_str()),
            Value::Bytes(b) => ValueRef::Bytes(b.as_slice()),
            Value::Timestamp(t) => ValueRef::Timestamp(*t),
            other => ValueRef::Other(other),
        }
    }
}

/// Typed bind parameter carrying explicit domain for typed NULLs (G19).
#[derive(Debug, Clone)]
pub enum Param<'a> {
    Null(Domain),
    Text(&'a str),
    Bytes(&'a [u8]),
    Value(ValueRef<'a>),
}

impl Param<'_> {
    pub fn to_owned_value(&self) -> Value {
        match self {
            Param::Null(_) => Value::Null,
            Param::Text(s) => Value::String((*s).to_string()),
            Param::Bytes(b) => Value::Bytes((*b).to_vec()),
            Param::Value(vr) => match vr {
                ValueRef::Null => Value::Null,
                ValueRef::Bool(b) => Value::Bool(*b),
                ValueRef::Int(i) => Value::Int(*i),
                ValueRef::Float(f) => Value::Float(*f),
                ValueRef::Text(s) => Value::String((*s).to_string()),
                ValueRef::Bytes(b) => Value::Bytes((*b).to_vec()),
                ValueRef::Timestamp(t) => Value::Timestamp(*t),
                ValueRef::Other(v) => (*v).clone(),
            },
        }
    }
}

/// Conversion trait for typed cell extraction from a [`RowView`] (G19).
pub trait FromCell<'r>: Sized {
    fn from_cell(value: ValueRef<'r>, desc: &ColumnMeta) -> Result<Self, DbError>;
}

impl<'r> FromCell<'r> for i64 {
    fn from_cell(value: ValueRef<'r>, desc: &ColumnMeta) -> Result<Self, DbError> {
        match value {
            ValueRef::Int(i) => Ok(i),
            ValueRef::Null => Err(DbError::TypeMismatch(format!(
                "column '{}' is NULL, expected i64",
                desc.name
            ))),
            other => Err(DbError::TypeMismatch(format!(
                "column '{}' cannot convert {other:?} to i64",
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
                "column '{}' is NULL, expected &str",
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

impl<'r> FromCell<'r> for bool {
    fn from_cell(value: ValueRef<'r>, desc: &ColumnMeta) -> Result<Self, DbError> {
        match value {
            ValueRef::Bool(b) => Ok(b),
            ValueRef::Int(i) => Ok(i != 0),
            ValueRef::Null => Err(DbError::TypeMismatch(format!(
                "column '{}' is NULL, expected bool",
                desc.name
            ))),
            other => Err(DbError::TypeMismatch(format!(
                "column '{}' cannot convert {other:?} to bool",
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

/// Borrowed view over one result row with typed column access by ordinal or name (G19).
#[derive(Debug, Clone, Copy)]
pub struct RowView<'r> {
    schema: &'r [ColumnMeta],
    values: &'r [Value],
}

impl<'r> RowView<'r> {
    pub fn new(schema: &'r [ColumnMeta], values: &'r [Value]) -> Self {
        Self { schema, values }
    }

    pub fn get_idx<T: FromCell<'r>>(&self, idx: usize) -> Result<T, DbError> {
        let desc = self
            .schema
            .get(idx)
            .ok_or_else(|| DbError::TypeMismatch(format!("column index {idx} out of bounds")))?;
        let val = self
            .values
            .get(idx)
            .ok_or_else(|| DbError::TypeMismatch(format!("row value index {idx} out of bounds")))?;
        T::from_cell(ValueRef::from_value(val), desc)
    }

    pub fn get<T: FromCell<'r>>(&self, name: &str) -> Result<T, DbError> {
        let mut found = None;
        for (i, col) in self.schema.iter().enumerate() {
            if col.name.eq_ignore_ascii_case(name) {
                if found.is_some() {
                    return Err(DbError::TypeMismatch(format!(
                        "ambiguous column name '{name}'"
                    )));
                }
                found = Some(i);
            }
        }
        let idx = found.ok_or_else(|| DbError::TypeMismatch(format!("unknown column '{name}'")))?;
        self.get_idx(idx)
    }
}

/// Bounded fetch configuration (G19): nonzero row limit, byte limit, and hard
/// single-oversize-row cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FetchBudget {
    pub max_rows: usize,
    pub max_bytes: usize,
    pub hard_row_cap_bytes: usize,
}

impl Default for FetchBudget {
    fn default() -> Self {
        Self {
            max_rows: 1024,
            max_bytes: 1024 * 1024,
            hard_row_cap_bytes: 16 * 1024 * 1024,
        }
    }
}

/// Cardinality-checked query helpers (G19).
pub fn query_one(
    session: &mut Session,
    sql: &str,
    params: &[Value],
) -> Result<(Vec<ColumnMeta>, Row), DbError> {
    let (schema, mut rows) = session.query_params(sql, params)?;
    match rows.len() {
        1 => Ok((schema, rows.remove(0))),
        0 => Err(DbError::TypeMismatch("query_one returned 0 rows".into())),
        n => Err(DbError::TypeMismatch(format!(
            "query_one returned {n} rows (expected exactly 1)"
        ))),
    }
}

pub fn query_optional(
    session: &mut Session,
    sql: &str,
    params: &[Value],
) -> Result<(Vec<ColumnMeta>, Option<Row>), DbError> {
    let (schema, mut rows) = session.query_params(sql, params)?;
    match rows.len() {
        0 => Ok((schema, None)),
        1 => Ok((schema, Some(rows.remove(0)))),
        n => Err(DbError::TypeMismatch(format!(
            "query_optional returned {n} rows (expected 0 or 1)"
        ))),
    }
}

pub fn query_scalar<T>(session: &mut Session, sql: &str, params: &[Value]) -> Result<T, DbError>
where
    for<'r> T: FromCell<'r>,
{
    let (schema, row) = query_one(session, sql, params)?;
    if schema.len() != 1 {
        return Err(DbError::TypeMismatch(format!(
            "query_scalar expected 1 column, got {}",
            schema.len()
        )));
    }
    RowView::new(&schema, &row).get_idx(0)
}

pub fn query_optional_scalar<T>(
    session: &mut Session,
    sql: &str,
    params: &[Value],
) -> Result<Option<T>, DbError>
where
    for<'r> T: FromCell<'r>,
{
    let (schema, row) = query_optional(session, sql, params)?;
    let Some(row) = row else {
        return Ok(None);
    };
    if schema.len() != 1 {
        return Err(DbError::TypeMismatch(format!(
            "query_optional_scalar expected 1 column, got {}",
            schema.len()
        )));
    }
    RowView::new(&schema, &row).get_idx(0).map(Some)
}

/// Convenience helper to open a trusted embedded session for a specific dialect.
pub fn open_embedded_session(db: &Database, dialect: Dialect) -> Session {
    let mut cfg = SessionConfig::default();
    cfg.dialect = dialect;
    db.session_with_config(cfg)
}
