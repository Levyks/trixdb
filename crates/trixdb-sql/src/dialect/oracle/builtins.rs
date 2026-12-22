//! The scalar builtins of Oracle SQL: spellings, argument counts and the types
//! their arguments are converted to.

use crate::frontend::lower::{LowerHost, string_literal};
use trixdb_core::{DataType, DbError, Release, Rule, Value};
use trixdb_ir::expr::{
    BoundExpr, ConcatMode, ExprKind, ExtremumNullMode, MathFunc, ModZeroMode, OracleFunc,
    ReplaceMode, ScalarFunc, TrimSide,
};

use crate::dialect::oracle::raise;
use crate::dialect::oracle::typing::{
    Kind, kind, session_format, session_settings, timestamp_to_text, to_number, to_text,
};

/// What an argument is converted to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Want {
    Any,
    Text,
    Number,
}

use Want::{Any, Number, Text};

/// How a call is built from its converted arguments.
#[derive(Debug, Clone, Copy)]
enum Build {
    /// The operation with the arguments as written.
    Plain(ScalarFunc),
    /// The same, with the session's language settings at the given position.
    Settings(OracleFunc, usize),
    /// A form of its own, by name.
    Special,
}

struct Builtin {
    name: &'static str,
    min: usize,
    max: usize,
    build: Build,
    /// The last one repeats.
    wants: &'static [Want],
}

const MANY: usize = usize::MAX;

const fn plain(
    name: &'static str,
    min: usize,
    max: usize,
    func: ScalarFunc,
    wants: &'static [Want],
) -> Builtin {
    Builtin {
        name,
        min,
        max,
        build: Build::Plain(func),
        wants,
    }
}

const fn oracle(
    name: &'static str,
    min: usize,
    max: usize,
    func: OracleFunc,
    wants: &'static [Want],
) -> Builtin {
    plain(name, min, max, ScalarFunc::Oracle(func), wants)
}

const fn math(name: &'static str, count: usize, func: MathFunc) -> Builtin {
    oracle(name, count, count, OracleFunc::Math(func), &[Number])
}

const fn special(name: &'static str, min: usize, max: usize, wants: &'static [Want]) -> Builtin {
    Builtin {
        name,
        min,
        max,
        build: Build::Special,
        wants,
    }
}

const fn settings(
    name: &'static str,
    min: usize,
    max: usize,
    func: OracleFunc,
    at: usize,
    wants: &'static [Want],
) -> Builtin {
    Builtin {
        name,
        min,
        max,
        build: Build::Settings(func, at),
        wants,
    }
}

const ANY_NULL: ExtremumNullMode = ExtremumNullMode::ReturnNullIfAnyNull;

