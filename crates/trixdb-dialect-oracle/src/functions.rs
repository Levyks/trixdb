//! Oracle builtin spellings and arity. Another frontend's names are not
//! reachable here, so a foreign function fails at bind time.

use trixdb_ir::dialect::{SpecialCall, SystemValue};
use trixdb_ir::expr::{
    JsonFunc,
    Builtin, BuiltinDef, ConcatMode, Determinism, ModZeroMode, OracleFunc, ReplaceMode, ScalarFunc,
    SqrtNegativeMode, common_builtin,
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

/// The statement or session value the unquoted upper-case `name` reads.
pub fn system_value(name: &str) -> Option<SystemValue> {
    Some(match name {
        "SYSDATE" | "CURRENT_DATE" => SystemValue::Date,
        "SYSTIMESTAMP" => SystemValue::SystemTimestamp,
        "CURRENT_TIMESTAMP" => SystemValue::SessionTimestamp,
        "LOCALTIMESTAMP" => SystemValue::LocalTimestamp,
        "UID" => SystemValue::UserId,
        "USER" => SystemValue::UserName,
        "DBTIMEZONE" => SystemValue::DatabaseTimeZone,
        "SESSIONTIMEZONE" => SystemValue::SessionTimeZone,
        _ => return None,
    })
}

/// How a call of `name`, qualified by `qualifier` when it has exactly two
/// parts, is bound outside the builtin table.
pub fn special_call(qualifier: Option<&str>, name: &str) -> Option<SpecialCall> {
    if qualifier.is_some_and(|q| q.eq_ignore_ascii_case("DBMS_LOB")) {
        return Some(SpecialCall::LobPackage);
    }
    Some(match name {
        "SYS_CONNECT_BY_PATH" => SpecialCall::HierarchyPath,
        "SYS_CONTEXT" => SpecialCall::SessionContext,
        "SYSTIMESTAMP" => SpecialCall::SystemTimestamp,
        "CURRENT_TIMESTAMP" => SpecialCall::SessionTimestamp,
        _ => return None,
    })
}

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
    common_builtin(name).or_else(|| oracle_only(name))
}

pub fn is_system_value(name: &str) -> bool {
    SYSTEM_VALUES.contains(&name)
}

/// Whether a call of `name` may not repeat its result, which a stored check,
/// generated column or expression index cannot accept.
pub fn is_nondeterministic_call(name: &str) -> bool {
    is_system_value(name)
        || lookup(name).is_some_and(|def| def.kind.determinism() != Determinism::Deterministic)
}

