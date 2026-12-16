//! Constructors for conditions that exist in the MySQL language only: MySQL
//! system variables and MySQL-only statements. The result is the
//! frontend-owned raw [`DbError::Mysql`]; the MySQL renderer passes it through
//! and the Oracle renderer wraps it in a defined generic error.

use trixdb_core::DbError;

fn my(code: u16, message: impl Into<String>) -> DbError {
    DbError::Mysql {
        code,
        message: message.into(),
    }
}

/// ER_UNKNOWN_SYSTEM_VARIABLE.
pub fn unknown_system_variable(name: &str) -> DbError {
    my(
        1193,
        format!("Unknown system variable '{}'", name.to_ascii_lowercase()),
    )
}

/// ER_DB_CREATE_EXISTS.
pub fn database_exists(schema: &str) -> DbError {
    my(
        1007,
        format!(
            "Can't create database '{}'; database exists",
            schema.to_lowercase()
        ),
    )
}

/// ER_DB_DROP_EXISTS.
pub fn database_missing(schema: &str) -> DbError {
    my(
        1008,
        format!(
            "Can't drop database '{}'; database doesn't exist",
            schema.to_lowercase()
        ),
    )
}

/// ER_DB_DROP_RMDIR; nothing has been changed.
pub fn database_not_empty(schema: &str) -> DbError {
    my(
        1010,
        format!(
            "Error dropping database '{}'; dropping a database that still holds tables or views is not supported yet (drop them first)",
            schema.to_lowercase()
        ),
    )
}
