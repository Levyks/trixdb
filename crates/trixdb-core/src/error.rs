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
    #[error("updated partition key would move the row to another partition")]
    PartitionMoveDisabled,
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
    /// MySQL system variable name that is not registered (ER_UNKNOWN_SYSTEM_VARIABLE).
    #[error("unknown system variable: {0}")]
    UnknownSystemVariable(String),
    /// A MySQL session variable could not be read or assigned as asked.
    #[error("{0}")]
    Variable(VariableFault),
    /// A condition raised by a vendor-language expression evaluator or its
    /// warnings area, carrying that language's own diagnostic code and text.
    /// The renderer of that language passes it through; another renderer wraps
    /// it as a generic error without translating the number.
    #[error("{0}")]
    Evaluator(EvaluatorFault),
    /// A database name is already registered in the session catalog.
    #[error("database '{0}' already exists")]
    DatabaseExists(String),
    /// A named database does not exist in the session catalog.
    #[error("database '{0}' does not exist")]
    DatabaseMissing(String),
    /// Frontend-owned raw MySQL error; the mirror of [`DbError::Oracle`] for
    /// conditions that exist in the MySQL language alone (SIGNAL, MySQL-only
    /// statements and system variables).
    #[error("{message}")]
    Mysql { code: u16, message: String },
    /// A condition stored code raised itself, with the state, number and text
    /// its author chose.
    #[error("{}", .0.message)]
    Raised(Box<RaisedCondition>),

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
    /// A window function was given a count or position below one.
    #[error("{function} takes a positive argument, got {requested}")]
    WindowArgument {
        function: &'static str,
        requested: i64,
    },
    /// A row supplies a different number of values than its target columns.
    #[error("column count does not match value count (found {found}, expected {expected})")]
    ColumnCountMismatch { found: usize, expected: usize },
    /// A column is named twice in one target list.
    #[error("duplicate INSERT column {0}")]
    DuplicateColumn(String),
    /// A stored program wrote more buffered output than it enabled room for.
    #[error("program output exceeds its limit of {limit} bytes")]
    OutputBufferOverflow { limit: usize },
    /// A DROP named an object that does not exist. Distinct from
    /// [`DbError::TableNotFound`], which a read or write raises. `IF EXISTS`
    /// never reaches this condition: the DDL layer treats the statement as a
    /// no-op before raising.
    #[error("{} does not exist: {name}", kind.missing_noun())]
    DropTargetMissing { kind: ObjectKind, name: String },
    /// A key, column or table that a foreign key still depends on cannot be
    /// dropped, truncated or have its key constraint removed.
    #[error("{} is referenced by a foreign key: {name}", target.noun())]
    ReferencedKeyInUse {
        target: ReferencedTarget,
        name: String,
        /// The referencing (child) table when known.
        referencing: Option<String>,
    },
    /// DROP or VALIDATE of a constraint that does not exist. `name` is `None`
    /// when the table has no primary key to drop.
    #[error("constraint does not exist{}", match name { Some(n) => format!(": {n}"), None => " (primary key)".to_string() })]
    ConstraintMissing {
        name: Option<String>,
        action: ConstraintAction,
    },
    /// A constraint (or index) name is already used in the schema.
    #[error("name already used by an existing constraint: {0}")]
    ConstraintNameInUse(String),
    /// The table already has a primary key.
    #[error("table can have only one primary key")]
    PrimaryKeyExists,
    /// A column cannot become NOT NULL because it already holds NULL values.
    #[error("column contains NULL values; cannot alter to NOT NULL")]
    ColumnHasNulls { column: Option<String> },
    /// An ALTER would leave the table without any column.
    #[error("cannot drop all columns in a table")]
    CannotDropAllColumns,
    /// A column name is already used in the table being defined or altered.
    #[error("duplicate column name {0}")]
    ColumnAlreadyExists(String),
    /// An index name is already used.
    #[error("index already exists: {0}")]
    IndexAlreadyExists(String),
    /// A sequence definition or generation rule was violated.
    #[error("{}", sequence_text(.name, .fault))]
    Sequence { name: String, fault: SequenceFault },
    /// A statement that changes data ran where only a query is allowed (for
    /// example inside a function called from a query).
    #[error("cannot perform a DML operation inside a query")]
    DmlInQuery,
    /// A data-changing statement ran in a READ ONLY transaction.
    #[error("may not perform insert/delete/update operation inside a READ ONLY transaction")]
    ReadOnlyTransaction,
    /// A time zone name or offset is not known.
    #[error("unknown time zone: {0}")]
    UnknownTimeZone(String),
    /// The session was invalidated by an earlier commit whose outcome is
    /// unknown. The statement did not run: its own outcome is known (it had no
    /// effect), the session just cannot be used. `batch_id` names the original
    /// ambiguous commit so it can be reconciled after reopening.
    #[error("session is invalid, statement not run: {cause}")]
    SessionInvalidated {
        batch_id: Option<u64>,
        cause: String,
    },
    /// A login or session identity was refused or is no longer valid.
    #[error("{0}")]
    Identity(IdentityFault),
    /// A failed statement could not be proved atomic, so the transaction
    /// must be rolled back before the session continues. The statement did
    /// not run.
    #[error(
        "session is poisoned: statement atomicity could not be proved; roll back the transaction before continuing"
    )]
    SessionPoisoned,
    /// GRANT named a procedure, function or package that does not exist.
    #[error("program unit does not exist: {0}")]
    ProgramUnitNotFound(String),
    /// ROLLBACK TO or RELEASE named a savepoint that does not exist.
    #[error("savepoint {0} does not exist")]
    SavepointMissing(String),
    /// A language rule one of the SQL languages enforces while binding or
    /// executing a statement. Both renderers choose their own number.
    #[error("{0}")]
    Rule(Rule),
    /// A prepared statement can no longer be executed as compiled.
    #[error("{0}")]
    StaleStatement(StaleReason),
    /// A handle or token was issued by another engine instance.
    #[error("{0}")]
    WrongEngine(String),
    /// A built-in value function rejected an argument or could not produce a
    /// result. Raised by the shared evaluator; each renderer numbers it.
    #[error("{0}")]
    Function(FunctionFault),
}

