//! Oracle scalar builtins.
//!
//! The frontend converts every argument to the type an operation takes and
//! supplies the session's formats, so nothing here reads a session. A trailing
//! settings argument is text in the form of `NLS_DATE_LANGUAGE = FRENCH`.

mod datetime;
mod math;
mod nls;
mod number;
mod regex;
mod rowid;
mod text;

pub use datetime::{
    IntervalField, check_model as check_datetime_model, datetime_literal, interval_literal,
};
pub use math::MathFunc;
pub use nls::{Language, Territory, language, numeric_characters, territory};

use std::rc::Rc;

use trixdb_core::{DataType, DatetimeFault, DbError, Decimal, FunctionFault, Row, Value};

use super::ExprList;
use super::coerce::value_to_i64;
use crate::value::{hex_decode, hex_encode, number_value, value_to_display_string};
use datetime::{Shown, Target, Zone};
use nls::Nls;

/// Operations only the Oracle frontend lowers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OracleFunc {
    // Numbers.
    Math(MathFunc),
    BitAnd,
    Remainder,
    Nanvl,
    WidthBucket,
    BinToNum,
    // Text. The flag says that positions count bytes.
    Substr {
        bytes: bool,
    },
    Instr {
        bytes: bool,
    },
    LengthBytes,
    Translate,
    Soundex,
    AsciiStr,
    UniStr,
    Chr,
    Nchr,
    Ascii,
    ToSingleByte,
    ToMultiByte,
    RegexpLike,
    RegexpReplace,
    RegexpSubstr,
    RegexpInstr,
    RegexpCount,
    // Conversions: `(value, [model], settings)`.
    NumberToText {
        single: bool,
    },
    /// A number by a written model; a NULL model gives NULL.
    FormatNumber,
    /// The conversion the value itself calls for.
    ToText,
    DateToText,
    /// A bare `FF` shows the `digits` the value's type declares.
    TimestampToText {
        digits: u8,
    },
    IntervalToText {
        lead: u8,
        fraction: u8,
    },
    ToNumber,
    ToBinary {
        single: bool,
    },
    ToDate,
    ToTimestamp,
    ToTimestampTz,
    ToDsInterval,
    ToYmInterval,
    HexToRaw,
    RawToHex,
    ToClob,
    // Datetimes.
    MonthsBetween,
    NextDay,
    NewTime,
    FromTz,
    AtTimeZone,
    ExtractUtc,
    TzOffset,
    TruncDate,
    RoundDate,
    ZoneField {
        hour: bool,
    },
    NumToDsInterval,
    NumToYmInterval,
    /// An interval times or over a number.
    ScaleInterval {
        divide: bool,
    },
    // Everything else.
    SysGuid,
    Lnnvl,
    Dump {
        literal: bool,
    },
    Vsize,
    StandardHash,
    RowidEnc,
    RowidDec,
    RowidToChar,
    CharToRowid,
}

