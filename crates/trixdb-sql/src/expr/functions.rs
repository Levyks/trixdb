//! Built-in scalar function registry and dialect-free evaluation.

use chrono::{DateTime, Datelike, NaiveDate, NaiveTime, Timelike};
use trixdb_core::{Decimal, RoundingStrategy, DataType, DbError, Row, Value};

use trixdb_core::Dialect;
use trixdb_core::datetime::parse_timestamp_with_format;
use crate::values::{NumericOp, numeric_binary, value_to_display_string};

use super::JsonFunc;
use super::coerce::{
    common_extremum_type, compare_sql_values, parse_oracle_number, trunc_digit_count,
    value_to_f64, value_to_i64, value_to_timestamp_micros, widened_numeric_type,
};
use super::oracle::{self, trunc_datetime};
use super::{MySqlFunc, OracleFunc};
use super::{
    BoundExpr, ConcatMode, ExtractField, ExtremumNullMode, ModZeroMode, ReplaceMode, ScalarFunc,
    SqrtNegativeMode, TrimSide,
};

const MICROS_PER_DAY: i128 = 86_400_000_000;

/// A typed builtin primitive with its arity contract, resolved once per
/// dialect through the registry below (D3.3). Dialects never share a flat
/// namespace: Oracle spellings are unreachable in MySQL sessions and vice
/// versa, so a wrong-dialect function fails at bind time rather than
/// silently executing with the wrong semantics.
#[derive(Debug, Clone, Copy)]
pub(super) struct BuiltinDef {
    pub(super) min_args: usize,
    pub(super) max_args: usize,
    pub(super) kind: BuiltinKind,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum BuiltinKind {
    /// An ordinary row-evaluated scalar primitive.
    Scalar(ScalarFunc),
    /// A statement-clock reading substituted as a literal at bind time.
    StatementTimestamp,
    /// Oracle `NVL2(expr, if_not_null, if_null)` desugared to `CASE`.
    Nvl2,
    /// MySQL `IF(cond, then_expr, else_expr)` desugared to `CASE`.
    If,
}

pub(super) fn builtin_def(dialect: Dialect, name: &str) -> Option<BuiltinDef> {
    const fn scalar(func: ScalarFunc, min_args: usize, max_args: usize) -> BuiltinDef {
        BuiltinDef {
            min_args,
            max_args,
            kind: BuiltinKind::Scalar(func),
        }
    }
    const fn clock() -> BuiltinDef {
        BuiltinDef {
            min_args: 0,
            max_args: 0,
            kind: BuiltinKind::StatementTimestamp,
        }
    }
    // Functions common to both dialects of the shared embedded subset.
    let common = match name {
        "COALESCE" => Some(scalar(ScalarFunc::Coalesce, 1, usize::MAX)),
        "UPPER" => Some(scalar(ScalarFunc::Upper, 1, 1)),
        "LOWER" => Some(scalar(ScalarFunc::Lower, 1, 1)),
        "LENGTH" => Some(scalar(ScalarFunc::Length, 1, 1)),
        // SUBSTR/SUBSTRING share 1-based positioning with negative counts
        // from the end across both supported dialects.
        "SUBSTR" | "SUBSTRING" => Some(scalar(ScalarFunc::Substr, 2, 3)),
        "TRIM" => Some(scalar(ScalarFunc::Trim(TrimSide::Both), 1, 2)),
        "LTRIM" => Some(scalar(ScalarFunc::Trim(TrimSide::Leading), 1, 2)),
        "RTRIM" => Some(scalar(ScalarFunc::Trim(TrimSide::Trailing), 1, 2)),
        "LPAD" => Some(scalar(ScalarFunc::Lpad, 2, 3)),
        "RPAD" => Some(scalar(ScalarFunc::Rpad, 2, 3)),
        "LEFT" => Some(scalar(ScalarFunc::Left, 2, 2)),
        "RIGHT" => Some(scalar(ScalarFunc::Right, 2, 2)),
        "INITCAP" => Some(scalar(ScalarFunc::Initcap, 1, 1)),
        "ASCII" => Some(scalar(ScalarFunc::Ascii, 1, 1)),
        "REVERSE" => Some(scalar(ScalarFunc::Reverse, 1, 1)),
        "ROUND" => Some(scalar(ScalarFunc::Round, 1, 2)),
        "FLOOR" => Some(scalar(ScalarFunc::Floor, 1, 1)),
        "CEIL" | "CEILING" => Some(scalar(ScalarFunc::Ceil, 1, 1)),
        "ABS" => Some(scalar(ScalarFunc::Abs, 1, 1)),
        "POWER" | "POW" => Some(scalar(ScalarFunc::Power, 2, 2)),
        "SIGN" => Some(scalar(ScalarFunc::Sign, 1, 1)),
        "GREATEST" => Some(scalar(
            ScalarFunc::Greatest(ExtremumNullMode::ReturnNullIfAnyNull),
            1,
            usize::MAX,
        )),
        "LEAST" => Some(scalar(
            ScalarFunc::Least(ExtremumNullMode::ReturnNullIfAnyNull),
            1,
            usize::MAX,
        )),
        "NULLIF" => Some(scalar(ScalarFunc::NullIf, 2, 2)),
        _ => None,
    };
    if common.is_some() {
        return common;
    }
    match dialect {
        Dialect::Oracle => match name {
            "NVL" => Some(scalar(ScalarFunc::Nvl, 2, 2)),
            "NVL2" => Some(BuiltinDef {
                min_args: 3,
                max_args: 3,
                kind: BuiltinKind::Nvl2,
            }),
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
        },
        Dialect::MySql => match name {
            // IFNULL is the MySQL spelling of the same two-argument null
            // coalescing primitive; the name maps to one primitive once.
            "IFNULL" => Some(scalar(ScalarFunc::Nvl, 2, 2)),
            "IF" => Some(BuiltinDef {
                min_args: 3,
                max_args: 3,
                kind: BuiltinKind::If,
            }),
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
            "UUID" => Some(scalar(ScalarFunc::MySql(MySqlFunc::Uuid), 0, 0)),
            "UUID_TO_BIN" => Some(scalar(ScalarFunc::MySql(MySqlFunc::UuidToBin), 1, 2)),
            "BIN_TO_UUID" => Some(scalar(ScalarFunc::MySql(MySqlFunc::BinToUuid), 1, 2)),
            "MOD" => Some(scalar(ScalarFunc::Mod(ModZeroMode::ReturnNull), 2, 2)),
            "SQRT" => Some(scalar(ScalarFunc::Sqrt(SqrtNegativeMode::ReturnNull), 1, 1)),
            "UCASE" => Some(scalar(ScalarFunc::Upper, 1, 1)),
            "LCASE" => Some(scalar(ScalarFunc::Lower, 1, 1)),
            name if super::mysql_basic::Basic::lookup(name).is_some() => {
                let (basic, min_args, max_args) = super::mysql_basic::Basic::lookup(name)?;
                Some(scalar(ScalarFunc::MySql(MySqlFunc::Basic(basic)), min_args, max_args))
            }
            "LAST_DAY" => Some(scalar(ScalarFunc::LastDay { strip_time: true }, 1, 1)),
            _ => None,
        },
    }
}

pub(super) fn scalar_data_type(func: ScalarFunc, args: &[BoundExpr]) -> DataType {
    match func {
        ScalarFunc::Nvl | ScalarFunc::Coalesce | ScalarFunc::NullIf => args
            .first()
            .map_or(DataType::Varchar { max_len: None }, BoundExpr::data_type),
        ScalarFunc::Upper
        | ScalarFunc::Lower
        | ScalarFunc::Concat(_)
        | ScalarFunc::ToChar
        | ScalarFunc::Substr
        | ScalarFunc::Trim(_)
        | ScalarFunc::Replace(_)
        | ScalarFunc::Lpad
        | ScalarFunc::Rpad
        | ScalarFunc::Left
        | ScalarFunc::Right
        | ScalarFunc::Initcap
        | ScalarFunc::Chr
        | ScalarFunc::Char
        | ScalarFunc::Reverse => DataType::Varchar { max_len: None },
        // DECODE's result type is the type of its first result
        // argument — Oracle's rule.
        ScalarFunc::Decode => args
            .get(2)
            .map_or(DataType::Varchar { max_len: None }, BoundExpr::data_type),
        ScalarFunc::Length | ScalarFunc::Ascii | ScalarFunc::Instr | ScalarFunc::Sign => {
            DataType::Int64
        }
        ScalarFunc::ToDate | ScalarFunc::AddMonths => DataType::Date,
        ScalarFunc::Oracle(func) => match func {
            OracleFunc::NumToDsInterval => DataType::IntervalDs {
                day_precision: 9,
                fraction_precision: 6,
            },
            OracleFunc::NumToYmInterval => DataType::IntervalYm { precision: 9 },
            OracleFunc::AtTimeZone => DataType::TimestampTz { precision: 6 },
            OracleFunc::ToClob | OracleFunc::RowidEnc => DataType::Varchar { max_len: None },
            OracleFunc::RowidDec => DataType::Varchar { max_len: None },
            OracleFunc::MonthsBetween
            | OracleFunc::BitAnd
            | OracleFunc::Remainder
            | OracleFunc::Nanvl => DataType::number(),
            OracleFunc::RegexpInstr | OracleFunc::RegexpCount => DataType::Int64,
            OracleFunc::NextDay => DataType::Date,
            OracleFunc::RegexpLike | OracleFunc::Lnnvl => DataType::Bool,
            OracleFunc::HexToRaw | OracleFunc::SysGuid => DataType::Bytes,
            OracleFunc::Translate
            | OracleFunc::RegexpReplace
            | OracleFunc::RegexpSubstr
            | OracleFunc::RawToHex => DataType::Varchar { max_len: None },
        },
        ScalarFunc::ToTimestamp => DataType::timestamp(),
        ScalarFunc::LocalTimestamp(_) => DataType::timestamp(),
        ScalarFunc::EnumOrdinal => DataType::Int64,
        ScalarFunc::Json(func) => match func {
            JsonFunc::Exists => DataType::Bool,
            JsonFunc::Valid => DataType::Int64,
            _ => DataType::Varchar { max_len: Some(4000) },
        },
        ScalarFunc::MySql(func) => match func {
            MySqlFunc::DateAdd { .. } | MySqlFunc::StrToDate | MySqlFunc::FromUnixtime => {
                DataType::timestamp()
            }
            MySqlFunc::DateDiff | MySqlFunc::TimestampDiff(_) | MySqlFunc::UnixTimestamp => {
                DataType::Int64
            }
            MySqlFunc::DateFormat | MySqlFunc::Uuid | MySqlFunc::BinToUuid => {
                DataType::Varchar { max_len: None }
            }
            MySqlFunc::UuidToBin => DataType::Bytes,
            MySqlFunc::Basic(basic) => basic.data_type(),
        },
        ScalarFunc::LastDay { strip_time } => {
            if strip_time {
                DataType::DateOnly
            } else {
                DataType::Date
            }
        }
        ScalarFunc::Trunc => {
            let input = args
                .first()
                .map_or(DataType::Varchar { max_len: None }, BoundExpr::data_type);
            if input.is_temporal() {
                DataType::Date
            } else {
                input
            }
        }
        ScalarFunc::Round | ScalarFunc::Floor | ScalarFunc::Ceil | ScalarFunc::Abs => {
            let input = args
                .first()
                .map_or(DataType::Decimal { precision: None, scale: None }, BoundExpr::data_type);
            if input.is_temporal() {
                DataType::Date
            } else if matches!(
                input,
                DataType::Int64 | DataType::Decimal { .. } | DataType::Float64
            ) {
                input
            } else {
                DataType::Decimal {
                    precision: None,
                    scale: None,
                }
            }
        }
        ScalarFunc::Mod(_) => widened_numeric_type(args.iter().map(BoundExpr::data_type)),
        ScalarFunc::Power | ScalarFunc::Sqrt(_) => DataType::Float64,
        ScalarFunc::Greatest(_) | ScalarFunc::Least(_) => common_extremum_type(args),
        ScalarFunc::ToNumber | ScalarFunc::DateDiffDays => DataType::Decimal {
            precision: None,
            scale: None,
        },
        ScalarFunc::TimestampDiff => DataType::IntervalDs {
            day_precision: 9,
            fraction_precision: 6,
        },
        ScalarFunc::Extract(ExtractField::Second) => DataType::Decimal {
            precision: None,
            scale: None,
        },
        ScalarFunc::Extract(_) => DataType::Int64,
        ScalarFunc::DateAddDays | ScalarFunc::DateSubDays => args
            .first()
            .map_or(DataType::Date, BoundExpr::data_type),
    }
}

pub(super) fn eval_scalar(
    func: ScalarFunc,
    args: &[BoundExpr],
    row: &Row,
    aggregate_values: Option<&[Value]>,
) -> Result<Value, DbError> {
    match func {
        ScalarFunc::Nvl => {
            let first = args[0].eval(row, aggregate_values)?;
            if !first.is_null() {
                Ok(first)
            } else {
                args[1].eval(row, aggregate_values)
            }
        }
        ScalarFunc::Coalesce => {
            for arg in args {
                let value = arg.eval(row, aggregate_values)?;
                if !value.is_null() {
                    return Ok(value);
                }
            }
            Ok(Value::Null)
        }
        ScalarFunc::NullIf => {
            let a = args[0].eval(row, aggregate_values)?;
            let b = args[1].eval(row, aggregate_values)?;
            if matches!(compare_sql_values(&a, &b)?, Some(std::cmp::Ordering::Equal)) {
                Ok(Value::Null)
            } else {
                Ok(a)
            }
        }
        ScalarFunc::Upper | ScalarFunc::Lower => {
            let value = args[0].eval(row, aggregate_values)?;
            match value {
                Value::Null => Ok(Value::Null),
                Value::Varchar(s) => Ok(Value::Varchar(if func == ScalarFunc::Upper {
                    s.to_uppercase()
                } else {
                    s.to_lowercase()
                })),
                other => Err(DbError::TypeMismatch(format!(
                    "string function requires VARCHAR, got {other:?}"
                ))),
            }
        }
        ScalarFunc::Length => match args[0].eval(row, aggregate_values)? {
            Value::Null => Ok(Value::Null),
            Value::Varchar(s) => Ok(Value::Int64(s.chars().count() as i64)),
            Value::Bytes(v) => Ok(Value::Int64(v.len() as i64)),
            other => Err(DbError::TypeMismatch(format!(
                "LENGTH requires VARCHAR or RAW, got {other:?}"
            ))),
        },
        ScalarFunc::Concat(mode) => {
            let mut pieces = Vec::with_capacity(args.len());
            let mut any_non_null = false;
            for arg in args {
                let value = arg.eval(row, aggregate_values)?;
                match value {
                    Value::Null => {
                        if matches!(mode, ConcatMode::MysqlPropagateNull) {
                            return Ok(Value::Null);
                        }
                        pieces.push(String::new());
                    }
                    other => {
                        any_non_null = true;
                        pieces.push(value_to_display_string(&other));
                    }
                }
            }
            if !any_non_null && matches!(mode, ConcatMode::OracleNullAsEmpty) {
                return Ok(Value::Null);
            }
            Ok(Value::Varchar(pieces.concat()))
        }
        ScalarFunc::Substr => {
            let value = args[0].eval(row, aggregate_values)?;
            let Value::Varchar(text) = value else {
                if value.is_null() {
                    return Ok(Value::Null);
                }
                return Err(DbError::TypeMismatch(format!(
                    "SUBSTR requires a string input, got {value:?}"
                )));
            };
            let position = match args[1].eval(row, aggregate_values)? {
                Value::Int64(v) => v,
                Value::Decimal(v) => v.trunc().to_i64().unwrap_or(0),
                Value::Null => return Ok(Value::Null),
                other => {
                    return Err(DbError::TypeMismatch(format!(
                        "SUBSTR position must be numeric, got {other:?}"
                    )));
                }
            };
            let length = if args.len() == 3 {
                match args[2].eval(row, aggregate_values)? {
                    Value::Int64(v) => Some(v),
                    Value::Decimal(v) => Some(v.trunc().to_i64().unwrap_or(0)),
                    Value::Null => return Ok(Value::Null),
                    other => {
                        return Err(DbError::TypeMismatch(format!(
                            "SUBSTR length must be numeric, got {other:?}"
                        )));
                    }
                }
            } else {
                None
            };
            Ok(Value::Varchar(substr_oracle(&text, position, length)))
        }
        ScalarFunc::Decode => {
            let target = args[0].eval(row, aggregate_values)?;
            // (search, result) pairs fill indices 1.., and a trailing
            // default exists exactly when the total count is even.
            let pair_count = (args.len() - 1) / 2;
            for pair in 0..pair_count {
                let index = 1 + pair * 2;
                let search = args[index].eval(row, aggregate_values)?;
                // Oracle DECODE equality: NULL equals NULL, otherwise the
                // ordinary SQL comparison domains apply.
                let equal = if target.is_null() && search.is_null() {
                    true
                } else {
                    matches!(
                        compare_sql_values(&target, &search)?,
                        Some(std::cmp::Ordering::Equal)
                    )
                };
                if equal {
                    return args[index + 1].eval(row, aggregate_values);
                }
            }
            if args.len().is_multiple_of(2) {
                args[args.len() - 1].eval(row, aggregate_values)
            } else {
                Ok(Value::Null)
            }
        }
        ScalarFunc::ToDate | ScalarFunc::ToTimestamp => {
            let fn_name = if func == ScalarFunc::ToDate {
                "TO_DATE"
            } else {
                "TO_TIMESTAMP"
            };
            let value = args[0].eval(row, aggregate_values)?;
            if value.is_null() {
                return Ok(Value::Null);
            }
            let Value::Varchar(text) = value else {
                return Err(DbError::TypeMismatch(format!(
                    "{fn_name} requires a string input"
                )));
            };
            let format = if args.len() == 2 {
                match args[1].eval(row, aggregate_values)? {
                    Value::Varchar(format) => Some(format),
                    Value::Null => None,
                    other => {
                        return Err(DbError::TypeMismatch(format!(
                            "{fn_name} format must be a string, got {other:?}"
                        )));
                    }
                }
            } else {
                None
            };
            Ok(Value::Timestamp(parse_timestamp_with_format(
                &text,
                format.as_deref(),
            )?))
        }
        ScalarFunc::Trunc => eval_trunc(args, row, aggregate_values),
        ScalarFunc::ToChar => eval_to_char(args, row, aggregate_values),
        ScalarFunc::Trim(side) => eval_trim(side, args, row, aggregate_values),
        ScalarFunc::Replace(mode) => eval_replace(mode, args, row, aggregate_values),
        ScalarFunc::Lpad => eval_pad(true, args, row, aggregate_values),
        ScalarFunc::Rpad => eval_pad(false, args, row, aggregate_values),
        ScalarFunc::Left => eval_left_right(true, args, row, aggregate_values),
        ScalarFunc::Right => eval_left_right(false, args, row, aggregate_values),
        ScalarFunc::Initcap => {
            let Some(text) = eval_varchar_or_null(&args[0], row, aggregate_values, "INITCAP")?
            else {
                return Ok(Value::Null);
            };
            Ok(Value::Varchar(initcap(&text)))
        }
        ScalarFunc::Chr => {
            let value = args[0].eval(row, aggregate_values)?;
            if value.is_null() {
                return Ok(Value::Null);
            }
            let code = value_to_i64(&value, "CHR")?;
            let ch = u32::try_from(code)
                .ok()
                .and_then(char::from_u32)
                .ok_or_else(|| DbError::TypeMismatch(format!("CHR codepoint {code} out of range")))?;
            Ok(Value::Varchar(ch.to_string()))
        }
        ScalarFunc::Char => {
            let mut out = String::new();
            for arg in args {
                let value = arg.eval(row, aggregate_values)?;
                if value.is_null() {
                    continue;
                }
                let code = value_to_i64(&value, "CHAR")?;
                let ch = u32::try_from(code)
                    .ok()
                    .and_then(char::from_u32)
                    .ok_or_else(|| {
                        DbError::TypeMismatch(format!("CHAR codepoint {code} out of range"))
                    })?;
                out.push(ch);
            }
            Ok(Value::Varchar(out))
        }
        ScalarFunc::Ascii => {
            let Some(text) = eval_varchar_or_null(&args[0], row, aggregate_values, "ASCII")? else {
                return Ok(Value::Null);
            };
            let code = text.as_bytes().first().copied().map_or(0, i64::from);
            Ok(Value::Int64(code))
        }
        ScalarFunc::Reverse => {
            let Some(text) = eval_varchar_or_null(&args[0], row, aggregate_values, "REVERSE")?
            else {
                return Ok(Value::Null);
            };
            Ok(Value::Varchar(text.chars().rev().collect()))
        }
        ScalarFunc::Instr => eval_instr(args, row, aggregate_values),
        ScalarFunc::Round => eval_round(args, row, aggregate_values),
        ScalarFunc::Oracle(func) => oracle::eval(func, args, row, aggregate_values),
        ScalarFunc::MySql(func) => super::mysql::eval(func, args, row, aggregate_values),
        ScalarFunc::Json(func) => super::json::eval(func, args, row, aggregate_values),
        ScalarFunc::EnumOrdinal => {
            let value = args[0].eval(row, aggregate_values)?;
            let (DataType::Enum { members }, Value::Varchar(text)) = (args[0].data_type(), &value)
            else {
                return Ok(Value::Null);
            };
            let at = members.iter().position(|member| member == text);
            Ok(at.map_or(Value::Null, |at| Value::Int64(at as i64 + 1)))
        }
        ScalarFunc::LocalTimestamp(minutes) => {
            Ok(match args[0].eval(row, aggregate_values)? {
                Value::Timestamp(utc) => Value::Timestamp(utc + i64::from(minutes) * 60_000_000),
                other => other,
            })
        }
        ScalarFunc::Floor => eval_floor_ceil(false, &args[0], row, aggregate_values),
        ScalarFunc::Ceil => eval_floor_ceil(true, &args[0], row, aggregate_values),
        ScalarFunc::Abs => eval_abs(&args[0], row, aggregate_values),
        ScalarFunc::Mod(mode) => eval_mod(mode, args, row, aggregate_values),
        ScalarFunc::Power => {
            let a = args[0].eval(row, aggregate_values)?;
            let b = args[1].eval(row, aggregate_values)?;
            if a.is_null() || b.is_null() {
                return Ok(Value::Null);
            }
            let base = value_to_f64(&a, "POWER")?;
            let exp = value_to_f64(&b, "POWER")?;
            let result = base.powf(exp);
            if !result.is_finite() {
                return Err(DbError::TypeMismatch(
                    "POWER produced a non-finite result".into(),
                ));
            }
            Ok(Value::Float64(result))
        }
        ScalarFunc::Sqrt(mode) => {
            let value = args[0].eval(row, aggregate_values)?;
            if value.is_null() {
                return Ok(Value::Null);
            }
            let x = value_to_f64(&value, "SQRT")?;
            if x < 0.0 {
                return match mode {
                    SqrtNegativeMode::Error => Err(DbError::TypeMismatch(
                        "SQRT argument cannot be negative".into(),
                    )),
                    SqrtNegativeMode::ReturnNull => Ok(Value::Null),
                };
            }
            Ok(Value::Float64(x.sqrt()))
        }
        ScalarFunc::Sign => eval_sign(&args[0], row, aggregate_values),
        ScalarFunc::Greatest(mode) => eval_extremum(true, mode, args, row, aggregate_values),
        ScalarFunc::Least(mode) => eval_extremum(false, mode, args, row, aggregate_values),
        ScalarFunc::ToNumber => eval_to_number(args, row, aggregate_values),
        ScalarFunc::AddMonths => eval_add_months(args, row, aggregate_values),
        ScalarFunc::LastDay { strip_time } => {
            eval_last_day(strip_time, &args[0], row, aggregate_values)
        }
        ScalarFunc::Extract(field) => eval_extract(field, &args[0], row, aggregate_values),
        ScalarFunc::DateAddDays => eval_date_add_days(false, args, row, aggregate_values),
        ScalarFunc::DateSubDays => eval_date_add_days(true, args, row, aggregate_values),
        ScalarFunc::DateDiffDays => eval_date_diff_days(args, row, aggregate_values),
        ScalarFunc::TimestampDiff => {
            let left = args[0].eval(row, aggregate_values)?;
            let right = args[1].eval(row, aggregate_values)?;
            if left.is_null() || right.is_null() {
                return Ok(Value::Null);
            }
            let a = value_to_timestamp_micros(&left, "TIMESTAMP subtraction")?;
            let b = value_to_timestamp_micros(&right, "TIMESTAMP subtraction")?;
            a.checked_sub(b)
                .map(Value::IntervalDs)
                .ok_or_else(|| DbError::NumericOverflow { operation: "TIMESTAMP subtraction".into() })
        }
    }
}

fn eval_varchar_or_null(
    expr: &BoundExpr,
    row: &Row,
    aggregate_values: Option<&[Value]>,
    fn_name: &str,
) -> Result<Option<String>, DbError> {
    match expr.eval(row, aggregate_values)? {
        Value::Null => Ok(None),
        Value::Varchar(s) => Ok(Some(s)),
        other => Err(DbError::TypeMismatch(format!(
            "{fn_name} requires a string input, got {other:?}"
        ))),
    }
}

fn substr_oracle(text: &str, position: i64, length: Option<i64>) -> String {
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len() as i64;
    let start = if position < 0 {
        (len + position).max(0)
    } else {
        (position - 1).max(0)
    };
    if start >= len {
        return String::new();
    }
    let end = match length {
        Some(l) if l >= 0 => (start + l).min(len),
        Some(_) => start,
        None => len,
    };
    chars[start as usize..end as usize].iter().collect()
}

fn eval_trunc(
    args: &[BoundExpr],
    row: &Row,
    aggregate_values: Option<&[Value]>,
) -> Result<Value, DbError> {
    let value = args[0].eval(row, aggregate_values)?;
    if value.is_null() {
        return Ok(Value::Null);
    }
    // NULL is not omission: TRUNC(x, NULL) is NULL in Oracle for both
    // the numeric digits and the datetime unit (verified against
    // Oracle 23.4), while omitting the argument truncates to the
    // integer/day default.
    let second = if args.len() == 2 {
        match args[1].eval(row, aggregate_values)? {
            Value::Null => return Ok(Value::Null),
            other => Some(other),
        }
    } else {
        None
    };
    // Truncating a zone-aware value works on its local reading and yields a
    // DATE.
    let value = match value {
        Value::TimestampTz {
            utc_micros,
            offset_minutes,
        } => Value::Timestamp(trixdb_core::datetime::local_micros(utc_micros, offset_minutes)),
        other => other,
    };
    match value {
        Value::Timestamp(micros) => {
            let unit = match &second {
                None => None,
                Some(Value::Varchar(unit)) => Some(unit.as_str()),
                Some(other) => {
                    return Err(DbError::TypeMismatch(format!(
                        "TRUNC datetime unit must be a string, got {other:?}"
                    )));
                }
            };
            Ok(Value::Timestamp(trunc_datetime(micros, unit)?))
        }
        // TRUNC(number, digits): digits counts fractional digits to
        // keep when positive, positions left of the decimal point
        // when negative; absent digits truncates to an integer.
        // Digit counts are clamped to +-64 after extraction — beyond
        // those magnitudes the outcome no longer changes (positive:
        // no representable value carries that many fractional
        // digits; negative: the result is zero) — so no narrowing
        // cast and no scale multiplication can overflow.
        Value::Decimal(number) => {
            let digits = trunc_digit_count(&second)?;
            number
                .round_to_scale(digits as i32, RoundingStrategy::ToZero)
                .map(Value::Decimal)
                .ok_or_else(|| DbError::NumericOverflow { operation: "TRUNC".into() })
        }
        Value::Int64(v) => {
            let digits = trunc_digit_count(&second)?;
            if digits >= 0 {
                return Ok(Value::Int64(v));
            }
            let magnitude = (-digits) as u32;
            // i64 magnitudes stay below 10^19, so truncating at 19+
            // integer positions is always zero.
            if magnitude >= 19 {
                return Ok(Value::Int64(0));
            }
            let scale = 10i64.pow(magnitude);
            // Integer division truncates toward zero, which is
            // exactly TRUNC's sign-independent behavior:
            // TRUNC(-123,-2) = -100 in Oracle.
            Ok(Value::Int64(v / scale * scale))
        }
        Value::Float64(v) => {
            let digits = trunc_digit_count(&second)?;
            let factor = 10f64.powi(digits.clamp(-308, 308) as i32);
            let truncated = if digits >= 0 {
                // When the scaling multiplication overflows, the
                // input's magnitude already exceeds the truncation
                // granularity and the value is its own truncation.
                let scaled = v * factor;
                if scaled.is_finite() {
                    scaled.trunc() / factor
                } else {
                    v
                }
            } else {
                (v / factor).trunc() * factor
            };
            Ok(Value::Float64(truncated))
        }
        other => Err(DbError::TypeMismatch(format!(
            "TRUNC requires a datetime or numeric input, got {other:?}"
        ))),
    }
}

fn eval_to_char(
    args: &[BoundExpr],
    row: &Row,
    aggregate_values: Option<&[Value]>,
) -> Result<Value, DbError> {
    let value = args[0].eval(row, aggregate_values)?;
    if value.is_null() {
        return Ok(Value::Null);
    }
    // Without a format model, numeric values convert to their canonical
    // decimal text, matching Oracle's TM9-ish default: trailing zeros
    // stripped.
    if args.len() == 2 {
        // Oracle: a NULL format model yields a NULL result.
        let format = match args[1].eval(row, aggregate_values)? {
            Value::Null => return Ok(Value::Null),
            Value::Varchar(format) => format,
            other => {
                return Err(DbError::TypeMismatch(format!(
                    "TO_CHAR format must be a string, got {other:?}"
                )));
            }
        };
        let text = match value {
            Value::Timestamp(micros) => oracle::format_datetime(micros, None, &format)?,
            Value::TimestampTz {
                utc_micros,
                offset_minutes,
            } => oracle::format_datetime(
                trixdb_core::datetime::local_micros(utc_micros, offset_minutes),
                Some(offset_minutes),
                &format,
            )?,
            Value::Int64(n) => oracle::format_number(Decimal::from(n), &format)?,
            Value::Decimal(d) => oracle::format_number(d, &format)?,
            other => {
                return Err(DbError::Unsupported(format!(
                    "TO_CHAR format models do not apply to {other:?}"
                )));
            }
        };
        return Ok(Value::Varchar(text));
    }
    let text = match value {
        Value::Int64(n) => n.to_string(),
        Value::Decimal(d) => d.normalize().to_string(),
        Value::Float64(f) => f.to_string(),
        Value::Varchar(s) => s,
        Value::Bool(b) => {
            return Err(DbError::TypeMismatch(format!(
                "TO_CHAR does not accept boolean input ({b})"
            )));
        }
        Value::Timestamp(_)
        | Value::TimestampTz { .. }
        | Value::Time(_)
        | Value::IntervalYm(_)
        | Value::IntervalDs(_)
        | Value::Bytes(_) => {
            return Err(DbError::Unsupported(
                "TO_CHAR for datetime/bytes values without a format is not implemented".into(),
            ));
        }
        Value::Null => unreachable!("null handled above"),
    };
    Ok(Value::Varchar(text))
}

fn eval_trim(
    side: TrimSide,
    args: &[BoundExpr],
    row: &Row,
    aggregate_values: Option<&[Value]>,
) -> Result<Value, DbError> {
    let Some(text) = eval_varchar_or_null(&args[0], row, aggregate_values, "TRIM")? else {
        return Ok(Value::Null);
    };
    let trim_chars: Vec<char> = if args.len() == 2 {
        let Some(set) = eval_varchar_or_null(&args[1], row, aggregate_values, "TRIM")? else {
            return Ok(Value::Null);
        };
        set.chars().collect()
    } else {
        vec![' ']
    };
    let pred = |ch: char| trim_chars.contains(&ch);
    let trimmed = match side {
        TrimSide::Both => text.trim_matches(pred),
        TrimSide::Leading => text.trim_start_matches(pred),
        TrimSide::Trailing => text.trim_end_matches(pred),
    };
    Ok(Value::Varchar(trimmed.to_string()))
}

fn eval_replace(
    mode: ReplaceMode,
    args: &[BoundExpr],
    row: &Row,
    aggregate_values: Option<&[Value]>,
) -> Result<Value, DbError> {
    let Some(text) = eval_varchar_or_null(&args[0], row, aggregate_values, "REPLACE")? else {
        return Ok(Value::Null);
    };
    let from = match args[1].eval(row, aggregate_values)? {
        Value::Null => match mode {
            ReplaceMode::OracleNullToEmpty => return Ok(Value::Varchar(text)),
            ReplaceMode::MysqlPropagateNull => return Ok(Value::Null),
        },
        Value::Varchar(s) => s,
        other => {
            return Err(DbError::TypeMismatch(format!(
                "REPLACE search pattern must be a string, got {other:?}"
            )));
        }
    };
    let to = if args.len() == 2 {
        String::new()
    } else {
        match args[2].eval(row, aggregate_values)? {
            Value::Null => match mode {
                ReplaceMode::OracleNullToEmpty => String::new(),
                ReplaceMode::MysqlPropagateNull => return Ok(Value::Null),
            },
            Value::Varchar(s) => s,
            other => {
                return Err(DbError::TypeMismatch(format!(
                    "REPLACE replacement must be a string, got {other:?}"
                )));
            }
        }
    };
    if from.is_empty() {
        return Ok(Value::Varchar(text));
    }
    Ok(Value::Varchar(text.replace(&from, &to)))
}

fn eval_pad(
    left_pad: bool,
    args: &[BoundExpr],
    row: &Row,
    aggregate_values: Option<&[Value]>,
) -> Result<Value, DbError> {
    let fn_name = if left_pad { "LPAD" } else { "RPAD" };
    let Some(text) = eval_varchar_or_null(&args[0], row, aggregate_values, fn_name)? else {
        return Ok(Value::Null);
    };
    let len_val = args[1].eval(row, aggregate_values)?;
    if len_val.is_null() {
        return Ok(Value::Null);
    }
    let target_len = value_to_i64(&len_val, fn_name)?;
    let pad_str = if args.len() == 3 {
        let Some(p) = eval_varchar_or_null(&args[2], row, aggregate_values, fn_name)? else {
            return Ok(Value::Null);
        };
        p
    } else {
        " ".to_string()
    };

    if target_len < 0 {
        return Ok(Value::Null);
    }
    let target_len = target_len as usize;
    if target_len == 0 {
        return Ok(Value::Varchar(String::new()));
    }

    let chars: Vec<char> = text.chars().collect();
    if chars.len() >= target_len {
        return Ok(Value::Varchar(chars[..target_len].iter().collect()));
    }

    let pad_chars: Vec<char> = pad_str.chars().collect();
    if pad_chars.is_empty() {
        return Ok(Value::Varchar(String::new()));
    }
    let needed = target_len - chars.len();
    let result: String = if left_pad {
        pad_chars
            .iter()
            .cycle()
            .take(needed)
            .chain(chars.iter())
            .collect()
    } else {
        chars
            .iter()
            .chain(pad_chars.iter().cycle().take(needed))
            .collect()
    };
    Ok(Value::Varchar(result))
}

fn eval_left_right(
    is_left: bool,
    args: &[BoundExpr],
    row: &Row,
    aggregate_values: Option<&[Value]>,
) -> Result<Value, DbError> {
    let fn_name = if is_left { "LEFT" } else { "RIGHT" };
    let Some(text) = eval_varchar_or_null(&args[0], row, aggregate_values, fn_name)? else {
        return Ok(Value::Null);
    };
    let len_val = args[1].eval(row, aggregate_values)?;
    if len_val.is_null() {
        return Ok(Value::Null);
    }
    let count = value_to_i64(&len_val, fn_name)?;
    if count <= 0 {
        return Ok(Value::Varchar(String::new()));
    }
    let count = count as usize;
    let out: String = if is_left {
        text.chars().take(count).collect()
    } else {
        let chars: Vec<char> = text.chars().collect();
        let start = chars.len().saturating_sub(count);
        chars[start..].iter().collect()
    };
    Ok(Value::Varchar(out))
}

fn initcap(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut new_word = true;
    for ch in text.chars() {
        if !ch.is_alphanumeric() {
            out.push(ch);
            new_word = true;
        } else if new_word {
            out.extend(ch.to_uppercase());
            new_word = false;
        } else {
            out.extend(ch.to_lowercase());
        }
    }
    out
}

fn eval_instr(
    args: &[BoundExpr],
    row: &Row,
    aggregate_values: Option<&[Value]>,
) -> Result<Value, DbError> {
    let Some(haystack) = eval_varchar_or_null(&args[0], row, aggregate_values, "INSTR")? else {
        return Ok(Value::Null);
    };
    let Some(needle) = eval_varchar_or_null(&args[1], row, aggregate_values, "INSTR")? else {
        return Ok(Value::Null);
    };
    let pos = if args.len() >= 3 {
        let v = args[2].eval(row, aggregate_values)?;
        if v.is_null() {
            return Ok(Value::Null);
        }
        value_to_i64(&v, "INSTR")?
    } else {
        1
    };
    let occ = if args.len() == 4 {
        let v = args[3].eval(row, aggregate_values)?;
        if v.is_null() {
            return Ok(Value::Null);
        }
        value_to_i64(&v, "INSTR")?
    } else {
        1
    };
    if occ <= 0 {
        return Err(DbError::TypeMismatch(
            "INSTR occurrence must be positive".into(),
        ));
    }
    if pos == 0 {
        return Ok(Value::Int64(0));
    }

    let h_chars: Vec<char> = haystack.chars().collect();
    let n_chars: Vec<char> = needle.chars().collect();
    let h_len = h_chars.len();
    let n_len = n_chars.len();

    if n_len == 0 {
        return Ok(Value::Int64(if pos == 1 && occ == 1 { 1 } else { 0 }));
    }
    if n_len > h_len {
        return Ok(Value::Int64(0));
    }

    let mut seen = 0i64;
    if pos > 0 {
        let start = (pos - 1) as usize;
        if start + n_len > h_len {
            return Ok(Value::Int64(0));
        }
        for i in start..=(h_len - n_len) {
            if h_chars[i..i + n_len] == n_chars[..] {
                seen += 1;
                if seen == occ {
                    return Ok(Value::Int64((i + 1) as i64));
                }
            }
        }
    } else {
        let back = pos.unsigned_abs() as usize;
        if back > h_len {
            return Ok(Value::Int64(0));
        }
        let max_start = (h_len - back).min(h_len - n_len);
        for i in (0..=max_start).rev() {
            if h_chars[i..i + n_len] == n_chars[..] {
                seen += 1;
                if seen == occ {
                    return Ok(Value::Int64((i + 1) as i64));
                }
            }
        }
    }
    Ok(Value::Int64(0))
}

fn eval_round(
    args: &[BoundExpr],
    row: &Row,
    aggregate_values: Option<&[Value]>,
) -> Result<Value, DbError> {
    if let Value::Timestamp(micros) = args[0].eval(row, aggregate_values)? {
        let unit = match args.get(1) {
            None => None,
            Some(arg) => match arg.eval(row, aggregate_values)? {
                Value::Null => return Ok(Value::Null),
                Value::Varchar(unit) => Some(unit),
                other => {
                    return Err(DbError::TypeMismatch(format!(
                        "ROUND datetime unit must be a string, got {other:?}"
                    )));
                }
            },
        };
        return Ok(Value::Timestamp(oracle::round_datetime(
            micros,
            unit.as_deref(),
        )?));
    }
    let value = args[0].eval(row, aggregate_values)?;
    if value.is_null() {
        return Ok(Value::Null);
    }
    let second = if args.len() == 2 {
        match args[1].eval(row, aggregate_values)? {
            Value::Null => return Ok(Value::Null),
            other => Some(other),
        }
    } else {
        None
    };
    let digits = trunc_digit_count(&second)?;
    match value {
        Value::Decimal(number) => number
            .round_to_scale(digits as i32, RoundingStrategy::MidpointAwayFromZero)
            .map(Value::Decimal)
            .ok_or_else(|| DbError::NumericOverflow { operation: "ROUND".into() }),
        Value::Int64(v) => {
            if digits >= 0 {
                return Ok(Value::Int64(v));
            }
            let magnitude = (-digits) as u32;
            if magnitude >= 19 {
                return Ok(Value::Int64(0));
            }
            let scale = 10i128.pow(magnitude);
            let v128 = i128::from(v);
            let q = v128 / scale;
            let rem = (v128 % scale).abs();
            let rounded = if rem * 2 >= scale {
                q + v128.signum()
            } else {
                q
            } * scale;
            Ok(i64::try_from(rounded).map_or_else(
                |_| Value::Decimal(Decimal::from_i128_with_scale(rounded, 0)),
                Value::Int64,
            ))
        }
        Value::Float64(v) => {
            if !v.is_finite() {
                return Err(DbError::TypeMismatch(
                    "ROUND requires a finite float input".into(),
                ));
            }
            let factor = 10f64.powi(digits.clamp(-308, 308) as i32);
            let rounded = if digits >= 0 {
                let scaled = v * factor;
                if scaled.is_finite() {
                    scaled.round() / factor
                } else {
                    v
                }
            } else {
                (v / factor).round() * factor
            };
            Ok(Value::Float64(rounded))
        }
        other => Err(DbError::TypeMismatch(format!(
            "ROUND requires a numeric input, got {other:?}"
        ))),
    }
}

fn eval_floor_ceil(
    is_ceil: bool,
    arg: &BoundExpr,
    row: &Row,
    aggregate_values: Option<&[Value]>,
) -> Result<Value, DbError> {
    let fn_name = if is_ceil { "CEIL" } else { "FLOOR" };
    match arg.eval(row, aggregate_values)? {
        Value::Null => Ok(Value::Null),
        Value::Int64(v) => Ok(Value::Int64(v)),
        Value::Decimal(d) => Ok(Value::Decimal(if is_ceil { d.ceil() } else { d.floor() })),
        Value::Float64(f) => {
            if !f.is_finite() {
                return Err(DbError::TypeMismatch(format!(
                    "{fn_name} requires a finite float input"
                )));
            }
            Ok(Value::Float64(if is_ceil { f.ceil() } else { f.floor() }))
        }
        other => Err(DbError::TypeMismatch(format!(
            "{fn_name} requires a numeric input, got {other:?}"
        ))),
    }
}

fn eval_abs(
    arg: &BoundExpr,
    row: &Row,
    aggregate_values: Option<&[Value]>,
) -> Result<Value, DbError> {
    match arg.eval(row, aggregate_values)? {
        Value::Null => Ok(Value::Null),
        Value::Int64(v) => v
            .checked_abs()
            .map(Value::Int64)
            .ok_or_else(|| DbError::NumericOverflow { operation: "integer ABS".into() }),
        Value::Decimal(d) => Ok(Value::Decimal(d.abs())),
        Value::Float64(f) => Ok(Value::Float64(f.abs())),
        other => Err(DbError::TypeMismatch(format!(
            "ABS requires a numeric input, got {other:?}"
        ))),
    }
}

fn eval_mod(
    mode: ModZeroMode,
    args: &[BoundExpr],
    row: &Row,
    aggregate_values: Option<&[Value]>,
) -> Result<Value, DbError> {
    let left = args[0].eval(row, aggregate_values)?;
    let right = args[1].eval(row, aggregate_values)?;
    if left.is_null() || right.is_null() {
        return Ok(Value::Null);
    }
    let right_is_zero = match &right {
        Value::Int64(v) => *v == 0,
        Value::Decimal(d) => d.is_zero(),
        Value::Float64(f) => *f == 0.0,
        other => {
            return Err(DbError::TypeMismatch(format!(
                "MOD requires numeric operands, got {other:?}"
            )));
        }
    };
    if right_is_zero {
        return match mode {
            ModZeroMode::ReturnNull => Ok(Value::Null),
            ModZeroMode::ReturnDividend => {
                if matches!(left, Value::Float64(_)) || matches!(right, Value::Float64(_)) {
                    Ok(Value::Float64(value_to_f64(&left, "MOD")?))
                } else if matches!(left, Value::Int64(_)) && matches!(right, Value::Decimal(_)) {
                    let Value::Int64(v) = left else {
                        unreachable!();
                    };
                    Ok(Value::Decimal(Decimal::from(v)))
                } else if matches!(left, Value::Int64(_) | Value::Decimal(_)) {
                    Ok(left)
                } else {
                    Err(DbError::TypeMismatch(format!(
                        "MOD requires numeric operands, got {left:?}"
                    )))
                }
            }
        };
    }
    numeric_binary(&left, &right, NumericOp::Mod)
}

fn eval_sign(
    arg: &BoundExpr,
    row: &Row,
    aggregate_values: Option<&[Value]>,
) -> Result<Value, DbError> {
    match arg.eval(row, aggregate_values)? {
        Value::Null => Ok(Value::Null),
        Value::Int64(v) => Ok(Value::Int64(v.signum())),
        Value::Decimal(d) => Ok(Value::Int64(if d.is_zero() {
            0
        } else if d.is_sign_negative() {
            -1
        } else {
            1
        })),
        Value::Float64(f) => {
            if f.is_nan() {
                return Err(DbError::TypeMismatch("SIGN received NaN".into()));
            }
            Ok(Value::Int64(if f == 0.0 {
                0
            } else if f < 0.0 {
                -1
            } else {
                1
            }))
        }
        other => Err(DbError::TypeMismatch(format!(
            "SIGN requires a numeric input, got {other:?}"
        ))),
    }
}

fn eval_extremum(
    is_greatest: bool,
    mode: ExtremumNullMode,
    args: &[BoundExpr],
    row: &Row,
    aggregate_values: Option<&[Value]>,
) -> Result<Value, DbError> {
    let mut best: Option<Value> = None;
    for arg in args {
        let value = arg.eval(row, aggregate_values)?;
        if value.is_null() {
            match mode {
                ExtremumNullMode::ReturnNullIfAnyNull => return Ok(Value::Null),
                ExtremumNullMode::IgnoreNulls => continue,
            }
        }
        match &best {
            None => best = Some(value),
            Some(current) => {
                let ord = compare_sql_values(current, &value)?;
                let take_new = match ord {
                    Some(std::cmp::Ordering::Less) => is_greatest,
                    Some(std::cmp::Ordering::Greater) => !is_greatest,
                    _ => false,
                };
                if take_new {
                    best = Some(value);
                }
            }
        }
    }
    Ok(best.unwrap_or(Value::Null))
}

fn eval_to_number(
    args: &[BoundExpr],
    row: &Row,
    aggregate_values: Option<&[Value]>,
) -> Result<Value, DbError> {
    let value = args[0].eval(row, aggregate_values)?;
    if value.is_null() {
        return Ok(Value::Null);
    }
    let format = if args.len() == 2 {
        match args[1].eval(row, aggregate_values)? {
            Value::Null => return Ok(Value::Null),
            Value::Varchar(s) => Some(s),
            other => {
                return Err(DbError::TypeMismatch(format!(
                    "TO_NUMBER format must be a string, got {other:?}"
                )));
            }
        }
    } else {
        None
    };

    match value {
        Value::Int64(v) => Ok(Value::Int64(v)),
        Value::Decimal(d) => Ok(Value::Decimal(d)),
        Value::Float64(f) => Decimal::try_from(f)
            .map(Value::Decimal)
            .map_err(|_| DbError::TypeMismatch(format!("cannot convert float `{f}` to NUMBER"))),
        Value::Varchar(s) => parse_oracle_number(&s, format.as_deref()),
        other => Err(DbError::TypeMismatch(format!(
            "TO_NUMBER requires a string or numeric input, got {other:?}"
        ))),
    }
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
            if leap { 29 } else { 28 }
        }
        _ => unreachable!("month out of 1..=12"),
    }
}