static BUILTINS: &[Builtin] = &[
    // Numbers.
    plain("ABS", 1, 1, ScalarFunc::Abs, &[Number]),
    math("ACOS", 1, MathFunc::Acos),
    math("ASIN", 1, MathFunc::Asin),
    math("ATAN", 1, MathFunc::Atan),
    math("ATAN2", 2, MathFunc::Atan2),
    oracle("BITAND", 2, 2, OracleFunc::BitAnd, &[Number]),
    oracle("BIN_TO_NUM", 1, MANY, OracleFunc::BinToNum, &[Number]),
    math("COS", 1, MathFunc::Cos),
    math("COSH", 1, MathFunc::Cosh),
    math("EXP", 1, MathFunc::Exp),
    math("LN", 1, MathFunc::Ln),
    math("LOG", 2, MathFunc::Log),
    plain(
        "MOD",
        2,
        2,
        ScalarFunc::Mod(ModZeroMode::ReturnDividend),
        &[Number],
    ),
    oracle("NANVL", 2, 2, OracleFunc::Nanvl, &[Number]),
    math("POWER", 2, MathFunc::Power),
    oracle("REMAINDER", 2, 2, OracleFunc::Remainder, &[Number]),
    plain("SIGN", 1, 1, ScalarFunc::Sign, &[Number]),
    math("SIN", 1, MathFunc::Sin),
    math("SINH", 1, MathFunc::Sinh),
    math("SQRT", 1, MathFunc::Sqrt),
    math("TAN", 1, MathFunc::Tan),
    math("TANH", 1, MathFunc::Tanh),
    oracle("WIDTH_BUCKET", 4, 4, OracleFunc::WidthBucket, &[Number]),
    special("ROUND", 1, 2, &[Any]),
    special("TRUNC", 1, 2, &[Any]),
    // Text.
    oracle("ASCII", 1, 1, OracleFunc::Ascii, &[Text]),
    oracle("ASCIISTR", 1, 1, OracleFunc::AsciiStr, &[Text]),
    oracle("CHR", 1, 1, OracleFunc::Chr, &[Number]),
    plain(
        "CONCAT",
        2,
        2,
        ScalarFunc::Concat(ConcatMode::OracleNullAsEmpty),
        &[Text],
    ),
    plain("INITCAP", 1, 1, ScalarFunc::Initcap, &[Text]),
    plain(
        "TO_NCHAR",
        1,
        1,
        ScalarFunc::Concat(ConcatMode::OracleNullAsEmpty),
        &[Text],
    ),
    oracle("INSTR", 2, 4, OracleFunc::Instr { bytes: false }, INSTR),
    oracle("INSTRB", 2, 4, OracleFunc::Instr { bytes: true }, INSTR),
    oracle("INSTRC", 2, 4, OracleFunc::Instr { bytes: false }, INSTR),
    plain("LENGTH", 1, 1, ScalarFunc::Length, &[Text]),
    plain("LENGTHC", 1, 1, ScalarFunc::Length, &[Text]),
    plain("LENGTH2", 1, 1, ScalarFunc::Length, &[Text]),
    plain("LENGTH4", 1, 1, ScalarFunc::Length, &[Text]),
    oracle("LENGTHB", 1, 1, OracleFunc::LengthBytes, &[Text]),
    plain("LOWER", 1, 1, ScalarFunc::Lower, &[Text]),
    plain("LPAD", 2, 3, ScalarFunc::Lpad, &[Text, Number, Text]),
    plain("LTRIM", 1, 2, ScalarFunc::Trim(TrimSide::Leading), &[Text]),
    oracle("NCHR", 1, 1, OracleFunc::Nchr, &[Number]),
    plain(
        "REPLACE",
        2,
        3,
        ScalarFunc::Replace(ReplaceMode::OracleNullToEmpty),
        &[Text],
    ),
    plain("REVERSE", 1, 1, ScalarFunc::Reverse, &[Text]),
    plain("RPAD", 2, 3, ScalarFunc::Rpad, &[Text, Number, Text]),
    plain("RTRIM", 1, 2, ScalarFunc::Trim(TrimSide::Trailing), &[Text]),
    oracle("SOUNDEX", 1, 1, OracleFunc::Soundex, &[Text]),
    oracle("SUBSTR", 2, 3, OracleFunc::Substr { bytes: false }, SUBSTR),
    oracle("SUBSTRB", 2, 3, OracleFunc::Substr { bytes: true }, SUBSTR),
    oracle("SUBSTRC", 2, 3, OracleFunc::Substr { bytes: false }, SUBSTR),
    oracle("TO_MULTI_BYTE", 1, 1, OracleFunc::ToMultiByte, &[Text]),
    oracle("TO_SINGLE_BYTE", 1, 1, OracleFunc::ToSingleByte, &[Text]),
    oracle("TRANSLATE", 3, 3, OracleFunc::Translate, &[Text]),
    plain("TRIM", 1, 1, ScalarFunc::Trim(TrimSide::Both), &[Text]),
    oracle("UNISTR", 1, 1, OracleFunc::UniStr, &[Text]),
    plain("UPPER", 1, 1, ScalarFunc::Upper, &[Text]),
    oracle(
        "REGEXP_COUNT",
        2,
        4,
        OracleFunc::RegexpCount,
        &[Text, Text, Number, Text],
    ),
    oracle(
        "REGEXP_INSTR",
        2,
        7,
        OracleFunc::RegexpInstr,
        &[Text, Text, Number, Number, Number, Text, Number],
    ),
    oracle("REGEXP_LIKE", 2, 3, OracleFunc::RegexpLike, &[Text]),
    oracle(
        "REGEXP_REPLACE",
        2,
        6,
        OracleFunc::RegexpReplace,
        &[Text, Text, Text, Number, Number, Text],
    ),
    oracle(
        "REGEXP_SUBSTR",
        2,
        6,
        OracleFunc::RegexpSubstr,
        &[Text, Text, Number, Number, Text, Number],
    ),
    // Datetimes.
    special("ADD_MONTHS", 2, 2, &[Any, Number]),
    special("FROM_TZ", 2, 2, &[Any, Text]),
    special("LAST_DAY", 1, 1, &[Any]),
    special("MONTHS_BETWEEN", 2, 2, &[Any]),
    special("NEW_TIME", 3, 3, &[Any, Text, Text]),
    special("NEXT_DAY", 2, 2, &[Any]),
    oracle(
        "NUMTODSINTERVAL",
        2,
        2,
        OracleFunc::NumToDsInterval,
        &[Number, Text],
    ),
    oracle(
        "NUMTOYMINTERVAL",
        2,
        2,
        OracleFunc::NumToYmInterval,
        &[Number, Text],
    ),
    special("SYS_EXTRACT_UTC", 1, 1, &[Any]),
    oracle("TZ_OFFSET", 1, 1, OracleFunc::TzOffset, &[Text]),
    // Conversions.
    special("TO_CHAR", 1, 3, &[Any, Text, Text]),
    special("TO_DATE", 1, 3, &[Text]),
    special("TO_TIMESTAMP", 1, 3, &[Text]),
    special("TO_TIMESTAMP_TZ", 1, 3, &[Text]),
    special("TO_NUMBER", 1, 3, &[Any, Text, Text]),
    settings(
        "TO_BINARY_DOUBLE",
        1,
        3,
        OracleFunc::ToBinary { single: false },
        2,
        &[Any, Text, Text],
    ),
    settings(
        "TO_BINARY_FLOAT",
        1,
        3,
        OracleFunc::ToBinary { single: true },
        2,
        &[Any, Text, Text],
    ),
    oracle("TO_DSINTERVAL", 1, 1, OracleFunc::ToDsInterval, &[Any]),
    oracle("TO_YMINTERVAL", 1, 1, OracleFunc::ToYmInterval, &[Any]),
    oracle("TO_CLOB", 1, 1, OracleFunc::ToClob, &[Text]),
    oracle("HEXTORAW", 1, 1, OracleFunc::HexToRaw, &[Any]),
    oracle("RAWTOHEX", 1, 1, OracleFunc::RawToHex, &[Any]),
    oracle("ROWIDTOCHAR", 1, 1, OracleFunc::RowidToChar, &[Any]),
    oracle("CHARTOROWID", 1, 1, OracleFunc::CharToRowid, &[Text]),
    oracle("ROWID_ENC", 1, 64, OracleFunc::RowidEnc, &[Any]),
    oracle("ROWID_DEC", 2, 2, OracleFunc::RowidDec, &[Any]),
    // Comparison and everything else.
    plain("COALESCE", 2, MANY, ScalarFunc::Coalesce, &[Any]),
    plain("GREATEST", 1, MANY, ScalarFunc::Greatest(ANY_NULL), &[Any]),
    plain("LEAST", 1, MANY, ScalarFunc::Least(ANY_NULL), &[Any]),
    plain("NULLIF", 2, 2, ScalarFunc::NullIf, &[Any]),
    plain("NVL", 2, 2, ScalarFunc::Nvl, &[Any]),
    oracle("LNNVL", 1, 1, OracleFunc::Lnnvl, &[Any]),
    special("DECODE", 3, MANY, &[Any]),
    special("NVL2", 3, 3, &[Any]),
    special("DUMP", 1, 4, &[Any, Number]),
    oracle("VSIZE", 1, 1, OracleFunc::Vsize, &[Any]),
    oracle(
        "STANDARD_HASH",
        1,
        2,
        OracleFunc::StandardHash,
        &[Any, Text],
    ),
    oracle("SYS_GUID", 0, 0, OracleFunc::SysGuid, &[Any]),
];

