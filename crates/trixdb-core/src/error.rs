/// Structured database error: the semantic condition. Vendor numbers, SQLSTATE
/// values and wording are produced only by the frontend renderers
/// (`trixdb_sql::dialect::{oracle,mysql}`), never by this type. The two
/// `Oracle`/`Mysql` variants are frontend-owned raw errors for conditions that
/// exist in one language only; see their documentation.
#[derive(Debug, Clone, thiserror::Error)]
pub enum DbError {
    #[error("syntax error: {0}")]
    Syntax(String),
    #[error("table or view does not exist: {0}")]
    TableNotFound(String),
    #[error("view is invalid: {0}")]
    InvalidObject(String),
    #[error("table already exists: {0}")]
    TableAlreadyExists(String),
    #[error("column not found: {0}")]
    ColumnNotFound(String),
    #[error("unique constraint violated: {0}")]
    UniqueViolation(UniqueKey),
    #[error("cannot insert NULL into NOT NULL column: {0}")]
    NotNullViolation(NotNullColumn),
    #[error("type mismatch: {0}")]
    TypeMismatch(String),
    #[error("serialization conflict; retry transaction")]
    SerializationConflict,
    /// ORA-00054: resource busy and acquire with NOWAIT specified.
    #[error("resource busy: {0}")]
    ResourceBusy(String),
    /// ORA-00060: deadlock detected while waiting for resource.
    #[error("deadlock detected while waiting for resource")]
    DeadlockDetected,
    /// ORA-30006: resource busy; acquire with WAIT timeout expired.
    #[error("lock wait timeout expired")]
    LockWaitTimeout,
    #[error("partition error: {0}")]
    Partition(String),
    #[error("storage I/O error: {0}")]
    Storage(String),
    /// ORA-01031.
    #[error("insufficient privileges: {0}")]
    InsufficientPrivileges(String),
    /// ORA-01918 / ORA-01919: no such user or role.
    #[error("user or role does not exist: {0}")]
    UnknownPrincipal(String),
    /// ORA-01435: no such schema to make current.
    #[error("user does not exist: {0}")]
    UnknownSchema(String),
    /// ORA-01920: the name is taken by a user or role.
    #[error("user or role name conflicts: {0}")]
    NameConflict(String),
    /// ORA-01927 / ORA-01924: revoking what was never granted.
    #[error("not granted to {0}")]
    NotGranted(String),
    #[error("authentication failed")]
    AuthenticationFailed,
    /// ORA-01045: user lacks CREATE SESSION privilege; logon denied.
    #[error("user {0} lacks CREATE SESSION privilege; logon denied")]
    CreateSessionDenied(String),
    #[error("unsupported operation: {0}")]
    Unsupported(String),
    #[error("constraint violation: {0}")]
    Constraint(String),
    #[error("internal error: {0}")]
    Internal(String),
    /// ORA-01436: hierarchical traversal reached a row already on its own
    /// ancestor path without NOCYCLE.
    #[error("CONNECT BY loop in user data")]
    ConnectByLoop,
    /// A storage commit may or may not have become durable: the error was
    /// raised during the commit pipeline at a point where persistence cannot
    /// be ruled out. The caller must reconcile (for example by close/reopen
    /// so WAL recovery completes or retracts the batch) before retrying; no
    /// automatic retry is safe.
    #[error("commit outcome unknown{}; reconcile before retry: {detail}", match batch_id { Some(id) => format!(" for batch {id}") , None => String::new() })]
    CommitOutcomeUnknown {
        batch_id: Option<u64>,
        detail: String,
    },
    /// The backend requires close/reopen recovery before it can serve new
    /// work. Raised to operations that arrive after a commit failure left a
    /// multi-file batch in doubt.
    #[error(
        "recovery required: close and reopen the database so startup recovery can complete: {0}"
    )]
    RecoveryRequired(String),
    /// The statement was cancelled before completion. Maps to Oracle
    /// ORA-01013 (user requested cancel of current operation). Partial
    /// statement effects are rolled back by the statement boundary.
    #[error("operation cancelled")]
    Cancelled,
    /// ORA-01427: a scalar (single-row) subquery produced more than one row.
    /// Raised exactly when the value is demanded — demand-driven evaluation
    /// means unselected CASE/COALESCE branches never raise it.
    #[error("single-row subquery returns more than one row")]
    SingleRowSubqueryMultiRow,
    /// ORA-00913: a scalar subquery projects more than one column. EXISTS
    /// probes are exempt — row presence is their whole semantics.
    #[error("too many values: scalar subquery returns {found} columns")]
    SubqueryTooManyColumns { found: usize },
    /// ORA-01789: set-operation branches project different column counts.
    #[error("query block has incorrect number of result columns: {left} vs {right}")]
    SetOperationColumnCount { left: usize, right: usize },
    /// ORA-01790: set-operation branch column types cannot be unified.
    #[error("expression must have same datatype as corresponding expression: {left} vs {right}")]
    SetOperationTypeMismatch { left: String, right: String },
    /// ORA-01791: ORDER BY references an expression absent from the SELECT
    /// list of a DISTINCT query.
    #[error("not a SELECTed expression: {0}")]
    DistinctOrderByNotSelected(String),
    /// ORA-06550 family: PL/SQL compilation error (undeclared identifier,
    /// malformed block structure). Carries the specific PLS-style detail.
    #[error("PL/SQL compilation error: {0}")]
    PlsqlCompile(String),
    /// A blocking operator (sort, hash build, aggregate) exceeded its byte
    /// budget. The statement fails explicitly rather than exhausting memory;
    /// spilling is not implemented.
    #[error("resource budget exceeded: {0}")]
    ResourceExceeded(String),
    /// Frontend-owned raw Oracle error. Legal only for conditions that exist
    /// in the Oracle language alone and are raised by Oracle frontend or
    /// procedural code (RAISE_APPLICATION_ERROR, named PL/SQL exceptions,
    /// Oracle-only syntax and function diagnostics). The Oracle renderer
    /// passes it through; the MySQL renderer wraps it in a defined generic
    /// error carrying this text and never maps the number. A repository test
    /// bounds where it may be constructed.
    #[error("ORA-{code:05}: {message}")]
    Oracle { code: u32, message: String },
    /// Frontend-owned raw MySQL error; the mirror of [`DbError::Oracle`] for
    /// conditions that exist in the MySQL language alone (SIGNAL, MySQL-only
    /// statements and system variables).
    #[error("{message}")]
    Mysql { code: u16, message: String },

    /// A child row names a parent key that does not exist.
    #[error("foreign key {} violated: parent key not found", .0.constraint)]
    ForeignKeyParentMissing(Box<ForeignKeyRef>),
    /// A parent key is still referenced by a child row.
    #[error("foreign key {} violated: child record found", .0.constraint)]
    ForeignKeyChildExists(Box<ForeignKeyRef>),
    /// A foreign-key action (ON DELETE SET NULL) would store NULL in a
    /// NOT NULL child column.
    #[error("cannot update ({table}.{column}) to NULL")]
    SetNullOnNotNull { table: String, column: String },
    /// A declared CHECK constraint rejected a row.
    #[error("check constraint ({schema}.{constraint}) violated")]
    CheckViolation {
        schema: String,
        table: String,
        constraint: String,
    },
    /// A value does not fit the numeric domain of its target.
    #[error("{}", out_of_range_text(.domain, .column))]
    OutOfRange {
        domain: RangeDomain,
        column: Option<String>,
    },
    /// Arithmetic left the representable numeric range. `operation` names the
    /// operation that overflowed.
    #[error("numeric overflow: {operation}")]
    NumericOverflow { operation: String },
    /// A text value does not fit its target length. `column` is the display
    /// name from the statement's pinned metadata when known.
    #[error("value too large for column{} (actual: {actual}, maximum: {limit})", match column { Some(c) => format!(" {c}"), None => String::new() })]
    ValueTooLong {
        column: Option<String>,
        actual: u64,
        limit: u64,
        unit: LengthUnit,
    },
    /// An aggregate's output exceeded its length limit (for example
    /// LISTAGG). Distinct from a stored-column length failure.
    #[error("aggregate {function} output too long (limit {limit})")]
    AggregateOutputTooLong { function: String, limit: u64 },
    /// Division (or modulo) by zero.
    #[error("divisor is equal to zero")]
    DivisionByZero,
    /// A value cannot be converted to a number.
    #[error("invalid number `{text}`")]
    InvalidNumber { text: String },
    /// A value cannot be converted to, or is not valid as, a temporal value.
    #[error("{}", temporal_text(.fault, .text))]
    InvalidTemporal { fault: TemporalFault, text: String },
    /// A window or bucketing function was given a non-positive bucket count.
    #[error("window bucket count must be positive")]
    InvalidBucketCount { requested: i64 },
    /// A row supplies a different number of values than its target columns.
    #[error("column count does not match value count (found {found}, expected {expected})")]
    ColumnCountMismatch { found: usize, expected: usize },
    /// A column is named twice in one target list.
    #[error("duplicate INSERT column {0}")]
    DuplicateColumn(String),
    /// A DROP named an object that does not exist. Distinct from
    /// [`DbError::TableNotFound`], which a read or write raises.
    #[error("cannot drop missing object: {0}")]
    DropTargetMissing(String),
    /// A prepared statement can no longer be executed as compiled.
    #[error("{0}")]
    StaleStatement(StaleReason),
    /// A handle or token was issued by another engine instance.
    #[error("{0}")]
    WrongEngine(String),
}

