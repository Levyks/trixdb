//! Session opening options. Mutable session state is owned by the session's
//! `LanguageState`, and transaction state by [`TxnState`].

use trixdb_core::Dialect;

pub use trixdb_core::{Scope, ScopeId, TxnState};

/// Immutable opening options retained for deterministic pool reset (G12.A/D).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenOptions {
    pub dialect: Dialect,
    pub schema: String,
    pub user: String,
    pub empty_string_as_null: bool,
    pub autocommit: bool,
    pub read_only: bool,
    pub operator_budget_bytes: u64,
}

impl OpenOptions {
    pub fn oracle(schema: impl Into<String>) -> Self {
        let schema = schema.into();
        Self {
            dialect: Dialect::Oracle,
            user: schema.clone(),
            schema,
            empty_string_as_null: true,
            autocommit: false,
            read_only: false,
            operator_budget_bytes: 1 << 30,
        }
    }

    pub fn mysql(schema: impl Into<String>) -> Self {
        let schema = schema.into();
        Self {
            dialect: Dialect::MySql,
            user: schema.clone(),
            schema,
            empty_string_as_null: false,
            autocommit: true,
            read_only: false,
            operator_budget_bytes: 1 << 30,
        }
    }
}