const INSTR: &[Want] = &[Text, Text, Number];
const SUBSTR: &[Want] = &[Text, Number];

fn find(name: &str) -> Option<&'static Builtin> {
    BUILTINS.iter().find(|builtin| builtin.name == name)
}

/// The operation a spelling names where it is one operation, whatever its
/// arguments are.
pub fn operation(name: &str) -> Option<(ScalarFunc, usize, usize)> {
    let builtin = find(name)?;
    let func = match builtin.build {
        Build::Plain(func) => func,
        Build::Settings(func, _) => ScalarFunc::Oracle(func),
        Build::Special => return None,
    };
    Some((func, builtin.min, builtin.max))
}

pub fn is_builtin(name: &str) -> bool {
    find(name).is_some()
}

/// A function with a fixed count has one error for a wrong one; a function
/// with optional arguments says in which direction it is wrong.
fn check_count(builtin: &Builtin, count: usize) -> Result<(), DbError> {
    if (builtin.min..=builtin.max).contains(&count) {
        return Ok(());
    }
    Err(if builtin.min == builtin.max {
        DbError::Rule(Rule::FunctionArgumentCount(builtin.name.to_string()))
    } else if count < builtin.min {
        raise::not_enough_arguments(builtin.name)
    } else {
        raise::too_many_arguments(builtin.name)
    })
}

