//! Identifier normalization and object-name handling.

use sqlparser::ast::{Ident, ObjectName, ObjectNamePart};
use trixdb_core::DbError;

use crate::config::Dialect;

/// Normalize one parsed identifier using the project's single deterministic
/// embedded policy (D3.1): ordinary identifiers fold to the Oracle uppercase
/// canonical spelling in BOTH dialects, double-quoted identifiers preserve
/// their exact spelling, and MySQL backtick identifiers fold like ordinary
/// names. Reaching an exact mixed-case object requires explicit double-quote
/// syntax. Uppercase folding is idempotent, so already-canonical catalog
/// names pass through unchanged even if folded again.
pub fn normalize_ident(ident: &Ident, _dialect: Dialect) -> String {
    match ident.quote_style {
        Some('"') => ident.value.clone(),
        _ => ident.value.to_uppercase(),
    }
}

/// Normalize an already available identifier string. Use this only for names
/// synthesized internally or supplied through session configuration; these
/// are always treated as ordinary unquoted spellings.
pub fn fold_unquoted(name: &str, _dialect: Dialect) -> String {
    name.to_uppercase()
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