/// A condition of the MySQL system-variable subsystem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VariableFault {
    /// `ER_WRONG_VALUE_FOR_VAR`.
    WrongValue { name: String, value: String },
    /// `ER_WRONG_TYPE_FOR_VAR`.
    WrongType { name: String },
    /// `ER_CANT_SET_READ_ONLY_VARIABLE` for a variable always read only.
    ReadOnly { name: String },
    /// A variable exists only in the other scope.
    WrongScope { name: String, global: bool },
    /// `ER_GLOBAL_VARIABLE`.
    GlobalVariable { name: String },
    /// `ER_SESSION_VARIABLE`.
    SessionVariable { name: String },
    /// `ER_VARIABLE_READ_ONLY` for a global-only variable assigned per session.
    GlobalOnly { name: String },
    /// Collation does not belong to the character set.
    CollationCharset { collation: String, charset: String },
    /// `ER_UNKNOWN_LOCALE`.
    UnknownLocale { value: String },
    /// `ER_UNKNOWN_CHARACTER_SET`.
    UnknownCharset { name: String },
    /// `ER_UNKNOWN_COLLATION`.
    UnknownCollation { name: String },
}

impl std::fmt::Display for VariableFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WrongValue { name, value } => {
                write!(
                    f,
                    "Variable '{name}' can't be set to the value of '{value}'"
                )
            }
            Self::WrongType { name } => {
                write!(f, "Incorrect argument type to variable '{name}'")
            }
            Self::ReadOnly { name } => write!(f, "Variable '{name}' is a read only variable"),
            Self::WrongScope { name, global } => write!(
                f,
                "Variable '{name}' is a {} variable",
                if *global { "GLOBAL" } else { "SESSION" }
            ),
            Self::GlobalVariable { name } => write!(
                f,
                "Variable '{name}' is a GLOBAL variable and should be set with SET GLOBAL"
            ),
            Self::SessionVariable { name } => write!(
                f,
                "Variable '{name}' is a SESSION variable and can't be used with SET GLOBAL"
            ),
            Self::GlobalOnly { name } => write!(
                f,
                "SESSION variable '{name}' is read-only. Use SET GLOBAL to assign the value"
            ),
            Self::CollationCharset { collation, charset } => write!(
                f,
                "COLLATION '{collation}' is not valid for CHARACTER SET '{charset}'"
            ),
            Self::UnknownLocale { value } => write!(f, "Unknown locale: '{value}'"),
            Self::UnknownCharset { name } => write!(f, "Unknown character set: '{name}'"),
            Self::UnknownCollation { name } => write!(f, "Unknown collation: '{name}'"),
        }
    }
}

/// A condition emitted by a vendor-language expression evaluator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvaluatorFault {
    pub vendor: Vendor,
    pub code: u16,
    pub message: String,
}

impl std::fmt::Display for EvaluatorFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// What `SIGNAL` and `RESIGNAL` raise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RaisedCondition {
    pub code: u32,
    /// Five-character SQLSTATE.
    pub state: String,
    pub message: String,
    /// The other condition information items that were set.
    pub items: Vec<(&'static str, String)>,
}

/// What is wrong with a datetime, its format model or an interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatetimeFault {
    Year,
    Month,
    Day,
    DayOfMonth,
    DayOfYear,
    Julian,
    DayOfWeek,
    WeekdayConflict,
    Hour12,
    Hour24,
    Minute,
    Second,
    SecondOfDay,
    Meridian,
    Era,
    MeridianWithHour24,
    EraWithSignedYear,
    ElementTwice,
    YearTwice,
    HourTwice,
    MonthTwice,
    OutputOnly,
    Model,
    TextLeft,
    TooShort,
    NonNumeric,
    Literal,
    NumericLength,
    Interval,
    ZoneHour,
    ZoneMinute,
    NewTimeZone,
    ExtractField,
}

