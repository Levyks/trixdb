//! MySQL `information_schema` relation naming rules (G14.B/D).
//!
//! `information_schema` relations require explicit `information_schema`
//! qualification - an unqualified `TABLES` is a user table, never the
//! dictionary. Row projection and visibility live in the engine provider.

/// Canonical MySQL information_schema virtual relation names.
pub const VIRTUAL_RELATIONS: &[&str] = &[
    "SCHEMATA",
    "TABLES",
    "COLUMNS",
    "STATISTICS",
    "TABLE_CONSTRAINTS",
    "KEY_COLUMN_USAGE",
    "VIEWS",
    "ROUTINES",
    "PARAMETERS",
    "TRIGGERS",
    "EVENTS",
];

/// Resolve already-normalized name parts to the canonical virtual relation
/// name using MySQL's qualification rules.
pub fn resolve_virtual_relation(parts: &[String]) -> Option<&'static str> {
    let name = match parts {
        [schema, name] if schema == "INFORMATION_SCHEMA" => name.as_str(),
        _ => return None,
    };
    VIRTUAL_RELATIONS
        .iter()
        .copied()
        .find(|candidate| *candidate == name)
}

/// MySQL virtual relation names (provider metadata list).
pub fn mysql_virtual_relation_names() -> &'static [&'static str] {
    VIRTUAL_RELATIONS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qualification_is_mandatory_and_owned_by_mysql_frontend() {
        assert_eq!(
            resolve_virtual_relation(&["INFORMATION_SCHEMA".into(), "TABLES".into()]),
            Some("TABLES")
        );
        assert_eq!(resolve_virtual_relation(&["TABLES".into()]), None);
        assert_eq!(
            resolve_virtual_relation(&["OTHER".into(), "TABLES".into()]),
            None
        );
    }
}
