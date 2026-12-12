//! Identifier normalization and object-name handling.

use sqlparser::ast::{Ident, ObjectName, ObjectNamePart};
use trixdb_core::DbError;

use crate::config::Dialect;

/// Normalize one parsed identifier using SQL dialect folding rules.
///
/// Oracle folds unquoted identifiers to uppercase and preserves quoted
/// identifiers exactly. MySQL mode currently uses lower-case folding for
/// unquoted names as a reserved, incomplete mode.
pub fn normalize_ident(ident: &Ident, dialect: Dialect) -> String {
    if ident.quote_style.is_some() {
        ident.value.clone()
    } else {
        match dialect {
            Dialect::Oracle => ident.value.to_uppercase(),
            Dialect::MySql => ident.value.to_lowercase(),
        }
    }
}

/// Normalize an already available identifier string. Use this only for names
/// synthesized internally or supplied through session configuration.
pub fn fold_unquoted(name: &str, dialect: Dialect) -> String {
    match dialect {
        Dialect::Oracle => name.to_uppercase(),
        Dialect::MySql => name.to_lowercase(),
    }
}

/// Convert a possibly qualified object name to `(schema, object)`.
pub fn object_schema_name(
    name: &ObjectName,
    default_schema: &str,
    dialect: Dialect,
) -> Result<(String, String), DbError> {
    let mut parts = Vec::new();
    for part in &name.0 {
        let ObjectNamePart::Identifier(ident) = part else {
            return Err(DbError::Unsupported(
                "function-generated object names are not supported".into(),
            ));
        };
        parts.push(normalize_ident(ident, dialect));
    }
    match parts.as_slice() {
        [object] => Ok((default_schema.to_string(), object.clone())),
        [schema, object] => Ok((schema.clone(), object.clone())),
        _ => Err(DbError::Unsupported(format!(
            "object name `{name}` has too many qualification parts"
        ))),
    }
}

/// Return the final identifier component of an object name.
pub fn object_last_name(name: &ObjectName, dialect: Dialect) -> Result<String, DbError> {
    let Some(ObjectNamePart::Identifier(ident)) = name.0.last() else {
        return Err(DbError::Unsupported(
            "function-generated object names are not supported".into(),
        ));
    };
    Ok(normalize_ident(ident, dialect))
}

/// Normalize a qualified sequence reference such as `seq` or `s.seq`.
pub fn compound_object_name(
    parts: &[Ident],
    default_schema: &str,
    dialect: Dialect,
) -> Result<(String, String), DbError> {
    let normalized = parts
        .iter()
        .map(|part| normalize_ident(part, dialect))
        .collect::<Vec<_>>();
    match normalized.as_slice() {
        [object] => Ok((default_schema.to_string(), object.clone())),
        [schema, object] => Ok((schema.clone(), object.clone())),
        _ => Err(DbError::Unsupported(
            "too many qualification parts in object reference".into(),
        )),
    }
}
