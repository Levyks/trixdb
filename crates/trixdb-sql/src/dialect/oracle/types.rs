//! Declared column and cast types of Oracle SQL.

use sqlparser::ast::{
    CharLengthUnits, CharacterLength, DataType as AstDataType, ExactNumberInfo, IntervalFields,
    ObjectNamePart, TimezoneInfo,
};
use trixdb_core::sqltext::{
    INTERVAL_DS_TYPE, INTERVAL_YM_TYPE, LOCAL_TIMESTAMP_TYPE, LONG_RAW_TYPE, NEGATIVE_SCALE_TYPE,
    STAR_NUMBER_TYPE,
};

use crate::dialect::oracle::raise;
use trixdb_core::{
    DEFAULT_TIMESTAMP_PRECISION, DataType, DbError, MAX_PRECISION, TextKind, TextType,
};

/// The canonical type `ast` declares.
pub fn convert_data_type(ast: &AstDataType) -> Result<DataType, DbError> {
    use AstDataType::*;
    Ok(match ast {
        Numeric(info) | Decimal(info) | Dec(info) | BigNumeric(info) | BigDecimal(info) => {
            // A negative scale, or one above the precision, is legal.
            let (precision, scale) = decimal_parts(*info)?;
            checked_number(precision, scale)?
        }
        Int2(_) | SmallInt(_) | TinyInt(_) | MediumInt(_) | Int(_) | Int4(_) | Int8(_)
        | Integer(_) | BigInt(_) | Signed | SignedInteger => integer_type(),
        // The ANSI spellings are `NUMBER` with a binary precision.
        Float(info) => float_type(match info {
            ExactNumberInfo::None => None,
            ExactNumberInfo::Precision(p) | ExactNumberInfo::PrecisionAndScale(p, _) => Some(*p),
        })?,
        Real => float_type(Some(63))?,
        Double(_) | DoublePrecision => float_type(None)?,
        Float4 | Float32 => DataType::Float32,
        Float64 | Float8 => DataType::Float64,
        Character(length) | Char(length) => {
            let (max_len, bytes) = character_len(*length);
            text(TextKind::Char, max_len.or(Some(1)), bytes)
        }
        CharacterVarying(length) | CharVarying(length) | Varchar(length) => {
            let (max_len, bytes) = character_len(*length);
            varchar2(max_len, bytes)
        }
        Nvarchar(length) => text(TextKind::Nvarchar2, character_len(*length).0, false),
        Clob(_) | CharacterLargeObject(_) | CharLargeObject(_) => DataType::CLOB,
        Text | TinyText | MediumText | LongText | String(_) => DataType::Varchar { max_len: None },
        // Oracle DATE carries time of day to seconds.
        Date => DataType::Date,
        Datetime(precision) | TimestampNtz(precision) => timestamp(*precision, false)?,
        Timestamp(precision, zone) => timestamp(
            *precision,
            matches!(zone, TimezoneInfo::WithTimeZone | TimezoneInfo::Tz),
        )?,
        Interval { fields, precision } => interval_type(*fields, *precision)?,
        Blob(_) => DataType::Blob,
        Binary(_) | Varbinary(_) | TinyBlob | MediumBlob | LongBlob | Bytes(_) | Bytea => {
            DataType::Bytes
        }
        Bool | Boolean => DataType::Bool,
        JSON => DataType::Json,
        Uuid => DataType::Uuid,
        TinyIntUnsigned(_) | UTinyInt | SmallIntUnsigned(_) | Int2Unsigned(_) | USmallInt
        | MediumIntUnsigned(_) | IntUnsigned(_) | Int4Unsigned(_) | IntegerUnsigned(_)
        | BigIntUnsigned(_) | Int8Unsigned(_) | Unsigned | UnsignedInteger | UBigInt => {
            return Err(DbError::Unsupported("UNSIGNED is MySQL syntax".into()));
        }
        Custom(name, modifiers) => {
            let Some(ObjectNamePart::Identifier(ident)) = name.0.first() else {
                return Err(DbError::Unsupported(format!("unsupported type `{ast}`")));
            };
            let type_name = crate::dialect::oracle::naming::normalize_ident(ident);
            match type_name.as_str() {
                "NUMBER" => number(modifiers)?,
                STAR_NUMBER_TYPE | NEGATIVE_SCALE_TYPE => {
                    marked_number(type_name == NEGATIVE_SCALE_TYPE, modifiers)?
                }
                "VARCHAR2" => varchar2(custom_length(modifiers), !character_unit(modifiers)),
                "NVARCHAR2" | "NVARCHAR" => {
                    text(TextKind::Nvarchar2, custom_length(modifiers), false)
                }
                "CHAR" => text(
                    TextKind::Char,
                    custom_length(modifiers).or(Some(1)),
                    !character_unit(modifiers),
                ),
                "NCHAR" => text(TextKind::Nchar, custom_length(modifiers).or(Some(1)), false),
                "CLOB" => DataType::CLOB,
                "NCLOB" => text(TextKind::Nclob, None, false),
                "BLOB" => DataType::Blob,
                "LONG" => text(TextKind::Long, None, true),
                LONG_RAW_TYPE => DataType::LongRaw,
                "RAW" => custom_length(modifiers)
                    .map_or(DataType::Bytes, |max_len| DataType::Raw { max_len }),
                "ROWID" => DataType::RowId { universal: false },
                "UROWID" => DataType::RowId { universal: true },
                "BINARY_DOUBLE" => DataType::Float64,
                "BINARY_FLOAT" => DataType::Float32,
                "JSON" => DataType::Json,
                "UUID" => DataType::Uuid,
                LOCAL_TIMESTAMP_TYPE => DataType::TimestampLtz {
                    precision: modifiers.first().and_then(|v| v.parse().ok()).unwrap_or(6),
                },
                "INTEGER" | "INT" => integer_type(),
                "TINYINT" | "MEDIUMINT" | "YEAR" => DataType::Int64,
                INTERVAL_YM_TYPE | INTERVAL_DS_TYPE => {
                    marked_interval(type_name == INTERVAL_YM_TYPE, modifiers)?
                }
                _ => return Err(DbError::Unsupported(format!("unsupported type `{ast}`"))),
            }
        }
        other => return Err(DbError::Unsupported(format!("unsupported type `{other}`"))),
    })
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

/// An `INTERVAL` column the grammar pass spelled as a marker type, with its
/// leading and fraction precisions.
fn marked_interval(year_month: bool, modifiers: &[String]) -> Result<DataType, DbError> {
    let digits = |index: usize| modifiers.get(index).and_then(|v| v.parse::<u64>().ok());
    let (fields, precision) = if year_month {
        (IntervalFields::YearToMonth, digits(0))
    } else {
        (IntervalFields::DayToSecond, digits(1))
    };
    let mut data_type = interval_type(Some(fields), precision)?;
    if let DataType::IntervalDs { day_precision, .. } = &mut data_type {
        *day_precision = digits(0).map_or(2, |v| v as u8);
    }
    if let DataType::IntervalYm { precision } = &mut data_type {
        *precision = digits(0).map_or(2, |v| v as u8);
    }
    Ok(data_type)
}

fn interval_type(
    fields: Option<IntervalFields>,
    precision: Option<u64>,
) -> Result<DataType, DbError> {
    let digits = |value: Option<u64>, default: u64| {
        u8::try_from(value.unwrap_or(default))
            .ok()
            .filter(|v| *v <= 9)
            .ok_or_else(raise::datetime_precision_out_of_range)
    };
    match fields {
        Some(IntervalFields::YearToMonth) => Ok(DataType::IntervalYm {
            precision: digits(precision, 2)?,
        }),
        Some(IntervalFields::DayToSecond) => Ok(DataType::IntervalDs {
            day_precision: digits(None, 2)?,
            fraction_precision: digits(precision, 6)?,
        }),
        _ => Err(DbError::Unsupported(
            "only INTERVAL YEAR TO MONTH and DAY TO SECOND columns are supported".into(),
        )),
    }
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

/// The declared length and whether it counts bytes.
fn character_len(length: Option<CharacterLength>) -> (Option<u32>, bool) {
    match length {
        Some(CharacterLength::IntegerLength { length, unit }) => (
            u32::try_from(length).ok(),
            !matches!(unit, Some(CharLengthUnits::Characters)),
        ),
        Some(CharacterLength::Max) | None => (None, true),
    }
}

/// Whether the modifiers end in `CHAR`.
fn character_unit(modifiers: &[String]) -> bool {
    modifiers.iter().any(|word| {
        word.rsplit(' ')
            .next()
            .is_some_and(|unit| unit.eq_ignore_ascii_case("CHAR"))
    })
}

/// `VARCHAR2(n)` and `CHAR(n)` spelled as custom types.
fn custom_length(modifiers: &[String]) -> Option<u32> {
    modifiers
        .first()
        .and_then(|v| v.split(' ').next())
        .and_then(|v| v.parse::<u32>().ok())
}

fn number(modifiers: &[String]) -> Result<DataType, DbError> {
    let parse = |index: usize| {
        modifiers
            .get(index)
            .filter(|v| v.as_str() != "*")
            .map(|v| {
                v.parse::<i64>()
                    .map_err(|_| DbError::Syntax(format!("invalid NUMBER modifier `{v}`")))
            })
            .transpose()
    };
    checked_number(parse(0)?, parse(1)?)
}

/// A `NUMBER` the grammar pass respelled: a zero precision stands for `*`, and
/// the scale may be negative.
fn marked_number(negative: bool, modifiers: &[String]) -> Result<DataType, DbError> {
    let digits = |index: usize| modifiers.get(index).and_then(|v| v.parse::<i64>().ok());
    let scale = digits(1).map(|scale| if negative { -scale } else { scale });
    match digits(0) {
        // `*` leaves the precision undeclared and keeps the scale.
        None | Some(0) => {
            let DataType::Decimal { scale, .. } = checked_number(None, scale)? else {
                unreachable!("a checked number is a decimal");
            };
            Ok(DataType::Decimal {
                precision: None,
                scale,
            })
        }
        precision => checked_number(precision, scale),
    }
}

fn checked_number(precision: Option<i64>, scale: Option<i64>) -> Result<DataType, DbError> {
    if precision.is_some_and(|p| !(1..=i64::from(MAX_PRECISION)).contains(&p)) {
        return Err(raise::number_precision_out_of_range());
    }
    DataType::checked_decimal(precision, scale).map_err(|_| raise::number_scale_out_of_range())
}

fn decimal_parts(info: ExactNumberInfo) -> Result<(Option<i64>, Option<i64>), DbError> {
    let (precision, scale) = match info {
        ExactNumberInfo::None => (None, None),
        ExactNumberInfo::Precision(p) => (Some(p), None),
        ExactNumberInfo::PrecisionAndScale(p, s) => (Some(p), Some(s)),
    };
    let precision = precision
        .map(i64::try_from)
        .transpose()
        .map_err(|_| DbError::TypeMismatch("numeric precision is out of range".into()))?;
    Ok((precision, scale))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlparser::ast::{Ident, ObjectName, Statement};
    use sqlparser::dialect::OracleDialect;
    use sqlparser::parser::Parser;

    fn column(ty: &str) -> DataType {
        let sql = format!("CREATE TABLE t (c {ty})");
        let statements = Parser::parse_sql(&OracleDialect {}, &sql).unwrap();
        let Statement::CreateTable(create) = &statements[0] else {
            panic!("expected CREATE TABLE for `{sql}`");
        };
        convert_data_type(&create.columns[0].data_type).unwrap()
    }

    fn custom(name: &str, mods: &[&str]) -> DataType {
        convert_data_type(&AstDataType::Custom(
            ObjectName(vec![ObjectNamePart::Identifier(Ident::new(name))]),
            mods.iter().map(|m| m.to_string()).collect(),
        ))
        .unwrap()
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
            custom("nvarchar", &["32"]),
            text(TextKind::Nvarchar2, Some(32), false)
        );
    }

    // The Oracle grammar in sqlparser does not yet produce this node for a
    // column, so the mapping is checked directly.
    #[test]
    fn interval_column_types_carry_their_precisions() {
        let interval =
            |fields, precision| convert_data_type(&AstDataType::Interval { fields, precision });
        assert_eq!(
            interval(Some(IntervalFields::YearToMonth), None).unwrap(),
            DataType::IntervalYm { precision: 2 }
        );
        assert_eq!(
            interval(Some(IntervalFields::DayToSecond), Some(3)).unwrap(),
            DataType::IntervalDs {
                day_precision: 2,
                fraction_precision: 3
            }
        );
        assert!(interval(Some(IntervalFields::Year), None).is_err());
    }
}
