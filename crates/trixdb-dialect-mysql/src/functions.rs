//! MySQL builtin spellings and arity. Another frontend's names are not
//! reachable here, so a foreign function fails at bind time.

use trixdb_ir::expr::{
    Builtin, BuiltinDef, ConcatMode, Determinism, JsonFunc, ModZeroMode, MySqlBasic as Basic,
    MySqlFunc, ReplaceMode, ScalarFunc, SqrtNegativeMode, common_builtin,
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

/// Calls lowered apart from the builtin table that read the statement or the
/// session, and so may not repeat their result.
const NONDETERMINISTIC_FORMS: [&str; 11] = [
    "CURDATE",
    "UTC_TIMESTAMP",
    "CURRENT_USER",
    "SESSION_USER",
    "SYSTEM_USER",
    "DATABASE",
    "SCHEMA",
    "CONNECTION_ID",
    "LAST_INSERT_ID",
    "ROW_COUNT",
    "VERSION",
];

/// Resolve an upper-cased function name.
pub fn lookup(name: &str) -> Option<BuiltinDef> {
    common_builtin(name)
        .or_else(|| mysql_only(name))
        .or_else(|| basic(name))
}

/// The JSON function `name` with its argument count range.
pub fn json_function(name: &str) -> Option<(JsonFunc, usize, usize)> {
    Some(match name {
        "JSON_VALUE" => (JsonFunc::Value, 2, 2),
        "JSON_EXTRACT" => (JsonFunc::Extract, 2, usize::MAX),
        "JSON_UNQUOTE" => (JsonFunc::Unquote, 1, 1),
        "JSON_VALID" => (JsonFunc::Valid, 1, 1),
        _ => return None,
    })
}

/// Whether `name` is an aggregate over an ordering.
pub fn is_ordered_aggregate(name: &str) -> bool {
    name == "GROUP_CONCAT"
}

pub fn is_system_value(name: &str) -> bool {
    SYSTEM_VALUES.contains(&name)
}

/// Whether a call of `name` may not repeat its result, which a stored check,
/// generated column or expression index cannot accept.
pub fn is_nondeterministic_call(name: &str) -> bool {
    is_system_value(name)
        || NONDETERMINISTIC_FORMS.contains(&name)
        || lookup(name).is_some_and(|def| def.kind.determinism() != Determinism::Deterministic)
}

fn mysql_only(name: &str) -> Option<BuiltinDef> {
    let scalar = BuiltinDef::scalar;
    let clock = BuiltinDef::clock;
    match name {
        // IFNULL is the MySQL spelling of the same two-argument null
        // coalescing primitive; the name maps to one primitive once.
        "IFNULL" => Some(scalar(ScalarFunc::Nvl, 2, 2)),
        "IF" => Some(BuiltinDef::new(Builtin::If, 3, 3)),
        // NOW() is one stable UTC statement instant. Precision arguments
        // are outside the current timestamp domain and rejected through
        // the arity contract below.
        "NOW" => Some(clock()),
        "CONCAT" => Some(scalar(
            ScalarFunc::Concat(ConcatMode::MysqlPropagateNull),
            1,
            usize::MAX,
        )),
        "REPLACE" => Some(scalar(
            ScalarFunc::Replace(ReplaceMode::MysqlPropagateNull),
            3,
            3,
        )),
        "CHAR" => Some(scalar(ScalarFunc::Char, 1, usize::MAX)),
        "INSTR" => Some(scalar(ScalarFunc::Instr, 2, 2)),
        "DATEDIFF" => Some(scalar(ScalarFunc::MySql(MySqlFunc::DateDiff), 2, 2)),
        "DATE_FORMAT" => Some(scalar(ScalarFunc::MySql(MySqlFunc::DateFormat), 2, 2)),
        "STR_TO_DATE" => Some(scalar(ScalarFunc::MySql(MySqlFunc::StrToDate), 2, 2)),
        "FROM_UNIXTIME" => Some(scalar(ScalarFunc::MySql(MySqlFunc::FromUnixtime), 1, 1)),
        "UUID_V4" => Some(scalar(ScalarFunc::UuidV4, 0, 0)),
        "UUID_V7" => Some(scalar(ScalarFunc::UuidV7, 0, 0)),
        "UUID" => Some(scalar(ScalarFunc::MySql(MySqlFunc::Uuid), 0, 0)),
        "UUID_TO_BIN" => Some(scalar(ScalarFunc::MySql(MySqlFunc::UuidToBin), 1, 2)),
        "BIN_TO_UUID" => Some(scalar(ScalarFunc::MySql(MySqlFunc::BinToUuid), 1, 2)),
        "MOD" => Some(scalar(ScalarFunc::Mod(ModZeroMode::ReturnNull), 2, 2)),
        "SQRT" => Some(scalar(ScalarFunc::Sqrt(SqrtNegativeMode::ReturnNull), 1, 1)),
        "UCASE" => Some(scalar(ScalarFunc::Upper, 1, 1)),
        "LCASE" => Some(scalar(ScalarFunc::Lower, 1, 1)),
        "LAST_DAY" => Some(scalar(ScalarFunc::LastDay { strip_time: true }, 1, 1)),
        _ => None,
    }
}

fn basic(name: &str) -> Option<BuiltinDef> {
    use Basic::*;
    let (func, min, max) = match name {
        "CHAR_LENGTH" | "CHARACTER_LENGTH" => (CharLength, 1, 1),
        "REPEAT" => (Repeat, 2, 2),
        "SPACE" => (Space, 1, 1),
        "HEX" => (Hex, 1, 1),
        "UNHEX" => (Unhex, 1, 1),
        "BIN" => (Bin, 1, 1),
        "OCT" => (Oct, 1, 1),
        "ORD" => (Ord, 1, 1),
        "LOCATE" => (Locate, 2, 3),
        "INSERT" => (InsertStr, 4, 4),
        "SUBSTRING_INDEX" => (SubstringIndex, 3, 3),
        "STRCMP" => (Strcmp, 2, 2),
        "QUOTE" => (Quote, 1, 1),
        "ELT" => (Elt, 2, usize::MAX),
        "FIELD" => (Field, 2, usize::MAX),
        "FIND_IN_SET" => (FindInSet, 2, 2),
        "CONCAT_WS" => (ConcatWs, 2, usize::MAX),
        "TRUNCATE" => (Truncate, 2, 2),
        "EXP" => (Exp, 1, 1),
        "LN" => (Ln, 1, 1),
        "LOG" => (Log, 1, 2),
        "LOG10" => (Log10, 1, 1),
        "LOG2" => (Log2, 1, 1),
        "SIN" => (Sin, 1, 1),
        "COS" => (Cos, 1, 1),
        "TAN" => (Tan, 1, 1),
        "ATAN" => (Atan, 1, 1),
        "ATAN2" => (Atan2, 2, 2),
        "PI" => (Pi, 0, 0),
        "YEAR" => (Year, 1, 1),
        "MONTH" => (Month, 1, 1),
        "DAY" | "DAYOFMONTH" => (Day, 1, 1),
        "HOUR" => (Hour, 1, 1),
        "MINUTE" => (Minute, 1, 1),
        "SECOND" => (Second, 1, 1),
        "DAYOFWEEK" => (DayOfWeek, 1, 1),
        "WEEKDAY" => (WeekDay, 1, 1),
        "DAYOFYEAR" => (DayOfYear, 1, 1),
        "DAYNAME" => (DayName, 1, 1),
        "MONTHNAME" => (MonthName, 1, 1),
        "QUARTER" => (Quarter, 1, 1),
        "DATE" => (Date, 1, 1),
        "TO_DAYS" => (ToDays, 1, 1),
        "FROM_DAYS" => (FromDays, 1, 1),
        "TIME_TO_SEC" => (TimeToSec, 1, 1),
        "MAKEDATE" => (MakeDate, 2, 2),
        _ => return None,
    };
    Some(BuiltinDef::scalar(
        ScalarFunc::MySql(MySqlFunc::Basic(func)),
        min,
        max,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frontend_owns_spellings_and_determinism() {
        let def = lookup("CHARACTER_LENGTH").unwrap();
        assert_eq!(
            def.kind,
            Builtin::Scalar(ScalarFunc::MySql(MySqlFunc::Basic(Basic::CharLength)))
        );
        assert_eq!((def.min_args, def.max_args), (1, 1));
        assert_eq!(lookup("ELT").unwrap().max_args, usize::MAX);
        assert!(lookup("NVL").is_none());
        assert!(is_nondeterministic_call("UUID"));
        assert!(is_nondeterministic_call("NOW"));
        assert!(is_nondeterministic_call("LAST_INSERT_ID"));
        assert!(!is_nondeterministic_call("UPPER"));
    }
}
