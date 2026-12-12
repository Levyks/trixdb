/// Structured database error. Codes are deliberately stable because protocol
/// adapters map them onto wire-level database errors.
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

impl DbError {
    /// Oracle ORA-xxxxx error code.
    pub fn oracle_code(&self) -> u32 {
        match self {
            Self::Syntax(_) => 900,
            Self::TableNotFound(_) => 942,
            Self::InvalidObject(_) => 4063,
            Self::TableAlreadyExists(_) => 955,
            Self::ColumnNotFound(_) => 904,
            Self::UniqueViolation(_) => 1,
            Self::NotNullViolation(_) => 1400,
            Self::TypeMismatch(_) => 932,
            Self::SerializationConflict => 8177,
            Self::Partition(_) => 14400,
            Self::Storage(_) => 600,
            Self::AuthenticationFailed => 1017,
            Self::Unsupported(_) => 3001,
            Self::Constraint(_) => 2290,
            Self::Internal(_) => 600,
        }
    }

    /// MySQL error number. Kept in the core error type even though the MySQL
    /// listener is intentionally outside the current implementation scope.
    pub fn mysql_code(&self) -> u16 {
        match self {
            Self::Syntax(_) => 1064,
            Self::TableNotFound(_) => 1146,
            Self::InvalidObject(_) => 1356,
            Self::TableAlreadyExists(_) => 1050,
            Self::ColumnNotFound(_) => 1054,
            Self::UniqueViolation(_) => 1062,
            Self::NotNullViolation(_) => 1048,
            Self::TypeMismatch(_) => 1366,
            Self::SerializationConflict => 1213,
            Self::Partition(_) => 1526,
            Self::Storage(_) => 1105,
            Self::AuthenticationFailed => 1045,
            Self::Unsupported(_) => 1235,
            Self::Constraint(_) => 3819,
            Self::Internal(_) => 1105,
        }
    }
}

impl From<std::io::Error> for DbError {
    fn from(value: std::io::Error) -> Self {
        Self::Storage(value.to_string())
    }
}
