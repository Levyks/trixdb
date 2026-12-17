//! Parser-free dialect policy values and defaults shared by the engine and the
//! SQL frontend profiles. No parser or concrete dialect crate is referenced
//! here; frontend-specific diagnostics stay in the dialect crates.

use std::collections::BTreeMap;

use trixdb_core::{DbError, Value};

/// Separately validated registry of recorded-only `ALTER SESSION` display
/// parameters. Unknown parameters are refused by the parser and again when the
/// session records the value; this registry is the only source of defaults.
pub const DISPLAY_PARAMETER_DEFAULTS: &[(&str, &str)] = &[
    ("NLS_LANGUAGE", "AMERICAN"),
    ("NLS_TERRITORY", "AMERICA"),
    ("NLS_CURRENCY", "$"),
    ("NLS_NUMERIC_CHARACTERS", ".,"),
    ("NLS_SORT", "BINARY"),
    ("NLS_COMP", "BINARY"),
    ("NLS_CALENDAR", "GREGORIAN"),
    ("NLS_LENGTH_SEMANTICS", "BYTE"),
    (
        "NLS_TIMESTAMP_TZ_FORMAT",
        "YYYY-MM-DD HH24:MI:SS.FF TZH:TZM",
    ),
    ("SQL_TRACE", "FALSE"),
    ("STATISTICS_LEVEL", "TYPICAL"),
    ("OPTIMIZER_MODE", "ALL_ROWS"),
    ("CURSOR_SHARING", "EXACT"),
    ("TRACEFILE_IDENTIFIER", ""),
    ("TIMED_STATISTICS", "FALSE"),
    ("RECYCLEBIN", "OFF"),
    ("PLSQL_WARNINGS", "DISABLE:ALL"),
    ("PLSQL_OPTIMIZE_LEVEL", "2"),
    ("SKIP_UNUSABLE_INDEXES", "FALSE"),
];

/// Whether `name` belongs to the validated display-only registry.
pub fn is_display_parameter(name: &str) -> bool {
    name.starts_with("NLS_")
        && name.len() > 4
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        || DISPLAY_PARAMETER_DEFAULTS
            .iter()
            .any(|(known, _)| *known == name)
}

/// The registered default of a display parameter, when one is documented.
pub fn display_parameter_default(name: &str) -> Option<&'static str> {
    DISPLAY_PARAMETER_DEFAULTS
        .iter()
        .find_map(|(known, default)| (*known == name).then_some(*default))
}

/// The session values MySQL system variables read.
pub struct MysqlSessionValues<'a> {
    /// Variables the session has set.
    pub assigned: &'a BTreeMap<String, Value>,
    pub autocommit: bool,
    pub last_insert_id: u64,
}

/// MySQL's reported server version for this profile.
pub const MYSQL_SERVER_VERSION: &str = "8.4.0-trixdb";

/// The `sql_mode` a session starts with.
pub const MYSQL_SQL_MODE: &str = "ONLY_FULL_GROUP_BY,STRICT_TRANS_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION";

fn text(value: &str) -> Value {
    Value::Varchar(value.to_string())
}

/// The value of the MySQL system variable `name` (upper-case, without `@@`).
/// Unknown names produce the profile's semantic unknown-variable error.
pub fn mysql_system_variable(
    session: &MysqlSessionValues<'_>,
    name: &str,
) -> Result<Value, DbError> {
    let name = name
        .strip_prefix("SESSION.")
        .or_else(|| name.strip_prefix("GLOBAL."))
        .or_else(|| name.strip_prefix("LOCAL."))
        .unwrap_or(name);
    if let Some(set) = session.assigned.get(name) {
        return Ok(set.clone());
    }
    Ok(match name {
        "AUTOCOMMIT" => Value::Int64(i64::from(session.autocommit)),
        "MAX_ALLOWED_PACKET" => Value::Int64(67_108_864),
        "NET_BUFFER_LENGTH" => Value::Int64(16_384),
        "NET_WRITE_TIMEOUT" | "NET_READ_TIMEOUT" => Value::Int64(60),
        "WAIT_TIMEOUT" | "INTERACTIVE_TIMEOUT" => Value::Int64(28_800),
        "LOWER_CASE_TABLE_NAMES" => Value::Int64(0),
        "AUTO_INCREMENT_INCREMENT" | "AUTO_INCREMENT_OFFSET" => Value::Int64(1),
        "SQL_SAFE_UPDATES" | "FOREIGN_KEY_CHECKS" | "UNIQUE_CHECKS" => {
            Value::Int64(i64::from(name != "SQL_SAFE_UPDATES"))
        }
        "SQL_MODE" => text(MYSQL_SQL_MODE),
        "VERSION" => text(MYSQL_SERVER_VERSION),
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
        "INNODB_LOCK_WAIT_TIMEOUT" => Value::Int64(50),
        "TRANSACTION_READ_ONLY" | "MAX_SP_RECURSION_DEPTH" | "LOG_BIN_TRUST_FUNCTION_CREATORS" => {
            Value::Int64(0)
        }
        "INIT_CONNECT" => text(""),
        "LICENSE" => text("Apache-2.0"),
        "HOSTNAME" => text("trixdb"),
        "PORT" => Value::Int64(3306),
        "SQL_SELECT_LIMIT" => Value::Decimal("18446744073709551615".parse().unwrap_or_default()),
        "LAST_INSERT_ID" => Value::Int64(i64::try_from(session.last_insert_id).unwrap_or(i64::MAX)),
        _ => {
            return Err(DbError::UnknownSystemVariable(name.to_string()));
        }
    })
}
