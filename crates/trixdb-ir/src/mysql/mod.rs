//! The MySQL evaluator: the types MySQL gives expressions, its implicit
//! conversions with their warnings, and its operators and functions.
//!
//! The frontend resolves every call once and stores the result type in it. A
//! call converts its arguments itself, from the type of the argument node, so
//! a tree needs no conversion nodes. What a statement changes about evaluation
//! (SQL mode, time zone, the place warnings go) is its [`Env`].

mod aggregate;
mod cipher;
mod compare;
pub mod convert;
mod crypto;
mod eval;
mod fulltext;
mod func;
mod geometry;
mod json;
mod json_funcs;
mod locales;
mod regex;
mod store;
mod strings;
pub mod temporal;
mod times;
mod xml;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use trixdb_core::{CharsetId, CollationId, DataType, DbError, Value};

use crate::expr::{AggregateFunc, ExprKind, ExprRef, KeepInner, ScalarFunc};

pub use aggregate::{Accumulator, AggregateKind, result_type as aggregate_type};
pub use cipher::BlockMode;
pub use compare::{CompareMode, aggregate_collation, common_mode, compare, compare_mode};
pub use convert::{decimal_text, double_text, float_text};
pub use eval::eval;
pub use fulltext::{FulltextCorpus, FulltextSource};
pub use func::{
    Call, Context, Func, MatchMode, Signature, common_type, concat_type, function, function_names,
    result_type,
};
pub use geometry::result_type as geometry_type;
pub use json::{Json, json_text};
pub use json_funcs::{JsonTableColumn, JsonTablePlan, json_table};
pub use store::{Target, assign, implicit_default};
pub(crate) use strings::replacement_size;
pub use times::format_type;

pub use trixdb_core::SqlModes;

/// Decimals of a floating-point value that shows as many as it needs.
pub const NOT_FIXED: u8 = 31;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// The type of a bare `NULL`.
    Null,
    Int,
    Year,
    Bit,
    Decimal,
    Float,
    Double,
    /// Character text, or bytes when the collation is `binary`.
    Str,
    Date,
    DateTime,
    Time,
    Json,
    Enum,
    Set,
    Geometry,
}

/// Coercibility: whose collation wins when two texts meet, lowest first.
pub mod coercibility {
    pub const EXPLICIT: u8 = 0;
    pub const NONE: u8 = 1;
    pub const IMPLICIT: u8 = 2;
    pub const SYSTEM: u8 = 3;
    pub const LITERAL: u8 = 4;
    pub const NUMERIC: u8 = 5;
    pub const IGNORABLE: u8 = 6;
}

/// The type MySQL gives an expression.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ty {
    pub class: Class,
    pub unsigned: bool,
    /// Widest text in characters, digits of a number included.
    pub len: u32,
    pub dec: u8,
    pub collation: CollationId,
    pub coercibility: u8,
}

impl Ty {
    const fn new(class: Class, len: u32, dec: u8) -> Self {
        Self {
            class,
            unsigned: false,
            len,
            dec,
            collation: CollationId::UTF8MB4_0900_AI_CI,
            coercibility: coercibility::NUMERIC,
        }
    }

    pub const NULL: Self = Self {
        collation: CollationId::BINARY,
        coercibility: coercibility::IGNORABLE,
        ..Self::new(Class::Null, 0, 0)
    };
    pub const INT: Self = Self::new(Class::Int, 21, 0);
    pub const BOOL: Self = Self::new(Class::Int, 1, 0);
    pub const UINT: Self = Self {
        unsigned: true,
        ..Self::INT
    };
    pub const DOUBLE: Self = Self::new(Class::Double, 23, NOT_FIXED);
    pub const DATE: Self = Self::new(Class::Date, 10, 0);
    pub const JSON: Self = Self {
        collation: CollationId::UTF8MB4_BIN,
        coercibility: coercibility::IMPLICIT,
        ..Self::new(Class::Json, u32::MAX, 0)
    };
    pub const GEOMETRY: Self = Self {
        collation: CollationId::BINARY,
        ..Self::new(Class::Geometry, u32::MAX, 0)
    };

    pub const fn int(len: u32) -> Self {
        Self::new(Class::Int, len, 0)
    }