impl OracleFunc {
    /// The result type, which depends on an argument for few operations.
    pub fn data_type(self, args: ExprList<'_>) -> DataType {
        let text = DataType::Varchar { max_len: None };
        match self {
            // One binary operand makes the computation binary.
            Self::Math(_) => {
                if args.iter().any(|arg| arg.data_type().is_float()) {
                    DataType::Float64
                } else {
                    DataType::number()
                }
            }
            Self::Nanvl | Self::Remainder => {
                super::coerce::widened_numeric_type(args.iter().map(|arg| arg.data_type()))
            }
            Self::BitAnd | Self::ToNumber | Self::MonthsBetween => DataType::number(),
            Self::WidthBucket
            | Self::BinToNum
            | Self::Instr { .. }
            | Self::LengthBytes
            | Self::Ascii
            | Self::RegexpInstr
            | Self::RegexpCount
            | Self::ZoneField { .. }
            | Self::Vsize => DataType::Int64,
            Self::RegexpLike | Self::Lnnvl => DataType::Bool,
            Self::ToBinary { single: true } => DataType::Float32,
            Self::ToBinary { single: false } => DataType::Float64,
            Self::ToDate | Self::NextDay | Self::NewTime | Self::TruncDate | Self::RoundDate => {
                DataType::Date
            }
            Self::ToTimestamp | Self::ExtractUtc => DataType::Timestamp { precision: 9 },
            Self::ToTimestampTz | Self::FromTz | Self::AtTimeZone => {
                DataType::TimestampTz { precision: 9 }
            }
            Self::ToDsInterval | Self::NumToDsInterval => DataType::IntervalDs {
                day_precision: 9,
                fraction_precision: 9,
            },
            Self::ToYmInterval | Self::NumToYmInterval => DataType::IntervalYm { precision: 9 },
            Self::ScaleInterval { .. } => match args.first().map(|arg| arg.data_type()) {
                Some(DataType::IntervalYm { .. }) => DataType::IntervalYm { precision: 9 },
                _ => DataType::IntervalDs {
                    day_precision: 9,
                    fraction_precision: 9,
                },
            },
            Self::HexToRaw | Self::SysGuid | Self::StandardHash => DataType::Bytes,
            Self::ToClob => DataType::CLOB,
            Self::Substr { .. }
            | Self::Translate
            | Self::Soundex
            | Self::AsciiStr
            | Self::UniStr
            | Self::Chr
            | Self::Nchr
            | Self::ToSingleByte
            | Self::ToMultiByte
            | Self::RegexpReplace
            | Self::RegexpSubstr
            | Self::NumberToText { .. }
            | Self::FormatNumber
            | Self::ToText
            | Self::DateToText
            | Self::TimestampToText { .. }
            | Self::IntervalToText { .. }
            | Self::RawToHex
            | Self::TzOffset
            | Self::Dump { .. }
            | Self::RowidEnc
            | Self::RowidDec
            | Self::RowidToChar
            | Self::CharToRowid => text,
        }
    }
}

/// A numeric value as an exact decimal.
fn decimal(value: &Value) -> Result<Decimal, DbError> {
    match value {
        Value::Int64(v) => Ok(Decimal::from(*v)),
        Value::Decimal(v) => Ok(*v),
        Value::Float64(v) => Decimal::try_from(*v).map_err(|_| DbError::NumericOverflow {
            operation: "conversion to NUMBER".into(),
        }),
        Value::Bool(v) => Ok(Decimal::from(i64::from(*v))),
        other => Err(DbError::TypeMismatch(format!(
            "a number is required, got {other:?}"
        ))),
    }
}

/// A numeric value as a double, special values included.
fn double(value: &Value) -> Result<f64, DbError> {
    match value {
        Value::Float64(v) => Ok(*v),
        other => decimal(other).map(|v| v.to_f64()),
    }
}

fn text(value: &Value) -> Result<&str, DbError> {
    match value {
        Value::Varchar(text) => Ok(text),
        other => Err(DbError::TypeMismatch(format!(
            "text is required, got {other:?}"
        ))),
    }
}

/// The arguments of one call, by position.
struct Args<'a> {
    values: &'a [Value],
}

impl<'a> Args<'a> {
    fn given(&self, index: usize) -> Option<&'a Value> {
        self.values.get(index).filter(|value| !value.is_null())
    }

    fn int(&self, index: usize, default: i64) -> Result<i64, DbError> {
        self.given(index)
            .map_or(Ok(default), |value| value_to_i64(value, "argument"))
    }

    /// An argument that has to be at least `least`.
    fn position(&self, index: usize, default: i64, least: i64) -> Result<i64, DbError> {
        let value = self.int(index, default)?;
        if value < least {
            return Err(DbError::Function(FunctionFault::ArgumentValue(
                value.to_string(),
            )));
        }
        Ok(value)
    }

    fn text(&self, index: usize) -> Result<&'a str, DbError> {
        self.given(index).map_or(Ok(""), text)
    }

    /// The language settings argument, or the defaults without one.
    fn nls(&self, index: usize) -> Result<Rc<Nls>, DbError> {
        nls::settings(self.text(index)?)
    }
}

