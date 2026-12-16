//! SQL type conversion and value arithmetic.

use sqlparser::ast::{
    CharacterLength, DataType as AstDataType, ExactNumberInfo, IntervalFields, ObjectNamePart,
    TimezoneInfo,
};
use trixdb_core::{
    DEFAULT_TIMESTAMP_PRECISION, DataType, DbError, MAX_DIGITS, Value,
};

use trixdb_core::Dialect;
use trixdb_ir::value::{coerce_value, local_datetime};
use crate::ident::normalize_ident;
use trixdb_core::sqltext::{INTERVAL_DS_TYPE, INTERVAL_YM_TYPE};

pub fn convert_data_type(ast: &AstDataType, dialect: Dialect) -> Result<DataType, DbError> {
    use AstDataType::*;
    Ok(match ast {
        Numeric(info) | Decimal(info) | Dec(info) | BigNumeric(info) | BigDecimal(info) => {
            decimal_type(*info, dialect)?
        }
        Int2(_) | SmallInt(_) | TinyInt(_) | MediumInt(_) | Int(_) | Int4(_) | Int8(_)
        | Integer(_) | BigInt(_) | Signed | SignedInteger => integer_type(dialect),
        Float(_) | Real | Float4 | Float32 | Float64 | Float8 | Double(_) | DoublePrecision => {
            DataType::Float64
        }
        Character(length) | Char(length) => DataType::Varchar {
            max_len: character_len(*length),
        },
        CharacterVarying(length) | CharVarying(length) | Varchar(length) | Nvarchar(length) => {
            DataType::Varchar {
                max_len: character_len(*length),
            }
        }
        Clob(_) | CharacterLargeObject(_) | CharLargeObject(_) if dialect == Dialect::Oracle => {
            DataType::CLOB
        }
        Clob(_)
        | CharacterLargeObject(_)
        | CharLargeObject(_)
        | Text
        | TinyText
        | MediumText
        | LongText
        | String(_) => DataType::Varchar { max_len: None },
        // Temporal resolution is dialect semantics, not spelling: MySQL DATE
        // is calendar-date-only while Oracle DATE carries time-of-day to
        // seconds — the canonical types keep them irreversibly distinct.
        // MySQL DATETIME(fsp≤6) is exactly the microsecond Timestamp domain.
        Date => match dialect {
            Dialect::MySql => DataType::DateOnly,
            Dialect::Oracle => DataType::Date,
        },
        // MySQL temporal types default to whole seconds, Oracle to six
        // fraction digits.
        Datetime(precision) => timestamp_type(*precision, false, dialect)?,
        Timestamp(precision, zone) => {
            let zoned = matches!(zone, TimezoneInfo::WithTimeZone | TimezoneInfo::Tz);
            // MySQL TIMESTAMP has no stored offset.
            timestamp_type(*precision, zoned && dialect == Dialect::Oracle, dialect)?
        }
        TimestampNtz(precision) => timestamp_type(*precision, false, dialect)?,
        Time(precision, _) if dialect == Dialect::MySql => {
            let precision = precision.unwrap_or(0);
            if precision > 6 {
                return Err(DbError::TypeMismatch(format!(
                    "datetime precision {precision} is out of range (0 to 6)"
                )));
            }
            DataType::Time {
                precision: precision as u8,
            }
        }
        Interval { fields, precision } if dialect == Dialect::Oracle => {
            interval_type(*fields, *precision)?
        }
        Blob(_) if dialect == Dialect::Oracle => DataType::Blob,
        Binary(_) | Varbinary(_) | Blob(_) | TinyBlob | MediumBlob | LongBlob | Bytes(_)
        | Bytea => DataType::Bytes,
        Bool | Boolean => DataType::Bool,
        JSON => DataType::Json,
        Uuid => DataType::Uuid,
        TinyIntUnsigned(_) | UTinyInt => unsigned_type(8, dialect)?,
        SmallIntUnsigned(_) | Int2Unsigned(_) | USmallInt => unsigned_type(16, dialect)?,
        MediumIntUnsigned(_) => unsigned_type(24, dialect)?,
        IntUnsigned(_) | Int4Unsigned(_) | IntegerUnsigned(_) => unsigned_type(32, dialect)?,
        BigIntUnsigned(_) | Int8Unsigned(_) | Unsigned | UnsignedInteger | UBigInt => {
            unsigned_type(64, dialect)?
        }
        Enum(members, _) if dialect == Dialect::MySql => DataType::Enum {
            members: members
                .iter()
                .map(|member| match member {
                    sqlparser::ast::EnumMember::Name(name)
                    | sqlparser::ast::EnumMember::NamedValue(name, _) => name.clone(),
                })
                .collect(),
        },
        Custom(name, modifiers) => {
            let Some(ObjectNamePart::Identifier(ident)) = name.0.first() else {
                return Err(DbError::Unsupported(format!("unsupported type `{ast}`")));
            };
            let type_name = normalize_ident(ident, dialect);
            match type_name.as_str() {
                "NUMBER" => {
                    let parse = |index: usize| {
                        modifiers
                            .get(index)
                            .filter(|v| v.as_str() != "*")
                            .map(|v| {
                                v.parse::<i64>().map_err(|_| {
                                    DbError::Syntax(format!("invalid NUMBER modifier `{v}`"))
                                })
                            })
                            .transpose()
                    };
                    number_type(parse(0)?, parse(1)?)?
                }
                "VARCHAR2" | "NVARCHAR2" | "NVARCHAR" => DataType::Varchar {
                    max_len: modifiers.first().and_then(|v| v.parse::<u32>().ok()),
                },
                "CHAR" | "NCHAR" => DataType::Varchar {
                    max_len: modifiers
                        .first()
                        .and_then(|v| v.parse::<u32>().ok())
                        .or(Some(1)),
                },
                "CLOB" | "NCLOB" if dialect == Dialect::Oracle => DataType::CLOB,
                "BLOB" if dialect == Dialect::Oracle => DataType::Blob,
                "CLOB" | "NCLOB" | "LONG" | "TINYTEXT" | "MEDIUMTEXT" | "LONGTEXT" => {
                    DataType::Varchar { max_len: None }
                }
                "RAW" | "TINYBLOB" | "MEDIUMBLOB" | "LONGBLOB" => DataType::Bytes,
                "BINARY_DOUBLE" | "BINARY_FLOAT" => DataType::Float64,
                "JSON" => DataType::Json,
                "UUID" => DataType::Uuid,
                trixdb_core::sqltext::LOCAL_TIMESTAMP_TYPE if dialect == Dialect::Oracle => {
                    DataType::TimestampLtz {
                        precision: modifiers.first().and_then(|v| v.parse().ok()).unwrap_or(6),
                    }
                }
                "INTEGER" | "INT" => integer_type(dialect),
                "TINYINT" | "MEDIUMINT" | "YEAR" => DataType::Int64,
                INTERVAL_YM_TYPE | INTERVAL_DS_TYPE if dialect == Dialect::Oracle => {
                    let digits = |index: usize| {
                        modifiers.get(index).and_then(|v| v.parse::<u64>().ok())
                    };
                    let (fields, precision) = if type_name == INTERVAL_YM_TYPE {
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
                    data_type
                }
                _ => return Err(DbError::Unsupported(format!("unsupported type `{ast}`"))),
            }
        }
        other => return Err(DbError::Unsupported(format!("unsupported type `{other}`"))),
    })
}

/// `UNSIGNED` exists only in MySQL.
fn unsigned_type(bits: u8, dialect: Dialect) -> Result<DataType, DbError> {
    match dialect {
        Dialect::MySql => Ok(DataType::Unsigned { bits }),
        Dialect::Oracle => Err(DbError::Unsupported("UNSIGNED is MySQL syntax".into())),
    }
}

pub(crate) fn localize(
    value: Value,
    target: &DataType,
    offset_minutes: i16,
) -> Result<Value, DbError> {
    if offset_minutes == 0
        || !matches!(target, DataType::TimestampLtz { .. })
        || !matches!(value, Value::Timestamp(_) | Value::Varchar(_))
    {
        return Ok(value);
    }
    let local = local_datetime(value, target)?;
    Ok(Value::TimestampTz {
        utc_micros: local - i64::from(offset_minutes) * 60_000_000,
        offset_minutes,
    })
}

/// The one assignment coercion path for every write (literal, bind, default,
/// generated column, CTAS/backfill, trigger NEW, cascade, upsert and ALTER):
/// canonical type conversion first, then the column's pre-resolved
/// [`trixdb_core::Domain`] through [`trixdb_core::CoercionPlan`]. The
/// declaration string supplies diagnostics only and is never re-parsed here
/// (G10.B).
pub fn coerce_column(
    value: Value,
    column: &crate::catalog::ColumnDef,
) -> Result<Value, DbError> {
    let name = column.display_spelling();
    let converted = coerce_value(value, &column.data_type).map_err(|error| error.with_column(name))?;
    trixdb_core::CoercionPlan::new(name, &column.domain, &column.declared, false).validate(converted)
}

/// Oracle integer spellings are `NUMBER(38,0)`; MySQL integers are machine
/// integers.
fn integer_type(dialect: Dialect) -> DataType {
    match dialect {
        Dialect::Oracle => DataType::Decimal {
            precision: Some(MAX_DIGITS as u8),
            scale: Some(0),
        },
        Dialect::MySql => DataType::Int64,
    }
}

fn number_type(precision: Option<i64>, scale: Option<i64>) -> Result<DataType, DbError> {
    let precision = precision
        .map(|p| {
            u8::try_from(p)
                .ok()
                .filter(|p| (1..=MAX_DIGITS as u8).contains(p))
                .ok_or_else(|| {
                    DbError::TypeMismatch(format!(
                        "numeric precision {p} is out of range (1 to {MAX_DIGITS})"
                    ))
                })
        })
        .transpose()?;
    let scale = scale
        .map(|s| {
            i8::try_from(s)
                .ok()
                .filter(|s| *s >= -84)
                .ok_or_else(|| {
                    DbError::TypeMismatch(format!(
                        "numeric scale {s} is out of range (-84 to 127)"
                    ))
                })
        })
        .transpose()?;
    Ok(DataType::Decimal { precision, scale })
}

fn decimal_type(info: ExactNumberInfo, dialect: Dialect) -> Result<DataType, DbError> {
    let (precision, scale) = match info {
        ExactNumberInfo::None => (None, None),
        ExactNumberInfo::Precision(p) => (Some(p), None),
        ExactNumberInfo::PrecisionAndScale(p, s) => (Some(p), Some(s)),
    };
    // MySQL DECIMAL without arguments is DECIMAL(10,0).
    let precision = match dialect {
        Dialect::MySql => Some(precision.unwrap_or(10)),
        Dialect::Oracle => precision,
    };
    let precision = precision
        .map(i64::try_from)
        .transpose()
        .map_err(|_| DbError::TypeMismatch("numeric precision is out of range".into()))?;
    // Oracle allows a negative scale or one above the precision; MySQL does not.
    if dialect == Dialect::MySql
        && let (Some(precision), Some(scale)) = (precision, scale)
        && (scale < 0 || scale > precision)
    {
        return Err(DbError::TypeMismatch(format!(
            "DECIMAL({precision},{scale}) needs a scale between 0 and the precision"
        )));
    }
    number_type(precision, scale)
}

fn timestamp_type(
    precision: Option<u64>,
    zoned: bool,
    dialect: Dialect,
) -> Result<DataType, DbError> {
    let default = match dialect {
        Dialect::Oracle => u64::from(DEFAULT_TIMESTAMP_PRECISION),
        Dialect::MySql => 0,
    };
    let limit = match dialect {
        Dialect::Oracle => 9,
        Dialect::MySql => 6,
    };
    let precision = precision.unwrap_or(default);
    if precision > limit {
        return Err(DbError::TypeMismatch(format!(
            "datetime precision {precision} is out of range (0 to {limit})"
        )));
    }
    let precision = precision as u8;
    Ok(if zoned {
        DataType::TimestampTz { precision }
    } else {
        DataType::Timestamp { precision }
    })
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

/// The one representation of a `NUMBER` column value: integers that fit
/// `i64` take the small form, so a value's key bytes determine it exactly.
pub fn type_name(data_type: &DataType) -> String {
    match data_type {
        DataType::Decimal { precision, scale } => match (precision, scale) {
            (Some(p), Some(s)) => format!("NUMBER({p},{s})"),
            (Some(p), None) => format!("NUMBER({p})"),
            _ => "NUMBER".into(),
        },
        DataType::Int64 => "INTEGER".into(),
        DataType::Float64 => "BINARY_DOUBLE".into(),
        DataType::Varchar {
            max_len: Some(DataType::CLOB_LENGTH),
        } => "CLOB".into(),
        DataType::Varchar { max_len } => {
            max_len.map_or_else(|| "VARCHAR2".into(), |len| format!("VARCHAR2({len})"))
        }
        DataType::Timestamp { precision } => format!("TIMESTAMP({precision})"),
        DataType::TimestampTz { precision } => {
            format!("TIMESTAMP({precision}) WITH TIME ZONE")
        }
        DataType::Time { precision } => format!("TIME({precision})"),
        DataType::IntervalYm { precision } => {
            format!("INTERVAL YEAR({precision}) TO MONTH")
        }
        DataType::IntervalDs {
            day_precision,
            fraction_precision,
        } => format!("INTERVAL DAY({day_precision}) TO SECOND({fraction_precision})"),
        DataType::Date => "DATE".into(),
        DataType::DateOnly => "DATE".into(),
        DataType::Bytes | DataType::Blob => "BLOB".into(),
        DataType::Bool => "BOOLEAN".into(),
        DataType::Json => "JSON".into(),
        DataType::Uuid => "UUID".into(),
        DataType::Unsigned { bits } => format!("UNSIGNED({bits})"),
        DataType::Enum { .. } => "ENUM".into(),
        DataType::TimestampLtz { precision } => {
            format!("TIMESTAMP({precision}) WITH LOCAL TIME ZONE")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use trixdb_core::LengthUnit;
    use sqlparser::ast::{Ident, ObjectName, ObjectNamePart, Statement};
    use sqlparser::dialect::{MySqlDialect, OracleDialect};
    use sqlparser::parser::Parser;

    fn parse_column_type(sql: &str, dialect: Dialect) -> DataType {
        let statements = match dialect {
            Dialect::Oracle => Parser::parse_sql(&OracleDialect {}, sql).unwrap(),
            Dialect::MySql => Parser::parse_sql(&MySqlDialect {}, sql).unwrap(),
        };
        let Statement::CreateTable(create) = &statements[0] else {
            panic!("expected CREATE TABLE for `{sql}`");
        };
        convert_data_type(&create.columns[0].data_type, dialect).unwrap()
    }

    #[test]
    fn converts_wave1_mysql_type_aliases() {
        assert_eq!(
            parse_column_type("CREATE TABLE t (c TINYINT)", Dialect::MySql),
            DataType::Int64
        );
        assert_eq!(
            parse_column_type("CREATE TABLE t (c TINYINT(1))", Dialect::MySql),
            DataType::Int64
        );
        assert_eq!(
            parse_column_type("CREATE TABLE t (c MEDIUMINT(9))", Dialect::MySql),
            DataType::Int64
        );
        assert_eq!(
            parse_column_type("CREATE TABLE t (c YEAR)", Dialect::MySql),
            DataType::Int64
        );
        assert_eq!(
            parse_column_type("CREATE TABLE t (c YEAR(4))", Dialect::MySql),
            DataType::Int64
        );
        for ty in ["TINYTEXT", "MEDIUMTEXT", "LONGTEXT"] {
            assert_eq!(
                parse_column_type(&format!("CREATE TABLE t (c {ty})"), Dialect::MySql),
                DataType::Varchar { max_len: None }
            );
        }
        for ty in ["TINYBLOB", "MEDIUMBLOB", "LONGBLOB"] {
            assert_eq!(
                parse_column_type(&format!("CREATE TABLE t (c {ty})"), Dialect::MySql),
                DataType::Bytes
            );
        }
    }

    #[test]
    fn converts_wave1_oracle_type_aliases() {
        assert_eq!(
            parse_column_type("CREATE TABLE t (c NCHAR(10))", Dialect::Oracle),
            DataType::Varchar { max_len: Some(10) }
        );
        assert_eq!(
            parse_column_type("CREATE TABLE t (c NVARCHAR(25))", Dialect::Oracle),
            DataType::Varchar { max_len: Some(25) }
        );
        assert_eq!(
            parse_column_type("CREATE TABLE t (c NCLOB)", Dialect::Oracle),
            DataType::CLOB
        );
        assert_eq!(
            parse_column_type("CREATE TABLE t (c LONG)", Dialect::Oracle),
            DataType::Varchar { max_len: None }
        );
    }

    #[test]
    fn converts_wave1_custom_fallback_aliases() {
        let custom = |name: &str, mods: Vec<&str>| {
            AstDataType::Custom(
                ObjectName(vec![ObjectNamePart::Identifier(Ident::new(name))]),
                mods.into_iter().map(String::from).collect(),
            )
        };
        assert_eq!(
            convert_data_type(&custom("tinyint", vec!["1"]), Dialect::MySql).unwrap(),
            DataType::Int64
        );
        assert_eq!(
            convert_data_type(&custom("mediumint", vec![]), Dialect::MySql).unwrap(),
            DataType::Int64
        );
        assert_eq!(
            convert_data_type(&custom("longtext", vec![]), Dialect::MySql).unwrap(),
            DataType::Varchar { max_len: None }
        );
        assert_eq!(
            convert_data_type(&custom("longblob", vec![]), Dialect::MySql).unwrap(),
            DataType::Bytes
        );
        assert_eq!(
            convert_data_type(&custom("nvarchar", vec!["32"]), Dialect::Oracle).unwrap(),
            DataType::Varchar { max_len: Some(32) }
        );
    }

    // The Oracle grammar in sqlparser does not yet produce this node for a
    // column, so the mapping is checked directly.
    #[test]
    fn interval_column_types_carry_their_precisions() {
        let interval = |fields, precision| {
            convert_data_type(
                &AstDataType::Interval { fields, precision },
                Dialect::Oracle,
            )
        };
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
        let ym = DataType::IntervalYm { precision: 1 };
        assert!(coerce_value(Value::Varchar("9-11".into()), &ym).is_ok());
        assert!(coerce_value(Value::Varchar("10-0".into()), &ym).is_err());
        let ds = DataType::IntervalDs {
            day_precision: 1,
            fraction_precision: 0,
        };
        assert_eq!(
            coerce_value(Value::Varchar("1 00:00:00.5".into()), &ds).unwrap(),
            Value::IntervalDs(86_401_000_000)
        );
        assert!(coerce_value(Value::Varchar("10 00:00".into()), &ds).is_err());
    }

    #[test]
    fn converts_oracle_ddl_types_and_enforces_varchar_length_ora_12899() {
        assert_eq!(
            parse_column_type("CREATE TABLE t (c CLOB)", Dialect::Oracle),
            DataType::CLOB
        );
        assert_eq!(
            parse_column_type("CREATE TABLE t (c RAW(16))", Dialect::Oracle),
            DataType::Bytes
        );
        assert_eq!(
            parse_column_type("CREATE TABLE t (c NVARCHAR2(20))", Dialect::Oracle),
            DataType::Varchar { max_len: Some(20) }
        );
        assert_eq!(
            parse_column_type("CREATE TABLE t (c NCHAR)", Dialect::Oracle),
            DataType::Varchar { max_len: Some(1) }
        );
        assert_eq!(
            parse_column_type("CREATE TABLE t (c BINARY_FLOAT)", Dialect::Oracle),
            DataType::Float64
        );
        assert_eq!(
            parse_column_type("CREATE TABLE t (c BINARY_DOUBLE)", Dialect::Oracle),
            DataType::Float64
        );
        assert_eq!(
            parse_column_type("CREATE TABLE t (c VARCHAR2(5 CHAR))", Dialect::Oracle),
            DataType::Varchar { max_len: Some(5) }
        );
        assert_eq!(
            parse_column_type("CREATE TABLE t (c VARCHAR2(5 BYTE))", Dialect::Oracle),
            DataType::Varchar { max_len: Some(5) }
        );
        let err = coerce_value(
            Value::Varchar("toolong".into()),
            &DataType::Varchar { max_len: Some(4) },
        )
        .unwrap_err();
        assert!(
            matches!(
                err,
                DbError::ValueTooLong { actual: 7, limit: 4, unit: LengthUnit::Characters, .. }
            ),
            "got {err:?}"
        );
    }
}
