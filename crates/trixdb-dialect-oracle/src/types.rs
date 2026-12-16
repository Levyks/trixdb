//! Declared column and cast types of Oracle SQL.

use sqlparser::ast::{
    CharacterLength, DataType as AstDataType, ExactNumberInfo, IntervalFields, ObjectNamePart,
    TimezoneInfo,
};
use trixdb_core::sqltext::{INTERVAL_DS_TYPE, INTERVAL_YM_TYPE, LOCAL_TIMESTAMP_TYPE};
use trixdb_core::{DEFAULT_TIMESTAMP_PRECISION, DataType, DbError, MAX_DIGITS};

/// The canonical type `ast` declares.
pub fn convert_data_type(ast: &AstDataType) -> Result<DataType, DbError> {
    use AstDataType::*;
    Ok(match ast {
        Numeric(info) | Decimal(info) | Dec(info) | BigNumeric(info) | BigDecimal(info) => {
            // A negative scale, or one above the precision, is legal.
            let (precision, scale) = decimal_parts(*info)?;
            DataType::checked_decimal(precision, scale)?
        }
        Int2(_) | SmallInt(_) | TinyInt(_) | MediumInt(_) | Int(_) | Int4(_) | Int8(_)
        | Integer(_) | BigInt(_) | Signed | SignedInteger => integer_type(),
        Float(_) | Real | Float4 | Float32 | Float64 | Float8 | Double(_) | DoublePrecision => {
            DataType::Float64
        }
        Character(length)
        | Char(length)
        | CharacterVarying(length)
        | CharVarying(length)
        | Varchar(length)
        | Nvarchar(length) => DataType::Varchar {
            max_len: character_len(*length),
        },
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
            let type_name = crate::naming::normalize_ident(ident);
            match type_name.as_str() {
                "NUMBER" => number(modifiers)?,
                "VARCHAR2" | "NVARCHAR2" | "NVARCHAR" => DataType::Varchar {
                    max_len: custom_length(modifiers),
                },
                "CHAR" | "NCHAR" => DataType::Varchar {
                    max_len: custom_length(modifiers).or(Some(1)),
                },
                "CLOB" | "NCLOB" => DataType::CLOB,
                "BLOB" => DataType::Blob,
                "LONG" | "TINYTEXT" | "MEDIUMTEXT" | "LONGTEXT" => {
                    DataType::Varchar { max_len: None }
                }
                "RAW" | "TINYBLOB" | "MEDIUMBLOB" | "LONGBLOB" => DataType::Bytes,
                "BINARY_DOUBLE" | "BINARY_FLOAT" => DataType::Float64,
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
        precision: Some(MAX_DIGITS as u8),
        scale: Some(0),
    }
}

fn timestamp(precision: Option<u64>, zoned: bool) -> Result<DataType, DbError> {
    DataType::checked_timestamp(precision, DEFAULT_TIMESTAMP_PRECISION, 9, zoned)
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
            .ok_or_else(|| DbError::TypeMismatch("interval precision is out of range".into()))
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

fn character_len(length: Option<CharacterLength>) -> Option<u32> {
    match length {
        Some(CharacterLength::IntegerLength { length, .. }) => u32::try_from(length).ok(),
        Some(CharacterLength::Max) | None => None,
    }
}

/// `VARCHAR2(n)` and `CHAR(n)` spelled as custom types.
fn custom_length(modifiers: &[String]) -> Option<u32> {
    modifiers.first().and_then(|v| v.parse::<u32>().ok())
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
    DataType::checked_decimal(parse(0)?, parse(1)?)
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
        for (ty, max_len) in [
            ("NCHAR(10)", Some(10)),
            ("NVARCHAR(25)", Some(25)),
            ("NVARCHAR2(20)", Some(20)),
            ("VARCHAR2(5 CHAR)", Some(5)),
            ("VARCHAR2(5 BYTE)", Some(5)),
            ("NCHAR", Some(1)),
            ("LONG", None),
        ] {
            assert_eq!(column(ty), DataType::Varchar { max_len });
        }
        for ty in ["CLOB", "NCLOB"] {
            assert_eq!(column(ty), DataType::CLOB);
        }
        assert_eq!(column("RAW(16)"), DataType::Bytes);
        assert_eq!(column("BINARY_FLOAT"), DataType::Float64);
        assert_eq!(column("BINARY_DOUBLE"), DataType::Float64);
        assert_eq!(
            custom("nvarchar", &["32"]),
            DataType::Varchar { max_len: Some(32) }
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