/// What a unique violation knows at its detection site. `description` is the
/// private diagnostic text; the other fields feed the renderers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UniqueKey {
    pub description: String,
    /// Unqualified table name.
    pub table: Option<String>,
    /// Index name; `None` for the primary key.
    pub index: Option<String>,
    /// Display form of the offending key values, in key-column order.
    pub values: Vec<String>,
}

impl std::fmt::Display for UniqueKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.description)
    }
}

impl From<String> for UniqueKey {
    fn from(description: String) -> Self {
        Self {
            description,
            table: None,
            index: None,
            values: Vec::new(),
        }
    }
}

impl From<&str> for UniqueKey {
    fn from(description: &str) -> Self {
        description.to_string().into()
    }
}

/// What a NOT NULL violation knows at its detection site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotNullColumn {
    pub description: String,
    pub column: Option<String>,
}

impl std::fmt::Display for NotNullColumn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.description)
    }
}

impl From<String> for NotNullColumn {
    fn from(description: String) -> Self {
        Self {
            description,
            column: None,
        }
    }
}

impl From<&str> for NotNullColumn {
    fn from(description: &str) -> Self {
        description.to_string().into()
    }
}

/// What a foreign-key violation knows at its detection site, already carrying
/// display names from the statement's pinned metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignKeyRef {
    pub constraint: String,
    pub child_schema: String,
    pub child_table: String,
    pub child_columns: Vec<String>,
    pub parent_schema: String,
    pub parent_table: String,
    pub parent_columns: Vec<String>,
}