/// The wall-clock reading of a datetime and its zone.
fn reading(value: &Value) -> Result<(i64, Option<i16>), DbError> {
    match value {
        Value::Timestamp(micros) => Ok((*micros, None)),
        Value::TimestampTz {
            utc_micros,
            offset_minutes,
        } => Ok((
            trixdb_core::datetime::local_micros(*utc_micros, *offset_minutes),
            Some(*offset_minutes),
        )),
        other => Err(DbError::Function(FunctionFault::NotDatetime(format!(
            "{other:?}"
        )))),
    }
}

fn zoned(local: i64, offset_minutes: i16) -> Value {
    Value::TimestampTz {
        utc_micros: local - i64::from(offset_minutes) * 60_000_000,
        offset_minutes,
    }
}

pub(super) fn eval(
    func: OracleFunc,
    args: ExprList<'_>,
    row: &Row,
    ctx: &crate::EvalCtx<'_>,
) -> Result<Value, DbError> {
    let values = args
        .iter()
        .map(|arg| arg.eval_ctx(row, ctx))
        .collect::<Result<Vec<_>, _>>()?;
    let argument = Args { values: &values };
    // These read NULL or unknown inputs themselves.
    match func {
        OracleFunc::SysGuid => {
            return Ok(Value::Bytes(
                trixdb_core::Uuid::new_v4().as_bytes().to_vec(),
            ));
        }
        OracleFunc::Lnnvl => return Ok(Value::Bool(values[0].truthy() != Some(true))),
        OracleFunc::RowidEnc => return rowid::encode(&values),
        OracleFunc::RowidDec => return rowid::decode(&values),
        OracleFunc::RowidToChar | OracleFunc::CharToRowid => return rowid::to_char(&values),
        OracleFunc::Dump { literal } => {
            return text::dump(
                &values[0],
                &args.at(0).data_type(),
                literal,
                argument.int(1, 10)?,
                argument.int(2, 1)?,
                argument
                    .given(3)
                    .map(|v| value_to_i64(v, "DUMP"))
                    .transpose()?,
            )
            .map(Value::Varchar);
        }
        // A missing replacement deletes the matches.
        OracleFunc::RegexpReplace => return regexp_replace(&argument),
        _ => {}
    }
    // Optional arguments may be NULL; the ones an operation needs may not.
    if values.iter().take(required(func)).any(Value::is_null) {
        return Ok(Value::Null);
    }
    let first = &values[0];
    let func = match (func, first) {
        (OracleFunc::ToText, Value::Timestamp(_) | Value::TimestampTz { .. }) => {
            OracleFunc::TimestampToText { digits: 9 }
        }
        (OracleFunc::ToText, _) => OracleFunc::FormatNumber,
        (func, _) => func,
    };
    match func {
        OracleFunc::Math(func) => math::eval(func, &values),
        OracleFunc::BitAnd => bit_and(&values),
        OracleFunc::Remainder => remainder(&values),
        OracleFunc::Nanvl => {
            if !matches!(first, Value::Float64(v) if v.is_nan()) {
                return Ok(first.clone());
            }
            double(&values[1]).map(Value::Float64)
        }
        OracleFunc::WidthBucket => width_bucket(&values),
        OracleFunc::BinToNum => values.iter().try_fold(Value::Int64(0), |total, bit| {
            let digit = value_to_i64(bit, "BIN_TO_NUM")?;
            if !(0..=1).contains(&digit) {
                return Err(DbError::Function(FunctionFault::ArgumentValue(
                    digit.to_string(),
                )));
            }
            Ok(Value::Int64(
                value_to_i64(&total, "BIN_TO_NUM")? * 2 + digit,
            ))
        }),
        OracleFunc::Substr { bytes } => {
            let (position, count) = (
                value_to_i64(&values[1], "SUBSTR")?,
                values
                    .get(2)
                    .map(|v| value_to_i64(v, "SUBSTR"))
                    .transpose()?,
            );
            let cut = if bytes {
                text::substr_bytes
            } else {
                text::substr
            };
            Ok(cut(text(first)?, position, count))
        }
        OracleFunc::Instr { bytes } => {
            let (position, occurrence) = (argument.int(2, 1)?, argument.int(3, 1)?);
            let (source, wanted) = (text(first)?, text(&values[1])?);
            let found = if bytes || source.is_ascii() && wanted.is_ascii() {
                text::instr(source.as_bytes(), wanted.as_bytes(), position, occurrence)
            } else {
                let chars = |text: &str| text.chars().collect::<Vec<char>>();
                text::instr(&chars(source), &chars(wanted), position, occurrence)
            };
            found.map(Value::Int64)
        }
        OracleFunc::LengthBytes => Ok(Value::Int64(match first {
            Value::Bytes(bytes) => bytes.len() as i64,
            other => text(other)?.len() as i64,
        })),
        OracleFunc::Translate => translate(&values),
        OracleFunc::Soundex => Ok(text::soundex(text(first)?)),
        OracleFunc::AsciiStr => Ok(Value::Varchar(text::ascii_str(text(first)?))),
        OracleFunc::UniStr => text::unistr(text(first)?),
        OracleFunc::Chr => text::chr(value_to_i64(first, "CHR")?),
        OracleFunc::Nchr => text::nchr(value_to_i64(first, "NCHR")?),
        OracleFunc::Ascii => Ok(text::ascii(text(first)?).map_or(Value::Null, Value::Int64)),
        OracleFunc::ToSingleByte => Ok(Value::Varchar(text::to_single_byte(text(first)?))),
        OracleFunc::ToMultiByte => Ok(Value::Varchar(text::to_multi_byte(text(first)?))),
        OracleFunc::RegexpLike => {
            let regex = regex::compile(text(&values[1])?, argument.text(2)?)?;
            let source: Vec<char> = text(first)?.chars().collect();
            Ok(Value::Bool(regex.find(&source, 0)?.is_some()))
        }
        OracleFunc::RegexpCount => {
            let source: Vec<char> = text(first)?.chars().collect();
            let from = argument.position(2, 1, 1)? as usize - 1;
            let regex = regex::compile(text(&values[1])?, argument.text(3)?)?;
            let mut count = 0;
            regex.each(&source, from, |_| {
                count += 1;
                true
            })?;
            Ok(Value::Int64(count))
        }
        OracleFunc::RegexpSubstr => regexp_locate(&argument, false),
        OracleFunc::RegexpInstr => regexp_locate(&argument, true),
        OracleFunc::NumberToText { single } => {
            let nls = argument.nls(2)?;
            Ok(Value::Varchar(match first {
                Value::Float64(v) => number::float_text(*v, single, &nls),
                _ => number::default_text(decimal(first)?, &nls),
            }))
        }
        OracleFunc::FormatNumber => {
            let nls = argument.nls(2)?;
            number::format(decimal(first)?, text(&values[1])?, &nls).map(Value::Varchar)
        }
        OracleFunc::DateToText | OracleFunc::TimestampToText { .. } => {
            let (local, zone) = reading(first)?;
            let digits = match func {
                OracleFunc::TimestampToText { digits } => digits,
                _ => 0,
            };
            let shown = match zone {
                Some(offset_minutes) => Shown::Zoned(Zone { offset_minutes }, digits),
                None if func == OracleFunc::DateToText => Shown::Date,
                None => Shown::Timestamp(digits),
            };
            let nls = argument.nls(2)?;
            datetime::format(local, shown, text(&values[1])?, &nls).map(text::text_value)
        }
        OracleFunc::IntervalToText { lead, fraction } => Ok(Value::Varchar(match first {
            Value::IntervalDs(v) => datetime::interval_ds_text(*v, lead, fraction),
            Value::IntervalYm(v) => datetime::interval_ym_text(*v, lead),
            other => value_to_display_string(other),
        })),
        OracleFunc::ToNumber => {
            let Value::Varchar(source) = first else {
                return decimal(first).map(number_value);
            };
            let nls = argument.nls(2)?;
            match argument.given(1) {
                Some(model) => number::parse(source, text(model)?, &nls),
                None => number::parse_plain(source, &nls),
            }
        }
        OracleFunc::ToBinary { single } => {
            let Value::Varchar(source) = first else {
                let value = double(first)?;
                return Ok(Value::Float64(if single {
                    f64::from(value as f32)
                } else {
                    value
                }));
            };
            number::parse_float(source, single, &*argument.nls(2)?)
        }
        OracleFunc::ToDate => convert(&argument, Target::Date),
        OracleFunc::ToTimestamp => convert(&argument, Target::Timestamp),
        OracleFunc::ToTimestampTz => convert(&argument, Target::Zoned),
        OracleFunc::ToDsInterval => match first {
            Value::IntervalDs(_) => Ok(first.clone()),
            other => datetime::to_ds_interval(text(other)?).map(Value::IntervalDs),
        },
        OracleFunc::ToYmInterval => match first {
            Value::IntervalYm(_) => Ok(first.clone()),
            other => datetime::to_ym_interval(text(other)?).map(Value::IntervalYm),
        },
        OracleFunc::HexToRaw => match first {
            Value::Bytes(_) => Ok(first.clone()),
            other => {
                let digits = text(other)?;
                let padded = if digits.len() % 2 == 1 {
                    format!("0{digits}")
                } else {
                    digits.to_string()
                };
                hex_decode(&padded)
                    .map(Value::Bytes)
                    .map_err(|_| DbError::Function(FunctionFault::InvalidHex))
            }
        },
        OracleFunc::RawToHex => Ok(Value::Varchar(
            match first {
                Value::Bytes(bytes) => hex_encode(bytes),
                other => hex_encode(text(other)?.as_bytes()),
            }
            .to_uppercase(),
        )),
        OracleFunc::ToClob => Ok(Value::Varchar(text(first)?.to_string())),
        OracleFunc::MonthsBetween => {
            datetime::months_between(reading(first)?.0, reading(&values[1])?.0)
        }
        OracleFunc::NextDay => {
            let local = reading(first)?.0;
            let nls = argument.nls(2)?;
            match &values[1] {
                Value::Varchar(name) => datetime::next_day(local, name, &nls),
                number => datetime::next_day_number(local, value_to_i64(number, "NEXT_DAY")?, &nls),
            }
            .map(whole_seconds)
        }
        OracleFunc::NewTime => {
            let from = datetime::new_time_offset(text(&values[1])?)?;
            let to = datetime::new_time_offset(text(&values[2])?)?;
            Ok(whole_seconds(reading(first)?.0 - from + to))
        }
        OracleFunc::FromTz => {
            let local = reading(first)?.0;
            Ok(zoned(local, datetime::zone_at(text(&values[1])?, local)?))
        }
        OracleFunc::AtTimeZone => {
            let (local, zone) = reading(first)?;
            // A value without a zone is in the session's, the third argument.
            let zone = match zone {
                Some(offset) => offset,
                None => argument
                    .given(2)
                    .map_or(Ok(0), |session| datetime::zone_at(text(session)?, local))?,
            };
            let utc = local - i64::from(zone) * 60_000_000;
            Ok(Value::TimestampTz {
                utc_micros: utc,
                offset_minutes: datetime::zone_at_instant(text(&values[1])?, utc)?,
            })
        }
        OracleFunc::ExtractUtc => {
            let (local, zone) = reading(first)?;
            Ok(Value::Timestamp(
                local - i64::from(zone.unwrap_or(0)) * 60_000_000,
            ))
        }
        OracleFunc::TzOffset => {
            let offset =
                datetime::zone_at_instant(text(first)?, trixdb_core::datetime::now_micros())?;
            let sign = if offset < 0 { '-' } else { '+' };
            let minutes = offset.unsigned_abs();
            Ok(Value::Varchar(format!(
                "{sign}{:02}:{:02}",
                minutes / 60,
                minutes % 60
            )))
        }
        OracleFunc::TruncDate | OracleFunc::RoundDate => {
            let unit = argument.given(1).map_or(Ok("DD"), text)?;
            let round = func == OracleFunc::RoundDate;
            datetime::to_unit(reading(first)?.0, unit, &*argument.nls(2)?, round)
                .map(Value::Timestamp)
        }
        OracleFunc::ZoneField { hour } => {
            let Some(offset) = reading(first)?.1 else {
                return Err(datetime::fault(DatetimeFault::ExtractField));
            };
            Ok(Value::Int64(i64::from(if hour {
                offset / 60
            } else {
                offset % 60
            })))
        }
        OracleFunc::NumToDsInterval => datetime::number_to_interval(first, text(&values[1])?, true),
        OracleFunc::NumToYmInterval => {
            datetime::number_to_interval(first, text(&values[1])?, false)
        }
        OracleFunc::ScaleInterval { divide } => scale_interval(first, &values[1], divide),
        OracleFunc::Vsize => text::vsize(first, &args.at(0).data_type()).map(Value::Int64),
        OracleFunc::StandardHash => {
            let method = argument.given(1).map_or(Ok("SHA1"), text)?;
            match first {
                Value::Bytes(bytes) => text::standard_hash(bytes, method),
                other => text::standard_hash(text(other)?.as_bytes(), method),
            }
        }
        OracleFunc::SysGuid
        | OracleFunc::Lnnvl
        | OracleFunc::RowidEnc
        | OracleFunc::RowidDec
        | OracleFunc::RowidToChar
        | OracleFunc::CharToRowid
        | OracleFunc::Dump { .. }
        | OracleFunc::RegexpReplace
        | OracleFunc::ToText => unreachable!("handled above"),
    }
}

