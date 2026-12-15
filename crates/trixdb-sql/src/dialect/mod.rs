//! Dialect semantics and closed frontend dispatch (G14, T13).
//!
//! Both Oracle and MySQL frontends now live in their own crates:
//! `trixdb-dialect-oracle` and `trixdb-dialect-mysql`.

pub use trixdb_dialect_mysql as mysql;
pub use trixdb_dialect_oracle as oracle;
pub use trixdb_core::sqltext::OriginMap;
pub use trixdb_ir::dialect::{
    ConcatMode, DialectSemantics, ParamSlot, SEMANTICS_VERSION, UniqueNulls,
};

use sqlparser::ast::Ident;
use trixdb_core::Dialect;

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

    pub fn dialect(&self) -> Dialect {
        match self {
            Self::Oracle(_) => Dialect::Oracle,
            Self::MySql(_) => Dialect::MySql,
        }
    }

    pub fn is_oracle(&self) -> bool {
        matches!(self, Self::Oracle(_))
    }

    pub fn is_mysql(&self) -> bool {
        matches!(self, Self::MySql(_))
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

    /// Frontend-owned virtual relation naming/qualification rule (G14.B/D).
    pub fn resolve_virtual_relation(&self, parts: &[String]) -> Option<&'static str> {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::relations::resolve_virtual_relation(parts),
            Self::MySql(_) => trixdb_dialect_mysql::relations::resolve_virtual_relation(parts),
        }
    }

    /// Whether this frontend accepts its native account/session extension
    /// grammar.
    pub fn supports_account_statements(&self) -> bool {
        self.is_oracle()
    }
}

/// Convenience helper retaining closed semantics dispatch for callers.
pub fn semantics_for(dialect: Dialect) -> DialectSemantics {
    Frontend::for_dialect(dialect).semantics()
}