    pub const fn datetime(dec: u8) -> Self {
        Self::new(
            Class::DateTime,
            if dec == 0 { 19 } else { 20 + dec as u32 },
            dec,
        )
    }

    pub const fn time(dec: u8) -> Self {
        Self::new(
            Class::Time,
            if dec == 0 { 10 } else { 11 + dec as u32 },
            dec,
        )
    }

    /// A decimal of `digits` digits, `dec` of them after the point.
    pub fn decimal(digits: u32, dec: u8) -> Self {
        let digits = digits.clamp(1, 65);
        Self::new(Class::Decimal, digits + 1 + u32::from(dec > 0), dec.min(30))
    }

    pub const fn text(len: u32, collation: CollationId, coercibility: u8) -> Self {
        Self {
            collation,
            coercibility,
            ..Self::new(Class::Str, len, NOT_FIXED)
        }
    }

    pub const fn binary(len: u32) -> Self {
        Self::text(len, CollationId::BINARY, coercibility::IMPLICIT)
    }

    /// Digits of a decimal or integer.
    pub fn digits(&self) -> u32 {
        match self.class {
            Class::Decimal => self.len - 1 - u32::from(self.dec > 0),
            Class::Int => self.len.saturating_sub(u32::from(!self.unsigned)).max(1),
            Class::Year => 4,
            Class::Bit => self.len.div_ceil(3).max(1),
            _ => self.len,
        }
    }

    pub fn is_binary_text(&self) -> bool {
        self.class == Class::Str && self.collation == CollationId::BINARY
    }

    /// Whether values are character strings, members of an ENUM included.
    pub fn is_textual(&self) -> bool {
        matches!(self.class, Class::Str | Class::Enum | Class::Set)
    }

    pub fn is_temporal(&self) -> bool {
        matches!(self.class, Class::Date | Class::DateTime | Class::Time)
    }

    pub fn is_exact(&self) -> bool {
        matches!(
            self.class,
            Class::Int | Class::Year | Class::Bit | Class::Decimal
        )
    }

    /// Decimals this type has when read as an exact number.
    pub fn exact_decimals(&self) -> u8 {
        match self.class {
            Class::Decimal | Class::DateTime | Class::Time => self.dec,
            _ => 0,
        }
    }

    pub fn charset(&self) -> CharsetId {
        self.collation.charset()
    }

    /// The engine type a value of this type is described and stored with.
    pub fn data_type(&self) -> DataType {
        match self.class {
            Class::Null => DataType::Varchar { max_len: None },
            Class::Int if self.unsigned => DataType::Unsigned { bits: 64 },
            Class::Int => DataType::Int64,
            Class::Year => DataType::Year,
            Class::Bit => DataType::Bit {
                bits: self.len.clamp(1, 64) as u8,
            },
            Class::Decimal => DataType::Decimal {
                precision: Some(self.digits().min(65) as u8),
                scale: Some(self.dec as i8),
            },
            Class::Float => DataType::Float32,
            Class::Double => DataType::Float64,
            Class::Str if self.collation == CollationId::BINARY => DataType::Bytes,
            Class::Str | Class::Enum | Class::Set => DataType::Collated {
                max_len: (self.len != u32::MAX).then_some(self.len),
                collation: self.collation,
            },
            Class::Date => DataType::DateOnly,
            Class::DateTime => DataType::Timestamp {
                precision: self.dec.min(6),
            },
            Class::Time => DataType::Time {
                precision: self.dec.min(6),
            },
            Class::Json => DataType::Json,
            Class::Geometry => DataType::Geometry {
                shape: trixdb_core::GeometryShape::Any,
                srid: None,
            },
        }
    }

