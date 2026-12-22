//! Parser-free bound expressions, operator specs and access specs shared across `trixdb-sql` (G08, G15, G16).
//!
//! Enforced acyclic boundary: the only workspace dependency is `trixdb-core`.
//! Zero `trixdb-syntax`, zero `trixdb-storage`, zero async runtime, zero session refs.
//!
//! Everything defined here is used by production code. Operators are closed
//! enums: the single parser-to-IR conversion lives in expression binding, which
//! rejects any operator the engine cannot evaluate.

pub mod access;
pub mod controls;
pub mod dialect;
pub mod expr;
pub mod json_spec;
mod json_text;
pub mod like;
pub mod mysql;
pub mod scope;
pub mod spec;
pub mod spill;
pub mod table_function;
pub mod value;
pub mod zone;
pub use scope::{FulltextIndexScope, Scope, ScopeColumn};
pub use spill::SpillPolicy;

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use trixdb_core::{DataType, DbError, Dialect, Row, Value};

/// Binary operators the engine evaluates. Comparisons and boolean connectives
/// are included; anything else is rejected when the expression is bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BinaryOp {
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    And,
    Or,
    Plus,
    Minus,
    Multiply,
    Divide,
    Modulo,
    /// `||` (Oracle concatenation).
    StringConcat,
}

impl BinaryOp {
    /// The comparison this operator performs, when it is one.
    pub fn comparison(self) -> Option<CompareOp> {
        Some(match self {
            Self::Eq => CompareOp::Eq,
            Self::NotEq => CompareOp::NotEq,
            Self::Lt => CompareOp::Lt,
            Self::LtEq => CompareOp::LtEq,
            Self::Gt => CompareOp::Gt,
            Self::GtEq => CompareOp::GtEq,
            _ => return None,
        })
    }

    pub fn is_comparison(self) -> bool {
        self.comparison().is_some()
    }
}

impl From<CompareOp> for BinaryOp {
    fn from(op: CompareOp) -> Self {
        match op {
            CompareOp::Eq => Self::Eq,
            CompareOp::NotEq => Self::NotEq,
            CompareOp::Lt => Self::Lt,
            CompareOp::LtEq => Self::LtEq,
            CompareOp::Gt => Self::Gt,
            CompareOp::GtEq => Self::GtEq,
        }
    }
}

/// Unary operators the engine evaluates (`!` is bound as `Not`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum UnaryOp {
    Plus,
    Minus,
    Not,
}

/// The six SQL comparison operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CompareOp {
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
}

impl CompareOp {
    /// This comparison as a binary operator.
    pub fn binary(self) -> BinaryOp {
        match self {
            Self::Eq => BinaryOp::Eq,
            Self::NotEq => BinaryOp::NotEq,
            Self::Lt => BinaryOp::Lt,
            Self::LtEq => BinaryOp::LtEq,
            Self::Gt => BinaryOp::Gt,
            Self::GtEq => BinaryOp::GtEq,
        }
    }

    /// The operator with its operands swapped: `a < b` is `b > a`.
    pub fn flip(self) -> Self {
        match self {
            Self::Eq => Self::Eq,
            Self::NotEq => Self::NotEq,
            Self::Lt => Self::Gt,
            Self::LtEq => Self::GtEq,
            Self::Gt => Self::Lt,
            Self::GtEq => Self::LtEq,
        }
    }

    /// Whether `left <op> right` holds given `left.cmp(right)`.
    pub fn holds(self, ordering: std::cmp::Ordering) -> bool {
        use std::cmp::Ordering;
        match self {
            Self::Eq => ordering == Ordering::Equal,
            Self::NotEq => ordering != Ordering::Equal,
            Self::Lt => ordering == Ordering::Less,
            Self::LtEq => ordering != Ordering::Greater,
            Self::Gt => ordering == Ordering::Greater,
            Self::GtEq => ordering != Ordering::Less,
        }
    }
}

