//! Declared column and cast types of MySQL SQL.

use trixdb_syntax::SmolStr;
use trixdb_syntax::ast::{DataType as AstDataType, Length, Precision, Width};
use trixdb_core::{CollationId, DataType, DbError, GeometryShape};

/// The canonical type `ast` declares.
pub fn convert_data_type(ast: &AstDataType) -> Result<DataType, DbError> {
    use AstDataType::*;
    let integer = |width: &Width, bits: u8| {
        if width.unsigned {
            DataType::Unsigned { bits }
        } else {
            DataType::Int64
        }
    };
    let national = |length: Option<u32>| DataType::Collated {
        max_len: length,
        collation: CollationId::UTF8MB3_GENERAL_CI,
    };
    Ok(match ast {
        Decimal(info) => decimal(*info)?,
        TinyInt(width) => integer(width, 8),
        SmallInt(width) => integer(width, 16),
        MediumInt(width) => integer(width, 24),
        Int(width) => integer(width, 32),
        BigInt(width) => integer(width, 64),
        Whole { unsigned } => integer(
            &Width {
                digits: None,
                unsigned: *unsigned,
            },
            64,
        ),
        // A single precision up to 24 digits is a FLOAT.
        Float(Precision {
            precision: Some(digits),
            scale: None,
            ..
        }) => match digits {
            0..=24 => DataType::Float32,
            25..=53 => DataType::Float64,
            _ => return Err(incorrect_specifier()),
        },
        Float(_) => DataType::Float32,
        Real { .. } | Double(_) => DataType::Float64,
        Char(length) => {
            let len = character_len(*length).unwrap_or(1);
            if len > 255 {
                return Err(too_long(255));
            }
            text(Some(len))
        }
        Varchar(length) => {
            let len = character_len(*length)
                .ok_or_else(|| DbError::Syntax("VARCHAR needs a length".into()))?;
            if len > 65_535 {
                return Err(too_long(16_383));
            }
            text(Some(len))
        }
        Nchar(length) => national(character_len(*length).or(Some(1))),
        Nvarchar(length) => national(character_len(*length)),
        Clob | Text(_) | Long => text(None),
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
                members: trimmed(members),
            }
        }
        // MySQL DATE is a calendar date only.
        Date => DataType::DateOnly,
        // MySQL TIMESTAMP has no stored offset.
        Datetime(precision) | Timestamp { precision, .. } => {
            // MySQL temporal types default to whole seconds.
            DataType::checked_timestamp(*precision, 0, 6, false)?
        }
        Time(precision) => {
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
        Year(None | Some(4)) => DataType::Year,
        Year(_) => return Err(my(1818, "Supports only YEAR or YEAR(4) column.")),
        Binary(_) | Varbinary(_) | Blob(_) => DataType::Bytes,
        Boolean => DataType::Bool,
        Json => DataType::Json,
        Uuid => DataType::Uuid,
        Enum(members) => DataType::Enum {
            members: trimmed(members),
        },
        Custom(custom) => {
            let name = custom.0.last().value.to_ascii_uppercase();
            match GeometryShape::from_name(&name) {
                Some(shape) => DataType::Geometry { shape, srid: None },
                None => return Err(DbError::Unsupported(format!("unsupported type `{ast}`"))),
            }
        }
        other => return Err(DbError::Unsupported(format!("unsupported type `{other}`"))),
    })
}

/// `DECIMAL` without arguments is `DECIMAL(10,0)`, and the scale lies between
/// zero and the precision.
fn decimal(info: Precision) -> Result<DataType, DbError> {
    let precision = i64::try_from(info.precision.unwrap_or(10))
        .map_err(|_| DbError::TypeMismatch("numeric precision is out of range".into()))?;
    if let Some(scale) = info.scale
        && (scale < 0 || scale > precision)
    {
        return Err(DbError::Mysql {
            code: 1427,
            message: "For float(M,D), double(M,D) or decimal(M,D), M must be >= D (column 'd')."
                .to_string(),
        });
    }
    DataType::checked_decimal(Some(precision), info.scale)
}

fn character_len(length: Length) -> Option<u32> {
    length
        .length
        .and_then(|length| u32::try_from(length).ok())
}

/// Text in the collation a column gets when nothing names another.
fn text(max_len: Option<u32>) -> DataType {
    DataType::Collated {
        max_len,
        collation: CollationId::UTF8MB4_0900_AI_CI,
    }
}

/// Members lose their trailing spaces.
fn trimmed(members: &[SmolStr]) -> Vec<String> {
    members
        .iter()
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

#[cfg(test)]
mod tests {
    use super::*;
    use trixdb_syntax::ast::{Ident, ObjectName};

    fn written(ty: &str) -> AstDataType {
        trixdb_syntax::Parser::new(ty, trixdb_syntax::Dialect::MySql(trixdb_core::SqlModes::DEFAULT))
            .and_then(|mut parser| parser.parse_data_type())
            .unwrap()
    }

    fn column(ty: &str) -> DataType {
        convert_data_type(&written(ty)).unwrap()
    }

    fn custom(name: &str, mods: &[&str]) -> DataType {
        convert_data_type(&AstDataType::Custom(Box::new((
            ObjectName::from(Ident::new(name)),
            mods.iter().map(|&modifier| modifier.into()).collect(),
        ))))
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