impl std::fmt::Display for DatetimeFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Year => "(full) year must be between -4713 and +9999, and not be 0",
            Self::Month => "not a valid month",
            Self::Day => "day of month must be between 1 and last day of month",
            Self::DayOfMonth => "date not valid for month specified",
            Self::DayOfYear => "day of year must be between 1 and 365 (366 for leap year)",
            Self::Julian => "julian date must be between 1 and 5373484",
            Self::DayOfWeek => "not a valid day of the week",
            Self::WeekdayConflict => "day of week conflicts with Julian date",
            Self::Hour12 => "hour must be between 1 and 12",
            Self::Hour24 => "hour must be between 0 and 23",
            Self::Minute => "minutes must be between 0 and 59",
            Self::Second => "seconds must be between 0 and 59",
            Self::SecondOfDay => "seconds in day must be between 0 and 86399",
            Self::Meridian => "AM/A.M. or PM/P.M. required",
            Self::Era => "BC/B.C. or AD/A.D. required",
            Self::MeridianWithHour24 => "'HH24' precludes use of meridian indicator",
            Self::EraWithSignedYear => "signed year precludes use of BC/AD",
            Self::ElementTwice => "format code appears twice",
            Self::YearTwice => "year may only be specified once",
            Self::HourTwice => "hour may only be specified once",
            Self::MonthTwice => "month may only be specified once",
            Self::OutputOnly => "format code cannot appear in date input format",
            Self::Model => "date format not recognized",
            Self::TextLeft => "date format picture ends before converting entire input string",
            Self::TooShort => "input value not long enough for date format",
            Self::NonNumeric => "a non-numeric character was found where a numeric was expected",
            Self::Literal => "literal does not match format string",
            Self::NumericLength => "the numeric value does not match the length of the format item",
            Self::Interval => "the interval is invalid",
            Self::ZoneHour => "time zone hour must be between -15 and 15",
            Self::ZoneMinute => "time zone minute must be between -59 and 59",
            Self::NewTimeZone => "not a valid time zone",
            Self::ExtractField => "invalid extract field for extract source",
        })
    }
}

/// Why a built-in value function failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FunctionFault {
    /// A datetime, its model or an interval.
    Datetime(DatetimeFault),
    /// The argument's value lies outside the function's domain.
    ArgumentValue(String),
    RegexBracket,
    RegexReference,
    RegexRange,
    RegexClass,
    RegexCollation,
    RegexInterval,
    RegexTooLong,
    UnicodeEscape,
    HashMethod,
    NlsParameter,
    BucketCount,
    IllegalArgument,
    NotDayOfWeek,
    YearOutOfRange,
    InvalidHex,
    UnsupportedRegex,
    ArgumentOutOfRange,
    PrecisionSpecifier,
    DateFormat,
    NumberFormat,
    InvalidRowId,
    /// The operand of a time-zone conversion is not a datetime; carries the
    /// offending value.
    NotDatetime(String),
    UnknownRegion,
    /// A JSON path expression does not parse; carries the path.
    JsonPath(String),
    JsonSyntax,
    /// The named JSON function selected nothing.
    JsonNoValue(String),
    JsonNonScalar(String),
    JsonMultipleValues(String),
    JsonWrapperRequired,
    /// A `DEFAULT ... ON EMPTY|ERROR` clause does not hold a constant value.
    JsonDefaultNotConstant,
}

impl std::fmt::Display for FunctionFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Datetime(fault) => fault.fmt(f),
            Self::ArgumentValue(value) => write!(f, "argument '{value}' is out of range"),
            Self::RegexBracket => f.write_str("unmatched bracket in regular expression"),
            Self::RegexReference => f.write_str("invalid back reference in regular expression"),
            Self::RegexRange => f.write_str("invalid range in regular expression"),
            Self::RegexClass => f.write_str("invalid character class in regular expression"),
            Self::RegexCollation => f.write_str("invalid collation class in regular expression"),
            Self::RegexInterval => f.write_str("invalid interval value in regular expression"),
            Self::RegexTooLong => f.write_str("regular expression too long"),
            Self::UnicodeEscape => {
                f.write_str("'\\' must be followed by four hexadecimal characters or another '\\'")
            }
            Self::HashMethod => f.write_str("invalid argument for STANDARD_HASH function"),
            Self::NlsParameter => f.write_str("invalid NLS parameter string used in SQL function"),
            Self::BucketCount => {
                f.write_str("the number of buckets of WIDTH_BUCKET is NULL or invalid")
            }
            Self::IllegalArgument => f.write_str("illegal argument for function"),
            Self::NotDayOfWeek => f.write_str("not a valid day of the week"),
            Self::YearOutOfRange => f.write_str("(full) year must be between -4713 and +9999"),
            Self::InvalidHex => f.write_str("invalid hex number"),
            Self::UnsupportedRegex => {
                f.write_str("unmatched parentheses or unsupported regular expression")
            }
            Self::ArgumentOutOfRange => f.write_str("argument is out of range"),
            Self::PrecisionSpecifier => f.write_str("too many precision specifiers"),
            Self::DateFormat => f.write_str("date format not recognized"),
            Self::NumberFormat => f.write_str("invalid number format model"),
            Self::InvalidRowId => f.write_str("invalid ROWID"),
            Self::NotDatetime(value) => {
                write!(f, "invalid data type for datetime primary: {value}")
            }
            Self::UnknownRegion => f.write_str("timezone region not found"),
            Self::JsonPath(path) => write!(f, "JSON path expression syntax error: {path}"),
            Self::JsonSyntax => f.write_str("JSON syntax error"),
            Self::JsonNoValue(name) => write!(f, "{name} evaluated to no value"),
            Self::JsonNonScalar(name) => write!(f, "{name} evaluated to non-scalar value"),
            Self::JsonMultipleValues(name) => write!(f, "{name} evaluated to multiple values"),
            Self::JsonWrapperRequired => {
                f.write_str("result of JSON_QUERY cannot be returned without array wrapper")
            }
            Self::JsonDefaultNotConstant => f.write_str("value for DEFAULT clause not a constant"),
        }
    }
}

