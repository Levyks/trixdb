//! Declared column and cast types of Oracle SQL.

use trixdb_syntax::ast::{DataType as AstDataType, Length, LengthUnit, TimeZone, Width};

use crate::dialect::oracle::raise;
use trixdb_core::{
    DEFAULT_TIMESTAMP_PRECISION, DataType, DbError, MAX_PRECISION, TextKind, TextType,
};

/// The canonical type `ast` declares.
pub fn convert_data_type(ast: &AstDataType) -> Result<DataType, DbError> {
    use AstDataType::*;
    Ok(match ast {
        // The ANSI spellings are `NUMBER`, with a binary precision for `FLOAT`.
        TinyInt(Width { unsigned, .. })
        | SmallInt(Width { unsigned, .. })
        | MediumInt(Width { unsigned, .. })
        | Int(Width { unsigned, .. })
        | BigInt(Width { unsigned, .. })
        | Whole { unsigned } => {
            reject_unsigned(*unsigned)?;
            integer_type()
        }
        Decimal(info) => {
            reject_unsigned(info.unsigned)?;
            // A negative scale, or one above the precision, is legal.
            number(info.precision, info.scale)?
        }
        Float(info) => {
            reject_unsigned(info.unsigned)?;
            float_type(info.precision)?
        }
        Real { unsigned } => {
            reject_unsigned(*unsigned)?;
            float_type(Some(63))?
        }
        Double(info) => {
            reject_unsigned(info.unsigned)?;
            float_type(None)?
        }
        // `*` leaves the precision undeclared and keeps the scale.
        Number {
            star: true, scale, ..
        } => DataType::Decimal {
            precision: None,
            scale: match checked_number(None, *scale)? {
                DataType::Decimal { scale, .. } => scale,
                _ => None,
            },
        },
        Number {
            precision, scale, ..
        } => number(*precision, *scale)?,
        BinaryFloat => DataType::Float32,
        BinaryDouble => DataType::Float64,
        Char(length) => text(
            TextKind::Char,
            max_len(length).or(Some(1)),
            in_bytes(length),
        ),
        Varchar(length) => varchar2(max_len(length), in_bytes(length)),
        Nchar(length) => text(TextKind::Nchar, max_len(length).or(Some(1)), false),
        Nvarchar(length) => text(TextKind::Nvarchar2, max_len(length), false),
        Clob => DataType::CLOB,
        Nclob => text(TextKind::Nclob, None, false),
        Long => text(TextKind::Long, None, true),
        LongRaw => DataType::LongRaw,
        Raw(length) => length
            .and_then(|length| u32::try_from(length).ok())
            .map_or(DataType::Bytes, |max_len| DataType::Raw { max_len }),
        RowId { universal } => DataType::RowId {
            universal: *universal,
        },
        Text(_) => DataType::Varchar { max_len: None },
        // Oracle DATE carries time of day to seconds.
        Date => DataType::Date,
        Datetime(precision) => timestamp(*precision, false)?,
        Timestamp {
            precision,
            zone: TimeZone::WithLocal,
        } => match timestamp(*precision, false)? {
            DataType::Timestamp { precision } => DataType::TimestampLtz { precision },
            other => other,
        },
        Timestamp { precision, zone } => timestamp(*precision, *zone == TimeZone::With)?,
        IntervalYearToMonth { precision } => DataType::IntervalYm {
            precision: interval_digits(*precision, 2)?,
        },
        IntervalDayToSecond { day, fraction } => DataType::IntervalDs {
            day_precision: interval_digits(*day, 2)?,
            fraction_precision: interval_digits(*fraction, 6)?,
        },
        Blob(trixdb_syntax::ast::BlobSize::Regular) => DataType::Blob,
        Binary(_) | Varbinary(_) | Blob(_) => DataType::Bytes,
        Boolean => DataType::Bool,
        Json => DataType::Json,
        Uuid => DataType::Uuid,
        Custom(custom) if custom.0.is_word("YEAR") => DataType::Int64,
        other => return Err(DbError::Unsupported(format!("unsupported type `{other}`"))),
    })
}

fn reject_unsigned(unsigned: bool) -> Result<(), DbError> {
    if unsigned {
        return Err(DbError::Unsupported("UNSIGNED is MySQL syntax".into()));
    }
    Ok(())
}

/// Oracle integer spellings are `NUMBER(38,0)`.
fn integer_type() -> DataType {
    DataType::Decimal {
        precision: Some(MAX_PRECISION as u8),
        scale: Some(0),
    }
}

fn timestamp(precision: Option<u64>, zoned: bool) -> Result<DataType, DbError> {
    DataType::checked_timestamp(precision, DEFAULT_TIMESTAMP_PRECISION, 9, zoned)
        .map_err(|_| raise::datetime_precision_out_of_range())
}

/// The digits an `INTERVAL` declares for a field.
fn interval_digits(declared: Option<u64>, default: u8) -> Result<u8, DbError> {
    declared.map_or(Ok(default), |digits| {
        u8::try_from(digits)
            .ok()
            .filter(|digits| *digits <= 9)
            .ok_or_else(raise::datetime_precision_out_of_range)
    })
}