/// How many leading arguments decide a NULL result.
fn required(func: OracleFunc) -> usize {
    match func {
        OracleFunc::Math(_)
        | OracleFunc::WidthBucket
        | OracleFunc::BinToNum
        | OracleFunc::Substr { .. }
        | OracleFunc::Instr { .. }
        | OracleFunc::Translate
        | OracleFunc::NewTime => usize::MAX,
        OracleFunc::BitAnd
        | OracleFunc::Remainder
        | OracleFunc::Nanvl
        | OracleFunc::RegexpLike
        | OracleFunc::RegexpSubstr
        | OracleFunc::RegexpInstr
        | OracleFunc::RegexpCount
        | OracleFunc::FormatNumber
        | OracleFunc::ToText
        | OracleFunc::DateToText
        | OracleFunc::TimestampToText { .. }
        | OracleFunc::MonthsBetween
        | OracleFunc::NextDay
        | OracleFunc::FromTz
        | OracleFunc::AtTimeZone
        | OracleFunc::NumToDsInterval
        | OracleFunc::NumToYmInterval
        | OracleFunc::ScaleInterval { .. } => 2,
        _ => 1,
    }
}

/// A `DATE` value: the fraction of a second is cut off.
fn whole_seconds(micros: i64) -> Value {
    Value::Timestamp(micros - micros.rem_euclid(1_000_000))
}

