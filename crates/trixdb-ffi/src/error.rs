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
        let phase = context
            .map(|ctx| ErrorPhase::from(ctx.phase))
            .unwrap_or(fallback_phase);
        let message = err.to_string();
        let (code, sql_state, vendor_code) = classify_db_error(&err, dialect);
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

fn classify_db_error(err: &DbError, dialect: Dialect) -> (ErrorCode, &'static str, i32) {
    let is_oracle = matches!(dialect, Dialect::Oracle);
    match err {
        DbError::Syntax(_) | DbError::PlsqlCompile(_) => (
            ErrorCode::Syntax,
            "42000",
            if is_oracle { 900 } else { 1064 },
        ),
        DbError::TableNotFound(_) => (
            ErrorCode::TableNotFound,
            "42S02",
            if is_oracle { 942 } else { 1146 },
        ),
        DbError::InvalidObject(_) | DbError::ProgramUnitNotFound(_) => (
            ErrorCode::InvalidObject,
            "42000",
            if is_oracle { 4043 } else { 1305 },
        ),
        DbError::TableAlreadyExists(_) => (
            ErrorCode::TableAlreadyExists,
            "42S01",
            if is_oracle { 955 } else { 1050 },
        ),
        DbError::ColumnNotFound(_) => (
            ErrorCode::ColumnNotFound,
            "42S22",
            if is_oracle { 904 } else { 1054 },
        ),
        DbError::UniqueViolation(_) => (
            ErrorCode::UniqueViolation,
            "23000",
            if is_oracle { 1 } else { 1062 },
        ),
        DbError::NotNullViolation(_) | DbError::SetNullOnNotNull { .. } | DbError::ColumnHasNulls { .. } => (
            ErrorCode::NotNullViolation,
            "23000",
            if is_oracle { 1400 } else { 1048 },
        ),
        DbError::ForeignKeyParentMissing(_) => (
            ErrorCode::ForeignKeyViolation,
            "23000",
            if is_oracle { 2291 } else { 1452 },
        ),
        DbError::ForeignKeyChildExists(_) | DbError::ReferencedKeyInUse { .. } => (
            ErrorCode::ForeignKeyViolation,
            "23000",
            if is_oracle { 2292 } else { 1451 },
        ),
        DbError::CheckViolation { .. } => (
            ErrorCode::CheckViolation,
            "23000",
            if is_oracle { 2290 } else { 3819 },
        ),
        DbError::TypeMismatch(_) | DbError::SetOperationTypeMismatch { .. } => (
            ErrorCode::TypeMismatch,
            "22000",
            if is_oracle { 932 } else { 1366 },
        ),
        DbError::OutOfRange { .. } => (
            ErrorCode::OutOfRange,
            "22003",
            if is_oracle { 1438 } else { 1264 },
        ),
        DbError::NumericOverflow { .. } => (
            ErrorCode::NumericOverflow,
            "22003",
            if is_oracle { 1426 } else { 1690 },
        ),
        DbError::ValueTooLong { .. } | DbError::AggregateOutputTooLong { .. } => (
            ErrorCode::ValueTooLong,
            "22001",
            if is_oracle { 12899 } else { 1406 },
        ),
        DbError::DivisionByZero => (
            ErrorCode::DivisionByZero,
            "22012",
            if is_oracle { 1476 } else { 1365 },
        ),
        DbError::InvalidNumber { .. } => (
            ErrorCode::InvalidNumber,
            "22018",
            if is_oracle { 1722 } else { 1366 },
        ),
        DbError::InvalidTemporal { .. } | DbError::UnknownTimeZone(_) => (
            ErrorCode::InvalidTemporal,
            "22007",
            if is_oracle { 1843 } else { 1292 },
        ),
        DbError::SerializationConflict => (
            ErrorCode::SerializationConflict,
            "40001",
            if is_oracle { 8177 } else { 1213 },
        ),
        DbError::DeadlockDetected => (
            ErrorCode::DeadlockDetected,
            "40001",
            if is_oracle { 60 } else { 1213 },
        ),
        DbError::LockWaitTimeout => (
            ErrorCode::LockWaitTimeout,
            "HY000",
            if is_oracle { 30006 } else { 1205 },
        ),
        DbError::ResourceBusy(_) => (
            ErrorCode::ResourceBusy,
            "HY000",
            if is_oracle { 54 } else { 1205 },
        ),
        DbError::AuthenticationFailed => (
            ErrorCode::AuthenticationFailed,
            "28000",
            if is_oracle { 1017 } else { 1045 },
        ),
        DbError::InsufficientPrivileges(_)
        | DbError::CreateSessionDenied(_)
        | DbError::NotGranted(_) => (
            ErrorCode::InsufficientPrivileges,
            "42000",
            if is_oracle { 1031 } else { 1142 },
        ),
        DbError::ReadOnlyTransaction => (
            ErrorCode::ReadOnlyTransaction,
            "25006",
            if is_oracle { 1456 } else { 1792 },
        ),
        DbError::Cancelled => (
            ErrorCode::Cancelled,
            "HY008",
            if is_oracle { 1013 } else { 1317 },
        ),
        DbError::SavepointMissing(_) => (
            ErrorCode::SavepointMissing,
            "3B001",
            if is_oracle { 1086 } else { 1305 },
        ),
        DbError::CommitOutcomeUnknown { .. } => (ErrorCode::CommitOutcomeUnknown, "08007", 0),
        DbError::RecoveryRequired(_) => (ErrorCode::RecoveryRequired, "08006", 0),
        DbError::SessionInvalidated { .. } => (ErrorCode::SessionInvalidated, "08003", 0),
        DbError::SessionPoisoned => (ErrorCode::SessionPoisoned, "08003", 0),
        DbError::StaleStatement(_) => (ErrorCode::StaleStatement, "0A000", 0),
        DbError::WrongEngine(_) => (ErrorCode::WrongEngine, "08000", 0),
        DbError::Unsupported(_) => (ErrorCode::Unsupported, "0A000", 0),
        DbError::Storage(_) | DbError::Partition(_) => (ErrorCode::Storage, "HY000", 0),
        DbError::ResourceExceeded(_) => (ErrorCode::ResourceExceeded, "53000", 0),
        DbError::Oracle { code, .. } => (ErrorCode::VendorError, "HY000", *code as i32),
        DbError::Mysql { code, .. } => (ErrorCode::VendorError, "HY000", *code as i32),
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
        | DbError::Function(_) => (ErrorCode::InvalidArgument, "42000", 0),
        DbError::Internal(_) => (ErrorCode::Internal, "XX000", 0),
    }
}
