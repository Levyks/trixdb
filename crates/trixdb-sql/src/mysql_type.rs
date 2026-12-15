//! MySQL declared column types.
//!
//! The canonical storage types are dialect-free (`TINYINT`, `INT` and
//! `BIGINT` are all `Int64`). MySQL clients still see the type they declared
//! (`SHOW COLUMNS`, `information_schema.COLUMNS.COLUMN_TYPE`) and are held to
//! its range, so a MySQL column keeps the declared type as text — in the form
//! `information_schema.COLUMNS.COLUMN_TYPE` prints it — next to its canonical
//! type, and assignments are checked against it.

use sqlparser::ast::{CharacterLength, DataType as Ast, ExactNumberInfo, TimezoneInfo};
use trixdb_core::{DbError, Value};

fn len(length: Option<CharacterLength>, default: u64) -> u64 {
    match length {
        Some(CharacterLength::IntegerLength { length, .. }) => length,
        _ => default,
    }
}

/// The `COLUMN_TYPE` MySQL 8.4 reports for a column declared as `ast`.
pub fn declared_type(ast: &Ast) -> Option<String> {
    use Ast::*;
    let width = |name: &str, w: &Option<u64>| {
        // 8.4 keeps only TINYINT(1)'s display width.
        if name == "tinyint" && *w == Some(1) {
            "tinyint(1)".to_string()
        } else {
            name.to_string()
        }
    };
    Some(match ast {
        TinyInt(w) => width("tinyint", w),
        SmallInt(_) | Int2(_) => "smallint".into(),
        MediumInt(_) => "mediumint".into(),
        Int(_) | Int4(_) | Integer(_) => "int".into(),
        BigInt(_) | Int8(_) => "bigint".into(),
        TinyIntUnsigned(_) | UTinyInt => "tinyint unsigned".into(),
        SmallIntUnsigned(_) | Int2Unsigned(_) | USmallInt => "smallint unsigned".into(),
        MediumIntUnsigned(_) => "mediumint unsigned".into(),
        IntUnsigned(_) | Int4Unsigned(_) | IntegerUnsigned(_) => "int unsigned".into(),
        BigIntUnsigned(_) | Int8Unsigned(_) | UBigInt | Unsigned | UnsignedInteger => {
            "bigint unsigned".into()
        }
        Bool | Boolean => "tinyint(1)".into(),
        Float(ExactNumberInfo::Precision(p) | ExactNumberInfo::PrecisionAndScale(p, _))
            if *p > 24 =>
        {
            "double".into()
        }
        Float(_) | Float4 | Float32 => "float".into(),
        Real | Float64 | Float8 | Double(_) | DoublePrecision => "double".into(),
        Numeric(info) | Decimal(info) | Dec(info) => match info {
            ExactNumberInfo::None => "decimal(10,0)".into(),
            ExactNumberInfo::Precision(p) => format!("decimal({p},0)"),
            ExactNumberInfo::PrecisionAndScale(p, s) => format!("decimal({p},{s})"),
        },
        Character(l) | Char(l) => format!("char({})", len(*l, 1)),
        CharacterVarying(l) | CharVarying(l) | Varchar(l) | Nvarchar(l) => {
            format!("varchar({})", len(*l, 255))
        }
        Text => "text".into(),
        TinyText => "tinytext".into(),
        MediumText => "mediumtext".into(),
        LongText => "longtext".into(),
        Binary(n) => format!("binary({})", n.unwrap_or(1)),
        Varbinary(Some(sqlparser::ast::BinaryLength::IntegerLength { length })) => {
            format!("varbinary({length})")
        }
        Varbinary(_) => "varbinary(255)".into(),
        Blob(_) => "blob".into(),
        TinyBlob => "tinyblob".into(),
        MediumBlob => "mediumblob".into(),
        LongBlob => "longblob".into(),
        Date => "date".into(),
        Datetime(p) => match p {
            Some(p) if *p > 0 => format!("datetime({p})"),
            _ => "datetime".into(),
        },
        Timestamp(p, TimezoneInfo::None) => match p {
            Some(p) if *p > 0 => format!("timestamp({p})"),
            _ => "timestamp".into(),
        },
        Time(p, _) => match p {
            Some(p) if *p > 0 => format!("time({p})"),
            _ => "time".into(),
        },
        JSON => "json".into(),
        Enum(members, _) => format!(
            "enum({})",
            members
                .iter()
                .map(|m| match m {
                    sqlparser::ast::EnumMember::Name(n)
                    | sqlparser::ast::EnumMember::NamedValue(n, _) => quote(n),
                })
                .collect::<Vec<_>>()
                .join(",")
        ),
        Set(members) => format!(
            "set({})",
            members.iter().map(|m| quote(m)).collect::<Vec<_>>().join(",")
        ),
        Bit(n) => format!("bit({})", n.unwrap_or(1)),
        Custom(name, modifiers) => {
            let name = name.to_string().to_ascii_lowercase();
            match (name.as_str(), modifiers.as_slice()) {
                ("year", _) => "year".into(),
                ("tinyint", [w]) if w == "1" => "tinyint(1)".into(),
                ("tinyint" | "smallint" | "mediumint", _) => name,
                ("bit", [n]) => format!("bit({n})"),
                ("bit", []) => "bit(1)".into(),
                _ => return None,
            }
        }
        _ => return None,
    })
}

fn quote(member: &str) -> String {
    format!("'{}'", member.replace('\'', "''"))
}

/// The integer range of a declared integer type.
fn integer_range(declared: &str) -> Option<(i128, i128)> {
    let (base, unsigned) = match declared.strip_suffix(" unsigned") {
        Some(base) => (base, true),
        None => (declared, false),
    };
    let base = base.split('(').next().unwrap_or(base);
    let bits: u32 = match base {
        "tinyint" => 8,
        "smallint" => 16,
        "mediumint" => 24,
        "int" => 32,
        "bigint" => 64,
        _ => return None,
    };
    Some(if unsigned {
        (0, (1i128 << bits) - 1)
    } else {
        (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1)
    })
}

fn out_of_range(declared: &str, column: &str) -> DbError {
    DbError::OutOfRange {
        domain: trixdb_core::RangeDomain::DeclaredType {
            declared: declared.to_string(),
        },
        column: Some(column.to_string()),
    }
}

/// Hold `value`, already coerced to the canonical type, to the declared type.
pub fn enforce(declared: &str, column: &str, value: Value) -> Result<Value, DbError> {
    if declared.is_empty() || matches!(value, Value::Null) {
        return Ok(value);
    }
    if let Some((low, high)) = integer_range(declared) {
        let number = match &value {
            Value::Int64(v) => i128::from(*v),
            Value::Bool(b) => i128::from(*b),
            _ => return Ok(value),
        };
        return if (low..=high).contains(&number) {
            Ok(value)
        } else {
            Err(out_of_range(declared, column))
        };
    }
    match (declared, &value) {
        ("float", Value::Float64(v)) => {
            if v.is_finite() && (*v as f32).is_infinite() {
                return Err(out_of_range(declared, column));
            }
            Ok(Value::Float64(f64::from(*v as f32)))
        }
        ("year", Value::Int64(v)) => match *v {
            0 | 1901..=2155 => Ok(value),
            1..=69 => Ok(Value::Int64(2000 + v)),
            70..=99 => Ok(Value::Int64(1900 + v)),
            _ => Err(out_of_range(declared, column)),
        },
        _ => Ok(value),
    }
}
