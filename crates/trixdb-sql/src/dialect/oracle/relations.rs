//! Oracle dictionary relation naming rules (G14.B/D).
//!
//! Ownership of names and qualification rules lives in the Oracle frontend:
//! an unqualified dictionary name resolves through the PUBLIC synonym
//! fallback, `SYS.` resolves directly, and any other qualification does not
//! resolve. Row projection and visibility live in the engine provider.

/// Canonical Oracle virtual relation names.
pub const VIRTUAL_RELATIONS: &[&str] = &[
    "DUAL",
    "SESSION_PRIVS",
    "SESSION_ROLES",
    "ALL_MVIEW_LOGS",
    "ALL_DIMENSIONS",
    "ALL_QUEUE_TABLES",
    "ALL_DB_LINKS",
    "ALL_CONTEXT",
    "ALL_CREDENTIALS",

    "USER_TABLES",
    "ALL_TABLES",
    "DBA_TABLES",
    "USER_VIEWS",
    "ALL_VIEWS",
    "DBA_VIEWS",
    "USER_TAB_COLUMNS",
    "ALL_TAB_COLUMNS",
    "DBA_TAB_COLUMNS",
    "USER_INDEXES",
    "ALL_INDEXES",
    "DBA_INDEXES",
    "USER_TAB_PARTITIONS",
    "ALL_TAB_PARTITIONS",
    "DBA_TAB_PARTITIONS",
    "V$VERSION",
    "V$SESSION",
    "V$DATABASE",
    "USER_USERS",
    "ALL_USERS",
    "DBA_USERS",
    "USER_OBJECTS",
    "ALL_OBJECTS",
    "DBA_OBJECTS",
    "USER_SEQUENCES",
    "ALL_SEQUENCES",
    "DBA_SEQUENCES",
    "USER_IND_COLUMNS",
    "ALL_IND_COLUMNS",
    "DBA_IND_COLUMNS",
    "USER_CONSTRAINTS",
    "ALL_CONSTRAINTS",
    "DBA_CONSTRAINTS",
    "USER_CONS_COLUMNS",
    "ALL_CONS_COLUMNS",
    "DBA_CONS_COLUMNS",
    "USER_TAB_COLS",
    "ALL_TAB_COLS",
    "DBA_TAB_COLS",
    "USER_TYPES",
    "ALL_TYPES",
    "DBA_TYPES",
    "ALL_TRIGGER_COLS",
    "USER_TAB_PRIVS",
    "ALL_TAB_PRIVS",
    "DBA_TAB_PRIVS",
    "ALL_PROCEDURES",
    "ALL_ARGUMENTS",
    "NLS_SESSION_PARAMETERS",
    "GLOBAL_NAME",
    "USER_TAB_COMMENTS",
    "ALL_TAB_COMMENTS",
    "DBA_TAB_COMMENTS",
    "USER_COL_COMMENTS",
    "ALL_COL_COMMENTS",
    "DBA_COL_COMMENTS",
    "USER_SYNONYMS",
    "ALL_SYNONYMS",
    "DBA_SYNONYMS",
    "USER_DEPENDENCIES",
    "ALL_DEPENDENCIES",
    "DBA_DEPENDENCIES",
    "USER_TRIGGERS",
    "ALL_TRIGGERS",
    "DBA_TRIGGERS",
    "USER_SOURCE",
    "ALL_SOURCE",
    "DBA_SOURCE",
];

/// Resolve already-normalized name parts to the canonical virtual relation
/// name using Oracle's qualification rules.
pub fn resolve_virtual_relation(parts: &[String]) -> Option<&'static str> {
    let name = match parts {
        [name] => name.as_str(),
        [schema, name] if schema == "SYS" => name.as_str(),
        _ => return None,
    };
    VIRTUAL_RELATIONS
        .iter()
        .copied()
        .find(|candidate| *candidate == name)
}

/// Oracle virtual relation names (kept as the provider metadata list).
pub fn oracle_virtual_relation_names() -> &'static [&'static str] {
    VIRTUAL_RELATIONS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qualification_rules_are_oracle_owned() {
        assert_eq!(
            resolve_virtual_relation(&["USER_TABLES".into()]),
            Some("USER_TABLES")
        );
        assert_eq!(
            resolve_virtual_relation(&["SYS".into(), "USER_TABLES".into()]),
            Some("USER_TABLES")
        );
        assert_eq!(
            resolve_virtual_relation(&["OTHER".into(), "USER_TABLES".into()]),
            None
        );
    }
}