/// A comparison of one value with every row of a subquery. `IN` is
/// `= ANY`, `NOT IN` its negation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Quantified {
    pub op: CompareOp,
    /// `ALL` rather than `ANY`.
    pub all: bool,
}

impl Quantified {
    pub const IN: Self = Self {
        op: CompareOp::Eq,
        all: false,
    };

    /// The truth of the comparison, given how the value orders against each
    /// row; `None` orders against NULL.
    pub fn holds(
        self,
        orderings: impl IntoIterator<Item = Result<Option<std::cmp::Ordering>, trixdb_core::DbError>>,
    ) -> Result<Option<bool>, trixdb_core::DbError> {
        let mut unknown = false;
        for ordering in orderings {
            match ordering? {
                // One row settles it: a match for ANY, a mismatch for ALL.
                Some(ordering) if self.op.holds(ordering) != self.all => {
                    return Ok(Some(!self.all));
                }
                Some(_) => {}
                None => unknown = true,
            }
        }
        Ok((!unknown).then_some(self.all))
    }
}

/// Where NULLs sort relative to non-NULL values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NullPlacement {
    First,
    Last,
}

/// Security frame operations a parser-free plan host needs while binding and
/// opening a plan. Implemented by the engine's rights context; the planner
/// names only this parser-free port so it never depends on the security module.
pub trait PlanRights: Send + Sync + std::fmt::Debug {
    /// The context of code owned by `owner` run from this one.
    fn definer(&self, owner: &str, owner_id: u64) -> std::sync::Arc<dyn PlanRights>;
    /// Verify a view's persisted owner still exists before running its body
    /// with [`Self::definer`].
    fn check_view_owner(&self, schema: &str, owner_id: u64) -> Result<(), trixdb_core::DbError>;
    /// Record the stored-definition frame a failure came from.
    fn note_origin(&self, frame: trixdb_core::DefinitionFrame);
    /// Recover the concrete engine context for runtime operations that need it.
    fn as_any_arc(self: std::sync::Arc<Self>) -> std::sync::Arc<dyn std::any::Any + Send + Sync>;
}

/// One resolved ORDER BY key: the sort key `K` (a bound expression in the
/// planner and executor), its direction, and the NULL placement resolved once
/// at plan time: explicit NULLS FIRST/LAST wins, otherwise the session dialect
/// default applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SortSpec<K> {
    pub expr: K,
    pub desc: bool,
    pub nulls_first: bool,
}

/// Port through which the executor evaluates a subquery or stored-function
/// call without knowing how it is planned. The implementation owns the query,
/// its outer-scope description, the read view and any read-only transaction;
/// the executor owns demand-driven evaluation order, uncorrelated caching,
/// cancellation and workspace budgets. One dynamic call per subquery
/// evaluation, never per scanned row.
///
/// `slot` indexes the subqueries of one expression set. `outer` is the full
/// current outer row.
pub trait SubqueryRunner: Send + Sync + std::fmt::Debug {
    /// Evaluate slot `slot` for one outer row as a single value: NULL for no
    /// row, the first column of the one row, or the marker value for a
    /// first-row-only (EXISTS) slot. More than one row of a single-row slot
    /// is [`trixdb_core::DbError::SingleRowSubqueryMultiRow`]. A stored
    /// function call slot returns the coerced routine result.
    fn scalar(
        &self,
        slot: usize,
        outer: &trixdb_core::Row,
    ) -> Result<trixdb_core::Value, trixdb_core::DbError>;

    /// Stream every result row of slot `slot` for one outer row into `sink`
    /// in order. A sink error stops the evaluation and is returned.
    fn rows(
        &self,
        slot: usize,
        outer: &trixdb_core::Row,
        sink: &mut dyn FnMut(trixdb_core::Row) -> Result<(), trixdb_core::DbError>,
    ) -> Result<(), trixdb_core::DbError>;
}