    /// The type of a column.
    pub fn of_column(data_type: &DataType, declared: &str) -> Self {
        let implicit = |ty: Self| Self {
            coercibility: coercibility::IMPLICIT,
            ..ty
        };
        match data_type {
            DataType::Int64 | DataType::Unsigned { .. } => {
                let unsigned = matches!(data_type, DataType::Unsigned { .. });
                let base = declared.split(['(', ' ']).next().unwrap_or("");
                let (signed_len, unsigned_len) = match base {
                    "tinyint" if declared.starts_with("tinyint(1)") => (1, 1),
                    "tinyint" => (4, 3),
                    "smallint" => (6, 5),
                    "mediumint" => (9, 8),
                    "int" => (11, 10),
                    _ => (20, 20),
                };
                Self {
                    unsigned,
                    ..Self::int(if unsigned { unsigned_len } else { signed_len })
                }
            }
            DataType::Bool => Self::BOOL,
            DataType::Year => Self {
                unsigned: true,
                ..Self::new(Class::Year, 4, 0)
            },
            DataType::Bit { bits } => Self {
                unsigned: true,
                ..Self::new(Class::Bit, u32::from(*bits), 0)
            },
            DataType::Decimal { precision, scale } => {
                let decimal = Self::decimal(
                    u32::from(precision.unwrap_or(38)),
                    scale.map_or(0, |scale| scale.max(0) as u8),
                );
                if precision.is_none() && scale.is_none() {
                    Self {
                        dec: NOT_FIXED,
                        ..decimal
                    }
                } else {
                    decimal
                }
            }
            DataType::Float32 => Self::new(Class::Float, 12, NOT_FIXED),
            DataType::Float64 => Self::new(Class::Double, 22, NOT_FIXED),
            DataType::Varchar { max_len } => implicit(Self::text(
                max_len.unwrap_or(u32::MAX),
                CollationId::UTF8MB4_0900_AI_CI,
                coercibility::IMPLICIT,
            )),
            DataType::Collated { max_len, collation } => implicit(Self::text(
                max_len.unwrap_or(u32::MAX),
                *collation,
                coercibility::IMPLICIT,
            )),
            DataType::Bytes | DataType::Blob => Self::binary(
                declared
                    .split(['(', ')'])
                    .nth(1)
                    .and_then(|len| len.parse().ok())
                    .unwrap_or(u32::MAX),
            ),
            // Oracle DATE has a time component when observed by MySQL.
            DataType::Date => Self::datetime(0),
            DataType::DateOnly => Self::DATE,
            DataType::Timestamp { precision }
            | DataType::TimestampTz { precision }
            | DataType::TimestampLtz { precision } => Self::datetime((*precision).min(6)),
            DataType::Time { precision } => Self::time((*precision).min(6)),
            DataType::Json => Self::JSON,
            DataType::Enum { members } => Self {
                class: Class::Enum,
                ..implicit(Self::text(
                    members.iter().map(|m| m.chars().count()).max().unwrap_or(0) as u32,
                    CollationId::UTF8MB4_0900_AI_CI,
                    coercibility::IMPLICIT,
                ))
            },
            DataType::Set { members } => Self {
                class: Class::Set,
                ..implicit(Self::text(
                    members.iter().map(|m| m.chars().count() + 1).sum::<usize>() as u32,
                    CollationId::UTF8MB4_0900_AI_CI,
                    coercibility::IMPLICIT,
                ))
            },
            DataType::Geometry { .. } => Self::GEOMETRY,
            // Columns another dialect declared.
            DataType::Text(text) => implicit(Self::text(
                text.max_len.unwrap_or(u32::MAX),
                CollationId::UTF8MB4_0900_AI_CI,
                coercibility::IMPLICIT,
            )),
            DataType::RowId { .. } => implicit(Self::text(
                4000,
                CollationId::UTF8MB4_0900_AI_CI,
                coercibility::IMPLICIT,
            )),
            DataType::BinaryDecimal { .. } => Self::decimal(38, 30),
            DataType::Raw { max_len } => Self::binary(*max_len),
            DataType::LongRaw => Self::binary(u32::MAX),
            DataType::Uuid | DataType::IntervalYm { .. } | DataType::IntervalDs { .. } => implicit(
                Self::text(36, CollationId::UTF8MB4_0900_AI_CI, coercibility::IMPLICIT),
            ),
        }
    }