/// The call of the builtin `name`, or `None` where there is none.
pub(crate) fn call<H: LowerHost + ?Sized>(
    host: &H,
    name: &str,
    args: Vec<BoundExpr>,
) -> Option<Result<BoundExpr, DbError>> {
    let builtin = find(name)?;
    Some(build(host, builtin, args))
}

fn build<H: LowerHost + ?Sized>(
    host: &H,
    builtin: &Builtin,
    args: Vec<BoundExpr>,
) -> Result<BoundExpr, DbError> {
    // 11g concatenates exactly two.
    let many = builtin.name == "CONCAT" && host.release() == Release::Current && args.len() > 2;
    if !many {
        check_count(builtin, args.len())?;
    }
    let mut args: Vec<BoundExpr> = args
        .into_iter()
        .enumerate()
        .map(|(at, arg)| {
            let want = builtin.wants.get(at).or(builtin.wants.last());
            match want {
                Some(Want::Text) => to_text(host, arg),
                Some(Want::Number) => to_number(host, arg),
                _ => arg,
            }
        })
        .collect();
    match builtin.build {
        Build::Plain(func) => Ok(BoundExpr::scalar(func, args)),
        Build::Settings(func, at) => {
            let model = args.get(1).cloned();
            with_settings(host, &mut args, at);
            Ok(null_without_model(model, scalar(func, args)))
        }
        Build::Special => special_call(host, builtin.name, args),
    }
}

fn scalar(func: OracleFunc, args: Vec<BoundExpr>) -> BoundExpr {
    BoundExpr::scalar(ScalarFunc::Oracle(func), args)
}

fn null() -> BoundExpr {
    BoundExpr::literal(Value::Null)
}

/// Put the language settings at position `at`: the session's, then the ones
/// the call names, which win.
fn with_settings<H: LowerHost + ?Sized>(host: &H, args: &mut Vec<BoundExpr>, at: usize) {
    while args.len() < at {
        args.push(null());
    }
    let session = session_settings(host);
    if args.len() == at {
        args.push(session);
        return;
    }
    let is_null = |expr: &BoundExpr| matches!(expr.node(), ExprKind::Literal(Value::Null));
    if !is_null(&session) {
        let own = std::mem::replace(&mut args[at], null());
        args[at] = BoundExpr::scalar(
            ScalarFunc::Concat(ConcatMode::OracleNullAsEmpty),
            vec![session, own],
        );
    }
}

/// A conversion whose written model is NULL gives NULL, where one without a
/// model uses the default.
fn null_without_model(model: Option<BoundExpr>, call: BoundExpr) -> BoundExpr {
    match model {
        None => call,
        Some(model) => match model.node() {
            ExprKind::Literal(Value::Varchar(_)) => call,
            _ => BoundExpr::case(
                None,
                vec![(BoundExpr::is_null(model, false), null())],
                Some(Box::new(call)),
            ),
        },
    }
}