/// Text to datetime, `(value, model, settings, session zone)`. A value that is
/// one already passes through.
fn convert(args: &Args<'_>, target: Target) -> Result<Value, DbError> {
    let Value::Varchar(source) = &args.values[0] else {
        let (local, zone) = reading(&args.values[0])?;
        return Ok(match target {
            Target::Date => whole_seconds(local),
            Target::Timestamp => Value::Timestamp(local),
            Target::Zoned => zoned(local, zone.unwrap_or(0)),
        });
    };
    let Some(model) = args.given(1) else {
        return Ok(Value::Null);
    };
    let read = datetime::parse(
        source,
        text(model)?,
        target,
        &*args.nls(2)?,
        trixdb_core::datetime::now_micros(),
    )?;
    Ok(match target {
        Target::Date => whole_seconds(read.local),
        Target::Timestamp => Value::Timestamp(read.local),
        Target::Zoned => {
            let offset = match read.offset_minutes {
                Some(offset) => offset,
                None => args
                    .given(3)
                    .map_or(Ok(0), |zone| datetime::zone_at(text(zone)?, read.local))?,
            };
            zoned(read.local, offset)
        }
    })
}

fn bit_and(values: &[Value]) -> Result<Value, DbError> {
    let bits = |value: &Value| {
        decimal(value)?
            .trunc()
            .to_i128()
            .ok_or_else(|| DbError::NumericOverflow {
                operation: "BITAND".into(),
            })
    };
    let result = bits(&values[0])? & bits(&values[1])?;
    Ok(match i64::try_from(result) {
        Ok(small) => Value::Int64(small),
        Err(_) => Value::Decimal(Decimal::parse_rounding(&result.to_string()).map_err(|_| {
            DbError::NumericOverflow {
                operation: "BITAND".into(),
            }
        })?),
    })
}