/// Why an identity was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentityFault {
    /// The password or scramble does not match.
    InvalidCredentials { user: String },
    /// The user has no stored verifier to authenticate against.
    NoVerifier { user: String },
    /// The verifier changed between authentication and opening the session.
    CredentialsChanged { user: String },
    /// The principal behind an open session no longer exists.
    PrincipalGone { user: String },
    /// A development (loopback) identity was refused.
    DevelopmentRefused(DevelopmentRefusal),
    /// The connection carries no verified identity.
    Unauthenticated,
}

/// Why a development identity was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DevelopmentRefusal {
    /// The listener is bound to a non-loopback or wildcard address.
    NonLoopbackBind { addr: String },
    /// The name is a catalog principal and must use its verifiers.
    CatalogPrincipal { user: String },
}

impl std::fmt::Display for IdentityFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidCredentials { user } => write!(f, "invalid credentials for user {user}"),
            Self::NoVerifier { user } => {
                write!(f, "user {user} has no stored password verifier")
            }
            Self::CredentialsChanged { user } => {
                write!(f, "credentials of user {user} changed after authentication")
            }
            Self::PrincipalGone { user } => write!(f, "user {user} no longer exists"),
            Self::DevelopmentRefused(DevelopmentRefusal::NonLoopbackBind { addr }) => write!(
                f,
                "development loopback authentication refused on non-loopback address {addr}"
            ),
            Self::DevelopmentRefused(DevelopmentRefusal::CatalogPrincipal { user }) => write!(
                f,
                "development login {user} is a catalog principal and must authenticate against its verifiers"
            ),
            Self::Unauthenticated => f.write_str("connection carries no verified identity"),
        }
    }
}

/// Whether a write is an insert or an update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteKind {
    Insert,
    Update,
}

/// What is wrong with a window frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowFrameFault {
    Unordered,
    OrderKeys,
    OrderKeyType,
    Offset,
    Reversed,
    StartsAtEnd,
    EndsAtStart,
    LoneFollowing,
}

/// What is wrong with a reference to a named window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamedWindowFault {
    Undefined,
    Circular,
    Duplicate,
    Partitioned,
    Framed,
    Ordered,
}

