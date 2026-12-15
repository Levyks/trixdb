//! MySQL system variables (`@@name`, `@@session.name`, `@@global.name`).
//!
//! A variable a session has set reads back what it set; the others read as
//! the defaults of a MySQL 8.4 server. Unknown names fail with error 1193,
//! as on a real server.

use trixdb_core::{DbError, Value};

use crate::SessionConfig;

/// The server version the engine reports.
pub const SERVER_VERSION: &str = "8.4.0-trixdb";

const SQL_MODE: &str = "ONLY_FULL_GROUP_BY,STRICT_TRANS_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION";

fn text(value: &str) -> Value {
    Value::Varchar(value.to_string())
}

/// The value of the system variable `name` (upper-case, without `@@`).
pub(crate) fn system_variable(config: &SessionConfig, name: &str) -> Result<Value, DbError> {
    let name = name
        .strip_prefix("SESSION.")
        .or_else(|| name.strip_prefix("GLOBAL."))
        .or_else(|| name.strip_prefix("LOCAL."))
        .unwrap_or(name);
    if let Some(set) = config.session_params.get(name) {
        return Ok(match set.parse::<i64>() {
            Ok(number) => Value::Int64(number),
            Err(_) => Value::Varchar(set.clone()),
        });
    }
    Ok(match name {
        "AUTOCOMMIT" => Value::Int64(i64::from(config.autocommit)),
        "MAX_ALLOWED_PACKET" => Value::Int64(67_108_864),
        "NET_BUFFER_LENGTH" => Value::Int64(16_384),
        "NET_WRITE_TIMEOUT" | "NET_READ_TIMEOUT" => Value::Int64(60),
        "WAIT_TIMEOUT" | "INTERACTIVE_TIMEOUT" => Value::Int64(28_800),
        "LOWER_CASE_TABLE_NAMES" => Value::Int64(0),
        "AUTO_INCREMENT_INCREMENT" | "AUTO_INCREMENT_OFFSET" => Value::Int64(1),
        "SQL_SAFE_UPDATES" | "FOREIGN_KEY_CHECKS" | "UNIQUE_CHECKS" => {
            Value::Int64(i64::from(name != "SQL_SAFE_UPDATES"))
        }
        "SQL_MODE" => text(SQL_MODE),
        "VERSION" => text(SERVER_VERSION),
        "VERSION_COMMENT" => text("TrixDB"),
        "VERSION_COMPILE_OS" => text("trixdb"),
        "CHARACTER_SET_CLIENT"
        | "CHARACTER_SET_CONNECTION"
        | "CHARACTER_SET_RESULTS"
        | "CHARACTER_SET_SERVER"
        | "CHARACTER_SET_DATABASE" => text("utf8mb4"),
        "COLLATION_CONNECTION" | "COLLATION_SERVER" | "COLLATION_DATABASE" => {
            text("utf8mb4_0900_ai_ci")
        }
        "TIME_ZONE" => text("SYSTEM"),
        "SYSTEM_TIME_ZONE" => text("UTC"),
        "TRANSACTION_ISOLATION" | "TX_ISOLATION" => text("REPEATABLE-READ"),
        "INIT_CONNECT" => text(""),
        "LICENSE" => text("Apache-2.0"),
        "HOSTNAME" => text("trixdb"),
        "PORT" => Value::Int64(3306),
        "SQL_SELECT_LIMIT" => Value::Decimal("18446744073709551615".parse().unwrap_or_default()),
        "LAST_INSERT_ID" => Value::Int64(i64::try_from(config.last_insert_id).unwrap_or(i64::MAX)),
        _ => {
            return Err(DbError::Oracle {
                code: 1193,
                message: format!("Unknown system variable '{}'", name.to_ascii_lowercase()),
            });
        }
    })
}

/// A user variable (`@name`) is kept in the session parameters under its
/// upper-case name with the `@` prefix, as `kind:text`.
pub(crate) fn encode_user_variable(value: &Value) -> String {
    match value {
        Value::Null => "n:".into(),
        Value::Int64(v) => format!("i:{v}"),
        Value::Float64(v) => format!("f:{v}"),
        Value::Decimal(v) => format!("d:{v}"),
        Value::Varchar(s) => format!("s:{s}"),
        other => format!("s:{}", crate::values::value_to_display_string(other)),
    }
}

pub(crate) fn decode_user_variable(text: &str) -> Value {
    match text.split_once(':') {
        Some(("i", v)) => v.parse().map_or(Value::Null, Value::Int64),
        Some(("f", v)) => v.parse().map_or(Value::Null, Value::Float64),
        Some(("d", v)) => v.parse().map_or(Value::Null, Value::Decimal),
        Some(("s", v)) => Value::Varchar(v.to_string()),
        _ => Value::Null,
    }
}

/// The value of user variable `name`, `NULL` when never set.
pub(crate) fn user_variable(config: &SessionConfig, name: &str) -> Value {
    config
        .session_params
        .get(&format!("@{}", name.to_uppercase()))
        .map_or(Value::Null, |text| decode_user_variable(text))
}