/// `a - b * round(a / b)`, where a tie goes to the even neighbour.
fn remainder(values: &[Value]) -> Result<Value, DbError> {
    if values.iter().any(|v| matches!(v, Value::Float64(_))) {
        let (a, b) = (double(&values[0])?, double(&values[1])?);
        return Ok(Value::Float64(a - b * (a / b).round_ties_even()));
    }
    let (a, b) = (decimal(&values[0])?, decimal(&values[1])?);
    let exact = a.checked_div(b).ok_or(DbError::DivisionByZero)?;
    let overflow = || DbError::NumericOverflow {
        operation: "remainder".into(),
    };
    let truncated = exact.trunc();
    let fraction = exact.fract().abs();
    let half = Decimal::new(5, 1);
    let odd = !truncated
        .checked_rem(Decimal::from(2))
        .ok_or_else(overflow)?
        .is_zero();
    let nearest = if fraction < half || fraction == half && !odd {
        truncated
    } else {
        let step = if exact.is_sign_negative() { -1 } else { 1 };
        truncated
            .checked_add(Decimal::from(step))
            .ok_or_else(overflow)?
    };
    b.checked_mul(nearest)
        .and_then(|product| a.checked_sub(product))
        .map(number_value)
        .ok_or_else(overflow)
}

fn scale_interval(interval: &Value, by: &Value, divide: bool) -> Result<Value, DbError> {
    let overflow = || DbError::OutOfRange {
        domain: trixdb_core::RangeDomain::IntervalLeading { precision: None },
        column: None,
    };
    let scaled = |amount: i64| {
        let (amount, by) = (Decimal::from(amount), decimal(by)?);
        let result = if divide {
            if by.is_zero() {
                return Err(DbError::DivisionByZero);
            }
            amount.checked_div(by)
        } else {
            amount.checked_mul(by)
        };
        result
            .map(|value| {
                value.round_dp_with_strategy(0, trixdb_core::RoundingStrategy::MidpointAwayFromZero)
            })
            .and_then(|value| value.to_i64())
            .ok_or_else(overflow)
    };
    match interval {
        Value::IntervalDs(amount) => scaled(*amount).map(Value::IntervalDs),
        Value::IntervalYm(amount) => i32::try_from(scaled(i64::from(*amount))?)
            .map(Value::IntervalYm)
            .map_err(|_| overflow()),
        other => Err(DbError::TypeMismatch(format!(
            "an interval is required, got {other:?}"
        ))),
    }
}

