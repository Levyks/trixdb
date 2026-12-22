//! MySQL declared column types.
//!
//! The canonical storage types are dialect-free (`TINYINT`, `INT` and
//! `BIGINT` are all `Int64`). MySQL clients still see the type they declared
//! (`SHOW COLUMNS`, `information_schema.COLUMNS.COLUMN_TYPE`) and are held to
//! its range, so a MySQL column keeps the declared type as text — in the form
//! `information_schema.COLUMNS.COLUMN_TYPE` prints it — next to its canonical
//! type. The catalog resolves that text into the column's typed domain once,
//! and assignments are checked against the domain.

use trixdb_core::GeometryShape;

use trixdb_syntax::ast::{BlobSize, DataType as Ast, Precision, TimeZone};

/// The `COLUMN_TYPE` MySQL 8.4 reports for a column declared as `ast`.
pub fn declared_type(ast: &Ast) -> Option<String> {
    use Ast::*;
    let integer = |name: &str, unsigned: bool| {
        if unsigned {
            format!("{name} unsigned")
        } else {
            name.to_string()
        }
    };
    let approximate = |name: &str, info: &Precision| {
        let name = match (info.precision, info.scale) {
            (Some(precision), _) if name == "float" && precision > 24 => "double".into(),
            (Some(precision), Some(scale)) => format!("{name}({precision},{scale})"),
            _ => name.to_string(),
        };
        integer(&name, info.unsigned)
    };
    let fraction = |name: &str, digits: Option<u64>| match digits {
        Some(digits) if digits > 0 => format!("{name}({digits})"),
        _ => name.to_string(),
    };
    let sized = |size: BlobSize, kind: &str| match size {
        BlobSize::Tiny => format!("tiny{kind}"),
        BlobSize::Regular => kind.to_string(),
        BlobSize::Medium => format!("medium{kind}"),
        BlobSize::Long => format!("long{kind}"),
    };
    Some(match ast {
        // 8.4 keeps only TINYINT(1)'s display width.
        TinyInt(width) if width.digits == Some(1) && !width.unsigned => "tinyint(1)".into(),
        TinyInt(width) => integer("tinyint", width.unsigned),
        SmallInt(width) => integer("smallint", width.unsigned),
        MediumInt(width) => integer("mediumint", width.unsigned),
        Int(width) => integer("int", width.unsigned),
        BigInt(width) => integer("bigint", width.unsigned),
        Whole { unsigned: true } => "bigint unsigned".into(),
        Boolean => "tinyint(1)".into(),
        Float(info) => approximate("float", info),
        Double(info) => approximate("double", info),
        Real { unsigned } => integer("double", *unsigned),
        Decimal(info) => integer(
            &format!(
                "decimal({},{})",
                info.precision.unwrap_or(10),
                info.scale.unwrap_or(0)
            ),
            info.unsigned,
        ),
        Char(length) | Nchar(length) => format!("char({})", length.length.unwrap_or(1)),
        Varchar(length) | Nvarchar(length) => {
            format!("varchar({})", length.length.unwrap_or(255))
        }
        Text(size) => sized(*size, "text"),
        Blob(size) => sized(*size, "blob"),
        Binary(length) => format!("binary({})", length.unwrap_or(1)),
        Varbinary(length) => format!("varbinary({})", length.unwrap_or(255)),
        Date => "date".into(),
        Datetime(digits) => fraction("datetime", *digits),
        Timestamp {
            precision,
            zone: TimeZone::None,
        } => fraction("timestamp", *precision),
        Time(digits) => fraction("time", *digits),
        Year(_) => "year".into(),
        Json => "json".into(),
        Enum(members) => format!(
            "enum({})",
            list(members.iter().map(|member| member.as_str()))
        ),
        Set(members) => format!(
            "set({})",
            list(members.iter().map(|member| member.trim_end_matches(' ')))
        ),
        Bit(bits) => format!("bit({})", bits.unwrap_or(1)),
        Custom(custom) => {
            let name = custom.0.to_string().to_ascii_lowercase();
            match name.as_str() {
                "geometrycollection" => "geomcollection".into(),
                _ if GeometryShape::from_name(&name).is_some() => name,
                _ => return None,
            }
        }
        _ => return None,
    })
}

fn list<'a>(members: impl Iterator<Item = &'a str>) -> String {
    members.map(quote).collect::<Vec<_>>().join(",")
}

fn quote(member: &str) -> String {
    format!("'{}'", member.replace('\'', "''"))
}
