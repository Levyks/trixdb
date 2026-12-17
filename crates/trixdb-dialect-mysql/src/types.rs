//! Declared column and cast types of MySQL SQL.

use sqlparser::ast::{
    CharacterLength, DataType as AstDataType, EnumMember, ExactNumberInfo, ObjectNamePart,
};
use trixdb_core::{CollationId, DataType, DbError, GeometryShape};

/// The canonical type `ast` declares.
pub fn convert_data_type(ast: &AstDataType) -> Result<DataType, DbError> {
    use AstDataType::*;
    Ok(match ast {
        Numeric(info) | Decimal(info) | Dec(info) | BigNumeric(info) | BigDecimal(info) => {
            decimal(*info)?
        }
        Int2(_) | SmallInt(_) | TinyInt(_) | MediumInt(_) | Int(_) | Int4(_) | Int8(_)
        | Integer(_) | BigInt(_) | Signed | SignedInteger => DataType::Int64,
        DecimalUnsigned(info) | DecUnsigned(info) => decimal(*info)?,
        // A single precision up to 24 digits is a FLOAT.
        Float(ExactNumberInfo::Precision(digits))
        | FloatUnsigned(ExactNumberInfo::Precision(digits)) => match digits {
            0..=24 => DataType::Float32,
            25..=53 => DataType::Float64,
            _ => return Err(incorrect_specifier()),
        },
        Float(_) | FloatUnsigned(_) | Float4 | Float32 => DataType::Float32,
        Real
        | RealUnsigned
        | Float64
        | Float8
        | Double(_)
        | DoubleUnsigned(_)
        | DoublePrecision
        | DoublePrecisionUnsigned => DataType::Float64,
        Character(length) | Char(length) => {
            let len = character_len(*length).unwrap_or(1);
            if len > 255 {
                return Err(too_long(255));
            }
            text(Some(len))
        }
        CharacterVarying(length) | CharVarying(length) | Varchar(length) => {
            let len = character_len(*length)
                .ok_or_else(|| DbError::Syntax("VARCHAR needs a length".into()))?;
            if len > 65_535 {
                return Err(too_long(16_383));
            }
            text(Some(len))
        }
        Nvarchar(length) => DataType::Collated {
            max_len: character_len(*length),
            collation: CollationId::UTF8MB3_GENERAL_CI,
        },
        Clob(_)
        | CharacterLargeObject(_)
        | CharLargeObject(_)
        | Text
        | TinyText
        | MediumText
        | LongText
        | String(_) => text(None),
        Bit(bits) => match bits.unwrap_or(1) {
            bits @ 1..=64 => DataType::Bit { bits: bits as u8 },
            0 => return Err(my(3013, "Invalid size for column 'bit'.")),
            _ => {
                return Err(my(
                    1439,
                    "Display width out of range for column 'bit' (max = 64)",
                ));
            }
        },
        Set(members) => {
            if members.len() > 64 {
                return Err(my(1097, "Too many strings for column and SET"));
            }
            DataType::Set {
                members: trimmed(members.iter()),
            }
        }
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
        Uuid => return Err(mysql_syntax(&ast.to_string())),
        TinyIntUnsigned(_) | UTinyInt => DataType::Unsigned { bits: 8 },
        SmallIntUnsigned(_) | Int2Unsigned(_) | USmallInt => DataType::Unsigned { bits: 16 },
        MediumIntUnsigned(_) => DataType::Unsigned { bits: 24 },
        IntUnsigned(_) | Int4Unsigned(_) | IntegerUnsigned(_) => DataType::Unsigned { bits: 32 },
        BigIntUnsigned(_) | Int8Unsigned(_) | Unsigned | UnsignedInteger | UBigInt => {
            DataType::Unsigned { bits: 64 }
        }
        Enum(members, _) => DataType::Enum {
            members: trimmed(members.iter().map(|member| match member {
                EnumMember::Name(name) | EnumMember::NamedValue(name, _) => name,
            })),
        },
        Custom(name, modifiers) => {
            let Some(ObjectNamePart::Identifier(ident)) = name.0.first() else {
                return Err(DbError::Unsupported(format!("unsupported type `{ast}`")));
            };
            match crate::naming::normalize_ident(ident).as_str() {
                "NCHAR" => DataType::Collated {
                    max_len: custom_length(modifiers).or(Some(1)),
                    collation: CollationId::UTF8MB3_GENERAL_CI,
                },
                "LONG" | "TINYTEXT" | "MEDIUMTEXT" | "LONGTEXT" => text(None),
                "TINYBLOB" | "MEDIUMBLOB" | "LONGBLOB" => DataType::Bytes,
                "JSON" => DataType::Json,
                "UUID" => return Err(mysql_syntax(&ast.to_string())),
                "INTEGER" | "INT" | "TINYINT" | "MEDIUMINT" => DataType::Int64,
                "YEAR" => match custom_length(modifiers) {
                    None | Some(4) => DataType::Year,
                    Some(_) => {
                        return Err(my(1818, "Supports only YEAR or YEAR(4) column."));
                    }
                },
                name if GeometryShape::from_name(name).is_some() => DataType::Geometry {
                    shape: GeometryShape::from_name(name).unwrap_or(GeometryShape::Any),
                    srid: None,
                },
                _ => return Err(DbError::Unsupported(format!("unsupported type `{ast}`"))),
            }
        }
        other => return Err(DbError::Unsupported(format!("unsupported type `{other}`"))),
    })
}