/// The numeric domain a value left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RangeDomain {
    /// `NUMBER(precision, scale)` or `DECIMAL(precision, scale)`.
    Decimal { precision: u8, scale: Option<i8> },
    /// A declared MySQL-style type domain (for example `tinyint unsigned`).
    DeclaredType { declared: String },
    /// An unsigned 64-bit integer column.
    Unsigned,
    /// The leading field of an INTERVAL.
    IntervalLeading { precision: u8 },
}

/// Unit in which a length limit is counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LengthUnit {
    Characters,
    Bytes,
}

/// What is wrong with a temporal input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemporalFault {
    /// Digits were expected where other text was found.
    NonNumeric,
    /// The year is missing or outside the supported range.
    YearOutOfRange,
    /// The day does not exist in the resulting month.
    DayInvalidForMonth,
}

/// Why a prepared statement is stale.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StaleReason {
    /// The catalog changed since the statement was compiled.
    CatalogChanged { compiled: u64, pinned: u64 },
    /// The session context (dialect, schema, input policies) differs from the
    /// compile-time context.
    ContextChanged,
    /// The statement was authorized against a different catalog cut.
    CutMismatch,
}

impl std::fmt::Display for StaleReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CatalogChanged { compiled, pinned } => write!(
                f,
                "stale prepared statement: compiled at catalog generation {compiled} but the transaction pins {pinned}; re-prepare and re-describe"
            ),
            Self::ContextChanged => f.write_str(
                "prepared statement was compiled under a different session context (dialect, schema, empty-string or date/timestamp format policy); re-prepare it",
            ),
            Self::CutMismatch => {
                f.write_str("statement was authorized against a different catalog cut")
            }
        }
    }
}