fn text(kind: TextKind, max_len: Option<u32>, bytes: bool) -> DataType {
    DataType::Text(TextType::new(kind, max_len, bytes))
}

/// `VARCHAR2`: a length counted in bytes, the default, is a property of the
/// declared type.
fn varchar2(max_len: Option<u32>, bytes: bool) -> DataType {
    match max_len {
        Some(_) if bytes => text(TextKind::Varchar2, max_len, true),
        _ => DataType::Varchar { max_len },
    }
}

/// `FLOAT(p)`, whose precision counts binary digits.
fn float_type(precision: Option<u64>) -> Result<DataType, DbError> {
    let bits = precision.unwrap_or(126);
    match u8::try_from(bits) {
        Ok(bits @ 1..=126) => Ok(DataType::BinaryDecimal { bits }),
        _ => Err(raise::float_precision_out_of_range()),
    }
}

fn max_len(length: &Length) -> Option<u32> {
    length
        .length
        .and_then(|length| u32::try_from(length).ok())
}

/// A length without a unit counts bytes.
fn in_bytes(length: &Length) -> bool {
    length.unit != Some(LengthUnit::Char)
}

fn number(precision: Option<u64>, scale: Option<i64>) -> Result<DataType, DbError> {
    let precision = precision
        .map(i64::try_from)
        .transpose()
        .map_err(|_| DbError::TypeMismatch("numeric precision is out of range".into()))?;
    checked_number(precision, scale)
}

fn checked_number(precision: Option<i64>, scale: Option<i64>) -> Result<DataType, DbError> {
    if precision.is_some_and(|p| !(1..=i64::from(MAX_PRECISION)).contains(&p)) {
        return Err(raise::number_precision_out_of_range());
    }
    DataType::checked_decimal(precision, scale).map_err(|_| raise::number_scale_out_of_range())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(ty: &str) -> AstDataType {
        trixdb_syntax::Parser::new(ty, trixdb_syntax::Dialect::Oracle)
            .and_then(|mut parser| parser.parse_data_type())
            .unwrap()
    }

    fn column(ty: &str) -> DataType {
        convert_data_type(&written(ty)).unwrap()
    }

    #[test]
    fn oracle_type_aliases() {
        for (ty, data_type) in [
            ("NCHAR(10)", text(TextKind::Nchar, Some(10), false)),
            ("NVARCHAR2(20)", text(TextKind::Nvarchar2, Some(20), false)),
            ("VARCHAR2(5 CHAR)", DataType::Varchar { max_len: Some(5) }),
            ("VARCHAR2(5 BYTE)", text(TextKind::Varchar2, Some(5), true)),
            ("VARCHAR2(5)", text(TextKind::Varchar2, Some(5), true)),
            ("CHAR(5)", DataType::char(5)),
            ("CHAR", DataType::char(1)),
            ("NCHAR", text(TextKind::Nchar, Some(1), false)),
            ("LONG", text(TextKind::Long, None, true)),
            ("CLOB", DataType::CLOB),
            ("NCLOB", text(TextKind::Nclob, None, false)),
            ("RAW(16)", DataType::Raw { max_len: 16 }),
            ("BINARY_FLOAT", DataType::Float32),
            ("BINARY_DOUBLE", DataType::Float64),
            ("FLOAT", DataType::BinaryDecimal { bits: 126 }),
            ("FLOAT(10)", DataType::BinaryDecimal { bits: 10 }),
            ("REAL", DataType::BinaryDecimal { bits: 63 }),
            ("ROWID", DataType::RowId { universal: false }),
        ] {
            assert_eq!(column(ty), data_type, "{ty}");
        }
        assert_eq!(
            column("nvarchar(32)"),
            text(TextKind::Nvarchar2, Some(32), false)
        );
    }

    #[test]
    fn interval_column_types_carry_their_precisions() {
        for (ty, data_type) in [
            (
                "INTERVAL YEAR TO MONTH",
                DataType::IntervalYm { precision: 2 },
            ),
            (
                "INTERVAL YEAR(4) TO MONTH",
                DataType::IntervalYm { precision: 4 },
            ),
            (
                "INTERVAL DAY TO SECOND(3)",
                DataType::IntervalDs {
                    day_precision: 2,
                    fraction_precision: 3,
                },
            ),
            (
                "INTERVAL DAY(3) TO SECOND",
                DataType::IntervalDs {
                    day_precision: 3,
                    fraction_precision: 6,
                },
            ),
        ] {
            assert_eq!(column(ty), data_type, "{ty}");
        }
        assert!(convert_data_type(&written("INTERVAL DAY TO SECOND(10)")).is_err());
    }

    #[test]
    fn number_scales() {
        let number = |precision, scale| DataType::Decimal { precision, scale };
        assert_eq!(column("NUMBER(*,2)"), number(None, Some(2)));
        assert_eq!(column("NUMBER(5,-2)"), number(Some(5), Some(-2)));
        assert!(convert_data_type(&written("NUMBER(39)")).is_err());
    }
}
