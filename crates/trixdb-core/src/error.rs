/// Structured database error. Vendor numeric codes live in
/// [`crate::codes`] at the protocol-adapter boundary; the semantic type
/// deliberately carries no vendor methods.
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
    UniqueViolation(String),
    #[error("cannot insert NULL into NOT NULL column: {0}")]
    NotNullViolation(String),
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
    /// An Oracle error identified by its own number, for conditions that have
    /// no dialect-neutral variant.
    #[error("ORA-{code:05}: {message}")]
    Oracle { code: u32, message: String },
    /// A MySQL error identified by its own number, for conditions that have
    /// no dialect-neutral variant.
    #[error("{message}")]
    Mysql { code: u16, message: String },
}

impl From<std::io::Error> for DbError {
    fn from(value: std::io::Error) -> Self {
        Self::Storage(value.to_string())
    }
}