fn eval_add_months(
    args: &[BoundExpr],
    row: &Row,
    aggregate_values: Option<&[Value]>,
) -> Result<Value, DbError> {
    let d = args[0].eval(row, aggregate_values)?;
    let n = args[1].eval(row, aggregate_values)?;
    if d.is_null() || n.is_null() {
        return Ok(Value::Null);
    }
    let micros = value_to_timestamp_micros(&d, "ADD_MONTHS")?;
    let months = value_to_i64(&n, "ADD_MONTHS")?;

    let dt = DateTime::from_timestamp_micros(micros)
        .ok_or_else(|| DbError::TypeMismatch(format!("timestamp {micros} out of range")))?
        .naive_utc();
    let orig_last_day = days_in_month(dt.year(), dt.month());
    let is_end_of_month = dt.day() == orig_last_day;

    let total_months = i64::from(dt.year())
        .checked_mul(12)
        .and_then(|m| m.checked_add(i64::from(dt.month() - 1)))
        .and_then(|m| m.checked_add(months))
        .ok_or_else(|| DbError::TypeMismatch("ADD_MONTHS year out of range".into()))?;
    let new_year = i32::try_from(total_months.div_euclid(12))
        .map_err(|_| DbError::TypeMismatch("ADD_MONTHS year out of range".into()))?;
    let new_month = (total_months.rem_euclid(12) + 1) as u32;
    let new_last_day = days_in_month(new_year, new_month);
    let new_day = if is_end_of_month {
        new_last_day
    } else {
        dt.day().min(new_last_day)
    };

    let new_date = NaiveDate::from_ymd_opt(new_year, new_month, new_day)
        .ok_or_else(|| DbError::TypeMismatch("ADD_MONTHS produced invalid date".into()))?;
    let new_dt = new_date.and_time(dt.time());
    Ok(Value::Timestamp(new_dt.and_utc().timestamp_micros()))
}