/// A rule of a SQL language violated by a statement. Structured so that no
/// shared module chooses a vendor number; each renderer decides how (and
/// whether) its language reports the rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rule {
    /// The statement cannot be prepared by name.
    NotPreparable,
    /// `EXECUTE` or `DEALLOCATE` named no prepared statement.
    UnknownPreparedStatement {
        name: String,
        verb: &'static str,
    },
    /// A system variable cannot take the value it was given.
    WrongVariableValue {
        name: String,
        value: String,
    },
    /// A stored function or trigger called itself.
    RecursiveFunction,
    /// `EXECUTE` supplied another number of values than the statement takes.
    ExecuteArguments,
    CheckSubquery,
    CheckSystemVariable,
    CheckOtherColumn,
    ForeignKeyAction,
    ForeignKeyParentWithoutKey,
    ForeignKeyColumnCount,
    ForeignKeyNoMatchingKey,
    ForeignKeyTypeMismatch,
    /// A write names a virtual (generated) column.
    VirtualColumnWrite(WriteKind),
    /// A write names a GENERATED ALWAYS identity column.
    IdentityAlwaysWrite(WriteKind),
    MergeUpdatesJoinColumn(String),
    MergeUnstableRows,
    HierarchyFunctionWithoutConnectBy,
    SiblingsWithoutConnectBy,
    /// Two entries of one `WITH` list share a name.
    DuplicateWithName,
    /// A recursive `WITH` query reached a row it had already expanded.
    RecursiveCycle,
    /// A recursion that ran longer than the session allows.
    RecursionTooDeep(u64),
    RecursiveWithoutUnionAll,
    RecursiveWithoutAnchor,
    RecursiveColumnCount,
    /// Table definition changes that the existing columns or rows refuse.
    ViewColumnNeedsAlias,
    MandatoryColumnNeedsEmptyTable,
    ColumnInMultiColumnConstraint,
    ModifyTypeNeedsEmptyColumn,
    ConstraintNullValues,
    RenameAcrossSchemas,
    /// `SET UNUSED` names a primary key column.
    UnusedPrimaryKeyColumn,
    /// Dropping a user that still owns objects.
    DropUserNeedsCascade(String),
    SysConnectByPathArguments,
    SysConnectByPathSeparator,
    /// `FOR UPDATE` over rows that are not table rows, in the statement itself
    /// or in a view it reads.
    LockingRead {
        in_view: bool,
    },
    /// A table named by `FOR UPDATE OF` that the query does not read.
    LockTableUnknown(String),
    /// A table two locking clauses name.
    LockTableRepeated(String),
    /// A statement touches a table outside the active `LOCK TABLES` set.
    TableNotLocked(String),
    /// A statement writes a table held under `LOCK TABLES ... READ`.
    TableReadLocked(String),
    SelectNotGrouped,
    /// A column beside an aggregate in a query without `GROUP BY`.
    SelectNotSingleGroup,
    HavingNotGrouped,
    AliasColumnCount,
    AmbiguousColumn(String),
    JoinColumnQualifier {
        natural: bool,
    },
    FunctionArgumentCount(String),
    PercentileFraction(String),
    /// The window function, outside a select list or `ORDER BY`.
    WindowNotAllowed(String),
    WindowFrame(WindowFrameFault),
    /// An `OVER` clause with an `ORDER BY` for a function that has its own.
    WindowOrderNotAllowed,
    WindowRequiresOrder(String),
    /// A reference to a named window that does not hold, and the name.
    NamedWindow(NamedWindowFault, String),
    CurrvalBeforeNextval {
        schema: String,
        name: String,
    },
    PivotAggregate,
    /// A column cannot both have a DEFAULT and be generated or an identity.
    DefaultWithGenerated,
    /// A TIMESTAMP WITH TIME ZONE column cannot be unique or a primary key.
    ZonedKey,
    /// The index enforces a primary or unique key and cannot be dropped.
    IndexEnforcesKey(String),
    /// A primary-key column cannot be made nullable.
    PrimaryKeyColumnNull(String),
    /// Transaction control, an implicit commit or DDL inside a trigger. Names
    /// the construct (`COMMIT`, `ROLLBACK`, `SET SAVEPOINT`, `SET TRANSACTION`).
    TransactionControlInTrigger(String),
    /// `SET TRANSACTION` was issued after the transaction had started.
    SetTransactionNotFirst,
    /// Statistics cannot be gathered: insufficient privileges or the table
    /// does not exist.
    StatisticsUnavailable {
        schema: String,
        name: String,
    },
    /// Stored code nested through SQL or unit calls beyond the limit.
    RecursionDepth(u32),
    /// A generated column or function-based index calls a nondeterministic
    /// function or reads a session value.
    ImpureExpression,
    /// A row trigger body read or wrote the table that fired it.
    MutatingTable(String),
    /// `ENABLE VALIDATE` found an existing row violating a check constraint.
    EnableCheckViolation,
    /// `ENABLE VALIDATE` found existing rows violating a unique/PK constraint.
    EnableUniqueViolation,
    /// `ENABLE VALIDATE` found existing rows violating a foreign key.
    EnableForeignKeyViolation,
    /// A SPATIAL index has more than its one allowed key part.
    SpatialIndexKeyParts,
    /// A SPATIAL index key part has a prefix length.
    SpatialIndexPrefix,
    /// A SPATIAL index names a column that is not a geometry type.
    SpatialIndexGeometry,
    /// A SPATIAL index names a column that may hold NULL.
    SpatialIndexNotNull,
    /// A view write produced a row its `CHECK OPTION` rejects.
    ViewCheckOptionFailed(String),
    /// A strict-mode write omitted a column that has no default.
    ColumnHasNoDefault(String),
    /// A full-text search names columns no full-text index covers together.
    FulltextIndexMissing,
    /// A view or program unit names a definer that does not exist.
    DefinerMissing {
        user: String,
        host: String,
    },
    /// `ORDER BY` uses an aggregate in a query that does not aggregate.
    AggregateInOrderBy(usize),
    /// A write statement reads no table where its dialect requires one.
    NoTablesUsed,
    /// `INFORMATION_SCHEMA` has no table of this name.
    UnknownInformationSchemaTable(String),
    /// A multi-table `UPDATE` uses a clause the form does not accept.
    MultiTableUpdateClause(&'static str),
    /// A subquery in `FROM` has no name where its dialect requires one.
    DerivedTableWithoutAlias,
    /// A built-in name stands apart from its parenthesis, so it names a stored
    /// function, and there is none.
    BuiltinNameApart(String),
    /// Two entries in a write's table list share one alias or target.
    DuplicateTableAlias(String),
    /// A table rename target is already occupied.
    RenameTargetExists(String),
    /// The target view cannot accept inserted rows.
    ViewNotInsertable(String),
    /// The target view cannot accept rows for this write.
    ViewNotUpdatable {
        action: &'static str,
        target: String,
    },
    /// `INITIALLY DEFERRED` on a constraint declared `NOT DEFERRABLE`.
    ConstraintNotDeferrable,
}

