//! Explicit session state split, transaction lifecycle state machine, and
//! deterministic pool reset contract (G12).

use std::collections::BTreeMap;

use trixdb_core::{Dialect, FaultContext, Value};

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

/// Mutable per-session language and display settings kept separate from public
/// construction options (G12.A).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LanguageState {
    pub schema: String,
    pub date_format: Option<String>,
    pub timestamp_format: Option<String>,
    pub time_zone_minutes: i16,
    pub time_zone_region: Option<String>,
    pub routine_package: Option<String>,
    pub user_variables: BTreeMap<String, Value>,
    pub display_params: BTreeMap<String, String>,
}

impl LanguageState {
    pub fn from_open(open: &OpenOptions) -> Self {
        Self {
            schema: open.schema.clone(),
            ..Self::default()
        }
    }
}

/// Previous-statement observable counters and fault context (G12.A, D12).
#[derive(Debug, Clone, Default)]
pub struct LastResult {
    pub last_insert_id: u64,
    pub row_count: i64,
    pub warning_count: u32,
    pub last_fault: Option<FaultContext>,
}


