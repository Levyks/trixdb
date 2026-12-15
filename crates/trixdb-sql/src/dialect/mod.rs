//! Dialect semantics and closed frontend dispatch (G14, T13).
//!
//! Both Oracle and MySQL frontends now live in their own crates:
//! `trixdb-dialect-oracle` and `trixdb-dialect-mysql`.

pub use trixdb_dialect_mysql as mysql;
pub use trixdb_dialect_oracle as oracle;
pub use trixdb_ir::dialect::{
    ConcatMode, DialectSemantics, ParamSlot, SEMANTICS_VERSION, UniqueNulls,
};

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

    pub fn semantics(&self) -> DialectSemantics {
        match self {
            Self::Oracle(_) => trixdb_dialect_oracle::SEMANTICS,
            Self::MySql(_) => trixdb_dialect_mysql::SEMANTICS,
        }
    }

    pub fn diagnose(&self, fault: &trixdb_core::Fault) -> trixdb_core::Diagnostic {
        match self {
            Self::Oracle(p) => trixdb_dialect_oracle::diagnose(fault, p),
            Self::MySql(p) => trixdb_dialect_mysql::diagnose(fault, p),
        }
    }
}

/// Convenience helper retaining closed semantics dispatch for callers.
pub fn semantics_for(dialect: Dialect) -> DialectSemantics {
    match dialect {
        Dialect::Oracle => trixdb_dialect_oracle::SEMANTICS,
        Dialect::MySql => trixdb_dialect_mysql::SEMANTICS,
    }
}