/// When an expression or runtime slot may be evaluated (G05).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EvalTime {
    /// Pure constant foldable at compile time.
    Compile,
    /// Captured once at statement execution boundary.
    Execution,
    /// Evaluated per row.
    PerRow,
    /// Non-deterministic or side-effecting (sequences, random).
    Volatile,
}

/// Dynamic session values that must NEVER be folded into compiled literals (G05, D10).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RuntimeSlot {
    /// Authenticated caller username (`USER`, `SESSION_USER`).
    User,
    /// Stable numeric user identifier (`UID`).
    UserId,
    /// Effective authorization schema (`CURRENT_SCHEMA`).
    CurrentSchema,
    /// Statement-boundary UTC clock in microseconds since Unix epoch.
    ClockMicros,
    /// The statement clock cut to this many fraction digits (`NOW(3)`).
    ClockTruncated(u8),
    /// The statement clock as a zoned timestamp at offset zero.
    ClockUtcZoned,
    /// The statement clock as a zoned timestamp at the session zone's offset
    /// for that instant.
    ClockSessionZoned,
    /// Session time zone display string (`SESSIONTIMEZONE`).
    SessionTimeZone,
    /// Session time zone offset in minutes east of UTC.
    TimeZoneMinutes,
    /// `LAST_INSERT_ID()` value from previous auto-increment statement.
    LastInsertId,
    /// `ROW_COUNT()` value from previous statement.
    PreviousRowCount,
    /// `FOUND_ROWS()`: rows of the previous query before its `LIMIT`.
    FoundRows,
    /// `CONNECTION_ID()`.
    ConnectionId,
}

impl RuntimeSlot {
    /// Return the SQL data type produced by evaluating this slot.
    pub fn data_type(&self) -> DataType {
        match self {
            Self::User | Self::CurrentSchema | Self::SessionTimeZone => {
                DataType::Varchar { max_len: None }
            }
            Self::UserId
            | Self::TimeZoneMinutes
            | Self::LastInsertId
            | Self::PreviousRowCount
            | Self::FoundRows
            | Self::ConnectionId => DataType::Int64,
            Self::ClockMicros => DataType::Timestamp {
                precision: trixdb_core::DEFAULT_TIMESTAMP_PRECISION,
            },
            Self::ClockTruncated(precision) => DataType::Timestamp {
                precision: *precision,
            },
            Self::ClockUtcZoned | Self::ClockSessionZoned => DataType::TimestampTz {
                precision: trixdb_core::DEFAULT_TIMESTAMP_PRECISION,
            },
        }
    }

    pub fn eval_time(&self) -> EvalTime {
        EvalTime::Execution
    }
}

/// Per-execution frame of dynamic session values populated once at the statement
/// boundary (and freshly for nested calls). Prepared plans and `BoundExpr`
/// trees never own a `RuntimeSlotFrame` (G05.C, D10).
#[derive(Debug, Clone, Default)]
pub struct RuntimeSlotFrame {
    pub user: Arc<str>,
    pub user_id: i64,
    pub current_schema: Arc<str>,
    pub clock_micros: i64,
    pub session_time_zone: Arc<str>,
    pub time_zone_minutes: i16,
    /// Session zone offset at `clock_micros`, which a region zone moves.
    pub clock_offset_minutes: i16,
    pub last_insert_id: i64,
    pub previous_row_count: i64,
    pub found_rows: i64,
    pub connection_id: i64,
    /// The evaluation environment of a MySQL statement.
    pub env: Option<Arc<mysql::Env>>,
}