    /// The type of a constant.
    pub fn of_value(value: &Value) -> Self {
        match value {
            Value::Null => Self::NULL,
            Value::Bool(_) => Self::BOOL,
            Value::Int64(v) => Self::int(v.unsigned_abs().checked_ilog10().unwrap_or(0) + 2),
            Value::Float64(_) => Self::DOUBLE,
            Value::Decimal(number) => {
                let scale = number.scale() as u8;
                let digits = number.adjusted().max(0) as u32 + u32::from(scale);
                if scale == 0 && digits <= 20 {
                    return Self {
                        unsigned: true,
                        ..Self::int(digits)
                    };
                }
                Self::decimal(digits.max(1), scale)
            }
            Value::Varchar(text) => Self::text(
                text.chars().count() as u32,
                CollationId::UTF8MB4_0900_AI_CI,
                coercibility::LITERAL,
            ),
            Value::Timestamp(micros) => {
                Self::datetime(if micros % temporal::SECOND == 0 { 0 } else { 6 })
            }
            Value::TimestampTz { .. } => Self::datetime(6),
            Value::Bytes(bytes) => Self {
                coercibility: coercibility::LITERAL,
                ..Self::binary(bytes.len() as u32)
            },
            Value::Time(micros) => Self::time(if micros % temporal::SECOND == 0 { 0 } else { 6 }),
            Value::IntervalYm(_) | Value::IntervalDs(_) | Value::Uuid(_) => {
                Self::text(36, CollationId::UTF8MB4_0900_AI_CI, coercibility::LITERAL)
            }
        }
    }

    /// The type of a bound expression.
    pub fn of(expr: ExprRef<'_>) -> Self {
        match expr.node() {
            ExprKind::Literal(value) => Self::of_value(value),
            ExprKind::Scalar {
                func: ScalarFunc::MySql(call),
                ..
            } => call.ty,
            ExprKind::Column {
                data_type,
                declared,
                ..
            } => Self::of_column(data_type, declared),
            ExprKind::Binary { .. }
            | ExprKind::IsNull { .. }
            | ExprKind::IsBool { .. }
            | ExprKind::Between { .. }
            | ExprKind::InList { .. }
            | ExprKind::InSubquery { .. }
            | ExprKind::Like { .. } => Self::BOOL,
            ExprKind::Aggregate(spec) => match &spec.func {
                AggregateFunc::MySql(_, ty) => *ty,
                AggregateFunc::Count
                | AggregateFunc::Keep {
                    inner: KeepInner::Count,
                    ..
                } => Self::int(21),
                _ => Self::of_column(&expr.data_type(), ""),
            },
            _ => Self::of_column(&expr.data_type(), ""),
        }
    }
}

/// How bad an entry of the diagnostics area is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Note,
    Warning,
    Error,
}

impl Level {
    pub fn name(self) -> &'static str {
        match self {
            Self::Note => "Note",
            Self::Warning => "Warning",
            Self::Error => "Error",
        }
    }
}

/// An entry of the diagnostics area. The frontend that shows it chooses the
/// number and wording of an error that brings none.
#[derive(Debug, Clone)]
pub struct Condition {
    pub level: Level,
    pub error: DbError,
}

impl PartialEq for Condition {
    fn eq(&self, other: &Self) -> bool {
        self.level == other.level && self.error.to_string() == other.error.to_string()
    }
}

impl Condition {
    pub fn new(level: Level, code: u16, message: impl Into<String>) -> Self {
        Self {
            level,
            error: error(code, message),
        }
    }

    /// The number the error brings.
    pub fn code(&self) -> Option<u16> {
        match &self.error {
            DbError::Evaluator(fault) if fault.vendor == trixdb_core::Vendor::Mysql => {
                Some(fault.code)
            }
            _ => None,
        }
    }
}

impl PartialEq for Diagnostics {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other) || self.entries() == other.entries()
    }
}

/// The conditions a statement raised. The count goes on when the list is full.
#[derive(Debug, Default)]
pub struct Diagnostics {
    entries: Mutex<Vec<Condition>>,
    total: AtomicU64,
    errors: AtomicU64,
    limits: Limits,
    /// The argument of the last `LAST_INSERT_ID(value)`.
    insert_id: Mutex<Option<u64>>,
}

/// What a diagnostics area keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// `max_error_count`.
    pub entries: usize,
    /// `sql_notes`.
    pub notes: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            entries: 1024,
            notes: true,
        }
    }
}