impl std::fmt::Display for Rule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotPreparable => f.write_str("this statement cannot be prepared"),
            Self::UnknownPreparedStatement { name, .. } => {
                write!(f, "unknown prepared statement {name}")
            }
            Self::WrongVariableValue { name, value } => {
                write!(f, "variable {name} cannot take the value {value}")
            }
            Self::RecursiveFunction => f.write_str("a stored function called itself"),
            Self::ExecuteArguments => f.write_str("wrong number of EXECUTE arguments"),
            Self::CheckSubquery => f.write_str("subquery not allowed here"),
            Self::CheckSystemVariable => f.write_str("date or system variable wrongly specified"),
            Self::CheckOtherColumn => {
                f.write_str("column check constraint cannot reference other columns")
            }
            Self::ForeignKeyAction => f.write_str("missing keyword"),
            Self::ForeignKeyParentWithoutKey => {
                f.write_str("referenced table does not have a primary key")
            }
            Self::ForeignKeyColumnCount => {
                f.write_str("number of referencing columns must match referenced columns")
            }
            Self::ForeignKeyNoMatchingKey => {
                f.write_str("no matching unique or primary key for this column-list")
            }
            Self::ForeignKeyTypeMismatch => {
                f.write_str("column type incompatible with referenced column type")
            }
            Self::VirtualColumnWrite(WriteKind::Insert) => {
                f.write_str("INSERT operation disallowed on virtual columns")
            }
            Self::VirtualColumnWrite(WriteKind::Update) => {
                f.write_str("UPDATE operation disallowed on virtual columns")
            }
            Self::IdentityAlwaysWrite(WriteKind::Insert) => {
                f.write_str("cannot insert into a generated always identity column")
            }
            Self::IdentityAlwaysWrite(WriteKind::Update) => {
                f.write_str("cannot update a generated always identity column")
            }
            Self::MergeUpdatesJoinColumn(c) => write!(
                f,
                "Columns referenced in the ON Clause cannot be updated: {c}"
            ),
            Self::MergeUnstableRows => {
                f.write_str("unable to get a stable set of rows in the source tables")
            }
            Self::HierarchyFunctionWithoutConnectBy => {
                f.write_str("SYS_CONNECT_BY_PATH and CONNECT_BY_ROOT require CONNECT BY")
            }
            Self::SiblingsWithoutConnectBy => f.write_str("ORDER SIBLINGS BY requires CONNECT BY"),
            Self::ViewColumnNeedsAlias => {
                f.write_str("must name this expression with a column alias")
            }
            Self::MandatoryColumnNeedsEmptyTable => {
                f.write_str("table must be empty to add mandatory (NOT NULL) column")
            }
            Self::ColumnInMultiColumnConstraint => {
                f.write_str("column is referenced in a multi-column constraint")
            }
            Self::ModifyTypeNeedsEmptyColumn => {
                f.write_str("column to be modified must be empty to change datatype")
            }
            Self::ConstraintNullValues => {
                f.write_str("cannot enable constraint - null values found")
            }
            Self::RenameAcrossSchemas => {
                f.write_str("ALTER TABLE RENAME may not specify a different schema")
            }
            Self::UnusedPrimaryKeyColumn => {
                f.write_str("cannot set unused column that is part of primary key")
            }
            Self::DropUserNeedsCascade(user) => {
                write!(f, "CASCADE must be specified to drop user {user}")
            }
            Self::DuplicateWithName => f.write_str("duplicate name in WITH clause"),
            Self::RecursionTooDeep(depth) => {
                write!(f, "recursive query aborted after {depth} iterations")
            }
            Self::RecursiveCycle => {
                f.write_str("cycle detected while executing recursive WITH query")
            }
            Self::RecursiveWithoutUnionAll => {
                f.write_str("recursive WITH clause must use a UNION ALL operation")
            }
            Self::RecursiveWithoutAnchor => {
                f.write_str("recursive WITH clause needs an anchor and a recursive member")
            }
            Self::RecursiveColumnCount => {
                f.write_str("query block has incorrect number of result columns")
            }
            Self::SysConnectByPathArguments => {
                f.write_str("invalid number of arguments to SYS_CONNECT_BY_PATH")
            }
            Self::SysConnectByPathSeparator => {
                f.write_str("the SYS_CONNECT_BY_PATH separator must be a literal")
            }
            Self::LockingRead { in_view: false } => {
                f.write_str("FOR UPDATE cannot lock grouped, distinct or combined rows")
            }
            Self::LockingRead { in_view: true } => {
                f.write_str("FOR UPDATE cannot lock the rows of this view")
            }
            Self::LockTableUnknown(name) => {
                write!(f, "unresolved table name `{name}` in locking clause")
            }
            Self::LockTableRepeated(name) => {
                write!(f, "table `{name}` appears in multiple locking clauses")
            }
            Self::TableNotLocked(name) => {
                write!(f, "Table '{name}' was not locked with LOCK TABLES")
            }
            Self::TableReadLocked(name) => {
                write!(
                    f,
                    "Table '{name}' was locked with a READ lock and can't be updated"
                )
            }
            Self::SelectNotGrouped | Self::SelectNotSingleGroup => {
                f.write_str("SELECT expression must be grouped or wrapped in an aggregate function")
            }
            Self::HavingNotGrouped => {
                f.write_str("HAVING expression must be grouped or wrapped in an aggregate function")
            }
            Self::AliasColumnCount => {
                f.write_str("number of column names does not match the query")
            }
            Self::AmbiguousColumn(n) => write!(f, "ambiguous column reference `{n}`"),
            Self::JoinColumnQualifier { natural: true } => {
                f.write_str("column used in NATURAL join cannot have qualifier")
            }
            Self::JoinColumnQualifier { natural: false } => {
                f.write_str("column part of USING clause cannot have qualifier")
            }
            Self::FunctionArgumentCount(n) => write!(f, "invalid number of arguments to {n}"),
            Self::PercentileFraction(n) => write!(f, "{n} takes a constant between 0 and 1"),
            Self::WindowNotAllowed(name) => {
                write!(f, "the window function {name} is not allowed here")
            }
            Self::WindowFrame(fault) => f.write_str(match fault {
                WindowFrameFault::Unordered => "a window frame requires ORDER BY",
                WindowFrameFault::OrderKeys => {
                    "RANGE with an offset requires exactly one ORDER BY expression"
                }
                WindowFrameFault::OrderKeyType => {
                    "RANGE with an offset requires a numeric or temporal ORDER BY expression"
                }
                WindowFrameFault::Offset => "the frame offset is negative or NULL",
                WindowFrameFault::Reversed => "the window frame ends before it starts",
                WindowFrameFault::StartsAtEnd => "a frame cannot start UNBOUNDED FOLLOWING",
                WindowFrameFault::EndsAtStart => "a frame cannot end UNBOUNDED PRECEDING",
                WindowFrameFault::LoneFollowing => {
                    "a frame that starts FOLLOWING needs BETWEEN and an end"
                }
            }),
            Self::WindowOrderNotAllowed => {
                f.write_str("ORDER BY is not allowed in this OVER clause")
            }
            Self::NamedWindow(fault, name) => match fault {
                NamedWindowFault::Undefined => write!(f, "window `{name}` is not defined"),
                NamedWindowFault::Circular => {
                    write!(f, "window `{name}` is defined in terms of itself")
                }
                NamedWindowFault::Duplicate => write!(f, "window `{name}` is defined twice"),
                NamedWindowFault::Partitioned => {
                    write!(f, "a window based on `{name}` cannot define partitioning")
                }
                NamedWindowFault::Framed => {
                    write!(
                        f,
                        "window `{name}` has a frame, so no window can be based on it"
                    )
                }
                NamedWindowFault::Ordered => {
                    write!(f, "a window based on `{name}` cannot override its ORDER BY")
                }
            },
            Self::WindowRequiresOrder(n) => {
                write!(f, "{n} requires ORDER BY in the window specification")
            }
            Self::CurrvalBeforeNextval { schema, name } => {
                write!(f, "CURRVAL before NEXTVAL for sequence {schema}.{name}")
            }
            Self::DefaultWithGenerated => {
                f.write_str("DEFAULT cannot be combined with GENERATED/IDENTITY column")
            }
            Self::ZonedKey => {
                f.write_str("a TIMESTAMP WITH TIME ZONE column cannot be unique or a primary key")
            }
            Self::IndexEnforcesKey(n) => write!(
                f,
                "cannot drop index {n} used for enforcement of the primary key"
            ),
            Self::PrimaryKeyColumnNull(c) => {
                write!(f, "column {c} is part of primary key and cannot be NULL")
            }
            Self::TransactionControlInTrigger(what) => {
                write!(f, "cannot {what} in a trigger")
            }
            Self::SetTransactionNotFirst => {
                f.write_str("SET TRANSACTION must be first statement of transaction")
            }
            Self::StatisticsUnavailable { schema, name } => write!(
                f,
                "Unable to analyze TABLE \"{schema}\".\"{name}\", insufficient privileges or does not exist"
            ),
            Self::PivotAggregate => f.write_str("expect aggregate function inside pivot operation"),
            Self::RecursionDepth(limit) => {
                write!(
                    f,
                    "maximum number of recursive SQL levels ({limit}) exceeded"
                )
            }
            Self::ImpureExpression => {
                f.write_str("only pure functions can be specified in a virtual column expression")
            }
            Self::MutatingTable(name) => write!(
                f,
                "table {name} is mutating, trigger/function may not see it"
            ),
            Self::EnableCheckViolation => {
                f.write_str("cannot validate constraint - check constraint violated")
            }
            Self::EnableUniqueViolation => {
                f.write_str("cannot validate constraint - duplicate keys found")
            }
            Self::EnableForeignKeyViolation => {
                f.write_str("cannot validate constraint - parent key not found")
            }
            Self::SpatialIndexKeyParts => {
                f.write_str("Too many key parts specified; max 1 parts allowed")
            }
            Self::SpatialIndexPrefix => f.write_str(
                "Incorrect prefix key; the used key part isn't a string, the used length is longer than the key part, or the storage engine doesn't support unique prefix keys",
            ),
            Self::SpatialIndexGeometry => {
                f.write_str("A SPATIAL index may only contain a geometrical type column")
            }
            Self::SpatialIndexNotNull => {
                f.write_str("All parts of a SPATIAL index must be NOT NULL")
            }
            Self::ViewCheckOptionFailed(view) => write!(f, "CHECK OPTION failed for view {view}"),
            Self::ColumnHasNoDefault(column) => {
                write!(f, "column {column} has no default value")
            }
            Self::FulltextIndexMissing => {
                f.write_str("no full-text index covers the searched columns")
            }
            Self::DefinerMissing { user, host } => {
                write!(f, "definer {user}@{host} does not exist")
            }
            Self::AggregateInOrderBy(position) => {
                write!(f, "ORDER BY expression {position} contains an aggregate function")
            }
            Self::NoTablesUsed => f.write_str("no tables used"),
            Self::UnknownInformationSchemaTable(name) => {
                write!(f, "unknown information_schema table {name}")
            }
            Self::MultiTableUpdateClause(clause) => {
                write!(f, "multi-table UPDATE cannot use {clause}")
            }
            Self::DerivedTableWithoutAlias => f.write_str("a derived table needs an alias"),
            Self::BuiltinNameApart(name) => write!(f, "function {name} does not exist"),
            Self::DuplicateTableAlias(name) => write!(f, "duplicate table alias {name}"),
            Self::RenameTargetExists(target) => write!(f, "rename target {target} already exists"),
            Self::ViewNotInsertable(target) => write!(f, "view {target} is not insertable"),
            Self::ViewNotUpdatable { action, target } => {
                write!(f, "view {target} is not updatable for {action}")
            }
            Self::ConstraintNotDeferrable => {
                f.write_str("cannot defer a constraint that is not deferrable")
            }
        }
    }
}

