/// Structured database error. Vendor numeric codes live in
/// [`crate::codes`] at the protocol-adapter boundary; the semantic type
/// deliberately carries no vendor methods.
#[derive(Debug, thiserror::Error)]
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
}

impl From<std::io::Error> for DbError {
    fn from(value: std::io::Error) -> Self {
        Self::Storage(value.to_string())
    }
}
