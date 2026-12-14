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
    #[error("partition error: {0}")]
    Partition(String),
    #[error("storage I/O error: {0}")]
    Storage(String),
    #[error("authentication failed")]
    AuthenticationFailed,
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
    /// A blocking operator (sort, hash build, aggregate) exceeded its byte
    /// budget. The statement fails explicitly rather than exhausting memory;
    /// spilling is not implemented.
    #[error("resource budget exceeded: {0}")]
    ResourceExceeded(String),
}

impl From<std::io::Error> for DbError {
    fn from(value: std::io::Error) -> Self {
        Self::Storage(value.to_string())
    }
}