impl RuntimeSlotFrame {
    /// Resolve a [`RuntimeSlot`] from this statement's captured frame.
    pub fn resolve(&self, slot: &RuntimeSlot) -> Value {
        match slot {
            RuntimeSlot::User => Value::Varchar(self.user.to_string()),
            RuntimeSlot::UserId => Value::Int64(self.user_id),
            RuntimeSlot::CurrentSchema => Value::Varchar(self.current_schema.to_string()),
            RuntimeSlot::ClockMicros => Value::Timestamp(self.clock_micros),
            RuntimeSlot::ClockTruncated(precision) => Value::Timestamp(
                trixdb_core::datetime::truncate_to_precision(self.clock_micros, *precision),
            ),
            RuntimeSlot::ClockUtcZoned => Value::TimestampTz {
                utc_micros: self.clock_micros,
                offset_minutes: 0,
            },
            RuntimeSlot::ClockSessionZoned => Value::TimestampTz {
                utc_micros: self.clock_micros,
                offset_minutes: self.clock_offset_minutes,
            },
            RuntimeSlot::SessionTimeZone => Value::Varchar(self.session_time_zone.to_string()),
            RuntimeSlot::TimeZoneMinutes => Value::Int64(i64::from(self.time_zone_minutes)),
            RuntimeSlot::LastInsertId => Value::Int64(self.last_insert_id),
            RuntimeSlot::PreviousRowCount => Value::Int64(self.previous_row_count),
            RuntimeSlot::FoundRows => Value::Int64(self.found_rows),
            RuntimeSlot::ConnectionId => Value::Int64(self.connection_id),
        }
    }
}

/// Unified borrowed expression evaluation context (Decision D10).
///
/// Replaces `aggregate_values: Option<&[Value]>` across scalar evaluation so
/// `BoundExpr` trees stay immutable, parser-free, and reusable across sessions
/// and executions without per-execution AST/template instantiation.
#[derive(Debug, Clone, Copy, Default)]
pub struct EvalCtx<'a> {
    /// Aggregate values computed for the current group, if evaluating post-aggregation.
    pub aggregate_values: Option<&'a [Value]>,
    /// Bind parameter values for the current execution (`BindSlot`).
    pub binds: Option<&'a [Value]>,
    /// Dynamic session slots captured once at the statement boundary (`RuntimeSlot`).
    pub slots: Option<&'a RuntimeSlotFrame>,
    /// Subquery / stored-function port for demand-driven evaluation (`ScalarSubquery`).
    pub subquery_runner: Option<&'a dyn SubqueryRunner>,
}

impl<'a> EvalCtx<'a> {
    pub const EMPTY: Self = Self {
        aggregate_values: None,
        binds: None,
        slots: None,
        subquery_runner: None,
    };

    #[inline]
    pub fn from_aggregates(aggregate_values: Option<&'a [Value]>) -> Self {
        Self {
            aggregate_values,
            ..Self::EMPTY
        }
    }

    #[inline]
    pub fn with_binds(mut self, binds: &'a [Value]) -> Self {
        self.binds = Some(binds);
        self
    }

    #[inline]
    pub fn with_slots(mut self, slots: &'a RuntimeSlotFrame) -> Self {
        self.slots = Some(slots);
        self
    }

    #[inline]
    pub fn with_subquery_runner(mut self, runner: &'a dyn SubqueryRunner) -> Self {
        self.subquery_runner = Some(runner);
        self
    }

    /// Resolve a bind parameter slot or return an explicit internal error.
    #[inline]
    pub fn bind(&self, index: usize) -> Result<&'a Value, DbError> {
        self.binds
            .and_then(|b| b.get(index))
            .ok_or_else(|| DbError::Internal(format!("bind slot {index} out of bounds or unbound")))
    }

    /// Resolve a runtime slot from the execution frame.
    #[inline]
    pub fn slot(&self, slot: &RuntimeSlot) -> Result<Value, DbError> {
        self.slots.map(|frame| frame.resolve(slot)).ok_or_else(|| {
            DbError::Internal(format!(
                "runtime slot {slot:?} evaluated without a RuntimeSlotFrame"
            ))
        })
    }

    /// Evaluate a demand-driven scalar subquery slot.
    #[inline]
    pub fn eval_subquery(&self, slot: usize, outer: &Row) -> Result<Value, DbError> {
        let runner = self.subquery_runner.ok_or_else(|| {
            DbError::Internal(format!(
                "scalar subquery slot {slot} reached evaluation without a SubqueryRunner"
            ))
        })?;
        runner.scalar(slot, outer)
    }
}