impl Diagnostics {
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            ..Self::default()
        }
    }

    pub fn set_insert_id(&self, id: u64) {
        *self.insert_id.lock().unwrap_or_else(|e| e.into_inner()) = Some(id);
    }

    pub fn insert_id(&self) -> Option<u64> {
        *self.insert_id.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn push(&self, condition: Condition) {
        if condition.level == Level::Note && !self.limits.notes {
            return;
        }
        self.total.fetch_add(1, Ordering::Relaxed);
        if condition.level == Level::Error {
            self.errors.fetch_add(1, Ordering::Relaxed);
        }
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if entries.len() < self.limits.entries {
            entries.push(condition);
        }
    }

    pub fn entries(&self) -> Vec<Condition> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn total(&self) -> u64 {
        self.total.load(Ordering::Relaxed)
    }

    pub fn errors(&self) -> u64 {
        self.errors.load(Ordering::Relaxed)
    }

    /// Hold `conditions` in place of what is there.
    pub fn replace(&self, conditions: Vec<Condition>) {
        self.truncate(0);
        for condition in conditions {
            self.push(condition);
        }
    }

    /// Forget everything but the first `keep` conditions.
    pub fn truncate(&self, keep: u64) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.truncate(keep as usize);
        let errors = entries
            .iter()
            .filter(|entry| entry.level == Level::Error)
            .count() as u64;
        self.total.store(keep, Ordering::Relaxed);
        self.errors.store(errors, Ordering::Relaxed);
    }
}

/// The time zone of a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Zone {
    /// Minutes east of UTC.
    Offset(i16),
    Region(String),
}

/// The zone `text` names, as `time_zone` takes it.
pub fn parse_zone(text: &str) -> Option<Zone> {
    match crate::zone::zone_offset(text) {
        Some(minutes) => (minutes > -14 * 60).then_some(Zone::Offset(minutes)),
        None => crate::zone::region_named(text).map(|name| Zone::Region(name.to_string())),
    }
}

/// The spelling of the locale `name`, written in any case.
pub fn locale_name(name: &str) -> Option<&'static str> {
    locales::LOCALES
        .iter()
        .map(|locale| locale.0)
        .find(|known| known.eq_ignore_ascii_case(name))
}

/// The session settings evaluation and binding read.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub modes: SqlModes,
    /// The character set statements arrive in.
    pub client: CharsetId,
    /// The collation of literals, whose character set is the connection's.
    pub connection_collation: CollationId,
    /// The character set results leave in; `None` leaves them as they are.
    pub results: Option<CharsetId>,
    pub div_precision_increment: u8,
    pub group_concat_max_len: u64,
    pub max_allowed_packet: u64,
    pub default_week_format: i64,
    pub cte_max_recursion_depth: u64,
    /// `max_sp_recursion_depth`: how many nested MySQL stored calls may
    /// recurse into the same routine.
    pub max_sp_recursion_depth: u64,
    /// `lc_time_names`.
    pub lc_time_names: String,
    /// `block_encryption_mode`.
    pub block_mode: BlockMode,
    /// What a statement's diagnostics area keeps.
    pub limits: Limits,
    /// `sql_select_limit`, when one is set.
    pub select_limit: Option<u64>,
    /// `sql_safe_updates`.
    pub safe_updates: bool,
    pub foreign_key_checks: bool,
    /// `auto_increment_increment`.
    pub auto_increment_increment: i64,
    /// `auto_increment_offset`.
    pub auto_increment_offset: i64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            modes: SqlModes::DEFAULT,
            client: CharsetId::UTF8MB4,
            connection_collation: CollationId::UTF8MB4_0900_AI_CI,
            results: Some(CharsetId::UTF8MB4),
            div_precision_increment: 4,
            group_concat_max_len: 1024,
            max_allowed_packet: 67_108_864,
            default_week_format: 0,
            cte_max_recursion_depth: 1000,
            max_sp_recursion_depth: 0,
            lc_time_names: "en_US".to_string(),
            block_mode: BlockMode::DEFAULT,
            limits: Limits::default(),
            select_limit: None,
            safe_updates: false,
            foreign_key_checks: true,
            auto_increment_increment: 1,
            auto_increment_offset: 1,
        }
    }
}

/// User variables (`@name`) by lower-case name.
#[derive(Debug, Default)]
pub struct UserVariables(Mutex<std::collections::BTreeMap<String, (Value, Ty)>>);

impl PartialEq for UserVariables {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other) || *self.lock() == *other.lock()
    }
}

