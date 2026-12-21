//! Oracle builtin spellings and arity. Another frontend's names are not
//! reachable here, so a foreign function fails at bind time.

use trixdb_ir::expr::{
    Builtin, BuiltinDef, Determinism, JsonFunc, ScalarFunc, WindowKind, common_builtin,
};

/// Names read without parentheses whose value belongs to the statement or the
/// session.
const SYSTEM_VALUES: [&str; 6] = [
    "SYSDATE",
    "SYSTIMESTAMP",
    "CURRENT_DATE",
    "CURRENT_TIMESTAMP",
    "LOCALTIMESTAMP",
    "USER",
];

/// The JSON function `name` with its argument count range.
pub fn json_function(name: &str) -> Option<(JsonFunc, usize, usize)> {
    Some(match name {
        "JSON_VALUE" => (JsonFunc::Value, 2, 2),
        "JSON_QUERY" => (JsonFunc::Query, 2, 2),
        "JSON_EXISTS" => (JsonFunc::Exists, 2, 2),
        _ => return None,
    })
}

/// Whether `name` is an aggregate over an ordering.
pub fn is_ordered_aggregate(name: &str) -> bool {
    matches!(
        name,
        "LISTAGG" | "MEDIAN" | "PERCENTILE_CONT" | "PERCENTILE_DISC"
    ) || name
        .strip_prefix("KEEP_FIRST_")
        .or_else(|| name.strip_prefix("KEEP_LAST_"))
        .is_some_and(|inner| matches!(inner, "COUNT" | "SUM" | "MIN" | "MAX" | "AVG"))
}

/// Resolve an upper-cased function name.
pub fn lookup(name: &str) -> Option<BuiltinDef> {
    // The shared table also has spellings Oracle does not.
    let shared = || {
        common_builtin(name).filter(|def| {
            !matches!(def.kind, Builtin::Scalar(_)) || matches!(name, "CEIL" | "FLOOR")
        })
    };
    oracle_only(name).or_else(shared)
}

pub fn is_system_value(name: &str) -> bool {
    SYSTEM_VALUES.contains(&name)
}

/// Whether `name` is a function of this dialect, including the spellings the
/// Oracle lowering consumes before the shared binder sees them.
pub fn is_known(name: &str) -> bool {
    lookup(name).is_some()
        || is_ordered_aggregate(name)
        || json_function(name).is_some()
        || crate::dialect::oracle::builtins::is_builtin(name)
        || crate::dialect::oracle::release::is_newer_function(name)
        || matches!(name, "SYS_CONTEXT" | "SYS_CONNECT_BY_PATH")
}

/// Whether a call of `name` may not repeat its result, which a stored check,
/// generated column or expression index cannot accept.
pub fn is_nondeterministic_call(name: &str) -> bool {
    // `SYS_CONTEXT` is lowered apart from the builtin table and reads the
    // session.
    is_system_value(name)
        || name == "SYS_CONTEXT"
        || lookup(name).is_some_and(|def| def.kind.determinism() != Determinism::Deterministic)
}

/// The builtins the shared binder still builds: clocks, windows and the two
/// that lower to `CASE` or have a form of their own in the parser.
fn oracle_only(name: &str) -> Option<BuiltinDef> {
    if let Some((func, min, max)) = crate::dialect::oracle::builtins::operation(name) {
        return Some(BuiltinDef::scalar(func, min, max));
    }
    match name {
        "RATIO_TO_REPORT" => Some(BuiltinDef::window(WindowKind::RatioToReport)),
        "SYSDATE" | "SYSTIMESTAMP" | "CURRENT_TIMESTAMP" | "CURRENT_DATE" | "LOCALTIMESTAMP" => {
            Some(BuiltinDef::clock())
        }
        "UUID_V4" => Some(BuiltinDef::scalar(ScalarFunc::UuidV4, 0, 0)),
        "UUID_V7" => Some(BuiltinDef::scalar(ScalarFunc::UuidV7, 0, 0)),
        "UUID_V7_MIN" => Some(BuiltinDef::scalar(ScalarFunc::UuidV7Min, 1, 1)),
        "UUID_V7_MAX" => Some(BuiltinDef::scalar(ScalarFunc::UuidV7Max, 1, 1)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frontend_owns_spellings_and_determinism() {
        assert!(lookup("NVL").is_some());
        assert!(lookup("IFNULL").is_none());
        assert!(lookup("RATIO_TO_REPORT").is_some());
        assert!(is_nondeterministic_call("SYS_GUID"));
        assert!(is_nondeterministic_call("SYSDATE"));
        assert!(!is_nondeterministic_call("UPPER"));
        assert!(!is_system_value("SYS_GUID"));
    }
}
