//! Parser-aware closed frontend dispatch for the SQL frontend layer.
//! Parser-free bind configuration and policy live in `trixdb-engine::dialect`;
//! this module keeps the parser-facing `Frontend` wrapper over the profiles.

pub use trixdb_compiler_port::{BindConfig, DialectPolicy, DialectPolicyOp, DialectPolicyResult};
pub(crate) use trixdb_dialect_mysql as mysql;
pub(crate) use trixdb_dialect_oracle as oracle;
pub use trixdb_engine::dialect::{
    CreationBinding, DialectSemantics, ParamSlot, SEMANTICS_VERSION, creation_binding,
    fold_unquoted, resolve_schema_name, semantics_for,
};
pub use trixdb_frontend_support::expr_bind::FrontendOps;
pub use trixdb_frontend_support::script::ProceduralEntry;

use trixdb_core::{DbError, Dialect, SqlModes};

/// Closed dispatch over the supported SQL frontends (G14.B). The flag hides
/// TrixDB's extensions; a MySQL text is read under its session's SQL mode.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Frontend {
    Oracle(bool),
    MySql(bool, SqlModes),
}

impl Frontend {
    pub fn for_dialect(dialect: Dialect) -> Self {
        Self::configured(dialect, false, SqlModes::DEFAULT)
    }

    pub fn configured(dialect: Dialect, strict_vendor: bool, modes: SqlModes) -> Self {
        match dialect {
            Dialect::Oracle => Self::Oracle(strict_vendor),
            Dialect::MySql => Self::MySql(strict_vendor, modes),
        }
    }

    pub fn strict_vendor(&self) -> bool {
        match self {
            Self::Oracle(strict) | Self::MySql(strict, _) => *strict,
        }
    }
}

/// Static parser-aware frontend operations for a dialect.
pub(crate) fn configured_ops(
    dialect: Dialect,
    strict_vendor: bool,
    modes: SqlModes,
) -> &'static dyn FrontendOps {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static KNOWN: OnceLock<Mutex<HashMap<Frontend, &'static Frontend>>> = OnceLock::new();
    let wanted = Frontend::configured(dialect, strict_vendor, modes.lexical());
    let mut known = KNOWN
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    // One for each combination of the few lexical modes, so never freed.
    *known
        .entry(wanted.clone())
        .or_insert_with(|| Box::leak(Box::new(wanted)))
}

pub fn frontend_ops_static(dialect: Dialect) -> &'static dyn FrontendOps {
    configured_ops(dialect, false, SqlModes::DEFAULT)
}

/// The frontend that reads the text of a stored definition.
pub(crate) fn definition_ops(
    creation: &trixdb_catalog::CreationContext,
) -> &'static dyn FrontendOps {
    configured_ops(creation.dialect, false, creation.mysql.modes)
}

/// Parser-aware frontend operations for a dialect.
pub fn frontend_ops(dialect: Dialect) -> &'static dyn FrontendOps {
    frontend_ops_static(dialect)
}

/// Byte span of a missing object name in stored SQL under `dialect`.
pub fn source_span(sql: &str, dialect: Dialect, error: &DbError) -> trixdb_core::Span {
    frontend_ops_static(dialect).source_span(sql, error)
}

/// Parser-only conveniences layered over the parser-free [`BindConfig`] port.
/// The frontend is chosen from the configuration's dialect, so engine-owned
/// config values need no parser dependency.
pub trait BindConfigExt: BindConfig {
    fn frontend(&self) -> &'static dyn FrontendOps {
        configured_ops(self.dialect(), self.strict_vendor(), self.mysql().modes)
    }

    fn normalize_ident(&self, ident: &sqlparser::ast::Ident) -> String {
        self.frontend().normalize_ident(ident)
    }

    fn object_name_parts(&self, name: &sqlparser::ast::ObjectName) -> Result<Vec<String>, DbError> {
        self.frontend().object_name_parts(name)
    }

    fn resolve_schema_name(&self, parts: &[String]) -> (String, String) {
        match parts {
            [name] => (self.schema().to_string(), name.clone()),
            [schema, name] => (schema.clone(), name.clone()),
            _ => (
                self.schema().to_string(),
                parts.last().cloned().unwrap_or_default(),
            ),
        }
    }
}

impl<T: BindConfig + ?Sized> BindConfigExt for T {}

#[cfg(test)]
mod stored_text_tests {
    use super::*;

    fn written(source: &str, name: Option<&str>, expr_sql: &str) -> String {
        let frontend = Frontend::for_dialect(Dialect::Oracle);
        let expr = frontend.parse_scalar_expression(expr_sql).unwrap();
        frontend.expression_text(source, name, &expr)
    }

    #[test]
    fn defaults_and_checks_keep_the_written_text() {
        let sql = "CREATE TABLE t (a NUMBER DEFAULT 1  +  /* one */ 2 NOT NULL, \
                   b NUMBER DEFAULT 1+2, CONSTRAINT c CHECK (a>0   AND b>0))";
        assert_eq!(written(sql, Some("A"), "1 + 2"), "1  +  /* one */ 2");
        assert_eq!(written(sql, Some("B"), "1 + 2"), "1+2");
        assert_eq!(written(sql, Some("C"), "a > 0 AND b > 0"), "a>0   AND b>0");
    }

    #[test]
    fn view_text_is_the_written_query() {
        let parsed = crate::parser::parse_statement(
            "CREATE VIEW v (x) AS select   '\u{fffd}',  q'[;]' /* kept */ from dual",
            Dialect::Oracle,
            SqlModes::DEFAULT,
        )
        .unwrap();
        let sqlparser::ast::Statement::CreateView(view) = &parsed.statement else {
            panic!("expected a view");
        };
        let frontend = Frontend::for_dialect(Dialect::Oracle);
        assert_eq!(
            frontend.view_query_text(&parsed.original_sql, &view.query),
            "select   '\u{fffd}',  q'[;]' /* kept */ from dual"
        );
    }

    #[test]
    fn binding_config_ports_preserve_frontend_and_view_scope() {
        let creation = trixdb_catalog::CreationContext::new(Dialect::Oracle, "OWNER", true);
        let caller = crate::config::LanguageState::mysql();
        let binding = creation_binding(&creation);
        assert_eq!(binding.dialect(), Dialect::Oracle);
        assert_eq!(binding.schema(), "OWNER");
        assert!(binding.empty_string_as_null());
        assert_eq!(binding.frontend().fold_unquoted("ab"), "AB");

        let view = caller.view_binding(&creation);
        assert_eq!(view.dialect(), Dialect::Oracle);
        assert_eq!(view.schema(), "OWNER");
        assert!(view.empty_string_as_null());
        let default = caller.caller_binding(&creation);
        assert_eq!(default.dialect(), Dialect::Oracle);
        assert_eq!(default.schema(), "OWNER");
        assert_eq!(default.user(), caller.user());
    }

    #[test]
    fn a_definition_absent_from_the_text_is_formatted() {
        assert_eq!(written("ALTER TABLE t ADD a NUMBER", None, "7"), "7");
    }
}