impl UserVariables {
    fn lock(&self) -> std::sync::MutexGuard<'_, std::collections::BTreeMap<String, (Value, Ty)>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The value and type of `name`; NULL when never assigned.
    pub fn get(&self, name: &str) -> (Value, Ty) {
        self.lock()
            .get(&name.to_lowercase())
            .cloned()
            .unwrap_or((Value::Null, Ty::NULL))
    }

    pub fn set(&self, name: &str, value: Value, ty: Ty) {
        let key = name.to_lowercase();
        let mut map = self.lock();
        // Assigning a bare NULL keeps the type the variable already had;
        // an explicit conversion (an OUT parameter, say) carries its own.
        let ty = if value.is_null() && ty.class == Class::Null {
            map.get(&key).map_or(ty, |(_, known)| *known)
        } else {
            ty
        };
        map.insert(key, (value, ty));
    }

    /// Give a variable that has no value yet the type it is about to get.
    pub fn declare(&self, name: &str, ty: Ty) {
        self.lock()
            .entry(name.to_lowercase())
            .or_insert((Value::Null, ty));
    }

    pub fn clear(&self) {
        self.lock().clear();
    }

    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }
}

// Named locks belong to a connection, independently of its transactions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamedLockOp {
    Acquire,
    Release,
    IsFree,
    IsUsed,
    ReleaseAll,
}

pub trait NamedLockService: Send + Sync {
    fn set_connection_id(&self, id: u64);
    fn close(&self);
    fn execute(
        &self,
        op: NamedLockOp,
        name: Option<&str>,
        timeout: f64,
        cancel: &trixdb_core::cancel::Cancel,
    ) -> Result<Value, DbError>;
}

/// Session service shared by statement environments and their cursors.
#[derive(Clone, Default)]
pub struct NamedLocks(pub Option<Arc<dyn NamedLockService>>);

impl std::fmt::Debug for NamedLocks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NamedLocks")
    }
}

impl PartialEq for NamedLocks {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        }
    }
}
/// What evaluation reads from the statement it belongs to.
#[derive(Debug)]
pub struct Env {
    pub settings: Arc<Settings>,
    pub zone: Zone,
    /// The statement clock in UTC.
    pub clock: i64,
    /// Stops functions that wait.
    pub cancel: trixdb_core::cancel::Cancel,
    pub diagnostics: Arc<Diagnostics>,
    /// A conversion that loses data stops the statement: a write under a
    /// strict mode without `IGNORE`.
    strict_write: AtomicBool,
    /// The row a write is at, from one.
    row: AtomicU64,
    /// The session's user variables, which a statement may assign.
    pub variables: Arc<UserVariables>,
    pub named_locks: NamedLocks,
    /// Generators of `RAND(seed)`, by the place of the call's node.
    seeded: Mutex<std::collections::HashMap<usize, eval::SeededRandom>>,
    /// Statement-snapshot access for FULLTEXT indexes.
    fulltext: OnceLock<Arc<dyn FulltextSource>>,
}

impl std::ops::Deref for Env {
    type Target = Settings;

    fn deref(&self) -> &Settings {
        &self.settings
    }
}

/// The conditions a strict write reports as errors.
fn escalates(code: u16) -> bool {
    matches!(
        code,
        1048 | 1260
            | 1261
            | 1262
            | 1263
            | 1264
            | 1265
            | 1292
            | 1364
            | 1365
            | 1366
            | 1369
            | 1406
            | 1411
            | 1441
            | 3020
    )
}

impl Env {
    pub fn new(
        settings: Arc<Settings>,
        zone: Zone,
        clock: i64,
        diagnostics: Arc<Diagnostics>,
        variables: Arc<UserVariables>,
    ) -> Self {
        Self {
            settings,
            zone,
            clock,
            cancel: trixdb_core::cancel::Cancel::never(),
            diagnostics,
            strict_write: AtomicBool::new(false),
            row: AtomicU64::new(1),
            variables,
            named_locks: NamedLocks::default(),
            seeded: Mutex::default(),
            fulltext: OnceLock::new(),
        }
    }

    /// Give this statement's expressions access to the rows of FULLTEXT
    /// indexes through the statement snapshot. Idempotent for one execution.
    pub fn install_fulltext_source(&self, source: impl FnOnce() -> Arc<dyn FulltextSource>) {
        if self.fulltext.get().is_none() {
            let _ = self.fulltext.set(source());
        }
    }

