//! The options of `CREATE TABLE` and `ALTER TABLE`.

use sqlparser::ast::{CommentDef, CreateTableOptions, Expr, SqlOption, Value};
use trixdb_compiler_port::schema::TableOptions;
use trixdb_core::DbError;

use crate::dialect::mysql::stored::raise;

/// Options that steer storage or statistics and change no result. A definition
/// shows them again in this order.
pub const RECORDED: &[&str] = &[
    "MIN_ROWS",
    "MAX_ROWS",
    "AVG_ROW_LENGTH",
    "PACK_KEYS",
    "STATS_PERSISTENT",
    "STATS_AUTO_RECALC",
    "STATS_SAMPLE_PAGES",
    "CHECKSUM",
    "DELAY_KEY_WRITE",
    "ROW_FORMAT",
    "KEY_BLOCK_SIZE",
];

/// Character sets and their default collations.
pub const CHARSETS: &[(&str, &str, &str, i64)] = &[
    ("ascii", "ascii_general_ci", "US ASCII", 1),
    ("binary", "binary", "Binary pseudo charset", 1),
    ("latin1", "latin1_swedish_ci", "cp1252 West European", 1),
    ("utf8mb3", "utf8mb3_general_ci", "UTF-8 Unicode", 3),
    ("utf8mb4", "utf8mb4_0900_ai_ci", "UTF-8 Unicode", 4),
];

/// A character set this server knows under its full name.
pub fn charset(
    name: &str,
) -> Result<&'static (&'static str, &'static str, &'static str, i64), DbError> {
    let wanted = match name.to_ascii_lowercase().as_str() {
        "utf8" => "utf8mb3".to_string(),
        other => other.to_string(),
    };
    CHARSETS
        .iter()
        .find(|(known, ..)| *known == wanted)
        .ok_or_else(|| raise::unknown_charset(name))
}

/// The character set a collation belongs to.
pub fn charset_of_collation(collation: &str) -> Result<&'static str, DbError> {
    let name = collation.to_ascii_lowercase();
    CHARSETS
        .iter()
        .map(|(charset, ..)| *charset)
        .find(|charset| {
            name == *charset
                || name
                    .strip_prefix(charset)
                    .is_some_and(|rest| rest.starts_with('_'))
        })
        .ok_or_else(|| raise::unknown_collation(collation))
}

pub fn of_statement(options: &CreateTableOptions) -> Result<TableOptions, DbError> {
    match options {
        CreateTableOptions::None => Ok(TableOptions::default()),
        CreateTableOptions::Plain(list) | CreateTableOptions::With(list) => read(list),
        other => Err(DbError::Unsupported(format!("table options `{other}`"))),
    }
}

pub fn read(list: &[SqlOption]) -> Result<TableOptions, DbError> {
    let mut options = TableOptions::default();
    for option in list {
        match option {
            SqlOption::Comment(CommentDef::WithEq(text) | CommentDef::WithoutEq(text)) => {
                options.comment = Some(text.clone());
            }
            SqlOption::NamedParenthesizedList(list) if list.key.value == "ENGINE" => {
                engine(list.name.as_ref().map_or("", |name| name.value.as_str()))?;
            }
            SqlOption::KeyValue { key, value } => {
                keyed(&mut options, &key.value.to_ascii_uppercase(), value)?;
            }
            other => return Err(refused(&other.to_string())),
        }
    }
    Ok(options)
}

fn refused(option: &str) -> DbError {
    DbError::Unsupported(format!("table option `{option}`"))
}

/// Tables have the transactions, row locks and foreign keys of InnoDB, the one
/// engine there is.
fn engine(name: &str) -> Result<(), DbError> {
    if name.eq_ignore_ascii_case("InnoDB") {
        Ok(())
    } else {
        Err(raise::unknown_engine(name))
    }
}

fn keyed(options: &mut TableOptions, key: &str, value: &Expr) -> Result<(), DbError> {
    let text = match value {
        Expr::Value(value) => match &value.value {
            Value::Number(digits, _) => digits.clone(),
            Value::SingleQuotedString(text) | Value::DoubleQuotedString(text) => text.clone(),
            other => other.to_string(),
        },
        Expr::Identifier(name) => name.value.clone(),
        other => other.to_string(),
    };
    let syntax = || DbError::Syntax(format!("table option `{key} = {text}`"));
    match key {
        "ENGINE" => engine(&text)?,
        "AUTO_INCREMENT" => options.next_key = Some(text.parse().map_err(|_| syntax())?),
        "DEFAULT CHARSET" | "CHARSET" | "DEFAULT CHARACTER SET" | "CHARACTER SET" => {
            let (name, collation, ..) = charset(&text)?;
            options.recorded.insert("CHARSET".into(), (*name).into());
            let collation = match options.recorded.get("COLLATE") {
                Some(chosen) if charset_of_collation(chosen)? == *name => chosen.clone(),
                Some(chosen) => return Err(raise::collation_mismatch(chosen, name)),
                None => (*collation).to_string(),
            };
            options.recorded.insert("COLLATE".into(), collation);
        }
        "DEFAULT COLLATE" | "COLLATE" => {
            let name = charset_of_collation(&text)?;
            options.recorded.insert("CHARSET".into(), name.into());
            options
                .recorded
                .insert("COLLATE".into(), text.to_ascii_lowercase());
        }
        // Neither asks for anything where it says what is the case anyway.
        "ENCRYPTION" if text.eq_ignore_ascii_case("N") => {}
        "COMPRESSION" if text.eq_ignore_ascii_case("NONE") => {}
        _ if RECORDED.contains(&key) => {
            let shown = if key == "ROW_FORMAT" {
                let format = text.to_ascii_uppercase();
                if !matches!(
                    format.as_str(),
                    "DEFAULT" | "DYNAMIC" | "COMPACT" | "REDUNDANT" | "COMPRESSED" | "FIXED"
                ) {
                    return Err(syntax());
                }
                format
            } else if text.eq_ignore_ascii_case("DEFAULT") {
                "DEFAULT".into()
            } else {
                text.parse::<u64>().map_err(|_| syntax())?.to_string()
            };
            // The default is the absence of the option.
            let shown = if shown == "DEFAULT" || (shown == "0" && !key.starts_with("STATS_")) {
                String::new()
            } else {
                shown
            };
            options.recorded.insert(key.to_string(), shown);
        }
        _ => return Err(refused(&format!("{key} = {text}"))),
    }
    Ok(())
}