fn width_bucket(values: &[Value]) -> Result<Value, DbError> {
    let (value, low, high) = (
        decimal(&values[0])?,
        decimal(&values[1])?,
        decimal(&values[2])?,
    );
    let count = value_to_i64(&values[3], "WIDTH_BUCKET")?;
    if count < 1 {
        return Err(DbError::Function(FunctionFault::BucketCount));
    }
    // A range written downwards counts its buckets from the high end.
    let (value, low, high) = if low <= high {
        (value, low, high)
    } else {
        (-value, -low, -high)
    };
    if value < low {
        return Ok(Value::Int64(0));
    }
    if value >= high {
        return Ok(Value::Int64(count.saturating_add(1)));
    }
    let overflow = || DbError::NumericOverflow {
        operation: "WIDTH_BUCKET".into(),
    };
    let bucket = (value - low)
        .checked_mul(Decimal::from(count))
        .and_then(|scaled| scaled.checked_div(high - low))
        .and_then(|bucket| bucket.floor().to_i64())
        .ok_or_else(overflow)?;
    Ok(Value::Int64(bucket + 1))
}

fn translate(values: &[Value]) -> Result<Value, DbError> {
    let from: Vec<char> = text(&values[1])?.chars().collect();
    let to: Vec<char> = text(&values[2])?.chars().collect();
    Ok(text::text_value(
        text(&values[0])?
            .chars()
            .filter_map(|c| match from.iter().position(|f| *f == c) {
                Some(i) => to.get(i).copied(),
                None => Some(c),
            })
            .collect(),
    ))
}