fn eval_last_day(
    strip_time: bool,
    arg: &BoundExpr,
    row: &Row,
    aggregate_values: Option<&[Value]>,
) -> Result<Value, DbError> {
    let d = arg.eval(row, aggregate_values)?;
    if d.is_null() {
        return Ok(Value::Null);
    }
    let micros = value_to_timestamp_micros(&d, "LAST_DAY")?;
    let dt = DateTime::from_timestamp_micros(micros)
        .ok_or_else(|| DbError::TypeMismatch(format!("timestamp {micros} out of range")))?
        .naive_utc();
    let last_day = days_in_month(dt.year(), dt.month());
    let new_date = NaiveDate::from_ymd_opt(dt.year(), dt.month(), last_day)
        .ok_or_else(|| DbError::TypeMismatch("LAST_DAY produced invalid date".into()))?;
    let time = if strip_time { NaiveTime::MIN } else { dt.time() };
    Ok(Value::Timestamp(
        new_date.and_time(time).and_utc().timestamp_micros(),
    ))
}

fn eval_extract(
    field: ExtractField,
    arg: &BoundExpr,
    row: &Row,
    aggregate_values: Option<&[Value]>,
) -> Result<Value, DbError> {
    let d = arg.eval(row, aggregate_values)?;
    if d.is_null() {
        return Ok(Value::Null);
    }
    let part = |value: i64| Ok(Value::Int64(value));
    match (&d, field) {
        (Value::IntervalYm(m), ExtractField::Year) => return part(i64::from(*m / 12)),
        (Value::IntervalYm(m), ExtractField::Month) => return part(i64::from(*m % 12)),
        (Value::IntervalDs(us), ExtractField::Day) => return part(us / 86_400_000_000),
        (Value::IntervalDs(us), ExtractField::Hour) => return part(us / 3_600_000_000 % 24),
        (Value::IntervalDs(us), ExtractField::Minute) => return part(us / 60_000_000 % 60),
        (Value::IntervalDs(us), ExtractField::Second) => {
            let seconds = Decimal::from_i128_with_scale(i128::from(us % 60_000_000), 6);
            return Ok(Value::Decimal(seconds));
        }
        _ => {}
    }
    let micros = value_to_timestamp_micros(&d, "EXTRACT")?;
    let dt = DateTime::from_timestamp_micros(micros)
        .ok_or_else(|| DbError::TypeMismatch(format!("timestamp {micros} out of range")))?
        .naive_utc();
    Ok(match field {
        ExtractField::Year => Value::Int64(i64::from(dt.year())),
        ExtractField::Month => Value::Int64(i64::from(dt.month())),
        ExtractField::Day => Value::Int64(i64::from(dt.day())),
        ExtractField::Hour => Value::Int64(i64::from(dt.hour())),
        ExtractField::Minute => Value::Int64(i64::from(dt.minute())),
        ExtractField::Second => {
            let subsec_micros = dt.and_utc().timestamp_subsec_nanos() / 1_000;
            if subsec_micros == 0 {
                Value::Int64(i64::from(dt.second()))
            } else {
                let total = i64::from(dt.second()) * 1_000_000 + i64::from(subsec_micros);
                Value::Decimal(Decimal::new(total, 6).normalize())
            }
        }
        ExtractField::Quarter => Value::Int64(i64::from((dt.month() - 1) / 3 + 1)),
        ExtractField::DayOfWeek => Value::Int64(i64::from(dt.weekday().num_days_from_sunday() + 1)),
        ExtractField::DayOfYear => Value::Int64(i64::from(dt.ordinal())),
        ExtractField::Microsecond => {
            Value::Int64(i64::from(dt.and_utc().timestamp_subsec_nanos() / 1_000))
        }
        ExtractField::Epoch => Value::Int64(dt.and_utc().timestamp()),
    })
}

