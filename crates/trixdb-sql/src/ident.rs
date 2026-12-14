//! Identifier normalization and object-name handling.

use sqlparser::ast::{Ident, ObjectName, ObjectNamePart};
use trixdb_core::DbError;

use crate::config::Dialect;

/// Normalize one parsed identifier to its canonical lookup key. Architecture
/// invariant 2 framing: the uppercase-folded unquoted key is NOT identity —
/// it is the case-insensitive resolution key shared by both dialects.
/// Oracle's unquoted-uppercase folding and MySQL's `lower_case_table_names=1`
/// comparison both reduce to case-insensitive matching, so one canonical key
/// serves both resolution policies and cross-dialect object sharing: an
/// object created through either dialect resolves through the other.
/// Double-quoted identifiers preserve exact spelling as their key — quoted
/// Oracle references are case-sensitive exact matches.
///
/// IDENTITY vs KEY: the declared spelling and quoting are identity metadata
/// preserved on the catalog objects themselves (`*_spelling` fields captured
/// at DDL time), which is what dictionary representations display. Nothing
/// is irreversibly lost by this fold because the spelling survives in the
/// catalog; resolution keys were never the identity carrier.
///
/// TRACKED GAP (A0.5): MySQL `lower_case_table_names=0` (Linux) case-sensitive
/// object resolution is a future resolution-policy variant — it requires
/// per-dialect resolution keys, which the spelling-preserving catalog makes
/// representable but the parse-fold alone cannot express.
pub fn normalize_ident(ident: &Ident, _dialect: Dialect) -> String {
    match ident.quote_style {
        Some('"') => ident.value.clone(),
        _ => ident.value.to_uppercase(),
    }
}

/// Normalize an already available identifier string to its canonical lookup
/// key. Use this only for names synthesized internally or supplied through
/// session configuration; these are always treated as ordinary unquoted
/// spellings.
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

/// The declared spelling of one identifier exactly as written, quotes
/// stripped — identity metadata for catalog capture, never a resolution key.
pub fn raw_spelling(ident: &Ident) -> String {
    ident.value.clone()
}

/// The declared spelling of the final component of an object name.
pub fn raw_object_spelling(name: &ObjectName) -> Option<String> {
    name.0.last().and_then(|part| match part {
        ObjectNamePart::Identifier(ident) => Some(ident.value.clone()),
        _ => None,
    })
}