/// Text in a place for a datetime is read with the session's format.
fn datetime<H: LowerHost + ?Sized>(host: &H, expr: BoundExpr) -> BoundExpr {
    if kind(&expr) != Kind::Text {
        return expr;
    }
    let format = session_format(host, Kind::Date);
    scalar(
        OracleFunc::ToDate,
        vec![expr, format, session_settings(host)],
    )
}

fn special_call<H: LowerHost + ?Sized>(
    host: &H,
    name: &str,
    mut args: Vec<BoundExpr>,
) -> Result<BoundExpr, DbError> {
    let first = kind(&args[0]);
    Ok(match name {
        // Binary text is made by RAWTOHEX, never by TO_CHAR.
        "TO_CHAR" if first == Kind::Raw => {
            return Err(DbError::TypeMismatch(
                "inconsistent datatypes: expected NUMBER got BINARY".into(),
            ));
        }
        "TO_CHAR" if args.len() == 1 => to_text(host, args.remove(0)),
        "TO_CHAR" => {
            let func = match first {
                Kind::Date => OracleFunc::DateToText,
                Kind::Timestamp | Kind::Zoned => timestamp_to_text(&args[0]),
                Kind::YearMonth | Kind::DaySecond => return Ok(to_text(host, args.remove(0))),
                Kind::Text | Kind::Number | Kind::Binary => {
                    args[0] = to_number(host, args[0].clone());
                    OracleFunc::FormatNumber
                }
                // The value of a bind decides.
                Kind::Unknown => OracleFunc::ToText,
                Kind::Raw | Kind::Other => {
                    return Err(DbError::TypeMismatch(
                        "inconsistent datatypes: expected NUMBER got BINARY".into(),
                    ));
                }
            };
            with_settings(host, &mut args, 2);
            scalar(func, args)
        }
        "TO_DATE" | "TO_TIMESTAMP" | "TO_TIMESTAMP_TZ" => {
            let (func, wanted) = match name {
                "TO_DATE" => (OracleFunc::ToDate, Kind::Date),
                "TO_TIMESTAMP" => (OracleFunc::ToTimestamp, Kind::Timestamp),
                _ => (OracleFunc::ToTimestampTz, Kind::Zoned),
            };
            if args.len() == 1 {
                args.push(session_format(host, wanted));
            }
            with_settings(host, &mut args, 2);
            if func == OracleFunc::ToTimestampTz {
                args.push(string_literal(host.time_zone()));
            }
            scalar(func, args)
        }
        "TO_NUMBER" => {
            if args.len() == 1 && first.is_datetime() {
                return Err(DbError::TypeMismatch(
                    "inconsistent datatypes: expected NUMBER got DATE".into(),
                ));
            }
            let model = args.get(1).cloned();
            with_settings(host, &mut args, 2);
            null_without_model(model, scalar(OracleFunc::ToNumber, args))
        }
        "TRUNC" | "ROUND" => {
            // A text unit tells a datetime whose type only its value has.
            let by_unit = first == Kind::Unknown && args.get(1).map(kind) == Some(Kind::Text);
            if first.is_datetime() || by_unit {
                if let Some(unit) = args.get_mut(1) {
                    *unit = to_text(host, unit.clone());
                }
                with_settings(host, &mut args, 2);
                return Ok(scalar(
                    if name == "TRUNC" {
                        OracleFunc::TruncDate
                    } else {
                        OracleFunc::RoundDate
                    },
                    args,
                ));
            }
            let args = args.into_iter().map(|arg| to_number(host, arg)).collect();
            BoundExpr::scalar(
                if name == "TRUNC" {
                    ScalarFunc::Trunc
                } else {
                    ScalarFunc::Round
                },
                args,
            )
        }
        "ADD_MONTHS" | "LAST_DAY" => {
            args[0] = datetime(host, args[0].clone());
            let func = if name == "ADD_MONTHS" {
                ScalarFunc::AddMonths
            } else {
                ScalarFunc::LastDay { strip_time: false }
            };
            BoundExpr::cast(BoundExpr::scalar(func, args), DataType::Date)
        }
        "MONTHS_BETWEEN" => scalar(
            OracleFunc::MonthsBetween,
            args.into_iter().map(|arg| datetime(host, arg)).collect(),
        ),
        "NEXT_DAY" => {
            args[0] = datetime(host, args[0].clone());
            with_settings(host, &mut args, 2);
            scalar(OracleFunc::NextDay, args)
        }
        "NEW_TIME" => {
            args[0] = datetime(host, args[0].clone());
            scalar(OracleFunc::NewTime, args)
        }
        "FROM_TZ" => scalar(OracleFunc::FromTz, args),
        "SYS_EXTRACT_UTC" => scalar(OracleFunc::ExtractUtc, args),
        "DUMP" => {
            let literal = matches!(args[0].node(), ExprKind::Literal(Value::Varchar(_)));
            scalar(OracleFunc::Dump { literal }, args)
        }
        "DECODE" => decode(host, args),
        "NVL2" => {
            let otherwise = args.remove(2);
            let present = args.remove(1);
            let wanted = kind(&present);
            let otherwise = match wanted {
                Kind::Number | Kind::Binary => to_number(host, otherwise),
                Kind::Text => to_text(host, otherwise),
                _ => otherwise,
            };
            let chosen = BoundExpr::case(
                None,
                vec![(BoundExpr::is_null(args.remove(0), true), present)],
                Some(Box::new(otherwise)),
            );
            // NVL2 of character data returns VARCHAR2, unlike a CASE over
            // fixed text of one length.
            if wanted == Kind::Text {
                BoundExpr::cast(chosen, DataType::Varchar { max_len: None })
            } else {
                chosen
            }
        }
        _ => return Err(DbError::Internal(format!("{name} has no lowering"))),
    })
}

