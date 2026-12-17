//! Built-in scalar function registry and dialect-free evaluation.

use chrono::{DateTime, Datelike, NaiveDate, NaiveTime, Timelike};
use trixdb_core::{DataType, DbError, Decimal, RoundingStrategy, Row, Value};

use crate::value::{NumericOp, numeric_binary, value_to_display_string};
use trixdb_core::datetime::parse_timestamp_with_format;

use super::JsonFunc;
use super::coerce::{
    common_extremum_type, compare_sql_values, parse_oracle_number, trunc_digit_count, value_to_f64,
    value_to_i64, value_to_timestamp_micros, widened_numeric_type,
};
use super::oracle::{self, trunc_datetime};
use super::{
    ConcatMode, ExprList, ExprRef, ExtractField, ExtremumNullMode, ModZeroMode, ReplaceMode,
    ScalarFunc, SqrtNegativeMode, TrimSide,
};
use super::{MySqlFunc, OracleFunc};

const MICROS_PER_DAY: i128 = 86_400_000_000;

pub fn scalar_data_type(func: ScalarFunc, args: ExprList<'_>) -> DataType {
    match func {
        // Untyped NULL arguments do not determine the result type; the
        // first non-null argument (and numeric widening across arguments)
        // does, matching MySQL's COALESCE/IFNULL rules.
        ScalarFunc::Nvl | ScalarFunc::Coalesce | ScalarFunc::NullIf => common_extremum_type(args),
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
            .map_or(DataType::Varchar { max_len: None }, ExprRef::data_type),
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
            OracleFunc::ToClob
            | OracleFunc::RowidEnc
            | OracleFunc::RowidToChar
            | OracleFunc::CharToRowid => DataType::Varchar { max_len: None },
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
        ScalarFunc::UuidV4 | ScalarFunc::UuidV7 => DataType::Uuid,
        ScalarFunc::Json(func) => match func {
            JsonFunc::Exists => DataType::Bool,
            JsonFunc::Valid => DataType::Int64,
            _ => DataType::Varchar {
                max_len: Some(4000),
            },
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
            MySqlFunc::Basic(basic) => super::mysql_basic::basic_data_type(basic),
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
                .map_or(DataType::Varchar { max_len: None }, ExprRef::data_type);
            if input.is_temporal() {
                DataType::Date
            } else {
                input
            }
        }
        ScalarFunc::Round | ScalarFunc::Floor | ScalarFunc::Ceil | ScalarFunc::Abs => {
            let input = args.first().map_or(
                DataType::Decimal {
                    precision: None,
                    scale: None,
                },
                ExprRef::data_type,
            );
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
        ScalarFunc::Mod(_) => widened_numeric_type(args.iter().map(ExprRef::data_type)),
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
        ScalarFunc::DateAddDays | ScalarFunc::DateSubDays => {
            args.first().map_or(DataType::Date, ExprRef::data_type)
        }
    }
}

pub(super) fn eval_scalar(
    func: ScalarFunc,
    args: ExprList<'_>,
    row: &Row,
    ctx: &crate::EvalCtx<'_>,
) -> Result<Value, DbError> {
    match func {
        ScalarFunc::Nvl => {
            let first = args.at(0).eval_ctx(row, ctx)?;
            if !first.is_null() {
                Ok(first)
            } else {
                args.at(1).eval_ctx(row, ctx)
            }
        }
        ScalarFunc::Coalesce => {
            for arg in args {
                let value = arg.eval_ctx(row, ctx)?;
                if !value.is_null() {
                    return Ok(value);
                }
            }
            Ok(Value::Null)
        }
        ScalarFunc::NullIf => {
            let a = args.at(0).eval_ctx(row, ctx)?;
            let b = args.at(1).eval_ctx(row, ctx)?;
            if matches!(compare_sql_values(&a, &b)?, Some(std::cmp::Ordering::Equal)) {
                Ok(Value::Null)
            } else {
                Ok(a)
            }
        }
        ScalarFunc::Upper | ScalarFunc::Lower => {
            let value = args.at(0).eval_ctx(row, ctx)?;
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
        ScalarFunc::Length => match args.at(0).eval_ctx(row, ctx)? {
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
                let value = arg.eval_ctx(row, ctx)?;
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
            let value = args.at(0).eval_ctx(row, ctx)?;
            let Value::Varchar(text) = value else {
                if value.is_null() {
                    return Ok(Value::Null);
                }
                return Err(DbError::TypeMismatch(format!(
                    "SUBSTR requires a string input, got {value:?}"
                )));
            };
            let position = match args.at(1).eval_ctx(row, ctx)? {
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
                match args.at(2).eval_ctx(row, ctx)? {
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
            let target = args.at(0).eval_ctx(row, ctx)?;
            // (search, result) pairs fill indices 1.., and a trailing
            // default exists exactly when the total count is even.
            let pair_count = (args.len() - 1) / 2;
            for pair in 0..pair_count {
                let index = 1 + pair * 2;
                let search = args.at(index).eval_ctx(row, ctx)?;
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
                    return args.at(index + 1).eval_ctx(row, ctx);
                }
            }
            if args.len().is_multiple_of(2) {
                args.at(args.len() - 1).eval_ctx(row, ctx)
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
            let value = args.at(0).eval_ctx(row, ctx)?;
            if value.is_null() {
                return Ok(Value::Null);
            }
            let Value::Varchar(text) = value else {
                return Err(DbError::TypeMismatch(format!(
                    "{fn_name} requires a string input"
                )));
            };
            let format = if args.len() == 2 {
                match args.at(1).eval_ctx(row, ctx)? {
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
        ScalarFunc::Trunc => eval_trunc(args, row, ctx),
        ScalarFunc::ToChar => eval_to_char(args, row, ctx),
        ScalarFunc::Trim(side) => eval_trim(side, args, row, ctx),
        ScalarFunc::Replace(mode) => eval_replace(mode, args, row, ctx),
        ScalarFunc::Lpad => eval_pad(true, args, row, ctx),
        ScalarFunc::Rpad => eval_pad(false, args, row, ctx),
        ScalarFunc::Left => eval_left_right(true, args, row, ctx),
        ScalarFunc::Right => eval_left_right(false, args, row, ctx),
        ScalarFunc::Initcap => {
            let Some(text) = eval_varchar_or_null(args.at(0), row, ctx, "INITCAP")? else {
                return Ok(Value::Null);
            };
            Ok(Value::Varchar(initcap(&text)))
        }
        ScalarFunc::Chr => {
            let value = args.at(0).eval_ctx(row, ctx)?;
            if value.is_null() {
                return Ok(Value::Null);
            }
            let code = value_to_i64(&value, "CHR")?;
            let ch = u32::try_from(code)
                .ok()
                .and_then(char::from_u32)
                .ok_or_else(|| {
                    DbError::TypeMismatch(format!("CHR codepoint {code} out of range"))
                })?;
            Ok(Value::Varchar(ch.to_string()))
        }
        ScalarFunc::Char => {
            let mut out = String::new();
            for arg in args {
                let value = arg.eval_ctx(row, ctx)?;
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
            let Some(text) = eval_varchar_or_null(args.at(0), row, ctx, "ASCII")? else {
                return Ok(Value::Null);
            };
            let code = text.as_bytes().first().copied().map_or(0, i64::from);
            Ok(Value::Int64(code))
        }
        ScalarFunc::Reverse => {
            let Some(text) = eval_varchar_or_null(args.at(0), row, ctx, "REVERSE")? else {
                return Ok(Value::Null);
            };
            Ok(Value::Varchar(text.chars().rev().collect()))
        }
        ScalarFunc::Instr => eval_instr(args, row, ctx),
        ScalarFunc::Round => eval_round(args, row, ctx),
        ScalarFunc::Oracle(func) => oracle::eval(func, args, row, ctx),
        ScalarFunc::MySql(func) => super::mysql::eval(func, args, row, ctx),
        ScalarFunc::UuidV4 => Ok(Value::Uuid(trixdb_core::Uuid::new_v4().into_bytes())),
        ScalarFunc::UuidV7 => Ok(Value::Uuid(trixdb_core::Uuid::now_v7().into_bytes())),
        ScalarFunc::Json(func) => super::json::eval(func, args, row, ctx),
        ScalarFunc::EnumOrdinal => {
            let value = args.at(0).eval_ctx(row, ctx)?;
            let (DataType::Enum { members }, Value::Varchar(text)) =
                (args.at(0).data_type(), &value)
            else {
                return Ok(Value::Null);
            };
            let at = members.iter().position(|member| member == text);
            Ok(at.map_or(Value::Null, |at| Value::Int64(at as i64 + 1)))
        }
        ScalarFunc::LocalTimestamp(minutes) => Ok(match args.at(0).eval_ctx(row, ctx)? {
            Value::Timestamp(utc) => Value::Timestamp(utc + i64::from(minutes) * 60_000_000),
            other => other,
        }),
        ScalarFunc::Floor => eval_floor_ceil(false, args.at(0), row, ctx),
        ScalarFunc::Ceil => eval_floor_ceil(true, args.at(0), row, ctx),
        ScalarFunc::Abs => eval_abs(args.at(0), row, ctx),
        ScalarFunc::Mod(mode) => eval_mod(mode, args, row, ctx),
        ScalarFunc::Power => {
            let a = args.at(0).eval_ctx(row, ctx)?;
            let b = args.at(1).eval_ctx(row, ctx)?;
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
            let value = args.at(0).eval_ctx(row, ctx)?;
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
        ScalarFunc::Sign => eval_sign(args.at(0), row, ctx),
        ScalarFunc::Greatest(mode) => eval_extremum(true, mode, args, row, ctx),
        ScalarFunc::Least(mode) => eval_extremum(false, mode, args, row, ctx),
        ScalarFunc::ToNumber => eval_to_number(args, row, ctx),
        ScalarFunc::AddMonths => eval_add_months(args, row, ctx),
        ScalarFunc::LastDay { strip_time } => eval_last_day(strip_time, args.at(0), row, ctx),
        ScalarFunc::Extract(field) => eval_extract(field, args.at(0), row, ctx),
        ScalarFunc::DateAddDays => eval_date_add_days(false, args, row, ctx),
        ScalarFunc::DateSubDays => eval_date_add_days(true, args, row, ctx),
        ScalarFunc::DateDiffDays => eval_date_diff_days(args, row, ctx),
        ScalarFunc::TimestampDiff => {
            let left = args.at(0).eval_ctx(row, ctx)?;
            let right = args.at(1).eval_ctx(row, ctx)?;
            if left.is_null() || right.is_null() {
                return Ok(Value::Null);
            }
            let a = value_to_timestamp_micros(&left, "TIMESTAMP subtraction")?;
            let b = value_to_timestamp_micros(&right, "TIMESTAMP subtraction")?;
            a.checked_sub(b)
                .map(Value::IntervalDs)
                .ok_or_else(|| DbError::NumericOverflow {
                    operation: "TIMESTAMP subtraction".into(),
                })
        }
    }
}

fn eval_varchar_or_null(
    expr: ExprRef<'_>,
    row: &Row,
    ctx: &crate::EvalCtx<'_>,
    fn_name: &str,
) -> Result<Option<String>, DbError> {
    match expr.eval_ctx(row, ctx)? {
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

fn eval_trunc(args: ExprList<'_>, row: &Row, ctx: &crate::EvalCtx<'_>) -> Result<Value, DbError> {
    let value = args.at(0).eval_ctx(row, ctx)?;
    if value.is_null() {
        return Ok(Value::Null);
    }
    // NULL is not omission: TRUNC(x, NULL) is NULL in Oracle for both
    // the numeric digits and the datetime unit (verified against
    // Oracle 23.4), while omitting the argument truncates to the
    // integer/day default.
    let second = if args.len() == 2 {
        match args.at(1).eval_ctx(row, ctx)? {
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
        } => Value::Timestamp(trixdb_core::datetime::local_micros(
            utc_micros,
            offset_minutes,
        )),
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
                .ok_or_else(|| DbError::NumericOverflow {
                    operation: "TRUNC".into(),
                })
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

fn eval_to_char(args: ExprList<'_>, row: &Row, ctx: &crate::EvalCtx<'_>) -> Result<Value, DbError> {
    let value = args.at(0).eval_ctx(row, ctx)?;
    if value.is_null() {
        return Ok(Value::Null);
    }
    // Without a format model, numeric values convert to their canonical
    // decimal text, matching Oracle's TM9-ish default: trailing zeros
    // stripped.
    if args.len() == 2 {
        // Oracle: a NULL format model yields a NULL result.
        let format = match args.at(1).eval_ctx(row, ctx)? {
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
        Value::Uuid(id) => trixdb_core::Uuid::from_bytes(id).to_string(),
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
    args: ExprList<'_>,
    row: &Row,
    ctx: &crate::EvalCtx<'_>,
) -> Result<Value, DbError> {
    let Some(text) = eval_varchar_or_null(args.at(0), row, ctx, "TRIM")? else {
        return Ok(Value::Null);
    };
    let trim_chars: Vec<char> = if args.len() == 2 {
        let Some(set) = eval_varchar_or_null(args.at(1), row, ctx, "TRIM")? else {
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
    args: ExprList<'_>,
    row: &Row,
    ctx: &crate::EvalCtx<'_>,
) -> Result<Value, DbError> {
    let Some(text) = eval_varchar_or_null(args.at(0), row, ctx, "REPLACE")? else {
        return Ok(Value::Null);
    };
    let from = match args.at(1).eval_ctx(row, ctx)? {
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
        match args.at(2).eval_ctx(row, ctx)? {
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
    args: ExprList<'_>,
    row: &Row,
    ctx: &crate::EvalCtx<'_>,
) -> Result<Value, DbError> {
    let fn_name = if left_pad { "LPAD" } else { "RPAD" };
    let Some(text) = eval_varchar_or_null(args.at(0), row, ctx, fn_name)? else {
        return Ok(Value::Null);
    };
    let len_val = args.at(1).eval_ctx(row, ctx)?;
    if len_val.is_null() {
        return Ok(Value::Null);
    }
    let target_len = value_to_i64(&len_val, fn_name)?;
    let pad_str = if args.len() == 3 {
        let Some(p) = eval_varchar_or_null(args.at(2), row, ctx, fn_name)? else {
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
    args: ExprList<'_>,
    row: &Row,
    ctx: &crate::EvalCtx<'_>,
) -> Result<Value, DbError> {
    let fn_name = if is_left { "LEFT" } else { "RIGHT" };
    let Some(text) = eval_varchar_or_null(args.at(0), row, ctx, fn_name)? else {
        return Ok(Value::Null);
    };
    let len_val = args.at(1).eval_ctx(row, ctx)?;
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

fn eval_instr(args: ExprList<'_>, row: &Row, ctx: &crate::EvalCtx<'_>) -> Result<Value, DbError> {
    let Some(haystack) = eval_varchar_or_null(args.at(0), row, ctx, "INSTR")? else {
        return Ok(Value::Null);
    };
    let Some(needle) = eval_varchar_or_null(args.at(1), row, ctx, "INSTR")? else {
        return Ok(Value::Null);
    };
    let pos = if args.len() >= 3 {
        let v = args.at(2).eval_ctx(row, ctx)?;
        if v.is_null() {
            return Ok(Value::Null);
        }
        value_to_i64(&v, "INSTR")?
    } else {
        1
    };
    let occ = if args.len() == 4 {
        let v = args.at(3).eval_ctx(row, ctx)?;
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

fn eval_round(args: ExprList<'_>, row: &Row, ctx: &crate::EvalCtx<'_>) -> Result<Value, DbError> {
    if let Value::Timestamp(micros) = args.at(0).eval_ctx(row, ctx)? {
        let unit = match args.get(1) {
            None => None,
            Some(arg) => match arg.eval_ctx(row, ctx)? {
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
    let value = args.at(0).eval_ctx(row, ctx)?;
    if value.is_null() {
        return Ok(Value::Null);
    }
    let second = if args.len() == 2 {
        match args.at(1).eval_ctx(row, ctx)? {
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
            .ok_or_else(|| DbError::NumericOverflow {
                operation: "ROUND".into(),
            }),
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
    arg: ExprRef<'_>,
    row: &Row,
    ctx: &crate::EvalCtx<'_>,
) -> Result<Value, DbError> {
    let fn_name = if is_ceil { "CEIL" } else { "FLOOR" };
    match arg.eval_ctx(row, ctx)? {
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

fn eval_abs(arg: ExprRef<'_>, row: &Row, ctx: &crate::EvalCtx<'_>) -> Result<Value, DbError> {
    match arg.eval_ctx(row, ctx)? {
        Value::Null => Ok(Value::Null),
        Value::Int64(v) => {
            v.checked_abs()
                .map(Value::Int64)
                .ok_or_else(|| DbError::NumericOverflow {
                    operation: "integer ABS".into(),
                })
        }
        Value::Decimal(d) => Ok(Value::Decimal(d.abs())),
        Value::Float64(f) => Ok(Value::Float64(f.abs())),
        other => Err(DbError::TypeMismatch(format!(
            "ABS requires a numeric input, got {other:?}"
        ))),
    }
}

fn eval_mod(
    mode: ModZeroMode,
    args: ExprList<'_>,
    row: &Row,
    ctx: &crate::EvalCtx<'_>,
) -> Result<Value, DbError> {
    let left = args.at(0).eval_ctx(row, ctx)?;
    let right = args.at(1).eval_ctx(row, ctx)?;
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

fn eval_sign(arg: ExprRef<'_>, row: &Row, ctx: &crate::EvalCtx<'_>) -> Result<Value, DbError> {
    match arg.eval_ctx(row, ctx)? {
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
    args: ExprList<'_>,
    row: &Row,
    ctx: &crate::EvalCtx<'_>,
) -> Result<Value, DbError> {
    let mut best: Option<Value> = None;
    for arg in args {
        let value = arg.eval_ctx(row, ctx)?;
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
    args: ExprList<'_>,
    row: &Row,
    ctx: &crate::EvalCtx<'_>,
) -> Result<Value, DbError> {
    let value = args.at(0).eval_ctx(row, ctx)?;
    if value.is_null() {
        return Ok(Value::Null);
    }
    let format = if args.len() == 2 {
        match args.at(1).eval_ctx(row, ctx)? {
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
    args: ExprList<'_>,
    row: &Row,
    ctx: &crate::EvalCtx<'_>,
) -> Result<Value, DbError> {
    let d = args.at(0).eval_ctx(row, ctx)?;
    let n = args.at(1).eval_ctx(row, ctx)?;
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
    arg: ExprRef<'_>,
    row: &Row,
    ctx: &crate::EvalCtx<'_>,
) -> Result<Value, DbError> {
    let d = arg.eval_ctx(row, ctx)?;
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
    let time = if strip_time {
        NaiveTime::MIN
    } else {
        dt.time()
    };
    Ok(Value::Timestamp(
        new_date.and_time(time).and_utc().timestamp_micros(),
    ))
}

fn eval_extract(
    field: ExtractField,
    arg: ExprRef<'_>,
    row: &Row,
    ctx: &crate::EvalCtx<'_>,
) -> Result<Value, DbError> {
    let d = arg.eval_ctx(row, ctx)?;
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
    args: ExprList<'_>,
    row: &Row,
    ctx: &crate::EvalCtx<'_>,
) -> Result<Value, DbError> {
    let d = args.at(0).eval_ctx(row, ctx)?;
    let n = args.at(1).eval_ctx(row, ctx)?;
    if d.is_null() || n.is_null() {
        return Ok(Value::Null);
    }
    if matches!(n, Value::IntervalYm(_) | Value::IntervalDs(_)) {
        let op = if subtract {
            NumericOp::Sub
        } else {
            NumericOp::Add
        };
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
            .ok_or_else(|| DbError::NumericOverflow {
                operation: "DATE arithmetic".into(),
            })?,
        Value::Decimal(days) => days
            .checked_mul(Decimal::from(MICROS_PER_DAY as i64))
            .map(|v| v.round_dp_with_strategy(0, RoundingStrategy::MidpointAwayFromZero))
            .and_then(|v| v.to_i128())
            .ok_or_else(|| DbError::NumericOverflow {
                operation: "DATE arithmetic".into(),
            })?,
        Value::Float64(days) => {
            if !days.is_finite() {
                return Err(DbError::TypeMismatch(
                    "DATE arithmetic requires finite days".into(),
                ));
            }
            let scaled = (days * (MICROS_PER_DAY as f64)).round();
            if !scaled.is_finite() || scaled < (i64::MIN as f64) || scaled > (i64::MAX as f64) {
                return Err(DbError::NumericOverflow {
                    operation: "DATE arithmetic".into(),
                });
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
    .ok_or_else(|| DbError::NumericOverflow {
        operation: "DATE arithmetic".into(),
    })?;
    Ok(Value::Timestamp(result_micros))
}

fn eval_date_diff_days(
    args: ExprList<'_>,
    row: &Row,
    ctx: &crate::EvalCtx<'_>,
) -> Result<Value, DbError> {
    let left = args.at(0).eval_ctx(row, ctx)?;
    let right = args.at(1).eval_ctx(row, ctx)?;
    if left.is_null() || right.is_null() {
        return Ok(Value::Null);
    }
    let a = value_to_timestamp_micros(&left, "DATE subtraction")?;
    let b = value_to_timestamp_micros(&right, "DATE subtraction")?;
    let diff_micros = i128::from(a) - i128::from(b);
    let days = Decimal::from_i128_with_scale(diff_micros, 0)
        .checked_div(Decimal::from(MICROS_PER_DAY as i64))
        .ok_or_else(|| DbError::NumericOverflow {
            operation: "DATE subtraction".into(),
        })?;
    Ok(Value::Decimal(days))
}