fn eval_date_add_days(
    subtract: bool,
    args: &[BoundExpr],
    row: &Row,
    aggregate_values: Option<&[Value]>,
) -> Result<Value, DbError> {
    let d = args[0].eval(row, aggregate_values)?;
    let n = args[1].eval(row, aggregate_values)?;
    if d.is_null() || n.is_null() {
        return Ok(Value::Null);
    }
    if matches!(n, Value::IntervalYm(_) | Value::IntervalDs(_)) {
        let op = if subtract { NumericOp::Sub } else { NumericOp::Add };
        return numeric_binary(&d, &n, op);
    }
    // Day arithmetic on a zone-aware value works on its local reading.
    let micros = match d {
        Value::TimestampTz {
            utc_micros,
            offset_minutes,
        } => trixdb_core::datetime::local_micros(utc_micros, offset_minutes),
        ref other => value_to_timestamp_micros(other, "DATE arithmetic")?,
    };
    let delta_micros: i128 = match n {
        Value::Int64(days) => i128::from(days)
            .checked_mul(MICROS_PER_DAY)
            .ok_or_else(|| DbError::NumericOverflow { operation: "DATE arithmetic".into() })?,
        Value::Decimal(days) => {
            days.checked_mul(Decimal::from(MICROS_PER_DAY as i64))
                .map(|v| v.round_dp_with_strategy(0, RoundingStrategy::MidpointAwayFromZero))
                .and_then(|v| v.to_i128())
                .ok_or_else(|| DbError::NumericOverflow { operation: "DATE arithmetic".into() })?
        }
        Value::Float64(days) => {
            if !days.is_finite() {
                return Err(DbError::TypeMismatch(
                    "DATE arithmetic requires finite days".into(),
                ));
            }
            let scaled = (days * (MICROS_PER_DAY as f64)).round();
            if !scaled.is_finite()
                || scaled < (i64::MIN as f64)
                || scaled > (i64::MAX as f64)
            {
                return Err(DbError::NumericOverflow { operation: "DATE arithmetic".into() });
            }
            scaled as i128
        }
        other => {
            return Err(DbError::TypeMismatch(format!(
                "DATE arithmetic requires numeric days, got {other:?}"
            )));
        }
    };
    let result_micros = if subtract {
        i128::from(micros).checked_sub(delta_micros)
    } else {
        i128::from(micros).checked_add(delta_micros)
    }
    .and_then(|v| i64::try_from(v).ok())
    .ok_or_else(|| DbError::NumericOverflow { operation: "DATE arithmetic".into() })?;
    Ok(Value::Timestamp(result_micros))
}