/// Errno 1064 for a type spelling MySQL's grammar does not have.
fn mysql_syntax(text: &str) -> DbError {
    DbError::Mysql {
        code: 1064,
        message: format!(
            "You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version for the right syntax to use near '{text}' at line 1"
        ),
    }
}

/// `DECIMAL` without arguments is `DECIMAL(10,0)`, and the scale lies between
/// zero and the precision.
fn decimal(info: ExactNumberInfo) -> Result<DataType, DbError> {
    let (precision, scale) = decimal_parts(info)?;
    let precision = precision.unwrap_or(10);
    if let Some(scale) = scale
        && (scale < 0 || scale > precision)
    {
        return Err(DbError::Mysql {
            code: 1427,
            message: format!(
                "For float(M,D), double(M,D) or decimal(M,D), M must be >= D (column 'd')."
            ),
        });
    }
    DataType::checked_decimal(Some(precision), scale)
}

fn character_len(length: Option<CharacterLength>) -> Option<u32> {
    match length {
        Some(CharacterLength::IntegerLength { length, .. }) => u32::try_from(length).ok(),
        Some(CharacterLength::Max) | None => None,
    }
}

/// The length of a type the grammar reads as a custom one.
fn custom_length(modifiers: &[String]) -> Option<u32> {
    modifiers.first().and_then(|v| v.parse::<u32>().ok())
}

/// Text in the collation a column gets when nothing names another.
fn text(max_len: Option<u32>) -> DataType {
    DataType::Collated {
        max_len,
        collation: CollationId::UTF8MB4_0900_AI_CI,
    }
}

/// Members lose their trailing spaces.
fn trimmed<'a>(members: impl Iterator<Item = &'a String>) -> Vec<String> {
    members
        .map(|member| member.trim_end_matches(' ').to_string())
        .collect()
}

fn my(code: u16, message: &str) -> DbError {
    DbError::Mysql {
        code,
        message: message.to_string(),
    }
}

fn incorrect_specifier() -> DbError {
    my(1063, "Incorrect column specifier for column")
}

fn too_long(max: u32) -> DbError {
    my(
        1074,
        &format!("Column length too big for column (max = {max}); use BLOB or TEXT instead"),
    )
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
        for ty in ["TINYINT", "TINYINT(1)", "MEDIUMINT(9)"] {
            assert_eq!(column(ty), DataType::Int64);
        }
        assert_eq!(column("YEAR(4)"), DataType::Year);
        for ty in ["TINYTEXT", "MEDIUMTEXT", "LONGTEXT"] {
            assert_eq!(column(ty), text(None));
        }
        for ty in ["TINYBLOB", "MEDIUMBLOB", "LONGBLOB"] {
            assert_eq!(column(ty), DataType::Bytes);
        }
        assert_eq!(column("FLOAT"), DataType::Float32);
        assert_eq!(column("FLOAT(30)"), DataType::Float64);
        assert_eq!(column("BIT(5)"), DataType::Bit { bits: 5 });
        assert_eq!(
            column("SET('a ','b')"),
            DataType::Set {
                members: vec!["a".into(), "b".into()]
            }
        );
        assert_eq!(column("CHAR"), text(Some(1)));
        assert_eq!(custom("tinyint", &["1"]), DataType::Int64);
        assert_eq!(custom("longblob", &[]), DataType::Bytes);
        assert_eq!(
            custom("point", &[]),
            DataType::Geometry {
                shape: GeometryShape::Point,
                srid: None
            }
        );
    }
}