/// Kind of schema object a DROP names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectKind {
    Table,
    View,
    MaterializedView,
    Index,
    Sequence,
    Synonym,
    PublicSynonym,
    Trigger,
    Procedure,
    Function,
    Package,
    PackageBody,
    Event,
    Type,
}

impl ObjectKind {
    /// Wording of a missing object: tables and views share one phrase because
    /// a DROP of either reports the same condition.
    pub fn missing_noun(self) -> &'static str {
        match self {
            Self::Table | Self::View | Self::MaterializedView => "table or view",
            other => other.noun(),
        }
    }

    pub fn noun(self) -> &'static str {
        match self {
            Self::Table => "table",
            Self::View => "view",
            Self::MaterializedView => "materialized view",
            Self::Index => "index",
            Self::Sequence => "sequence",
            Self::Synonym => "synonym",
            Self::PublicSynonym => "public synonym",
            Self::Trigger => "trigger",
            Self::Procedure => "procedure",
            Self::Function => "function",
            Self::Package => "package",
            Self::PackageBody => "package body",
            Self::Event => "event",
            Self::Type => "type",
        }
    }
}

/// What a foreign key keeps from being removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferencedTarget {
    /// DROP TABLE of a parent table.
    Table,
    /// TRUNCATE of a parent table.
    Truncate,
    /// Dropping a unique or primary key constraint.
    Key,
    /// Dropping (or setting unused) a parent key column.
    Column,
}

