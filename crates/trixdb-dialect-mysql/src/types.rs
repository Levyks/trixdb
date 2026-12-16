//! Declared column and cast types of MySQL SQL.

use sqlparser::ast::{
    CharacterLength, DataType as AstDataType, EnumMember, ExactNumberInfo, ObjectNamePart,
};
use trixdb_core::{DataType, DbError};

/// The canonical type `ast` declares.
pub fn convert_data_type(ast: &AstDataType) -> Result<DataType, DbError> {
    use AstDataType::*;
    Ok(match ast {
        Numeric(info) | Decimal(info) | Dec(info) | BigNumeric(info) | BigDecimal(info) => {
            decimal(*info)?
        }
        Int2(_) | SmallInt(_) | TinyInt(_) | MediumInt(_) | Int(_) | Int4(_) | Int8(_)
        | Integer(_) | BigInt(_) | Signed | SignedInteger => DataType::Int64,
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
        Clob(_)
        | CharacterLargeObject(_)
        | CharLargeObject(_)
        | Text
        | TinyText
        | MediumText
        | LongText
        | String(_) => DataType::Varchar { max_len: None },
        // MySQL DATE is a calendar date only.
        Date => DataType::DateOnly,
        // MySQL TIMESTAMP has no stored offset.
        Datetime(precision) | Timestamp(precision, _) | TimestampNtz(precision) => {
            // MySQL temporal types default to whole seconds.
            DataType::checked_timestamp(*precision, 0, 6, false)?
        }
        Time(precision, _) => {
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
        Binary(_) | Varbinary(_) | Blob(_) | TinyBlob | MediumBlob | LongBlob | Bytes(_)
        | Bytea => DataType::Bytes,
        Bool | Boolean => DataType::Bool,
        JSON => DataType::Json,
        Uuid => DataType::Uuid,
        TinyIntUnsigned(_) | UTinyInt => DataType::Unsigned { bits: 8 },
        SmallIntUnsigned(_) | Int2Unsigned(_) | USmallInt => DataType::Unsigned { bits: 16 },
        MediumIntUnsigned(_) => DataType::Unsigned { bits: 24 },
        IntUnsigned(_) | Int4Unsigned(_) | IntegerUnsigned(_) => DataType::Unsigned { bits: 32 },
        BigIntUnsigned(_) | Int8Unsigned(_) | Unsigned | UnsignedInteger | UBigInt => {
            DataType::Unsigned { bits: 64 }
        }
        Enum(members, _) => DataType::Enum {
            members: members
                .iter()
                .map(|member| match member {
                    EnumMember::Name(name) | EnumMember::NamedValue(name, _) => name.clone(),
                })
                .collect(),
        },
        Custom(name, modifiers) => {
            let Some(ObjectNamePart::Identifier(ident)) = name.0.first() else {
                return Err(DbError::Unsupported(format!("unsupported type `{ast}`")));
            };
            match crate::naming::normalize_ident(ident).as_str() {
                "NUMBER" => number(modifiers)?,
                "VARCHAR2" | "NVARCHAR2" | "NVARCHAR" => DataType::Varchar {
                    max_len: custom_length(modifiers),
                },
                "CHAR" | "NCHAR" => DataType::Varchar {
                    max_len: custom_length(modifiers).or(Some(1)),
                },
                "CLOB" | "NCLOB" | "LONG" | "TINYTEXT" | "MEDIUMTEXT" | "LONGTEXT" => {
                    DataType::Varchar { max_len: None }
                }
                "RAW" | "TINYBLOB" | "MEDIUMBLOB" | "LONGBLOB" => DataType::Bytes,
                "BINARY_DOUBLE" | "BINARY_FLOAT" => DataType::Float64,
                "JSON" => DataType::Json,
                "UUID" => DataType::Uuid,
                "INTEGER" | "INT" | "TINYINT" | "MEDIUMINT" | "YEAR" => DataType::Int64,
                _ => return Err(DbError::Unsupported(format!("unsupported type `{ast}`"))),
            }
        }
        other => return Err(DbError::Unsupported(format!("unsupported type `{other}`"))),
    })
}

/// `DECIMAL` without arguments is `DECIMAL(10,0)`, and the scale lies between
/// zero and the precision.
fn decimal(info: ExactNumberInfo) -> Result<DataType, DbError> {
    let (precision, scale) = decimal_parts(info)?;
    let precision = precision.unwrap_or(10);
    if let Some(scale) = scale
        && (scale < 0 || scale > precision)
    {
        return Err(DbError::TypeMismatch(format!(
            "DECIMAL({precision},{scale}) needs a scale between 0 and the precision"
        )));
    }
    DataType::checked_decimal(Some(precision), scale)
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
    use sqlparser::dialect::MySqlDialect;
    use sqlparser::parser::Parser;

    fn column(ty: &str) -> DataType {
        let sql = format!("CREATE TABLE t (c {ty})");
        let statements = Parser::parse_sql(&MySqlDialect {}, &sql).unwrap();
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
    fn mysql_type_aliases() {
        for ty in ["TINYINT", "TINYINT(1)", "MEDIUMINT(9)", "YEAR", "YEAR(4)"] {
            assert_eq!(column(ty), DataType::Int64);
        }
        for ty in ["TINYTEXT", "MEDIUMTEXT", "LONGTEXT"] {
            assert_eq!(column(ty), DataType::Varchar { max_len: None });
        }
        for ty in ["TINYBLOB", "MEDIUMBLOB", "LONGBLOB"] {
            assert_eq!(column(ty), DataType::Bytes);
        }
        assert_eq!(custom("tinyint", &["1"]), DataType::Int64);
        assert_eq!(custom("mediumint", &[]), DataType::Int64);
        assert_eq!(custom("longtext", &[]), DataType::Varchar { max_len: None });
        assert_eq!(custom("longblob", &[]), DataType::Bytes);
    }
}
