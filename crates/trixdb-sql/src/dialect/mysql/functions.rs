//! What the shared binder asks about MySQL function names. Scalar calls and
//! aggregates are bound by [`crate::dialect::mysql::expression`] and [`crate::dialect::mysql::aggregates`].

use trixdb_ir::expr::{Builtin, BuiltinDef, ScalarFunc, common_builtin};
use trixdb_ir::mysql::function;

/// Names read without parentheses whose value belongs to the statement.
const SYSTEM_VALUES: [&str; 9] = [
    "CURRENT_DATE",
    "CURRENT_TIME",
    "CURRENT_TIMESTAMP",
    "CURRENT_USER",
    "LOCALTIME",
    "LOCALTIMESTAMP",
    "UTC_DATE",
    "UTC_TIME",
    "UTC_TIMESTAMP",
];

/// Calls that read the statement, the session, the server or chance.
const NONDETERMINISTIC: [&str; 33] = [
    "BENCHMARK",
    "CONNECTION_ID",
    "CURDATE",
    "CURRENT_ROLE",
    "CURTIME",
    "DATABASE",
    "FOUND_ROWS",
    "GET_LOCK",
    "IS_FREE_LOCK",
    "IS_USED_LOCK",
    "LAST_INSERT_ID",
    "LOAD_FILE",
    "NOW",
    "RAND",
    "RANDOM_BYTES",
    "RELEASE_ALL_LOCKS",
    "RELEASE_LOCK",
    "ROW_COUNT",
    "SCHEMA",
    "SESSION_USER",
    "SLEEP",
    "SOURCE_POS_WAIT",
    "STATEMENT_DIGEST",
    "SYSDATE",
    "SYSTEM_USER",
    "USER",
    "UNIX_TIMESTAMP",
    "UUID",
    "UUID_SHORT",
    "UUID_V4",
    "UUID_V7",
    "VERSION",
    "WAIT_FOR_EXECUTED_GTID_SET",
];

/// The window functions, and the functions TrixDB adds.
pub fn lookup(name: &str) -> Option<BuiltinDef> {
    match name {
        "UUID_V4" => Some(BuiltinDef::scalar(ScalarFunc::UuidV4, 0, 0)),
        "UUID_V7" => Some(BuiltinDef::scalar(ScalarFunc::UuidV7, 0, 0)),
        "UUID_V7_MIN" => Some(BuiltinDef::scalar(ScalarFunc::UuidV7Min, 1, 1)),
        "UUID_V7_MAX" => Some(BuiltinDef::scalar(ScalarFunc::UuidV7Max, 1, 1)),
        _ => common_builtin(name).filter(|def| matches!(def.kind, Builtin::Window(_))),
    }
}

/// Every aggregate is bound by this frontend.
pub fn is_ordered_aggregate(name: &str) -> bool {
    crate::dialect::mysql::aggregates::is_aggregate(name)
}

pub fn is_system_value(name: &str) -> bool {
    SYSTEM_VALUES.contains(&name)
}

/// Whether a call of `name` may not repeat its result, which a stored check,
/// generated column or expression index cannot accept.
pub fn is_nondeterministic_call(name: &str) -> bool {
    is_system_value(name) || NONDETERMINISTIC.contains(&name)
}

/// Whether `name` is a function of this dialect.
pub fn is_known(name: &str) -> bool {
    lookup(name).is_some()
        || is_ordered_aggregate(name)
        || is_system_value(name)
        || function(name).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_determinism() {
        assert!(is_known("CHARACTER_LENGTH"));
        assert!(is_known("ROW_NUMBER"));
        assert!(!is_known("NVL"));
        assert!(is_ordered_aggregate("COUNT"));
        assert!(is_nondeterministic_call("UUID"));
        assert!(is_nondeterministic_call("NOW"));
        assert!(is_nondeterministic_call("LAST_INSERT_ID"));
        assert!(!is_nondeterministic_call("UPPER"));
    }
}