/// The searches take the type of the first one, and the results the type of
/// the first result, which is text where that is NULL.
fn decode<H: LowerHost + ?Sized>(host: &H, args: Vec<BoundExpr>) -> BoundExpr {
    let convert = |arg: BoundExpr, wanted: Kind| match wanted {
        Kind::Number | Kind::Binary => to_number(host, arg),
        Kind::Text | Kind::Unknown => to_text(host, arg),
        wanted if wanted.is_datetime() => datetime(host, arg),
        _ => arg,
    };
    let (search, result) = (kind(&args[1]), kind(&args[2]));
    let count = args.len();
    let args = args
        .into_iter()
        .enumerate()
        .map(|(at, arg)| {
            let is_default = at == count - 1 && count.is_multiple_of(2);
            let is_result = is_default || at >= 2 && at % 2 == 0;
            if is_result {
                convert(arg, result)
            } else if search == Kind::Unknown {
                arg
            } else {
                convert(arg, search)
            }
        })
        .collect();
    BoundExpr::scalar(ScalarFunc::Decode, args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_listed_once_and_foreign_ones_not_at_all() {
        for (at, builtin) in BUILTINS.iter().enumerate() {
            assert!(
                BUILTINS[at + 1..].iter().all(|b| b.name != builtin.name),
                "{}",
                builtin.name
            );
        }
        // Each is ORA-00904 on Oracle 23 Free.
        for foreign in ["LEFT", "RIGHT", "POW", "CEILING", "SUBSTRING", "IFNULL"] {
            assert!(!is_builtin(foreign), "{foreign}");
        }
    }

    // Numbers observed on Oracle 23 Free.
    #[test]
    fn a_wrong_argument_count_says_which_way_it_is_wrong() {
        let code = |name: &str, count| {
            let error = check_count(find(name).unwrap(), count).unwrap_err();
            crate::dialect::oracle::code(&error)
        };
        assert_eq!(code("EXP", 2), 909);
        assert_eq!(code("MONTHS_BETWEEN", 1), 909);
        assert_eq!(code("INSTR", 1), 938);
        assert_eq!(code("INSTR", 5), 939);
        assert_eq!(code("DECODE", 2), 938);
        assert_eq!(code("TO_CHAR", 4), 939);
        assert!(check_count(find("GREATEST").unwrap(), 1).is_ok());
    }
}