fn eval_date_diff_days(
    args: &[BoundExpr],
    row: &Row,
    aggregate_values: Option<&[Value]>,
) -> Result<Value, DbError> {
    let left = args[0].eval(row, aggregate_values)?;
    let right = args[1].eval(row, aggregate_values)?;
    if left.is_null() || right.is_null() {
        return Ok(Value::Null);
    }
    let a = value_to_timestamp_micros(&left, "DATE subtraction")?;
    let b = value_to_timestamp_micros(&right, "DATE subtraction")?;
    let diff_micros = i128::from(a) - i128::from(b);
    let days = Decimal::from_i128_with_scale(diff_micros, 0)
        .checked_div(Decimal::from(MICROS_PER_DAY as i64))
        .ok_or_else(|| DbError::NumericOverflow { operation: "DATE subtraction".into() })?;
    Ok(Value::Decimal(days))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expr::{Binder, Scope};
    use crate::params::BindLayout;
    use trixdb_core::Dialect;
    use crate::SessionConfig;
    use sqlparser::ast::{SelectItem, SetExpr, Statement};
    use sqlparser::dialect::{MySqlDialect, OracleDialect};
    use sqlparser::parser::Parser;

    fn eval_sql(dialect: Dialect, sql: &str) -> Result<Value, DbError> {
        let config = match dialect {
            Dialect::Oracle => SessionConfig::oracle(),
            Dialect::MySql => SessionConfig::mysql(),
        };
        let stmts = match dialect {
            Dialect::Oracle => Parser::parse_sql(&OracleDialect {}, sql).unwrap(),
            Dialect::MySql => Parser::parse_sql(&MySqlDialect {}, sql).unwrap(),
        };
        let Statement::Query(query) = &stmts[0] else {
            panic!("expected SELECT");
        };
        let SetExpr::Select(select) = query.body.as_ref() else {
            panic!("expected Select");
        };
        let SelectItem::UnnamedExpr(expr) = &select.projection[0] else {
            panic!("expected unnamed expr");
        };
        let layout = BindLayout::default();
        let mut binder = Binder::new(&[], &config, &layout);
        let bound = binder.bind(expr, &Scope::empty_row())?;
        bound.eval(&Row::new(vec![]), None)
    }

    #[test]
    fn trim_ltrim_rtrim_and_strings() {
        for dialect in [Dialect::Oracle, Dialect::MySql] {
            assert_eq!(
                eval_sql(dialect, "SELECT TRIM('  hello  ') FROM dual").unwrap(),
                Value::Varchar("hello".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT TRIM(BOTH 'x' FROM 'xxhelloxx') FROM dual").unwrap(),
                Value::Varchar("hello".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT TRIM(LEADING '0' FROM '00420') FROM dual").unwrap(),
                Value::Varchar("420".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT TRIM(TRAILING '!' FROM '!hi!!') FROM dual").unwrap(),
                Value::Varchar("!hi".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT LTRIM('xxabc', 'x') FROM dual").unwrap(),
                Value::Varchar("abc".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT RTRIM('abcyx', 'xy') FROM dual").unwrap(),
                Value::Varchar("abc".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT LPAD('42', 5, '0') FROM dual").unwrap(),
                Value::Varchar("00042".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT RPAD('hi', 5, '._') FROM dual").unwrap(),
                Value::Varchar("hi._.".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT LEFT('abcdef', 3) FROM dual").unwrap(),
                Value::Varchar("abc".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT RIGHT('abcdef', 2) FROM dual").unwrap(),
                Value::Varchar("ef".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT INITCAP('hELLO wORLD-test') FROM dual").unwrap(),
                Value::Varchar("Hello World-Test".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT ASCII('A') FROM dual").unwrap(),
                Value::Int64(65)
            );
            assert_eq!(
                eval_sql(dialect, "SELECT REVERSE('stressed') FROM dual").unwrap(),
                Value::Varchar("desserts".into())
            );
            assert_eq!(
                eval_sql(dialect, "SELECT POSITION('lo' IN 'hello') FROM dual").unwrap(),
                Value::Int64(4)
            );
        }

        // Dialect-specific REPLACE empty/NULL & CHR/CHAR & INSTR
        assert_eq!(
            eval_sql(Dialect::Oracle, "SELECT REPLACE('abc', 'b', '') FROM dual").unwrap(),
            Value::Varchar("ac".into())
        );
        assert_eq!(
            eval_sql(Dialect::Oracle, "SELECT REPLACE('abc', 'b') FROM dual").unwrap(),
            Value::Varchar("ac".into())
        );
        assert_eq!(
            eval_sql(Dialect::MySql, "SELECT REPLACE('abc', 'b', '')").unwrap(),
            Value::Varchar("ac".into())
        );
        assert_eq!(
            eval_sql(Dialect::MySql, "SELECT REPLACE('abc', 'b', NULL)").unwrap(),
            Value::Null
        );
        assert_eq!(
            eval_sql(Dialect::Oracle, "SELECT CHR(65) FROM dual").unwrap(),
            Value::Varchar("A".into())
        );
        assert_eq!(
            eval_sql(Dialect::MySql, "SELECT CHAR(72, 105)").unwrap(),
            Value::Varchar("Hi".into())
        );
        assert_eq!(
            eval_sql(
                Dialect::Oracle,
                "SELECT INSTR('CORPORATE FLOOR', 'OR', -3, 2) FROM dual"
            )
            .unwrap(),
            Value::Int64(2)
        );
        assert_eq!(
            eval_sql(Dialect::MySql, "SELECT INSTR('foobarbar', 'bar')").unwrap(),
            Value::Int64(4)
        );
    }

    #[test]
    fn math_nulls_and_conditionals() {
        for dialect in [Dialect::Oracle, Dialect::MySql] {
            assert_eq!(
                eval_sql(dialect, "SELECT ROUND(12.345, 2) FROM dual").unwrap(),
                Value::Decimal(Decimal::new(1235, 2))
            );
            assert_eq!(
                eval_sql(dialect, "SELECT ROUND(155, -1) FROM dual").unwrap(),
                Value::Int64(160)
            );
            assert_eq!(
                eval_sql(dialect, "SELECT FLOOR(-2.3) FROM dual").unwrap(),
                Value::Decimal(Decimal::new(-3, 0))
            );
            assert_eq!(
                eval_sql(dialect, "SELECT CEIL(-2.3) FROM dual").unwrap(),
                Value::Decimal(Decimal::new(-2, 0))
            );
            assert_eq!(
                eval_sql(dialect, "SELECT CEILING(2.1) FROM dual").unwrap(),
                Value::Decimal(Decimal::new(3, 0))
            );
            assert_eq!(
                eval_sql(dialect, "SELECT ABS(-42) FROM dual").unwrap(),
                Value::Int64(42)
            );
            assert_eq!(
                eval_sql(dialect, "SELECT MOD(10, 3) FROM dual").unwrap(),
                Value::Int64(1)
            );
            assert_eq!(
                eval_sql(dialect, "SELECT POWER(2, 3) FROM dual").unwrap(),
                Value::Float64(8.0)
            );
            assert_eq!(
                eval_sql(dialect, "SELECT POW(3, 2) FROM dual").unwrap(),
                Value::Float64(9.0)
            );
            assert_eq!(
                eval_sql(dialect, "SELECT SQRT(9) FROM dual").unwrap(),
                Value::Float64(3.0)
            );
            assert_eq!(
                eval_sql(dialect, "SELECT SIGN(-7) FROM dual").unwrap(),
                Value::Int64(-1)
            );
            assert_eq!(
                eval_sql(dialect, "SELECT GREATEST(1, 5, 3) FROM dual").unwrap(),
                Value::Int64(5)
            );
            assert_eq!(
                eval_sql(dialect, "SELECT LEAST(1, NULL, 3) FROM dual").unwrap(),
                Value::Null
            );
            assert_eq!(
                eval_sql(dialect, "SELECT NULLIF(5, 5) FROM dual").unwrap(),
                Value::Null
            );
            assert_eq!(
                eval_sql(dialect, "SELECT NULLIF(5, 6) FROM dual").unwrap(),
                Value::Int64(5)
            );
        }

        // Dialect-specific MOD(x, 0), SQRT(-1), NVL2, IFNULL, IF
        assert_eq!(
            eval_sql(Dialect::Oracle, "SELECT MOD(10, 0) FROM dual").unwrap(),
            Value::Int64(10)
        );
        assert_eq!(
            eval_sql(Dialect::MySql, "SELECT MOD(10, 0)").unwrap(),
            Value::Null
        );
        assert!(eval_sql(Dialect::Oracle, "SELECT SQRT(-1) FROM dual").is_err());
        assert_eq!(
            eval_sql(Dialect::MySql, "SELECT SQRT(-1)").unwrap(),
            Value::Null
        );
        assert_eq!(
            eval_sql(Dialect::Oracle, "SELECT NVL2(1, 'yes', 'no') FROM dual").unwrap(),
            Value::Varchar("yes".into())
        );
        assert_eq!(
            eval_sql(Dialect::Oracle, "SELECT NVL2(NULL, 'yes', 'no') FROM dual").unwrap(),
            Value::Varchar("no".into())
        );
        assert_eq!(
            eval_sql(Dialect::MySql, "SELECT IFNULL(NULL, 9)").unwrap(),
            Value::Int64(9)
        );
        assert_eq!(
            eval_sql(Dialect::MySql, "SELECT IF(1 > 0, 'ok', 'bad')").unwrap(),
            Value::Varchar("ok".into())
        );
        assert_eq!(
            eval_sql(Dialect::MySql, "SELECT IF(NULL, 'ok', 'bad')").unwrap(),
            Value::Varchar("bad".into())
        );
    }

    #[test]
    fn oracle_conversions_dates_and_arithmetic() {
        assert_eq!(
            eval_sql(Dialect::Oracle, "SELECT TO_NUMBER('42') FROM dual").unwrap(),
            Value::Int64(42)
        );
        assert_eq!(
            eval_sql(
                Dialect::Oracle,
                "SELECT TO_NUMBER('$1,234.50', '$999,999.99') FROM dual"
            )
            .unwrap(),
            Value::Decimal(Decimal::new(123450, 2))
        );
        assert_eq!(
            eval_sql(Dialect::Oracle, "SELECT TO_NUMBER('FF', 'XX') FROM dual").unwrap(),
            Value::Int64(255)
        );
        assert_eq!(
            eval_sql(
                Dialect::Oracle,
                "SELECT TO_TIMESTAMP('2024-02-29 12:30:45.123456', 'YYYY-MM-DD HH24:MI:SS.FF6') FROM dual"
            )
            .unwrap(),
            eval_sql(
                Dialect::Oracle,
                "SELECT TIMESTAMP '2024-02-29 12:30:45.123456' FROM dual"
            )
            .unwrap()
        );
        assert_eq!(
            eval_sql(
                Dialect::Oracle,
                "SELECT ADD_MONTHS(DATE '2024-01-31', 1) FROM dual"
            )
            .unwrap(),
            eval_sql(Dialect::Oracle, "SELECT DATE '2024-02-29' FROM dual").unwrap()
        );
        assert_eq!(
            eval_sql(
                Dialect::Oracle,
                "SELECT LAST_DAY(TIMESTAMP '2024-02-10 15:30:00') FROM dual"
            )
            .unwrap(),
            eval_sql(
                Dialect::Oracle,
                "SELECT TIMESTAMP '2024-02-29 15:30:00' FROM dual"
            )
            .unwrap()
        );
        assert_eq!(
            eval_sql(
                Dialect::MySql,
                "SELECT LAST_DAY('2024-02-10 15:30:00')"
            )
            .unwrap(),
            eval_sql(Dialect::MySql, "SELECT DATE '2024-02-29'").unwrap()
        );
        assert_eq!(
            eval_sql(
                Dialect::Oracle,
                "SELECT EXTRACT(YEAR FROM DATE '2024-07-15') FROM dual"
            )
            .unwrap(),
            Value::Int64(2024)
        );
        assert_eq!(
            eval_sql(
                Dialect::MySql,
                "SELECT EXTRACT(MONTH FROM TIMESTAMP '2024-07-15 10:20:30')"
            )
            .unwrap(),
            Value::Int64(7)
        );
        assert_eq!(
            eval_sql(
                Dialect::Oracle,
                "SELECT DATE '2024-01-01' + 0.5 FROM dual"
            )
            .unwrap(),
            eval_sql(
                Dialect::Oracle,
                "SELECT TIMESTAMP '2024-01-01 12:00:00' FROM dual"
            )
            .unwrap()
        );
        assert_eq!(
            eval_sql(
                Dialect::Oracle,
                "SELECT DATE '2024-01-05' - DATE '2024-01-01' FROM dual"
            )
            .unwrap(),
            Value::Decimal(Decimal::from(4))
        );
        assert_eq!(
            eval_sql(
                Dialect::Oracle,
                "SELECT TIMESTAMP '2024-01-02 12:00:00' - TIMESTAMP '2024-01-01 00:00:00' FROM dual"
            )
            .unwrap(),
            Value::IntervalDs(129_600_000_000)
        );
        assert_eq!(
            eval_sql(
                Dialect::Oracle,
                "SELECT CAST(TIMESTAMP '2024-01-02 12:00:00' AS DATE) - DATE '2024-01-01' FROM dual"
            )
            .unwrap(),
            Value::Decimal(Decimal::new(15, 1))
        );
    }
}