    pub fn fulltext_source(&self) -> Option<&Arc<dyn FulltextSource>> {
        self.fulltext.get()
    }

    /// The same settings and clock with warnings that go nowhere.
    fn quiet(&self) -> Self {
        Self::new(
            Arc::clone(&self.settings),
            self.zone.clone(),
            self.clock,
            Arc::default(),
            Arc::default(),
        )
    }

    /// The environment of an expression evaluated outside any statement. Its
    /// warnings go nowhere.
    pub fn detached() -> &'static Self {
        static DETACHED: std::sync::OnceLock<Env> = std::sync::OnceLock::new();
        DETACHED.get_or_init(|| {
            Self::new(
                Arc::default(),
                Zone::Offset(0),
                0,
                Arc::new(Diagnostics::default()),
                Arc::default(),
            )
        })
    }

    pub fn set_strict_write(&self, strict: bool) {
        self.strict_write.store(strict, Ordering::Relaxed);
    }

    pub fn strict_write(&self) -> bool {
        self.strict_write.load(Ordering::Relaxed)
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    pub fn set_row(&self, row: u64) {
        self.row.store(row, Ordering::Relaxed);
    }

    pub fn row(&self) -> u64 {
        self.row.load(Ordering::Relaxed)
    }

    /// Record a warning, or fail with it in a strict write.
    pub fn warn(&self, code: u16, message: impl Into<String>) -> Result<(), DbError> {
        let message = message.into();
        if escalates(code) && self.strict_write() {
            return Err(error(code, message));
        }
        self.diagnostics
            .push(Condition::new(Level::Warning, code, message));
        Ok(())
    }

    /// Record a warning that stays one in a strict write.
    pub fn note(&self, level: Level, code: u16, message: impl Into<String>) {
        self.diagnostics.push(Condition::new(level, code, message));
    }

    /// The session zone's offset in seconds at an instant.
    pub fn offset_at(&self, utc_micros: i64) -> i64 {
        match &self.zone {
            Zone::Offset(minutes) => i64::from(*minutes) * 60,
            Zone::Region(name) => crate::zone::region_offset_seconds(name, utc_micros).unwrap_or(0),
        }
    }

    /// An instant as the session reads it.
    pub fn to_local(&self, utc_micros: i64) -> i64 {
        utc_micros + self.offset_at(utc_micros) * temporal::SECOND
    }

    /// The instant of a local reading, and whether the zone skipped it.
    pub fn to_utc(&self, local_micros: i64) -> (i64, bool) {
        match &self.zone {
            Zone::Offset(minutes) => (
                local_micros - i64::from(*minutes) * 60 * temporal::SECOND,
                false,
            ),
            Zone::Region(name) => crate::zone::region_to_utc(name, local_micros),
        }
    }

    /// Midnight of the statement's day in the session zone.
    pub fn today(&self) -> i64 {
        let local = self.to_local(self.clock);
        local - local.rem_euclid(temporal::DAY)
    }
}

pub(crate) fn error(code: u16, message: impl Into<String>) -> DbError {
    DbError::Evaluator(trixdb_core::EvaluatorFault {
        vendor: trixdb_core::Vendor::Mysql,
        code,
        message: message.into(),
    })
}

/// `ER_WRONG_ARGUMENTS`.
pub(crate) fn wrong_arguments(name: &str) -> DbError {
    error(1210, format!("Incorrect arguments to {name}"))
}

/// `ER_STD_INVALID_ARGUMENT` and its kin for an incorrect value.
pub(crate) fn incorrect_value(kind: &str, value: &str, function: &str) -> DbError {
    error(
        1411,
        format!("Incorrect {kind} value: '{value}' for function {function}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_strict_write_turns_a_lossy_conversion_into_an_error() {
        let diagnostics = Arc::new(Diagnostics::default());
        let env = Env::new(
            Arc::default(),
            Zone::Offset(0),
            0,
            Arc::clone(&diagnostics),
            Arc::default(),
        );
        env.warn(1292, "kept").unwrap();
        env.set_strict_write(true);
        assert!(env.warn(1292, "raised").is_err());
        env.warn(1681, "kept too").unwrap();
        assert_eq!(diagnostics.total(), 2);
    }
}
