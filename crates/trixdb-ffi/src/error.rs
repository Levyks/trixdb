use boltffi::{data, error};
use trixdb::{BatchFailure, DbError, Dialect, FaultContext, Phase, Retry};

#[data]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    Syntax,
    TableNotFound,
    InvalidObject,
    TableAlreadyExists,
    ColumnNotFound,
    UniqueViolation,
    NotNullViolation,
    ForeignKeyViolation,
    CheckViolation,
    TypeMismatch,
    OutOfRange,
    NumericOverflow,
    ValueTooLong,
    DivisionByZero,
    InvalidNumber,
    InvalidTemporal,
    SerializationConflict,
    DeadlockDetected,
    LockWaitTimeout,
    ResourceBusy,
    AuthenticationFailed,
    InsufficientPrivileges,
    ReadOnlyTransaction,
    Cancelled,
    SavepointMissing,
    CommitOutcomeUnknown,
    RecoveryRequired,
    SessionInvalidated,
    SessionPoisoned,
    StaleStatement,
    WrongEngine,
    Unsupported,
    HandleClosed,
    InvalidArgument,
    Storage,
    ResourceExceeded,
    BatchFailed,
    VendorError,
    Internal,
}

#[data]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryKind {
    Never,
    Transaction,
    Reprepare,
    OutcomeUnknown,
    ReopenSession,
}

#[data]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorPhase {
    Connect,
    Prepare,
    Execute,
    Fetch,
    Commit,
    Rollback,
}

#[error]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrixError {
    pub code: ErrorCode,
    pub sql_state: String,
    pub vendor_code: i32,
    pub retry: RetryKind,
    pub phase: ErrorPhase,
    pub message: String,
    pub batch_row: Option<u64>,
    pub batch_committed: Option<u64>,
    /// Exact affected-row counts of commands executed before a batch failure.
    pub batch_counts: Vec<u64>,
}

impl std::fmt::Display for TrixError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}:{}] {}", self.sql_state, self.vendor_code, self.message)
    }
}

impl std::error::Error for TrixError {}

impl From<Retry> for RetryKind {
    fn from(value: Retry) -> Self {
        match value {
            Retry::Never => Self::Never,
            Retry::Transaction => Self::Transaction,
            Retry::Reprepare => Self::Reprepare,
            Retry::OutcomeUnknown => Self::OutcomeUnknown,
            Retry::ReopenSession => Self::ReopenSession,
        }
    }
}

impl From<Phase> for ErrorPhase {
    fn from(value: Phase) -> Self {
        match value {
            Phase::Connect => Self::Connect,
            Phase::Prepare => Self::Prepare,
            Phase::Execute => Self::Execute,
            Phase::Fetch => Self::Fetch,
            Phase::Commit => Self::Commit,
            Phase::Rollback => Self::Rollback,
        }
    }
}

impl TrixError {
    pub fn handle_closed(kind: &str) -> Self {
        Self {
            code: ErrorCode::HandleClosed,
            sql_state: "08003".to_string(),
            vendor_code: 0,
            retry: RetryKind::Never,
            phase: ErrorPhase::Execute,
            message: format!("{kind} is closed"),
            batch_row: None,
            batch_committed: None,
            batch_counts: Vec::new(),
        }
    }

    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::InvalidArgument,
            sql_state: "22023".to_string(),
            vendor_code: 0,
            retry: RetryKind::Never,
            phase: ErrorPhase::Execute,
            message: message.into(),
            batch_row: None,
            batch_committed: None,
            batch_counts: Vec::new(),
        }
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::Internal,
            sql_state: "XX000".to_string(),
            vendor_code: 0,
            retry: RetryKind::Never,
            phase: ErrorPhase::Execute,
            message: message.into(),
            batch_row: None,
            batch_committed: None,
            batch_counts: Vec::new(),
        }
    }

    pub fn from_db_error(
        err: DbError,
        dialect: Dialect,
        context: Option<FaultContext>,
        fallback_phase: ErrorPhase,
    ) -> Self {
        let retry = RetryKind::from(err.retry());
        let phase = context.as_ref()
            .map(|ctx| ErrorPhase::from(ctx.phase))
            .unwrap_or(fallback_phase);
        let (code, fallback_state) = classify_db_error(&err);
        let context = context.unwrap_or_else(|| FaultContext::in_phase(match phase {
            ErrorPhase::Connect => Phase::Connect,
            ErrorPhase::Prepare => Phase::Prepare,
            ErrorPhase::Execute => Phase::Execute,
            ErrorPhase::Fetch => Phase::Fetch,
            ErrorPhase::Commit => Phase::Commit,
            ErrorPhase::Rollback => Phase::Rollback,
        }));
        let diagnostic = trixdb::render_diagnostic(dialect, &trixdb::Fault::new(err, context));
        let sql_state = diagnostic.state.unwrap_or(fallback_state);
        let vendor_code = diagnostic.code as i32;
        let message = diagnostic.text;
        Self {
            code,
            sql_state: sql_state.to_string(),
            vendor_code,
            retry,
            phase,
            message,
            batch_row: None,
            batch_committed: None,
            batch_counts: Vec::new(),
        }
    }

    pub fn from_batch_failure(
        failure: BatchFailure,
        dialect: Dialect,
        context: Option<FaultContext>,
    ) -> Self {
        let mut mapped = Self::from_db_error(failure.error, dialect, context, ErrorPhase::Execute);
        mapped.batch_row = Some(failure.row as u64);
        mapped.batch_committed = Some(failure.committed_rows as u64);
        mapped
    }
}