/// Kind of a catalog object a compiled artifact depends on (G05.B).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ObjectKind {
    Table,
    View,
    Sequence,
    Synonym,
    ProgramUnit,
}

/// Object or negative-resolution dependency recorded during binding (G05.B).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ObjectVersion {
    pub kind: ObjectKind,
    pub schema: String,
    pub name: String,
    /// `None` denotes negative resolution (guards against shadowing by a later CREATE).
    pub object_id: Option<u32>,
    pub definition_version: u64,
}

/// Session policies that affect binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct ModeBits(pub u64);

impl ModeBits {
    pub const STRICT_VENDOR: u32 = 1;
    /// The client chose the current schema, so `DATABASE()` names it.
    pub const SCHEMA_SELECTED: u32 = 2;
    /// The session speaks Oracle 11g Release 2.
    pub const ORACLE_11: u32 = 4;
}

/// Immutable binding environment key shared by prepared handles and plan caches (G05.B).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindKey {
    pub dialect: Dialect,
    pub schema: String,
    /// Schema resolution order; the first entry is the current schema.
    pub search_path: Vec<String>,
    pub empty_string_as_null: bool,
    pub date_format: Option<String>,
    pub timestamp_format: Option<String>,
    /// The session parameters the session has altered, by name.
    pub parameters: std::collections::BTreeMap<String, String>,
    pub time_zone_minutes: i16,
    pub time_zone_region: Option<String>,
    pub routine_package: Option<String>,
    pub semantics_version: u32,
    /// Version of the language/session-command implementation compiled against.
    pub language_epoch: u32,
    /// SQL mode / policy bits that affect binding.
    pub modes: ModeBits,
    /// MySQL's `sql_mode`.
    pub sql_mode: trixdb_core::SqlModes,
    /// Collation of MySQL string literals.
    pub collation: trixdb_core::CollationId,
    /// Prepared descriptor parameter shape. `None` means an open parameter.
    pub bind_types: Vec<Option<DataType>>,
}

impl BindKey {
    /// Compare every binding-affecting setting except the parameter type shape.
    /// A prepared handle carries its own descriptor shape; two sessions with
    /// identical settings may share it even though their execution values differ.
    #[inline]
    pub fn same_context(&self, other: &BindKey) -> bool {
        self.dialect == other.dialect
            && self.schema == other.schema
            && self.search_path == other.search_path
            && self.empty_string_as_null == other.empty_string_as_null
            && self.date_format == other.date_format
            && self.timestamp_format == other.timestamp_format
            && self.parameters == other.parameters
            && self.time_zone_minutes == other.time_zone_minutes
            && self.time_zone_region == other.time_zone_region
            && self.routine_package == other.routine_package
            && self.semantics_version == other.semantics_version
            && self.language_epoch == other.language_epoch
            && self.modes == other.modes
            && self.sql_mode == other.sql_mode
            && self.collation == other.collation
    }
}

/// Complete validity proof checked against the execution's pinned catalog cut (G05.B).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Validity {
    pub engine_id: u64,
    pub bind: BindKey,
    pub catalog_generation: u64,
    pub objects: Arc<[ObjectVersion]>,
}

impl Validity {
    #[inline]
    pub fn matches(&self, engine_id: u64, bind: &BindKey, pinned_generation: u64) -> bool {
        self.engine_id == engine_id
            && self.catalog_generation == pinned_generation
            && self.bind.same_context(bind)
    }

    /// Check the conservative generation guard and every recorded object or
    /// negative-resolution dependency against the execution's pinned cut.
    #[inline]
    pub fn matches_with_objects(
        &self,
        engine_id: u64,
        bind: &BindKey,
        pinned_generation: u64,
        object_matches: impl FnMut(&ObjectVersion) -> bool,
    ) -> bool {
        self.matches(engine_id, bind, pinned_generation) && self.objects.iter().all(object_matches)
    }
}