fn out_of_range_text(domain: &RangeDomain, column: &Option<String>) -> String {
    let target = match column {
        Some(c) => format!(" for column {c}"),
        None => String::new(),
    };
    match domain {
        RangeDomain::Decimal { precision, .. } => {
            format!("NUMBER precision {precision} exceeded{target}")
        }
        RangeDomain::DeclaredType { declared } => {
            format!("value out of range for {declared}{target}")
        }
        RangeDomain::Unsigned => format!("value out of range for unsigned column{target}"),
        RangeDomain::IntervalLeading { .. } => {
            format!("the leading precision of the interval is too small{target}")
        }
    }
}

fn temporal_text(fault: &TemporalFault, text: &str) -> String {
    match fault {
        TemporalFault::DayInvalidForMonth => "date not valid for month specified".to_string(),
        _ => format!("cannot parse `{text}` as a UTC timestamp"),
    }
}

/// Whether and how a caller may retry after an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retry {
    /// The same request would fail again.
    Never,
    /// Restart the transaction (or re-execute the statement) and try again.
    Transaction,
    /// Prepare the statement again, then execute it.
    Reprepare,
    /// The commit may or may not have become durable. Never retry
    /// automatically; reconcile first.
    OutcomeUnknown,
}

impl DbError {
    /// Whether the caller may retry, and what must happen first.
    pub fn retry(&self) -> Retry {
        match self {
            Self::SerializationConflict
            | Self::DeadlockDetected
            | Self::LockWaitTimeout
            | Self::ResourceBusy(_) => Retry::Transaction,
            Self::StaleStatement(StaleReason::CatalogChanged { .. }) => Retry::Reprepare,
            Self::StaleStatement(StaleReason::ContextChanged) => Retry::Reprepare,
            Self::CommitOutcomeUnknown { .. } | Self::RecoveryRequired(_) => Retry::OutcomeUnknown,
            _ => Retry::Never,
        }
    }

    /// Name the column a value-level failure concerns, taking the display name
    /// from the statement's pinned metadata. Other conditions pass through.
    #[must_use]
    pub fn with_column(self, name: &str) -> Self {
        match self {
            Self::ValueTooLong {
                column: None,
                actual,
                limit,
                unit,
            } => Self::ValueTooLong {
                column: Some(name.to_string()),
                actual,
                limit,
                unit,
            },
            Self::OutOfRange {
                column: None,
                domain,
            } => Self::OutOfRange {
                column: Some(name.to_string()),
                domain,
            },
            other => other,
        }
    }

    /// True when the commit may or may not have become durable.
    pub fn outcome_unknown(&self) -> bool {
        self.retry() == Retry::OutcomeUnknown
    }
}

/// The request phase in which a condition surfaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase {
    /// Session establishment and authentication.
    Connect,
    /// Parsing, binding and preparing a statement.
    Prepare,
    /// Executing a statement (the default).
    #[default]
    Execute,
    /// Fetching further rows from an open cursor.
    Fetch,
    Commit,
    Rollback,
}

/// A source range in the statement text, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

/// Where a condition surfaced. Batch row offsets are zero-based here and
/// converted by the renderer that needs another convention.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FaultContext {
    pub phase: Phase,
    /// Zero-based row offset within a batch or multi-row operation.
    pub row: Option<u64>,
    pub span: Option<Span>,
}

impl FaultContext {
    pub fn in_phase(phase: Phase) -> Self {
        Self {
            phase,
            ..Self::default()
        }
    }

    pub fn at_row(mut self, row: u64) -> Self {
        self.row = Some(row);
        self
    }
}

/// A condition together with the context in which it surfaced.
#[derive(Debug, Clone)]
pub struct Fault {
    pub condition: DbError,
    pub context: FaultContext,
}

impl Fault {
    pub fn new(condition: DbError, context: FaultContext) -> Self {
        Self { condition, context }
    }
}

/// The database vendor whose conventions a diagnostic follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Vendor {
    Oracle,
    Mysql,
}

/// A rendered, client-facing error: vendor number, SQLSTATE where the vendor
/// protocol carries one, and text. Produced only by the frontend renderers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub vendor: Vendor,
    pub code: u32,
    /// Five-character SQLSTATE; `None` for Oracle, whose wire protocol
    /// carries no SQLSTATE (drivers derive one from the number).
    pub state: Option<&'static str>,
    pub text: String,
}

impl From<std::io::Error> for DbError {
    fn from(value: std::io::Error) -> Self {
        Self::Storage(value.to_string())
    }
}