fn classify_db_error(err: &DbError) -> (ErrorCode, &'static str) {
    match err {
        DbError::Syntax(_) | DbError::PlsqlCompile(_) => (
            ErrorCode::Syntax,
            "42000",
        ),
        DbError::TableNotFound(_) => (
            ErrorCode::TableNotFound,
            "42S02",
        ),
        DbError::InvalidObject(_) | DbError::ProgramUnitNotFound(_) => (
            ErrorCode::InvalidObject,
            "42000",
        ),
        DbError::TableAlreadyExists(_) => (
            ErrorCode::TableAlreadyExists,
            "42S01",
        ),
        DbError::ColumnNotFound(_) => (
            ErrorCode::ColumnNotFound,
            "42S22",
        ),
        DbError::UniqueViolation(_) => (
            ErrorCode::UniqueViolation,
            "23000",
        ),
        DbError::NotNullViolation(_) | DbError::SetNullOnNotNull { .. } | DbError::ColumnHasNulls { .. } => (
            ErrorCode::NotNullViolation,
            "23000",
        ),
        DbError::ForeignKeyParentMissing(_) => (
            ErrorCode::ForeignKeyViolation,
            "23000",
        ),
        DbError::ForeignKeyChildExists(_) | DbError::ReferencedKeyInUse { .. } => (
            ErrorCode::ForeignKeyViolation,
            "23000",
        ),
        DbError::CheckViolation { .. } => (
            ErrorCode::CheckViolation,
            "23000",
        ),
        DbError::TypeMismatch(_) | DbError::SetOperationTypeMismatch { .. } => (
            ErrorCode::TypeMismatch,
            "22000",
        ),
        DbError::OutOfRange { .. } => (
            ErrorCode::OutOfRange,
            "22003",
        ),
        DbError::NumericOverflow { .. } => (
            ErrorCode::NumericOverflow,
            "22003",
        ),
        DbError::ValueTooLong { .. } | DbError::AggregateOutputTooLong { .. } => (
            ErrorCode::ValueTooLong,
            "22001",
        ),
        DbError::DivisionByZero => (
            ErrorCode::DivisionByZero,
            "22012",
        ),
        DbError::InvalidNumber { .. } => (
            ErrorCode::InvalidNumber,
            "22018",
        ),
        DbError::InvalidTemporal { .. } | DbError::UnknownTimeZone(_) => (
            ErrorCode::InvalidTemporal,
            "22007",
        ),
        DbError::SerializationConflict => (
            ErrorCode::SerializationConflict,
            "40001",
        ),
        DbError::DeadlockDetected => (
            ErrorCode::DeadlockDetected,
            "40001",
        ),
        DbError::LockWaitTimeout => (
            ErrorCode::LockWaitTimeout,
            "HY000",
        ),
        DbError::ResourceBusy(_) => (
            ErrorCode::ResourceBusy,
            "HY000",
        ),
        DbError::AuthenticationFailed => (
            ErrorCode::AuthenticationFailed,
            "28000",
        ),
        DbError::InsufficientPrivileges(_)
        | DbError::CreateSessionDenied(_)
        | DbError::NotGranted(_) => (
            ErrorCode::InsufficientPrivileges,
            "42000",
        ),
        DbError::ReadOnlyTransaction => (
            ErrorCode::ReadOnlyTransaction,
            "25006",
        ),
        DbError::Cancelled => (
            ErrorCode::Cancelled,
            "HY008",
        ),
        DbError::SavepointMissing(_) => (
            ErrorCode::SavepointMissing,
            "3B001",
        ),
        DbError::CommitOutcomeUnknown { .. } => (ErrorCode::CommitOutcomeUnknown, "08007"),
        DbError::RecoveryRequired(_) => (ErrorCode::RecoveryRequired, "08006"),
        DbError::SessionInvalidated { .. } => (ErrorCode::SessionInvalidated, "08003"),
        DbError::SessionPoisoned => (ErrorCode::SessionPoisoned, "08003"),
        DbError::StaleStatement(_) => (ErrorCode::StaleStatement, "0A000"),
        DbError::WrongEngine(_) => (ErrorCode::WrongEngine, "08000"),
        DbError::Unsupported(_) => (ErrorCode::Unsupported, "0A000"),
        DbError::Storage(_) | DbError::Partition(_) => (ErrorCode::Storage, "HY000"),
        DbError::ResourceExceeded(_) => (ErrorCode::ResourceExceeded, "53000"),
        DbError::Oracle { .. } => (ErrorCode::VendorError, "HY000"),
        DbError::Mysql { .. } => (ErrorCode::VendorError, "HY000"),
        DbError::ColumnCountMismatch { .. }
        | DbError::SetOperationColumnCount { .. }
        | DbError::DuplicateColumn(_)
        | DbError::ColumnAlreadyExists(_)
        | DbError::IndexAlreadyExists(_)
        | DbError::ConstraintNameInUse(_)
        | DbError::PrimaryKeyExists
        | DbError::CannotDropAllColumns
        | DbError::ConstraintMissing { .. }
        | DbError::DropTargetMissing { .. }
        | DbError::DistinctOrderByNotSelected(_)
        | DbError::SingleRowSubqueryMultiRow
        | DbError::SubqueryTooManyColumns { .. }
        | DbError::DmlInQuery
        | DbError::ConnectByLoop
        | DbError::InvalidBucketCount { .. }
        | DbError::UnknownPrincipal(_)
        | DbError::UnknownSchema(_)
        | DbError::NameConflict(_)
        | DbError::Sequence { .. }
        | DbError::Identity(_)
        | DbError::Rule(_)
        | DbError::Function(_) => (ErrorCode::InvalidArgument, "42000"),
        DbError::Internal(_) => (ErrorCode::Internal, "XX000"),
    }
}