impl ReferencedTarget {
    pub fn noun(self) -> &'static str {
        match self {
            Self::Table => "table",
            Self::Truncate => "truncated table",
            Self::Key => "key",
            Self::Column => "column",
        }
    }
}

/// The constraint operation that found no constraint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConstraintAction {
    Drop,
    Validate,
}

/// What is wrong with a sequence definition or its next value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SequenceFault {
    /// NEXTVAL passed MAXVALUE of a sequence that does not cycle.
    ExceedsMax,
    /// NEXTVAL passed MINVALUE of a descending sequence that does not cycle.
    BelowMin,
    /// The next value does not fit the 64-bit counter.
    CounterOverflow,
    IncrementZero,
    MinExceedsMax,
    MinAboveCurrent {
        min: i64,
        current: i64,
    },
    MaxBelowCurrent {
        max: i64,
        current: i64,
    },
    CacheTooSmall,
    StartNotAlterable,
    /// An option value does not fit the supported 64-bit range.
    ValueOutOfRange,
}

fn sequence_text(name: &str, fault: &SequenceFault) -> String {
    match fault {
        SequenceFault::ExceedsMax => format!("sequence {name} exceeds MAXVALUE"),
        SequenceFault::BelowMin => format!("sequence {name} exceeds MINVALUE"),
        SequenceFault::CounterOverflow => format!("sequence {name} overflow"),
        SequenceFault::IncrementZero => "sequence INCREMENT cannot be zero".to_string(),
        SequenceFault::MinExceedsMax => "sequence MINVALUE cannot exceed MAXVALUE".to_string(),
        SequenceFault::MinAboveCurrent { min, current } => {
            format!("sequence {name} MINVALUE ({min}) cannot exceed current value ({current})")
        }
        SequenceFault::MaxBelowCurrent { max, current } => format!(
            "sequence {name} MAXVALUE ({max}) cannot be less than current value ({current})"
        ),
        SequenceFault::CacheTooSmall => {
            "the number of values to CACHE must be greater than 1".to_string()
        }
        SequenceFault::StartNotAlterable => "cannot alter starting sequence number".to_string(),
        SequenceFault::ValueOutOfRange => "sequence number out of i64 range".to_string(),
    }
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
    IntervalLeading { precision: Option<u8> },
}

/// Unit in which a length limit is counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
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
    /// The session is unusable after an earlier commit of unknown outcome.
    /// This statement did not run; reopen the session and reconcile the
    /// original commit first.
    ReopenSession,
}

impl DbError {
    /// Whether the condition exists only as one vendor's error, with no neutral
    /// meaning a shared layer could act on.
    pub fn is_vendor_specific(&self) -> bool {
        matches!(
            self,
            Self::Oracle { .. } | Self::Mysql { .. } | Self::Evaluator(_)
        )
    }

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
            Self::SessionInvalidated { .. } => Retry::ReopenSession,
            Self::SessionPoisoned => Retry::Transaction,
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

/// A stored definition a condition left on its way to the outer caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefinitionFrame {
    /// `SCHEMA.NAME` of the definition; a table expression is named with its
    /// kind (`default of SCHEMA.TABLE.COLUMN`).
    pub definition: String,
    /// The failing statement in the definition's stored source, when known.
    pub span: Option<Span>,
}

/// How many nested definitions one diagnostic names.
pub const MAX_DEFINITION_FRAMES: usize = 8;

/// The text a renderer appends for the definitions not already named in
/// `text`, innermost first.
pub fn definition_suffix(text: &str, origin: &[DefinitionFrame]) -> String {
    origin
        .iter()
        .map(|frame| format!(" in definition {}", frame.definition))
        .filter(|label| !text.contains(label.as_str()))
        .collect()
}

/// Where a condition surfaced. Batch row offsets are zero-based here and
/// converted by the renderer that needs another convention.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FaultContext {
    pub phase: Phase,
    /// Zero-based row offset within a batch or multi-row operation.
    pub row: Option<u64>,
    pub span: Option<Span>,
    /// The stored definitions the condition came out of, innermost first and
    /// bounded by [`MAX_DEFINITION_FRAMES`], whatever the condition is.
    pub origin: Vec<DefinitionFrame>,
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
    pub state: Option<std::borrow::Cow<'static, str>>,
    pub text: String,
}

impl From<std::io::Error> for DbError {
    fn from(value: std::io::Error) -> Self {
        Self::Storage(value.to_string())
    }
}