/// `REGEXP_SUBSTR(source, pattern, position, occurrence, flags, group)` and
/// `REGEXP_INSTR(source, pattern, position, occurrence, option, flags, group)`.
fn regexp_locate(args: &Args<'_>, instr: bool) -> Result<Value, DbError> {
    let shift = usize::from(instr);
    let from = args.position(2, 1, 1)? as usize - 1;
    let occurrence = args.position(3, 1, 1)?;
    let after = instr && args.position(4, 0, 0)? != 0;
    let group = args.position(5 + shift, 0, 0)? as usize;
    let regex = regex::compile(args.text(1)?, args.text(4 + shift)?)?;
    let source: Vec<char> = args.text(0)?.chars().collect();
    let mut left = occurrence;
    let mut found = None;
    regex.each(&source, from, |captures| {
        left -= 1;
        if left == 0 {
            found = captures.get(group).copied().flatten();
        }
        left > 0
    })?;
    if instr {
        return Ok(Value::Int64(found.map_or(0, |(start, end)| {
            (if after { end } else { start }) as i64 + 1
        })));
    }
    Ok(found.map_or(Value::Null, |(start, end)| {
        text::text_value(source[start..end].iter().collect())
    }))
}

/// `REGEXP_REPLACE(source, pattern, replacement, position, occurrence, flags)`.
fn regexp_replace(args: &Args<'_>) -> Result<Value, DbError> {
    let (Some(source), Some(_)) = (args.given(0), args.given(1)) else {
        return Ok(args.values[0].clone());
    };
    let replacement: Vec<char> = args.text(2)?.chars().collect();
    let from = args.position(3, 1, 1)? as usize - 1;
    let occurrence = args.position(4, 0, 0)?;
    let regex = regex::compile(args.text(1)?, args.text(5)?)?;
    let source: Vec<char> = text(source)?.chars().collect();
    let mut out = String::new();
    let mut copied = 0;
    let mut seen = 0;
    regex.each(&source, from, |captures| {
        seen += 1;
        if occurrence != 0 && seen != occurrence {
            return true;
        }
        let (start, end) = captures[0].expect("the whole match is always there");
        out.extend(&source[copied..start]);
        copied = end;
        let mut chars = replacement.iter().peekable();
        while let Some(&c) = chars.next() {
            // `\1` to `\9` name a group and `\\` is a backslash.
            match (c, chars.peek()) {
                ('\\', Some(&&digit @ '1'..='9')) => {
                    chars.next();
                    let group = digit as usize - '0' as usize;
                    if let Some((start, end)) = captures.get(group).copied().flatten() {
                        out.extend(&source[start..end]);
                    }
                }
                ('\\', Some('\\')) => {
                    chars.next();
                    out.push('\\');
                }
                _ => out.push(c),
            }
        }
        occurrence == 0
    })?;
    out.extend(&source[copied..]);
    Ok(text::text_value(out))
}