fn oracle_only(name: &str) -> Option<BuiltinDef> {
    let scalar = BuiltinDef::scalar;
    let clock = BuiltinDef::clock;
    match name {
        "NVL" => Some(scalar(ScalarFunc::Nvl, 2, 2)),
        "NVL2" => Some(BuiltinDef::new(Builtin::Nvl2, 3, 3)),
        // DECODE(expr, search, result, ..., default?) — variadic
        // search-equality switching, an Oracle-only idiom with no
        // MySQL analogue.
        "DECODE" => Some(scalar(ScalarFunc::Decode, 3, usize::MAX)),
        "SYSDATE" | "SYSTIMESTAMP" | "CURRENT_TIMESTAMP" | "CURRENT_DATE"
        | "LOCALTIMESTAMP" => Some(clock()),
        "MONTHS_BETWEEN" => Some(scalar(ScalarFunc::Oracle(OracleFunc::MonthsBetween), 2, 2)),
        "NEXT_DAY" => Some(scalar(ScalarFunc::Oracle(OracleFunc::NextDay), 2, 2)),
        "TRANSLATE" => Some(scalar(ScalarFunc::Oracle(OracleFunc::Translate), 3, 3)),
        "REGEXP_LIKE" => Some(scalar(ScalarFunc::Oracle(OracleFunc::RegexpLike), 2, 3)),
        "REGEXP_REPLACE" => Some(scalar(ScalarFunc::Oracle(OracleFunc::RegexpReplace), 2, 6)),
        "REGEXP_SUBSTR" => Some(scalar(ScalarFunc::Oracle(OracleFunc::RegexpSubstr), 2, 6)),
        "REGEXP_INSTR" => Some(scalar(ScalarFunc::Oracle(OracleFunc::RegexpInstr), 2, 7)),
        "REGEXP_COUNT" => Some(scalar(ScalarFunc::Oracle(OracleFunc::RegexpCount), 2, 4)),
        "BITAND" => Some(scalar(ScalarFunc::Oracle(OracleFunc::BitAnd), 2, 2)),
        "REMAINDER" => Some(scalar(ScalarFunc::Oracle(OracleFunc::Remainder), 2, 2)),
        "ROWID_ENC" => Some(scalar(ScalarFunc::Oracle(OracleFunc::RowidEnc), 1, 64)),
        "ROWID_DEC" => Some(scalar(ScalarFunc::Oracle(OracleFunc::RowidDec), 2, 2)),
        "NANVL" => Some(scalar(ScalarFunc::Oracle(OracleFunc::Nanvl), 2, 2)),
        "LNNVL" => Some(scalar(ScalarFunc::Oracle(OracleFunc::Lnnvl), 1, 1)),
        "HEXTORAW" => Some(scalar(ScalarFunc::Oracle(OracleFunc::HexToRaw), 1, 1)),
        "RAWTOHEX" => Some(scalar(ScalarFunc::Oracle(OracleFunc::RawToHex), 1, 1)),
        "NUMTODSINTERVAL" => Some(scalar(
            ScalarFunc::Oracle(OracleFunc::NumToDsInterval),
            2,
            2,
        )),
        "NUMTOYMINTERVAL" => Some(scalar(
            ScalarFunc::Oracle(OracleFunc::NumToYmInterval),
            2,
            2,
        )),
        "SYS_GUID" => Some(scalar(ScalarFunc::Oracle(OracleFunc::SysGuid), 0, 0)),
        "TO_CLOB" => Some(scalar(ScalarFunc::Oracle(OracleFunc::ToClob), 1, 1)),
        "TO_DATE" => Some(scalar(ScalarFunc::ToDate, 1, 2)),
        "TO_TIMESTAMP" => Some(scalar(ScalarFunc::ToTimestamp, 1, 2)),
        "TO_NUMBER" => Some(scalar(ScalarFunc::ToNumber, 1, 2)),
        "TRUNC" => Some(scalar(ScalarFunc::Trunc, 1, 2)),
        "TO_CHAR" => Some(scalar(ScalarFunc::ToChar, 1, 2)),
        "ADD_MONTHS" => Some(scalar(ScalarFunc::AddMonths, 2, 2)),
        "LAST_DAY" => Some(scalar(ScalarFunc::LastDay { strip_time: false }, 1, 1)),
        "CONCAT" => Some(scalar(
            ScalarFunc::Concat(ConcatMode::OracleNullAsEmpty),
            2,
            2,
        )),
        "REPLACE" => Some(scalar(
            ScalarFunc::Replace(ReplaceMode::OracleNullToEmpty),
            2,
            3,
        )),
        "CHR" => Some(scalar(ScalarFunc::Chr, 1, 1)),
        "INSTR" => Some(scalar(ScalarFunc::Instr, 2, 4)),
        "MOD" => Some(scalar(ScalarFunc::Mod(ModZeroMode::ReturnDividend), 2, 2)),
        "SQRT" => Some(scalar(ScalarFunc::Sqrt(SqrtNegativeMode::Error), 1, 1)),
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
        assert!(is_nondeterministic_call("SYS_GUID"));
        assert!(is_nondeterministic_call("SYSDATE"));
        assert!(!is_nondeterministic_call("UPPER"));
        assert!(!is_system_value("SYS_GUID"));
    }
}
