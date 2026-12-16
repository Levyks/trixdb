//! Dialect semantics and closed frontend dispatch (G14, T13).
//!
//! Both Oracle and MySQL frontends now live in their own crates:
//! `trixdb-dialect-oracle` and `trixdb-dialect-mysql`.

pub use trixdb_dialect_mysql as mysql;
pub use trixdb_dialect_oracle as oracle;
pub use trixdb_ir::dialect::{
    ConcatMode, DialectSemantics, ParamSlot, SEMANTICS_VERSION, UniqueNulls,
};

use sqlparser::ast::Ident;
use trixdb_core::Dialect;
use trixdb_ir::expr::BuiltinDef;

/// Closed dispatch over the supported SQL frontends (G14.B).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frontend {
    Oracle(trixdb_dialect_oracle::OracleProfile),
    MySql(trixdb_dialect_mysql::MysqlProfile),
}

impl Frontend {
    pub fn for_dialect(dialect: Dialect) -> Self {
        match dialect {
            Dialect::Oracle => Self::Oracle(trixdb_dialect_oracle::OracleProfile::default()),
            Dialect::MySql => Self::MySql(trixdb_dialect_mysql::MysqlProfile::default()),
        }
    }

    pub fn semantics(&self) -> DialectSemantics {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::SEMANTICS,
            Self::MySql(_) => trixdb_dialect_mysql::SEMANTICS,
        }
    }

    pub fn diagnose(&self, fault: &trixdb_core::Fault) -> trixdb_core::Diagnostic {
        match self {
            Self::Oracle(p) => trixdb_dialect_oracle::render(fault, p),
            Self::MySql(p) => trixdb_dialect_mysql::render(fault, p),
        }
    }

    /// Frontend-owned identifier resolution key (G14.B).
    pub fn normalize_ident(&self, ident: &Ident) -> String {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::naming::normalize_ident(ident),
            Self::MySql(_) => trixdb_dialect_mysql::naming::normalize_ident(ident),
        }
    }

    /// Frontend-owned folding of an already textual unquoted name.
    pub fn fold_unquoted(&self, name: &str) -> String {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::naming::fold_unquoted(name),
            Self::MySql(_) => trixdb_dialect_mysql::naming::fold_unquoted(name),
        }
    }

    /// Resolve an upper-cased builtin function name of this frontend.
    pub fn builtin(&self, name: &str) -> Option<BuiltinDef> {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::functions::lookup(name),
            Self::MySql(_) => trixdb_dialect_mysql::functions::lookup(name),
        }
    }

    /// Whether `name`, read without parentheses, is a statement or session
    /// value.
    pub fn is_system_value(&self, name: &str) -> bool {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::functions::is_system_value(name),
            Self::MySql(_) => trixdb_dialect_mysql::functions::is_system_value(name),
        }
    }

    /// Whether a call of `name` may not repeat its result.
    pub fn is_nondeterministic_call(&self, name: &str) -> bool {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::functions::is_nondeterministic_call(name),
            Self::MySql(_) => trixdb_dialect_mysql::functions::is_nondeterministic_call(name),
        }
    }

    /// The dictionary relation the normalized name `parts` resolve to under
    /// this frontend's naming rules.
    pub fn virtual_relation(
        &self,
        parts: &[String],
    ) -> Option<Box<dyn trixdb_catalog::VirtualRelation>> {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::dictionary::relation(parts),
            Self::MySql(_) => trixdb_dialect_mysql::dictionary::relation(parts),
        }
    }

    /// The canonical type a declared column or cast type means.
    pub fn data_type(
        &self,
        ast: &sqlparser::ast::DataType,
    ) -> Result<trixdb_core::DataType, trixdb_core::DbError> {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::types::convert_data_type(ast),
            Self::MySql(_) => trixdb_dialect_mysql::types::convert_data_type(ast),
        }
    }

    /// The account or session statement `sql` is in this frontend's native
    /// grammar, if it is one sqlparser cannot read.
    pub fn parse_account(
        &self,
        sql: &str,
    ) -> Option<Result<trixdb_dialect_oracle::account::AccountStatement, trixdb_core::DbError>> {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::account::parse(sql),
            Self::MySql(_) => None,
        }
    }

    /// Whether this frontend accepts its native account/session extension
    /// grammar.
    pub fn supports_account_statements(&self) -> bool {
        matches!(self, Self::Oracle(_))
    }
}

/// Convenience helper retaining closed semantics dispatch for callers.
pub fn semantics_for(dialect: Dialect) -> DialectSemantics {
    Frontend::for_dialect(dialect).semantics()
}
