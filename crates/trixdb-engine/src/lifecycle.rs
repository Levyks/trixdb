//! Explicit session state split, transaction lifecycle state machine, and
//! deterministic pool reset contract (G12).

use std::collections::BTreeMap;

use trixdb_core::{DbError, Dialect, FaultContext, Value};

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
    pub date_format: Option<String>,
    pub timestamp_format: Option<String>,
    pub time_zone_minutes: i16,
    pub time_zone_region: Option<String>,
    pub session_params: BTreeMap<String, String>,
    pub routine_package: Option<String>,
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
            date_format: None,
            timestamp_format: None,
            time_zone_minutes: 0,
            time_zone_region: None,
            session_params: BTreeMap::new(),
            routine_package: None,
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
            date_format: None,
            timestamp_format: None,
            time_zone_minutes: 0,
            time_zone_region: None,
            session_params: BTreeMap::new(),
            routine_package: None,
        }
    }

    /// Validate construction options before a database or session is opened
    /// (G18.A/B). Defaults produced by [`Self::oracle`] and [`Self::mysql`]
    /// are valid; explicitly empty schemas, zero operator budgets, zero zone
    /// regions and out-of-range UTC offsets are refused instead of silently
    /// degrading.
    pub fn validate(&self) -> Result<(), DbError> {
        if self.schema.trim().is_empty() {
            return Err(DbError::TypeMismatch(
                "session schema must not be empty".into(),
            ));
        }
        if self.operator_budget_bytes == 0 {
            return Err(DbError::TypeMismatch(
                "session operator_budget_bytes must be nonzero".into(),
            ));
        }
        if !(-14 * 60..=14 * 60).contains(&self.time_zone_minutes) {
            return Err(DbError::TypeMismatch(format!(
                "session time zone offset {} minutes is out of range",
                self.time_zone_minutes
            )));
        }
        if let Some(region) = &self.time_zone_region
            && region.trim().is_empty()
        {
            return Err(DbError::TypeMismatch(
                "session time zone region must not be empty".into(),
            ));
        }
        Ok(())
    }

    /// Materialize the engine session configuration from validated options.
    pub fn to_session_config(&self) -> Result<trixdb_sql::SessionConfig, DbError> {
        self.validate()?;
        Ok(trixdb_sql::SessionConfig {
            dialect: self.dialect,
            schema: self.schema.clone(),
            user: self.user.clone(),
            date_format: self.date_format.clone(),
            timestamp_format: self.timestamp_format.clone(),
            time_zone_minutes: self.time_zone_minutes,
            time_zone_region: self.time_zone_region.clone(),
            session_params: self.session_params.clone(),
            empty_string_as_null: self.empty_string_as_null,
            autocommit: self.autocommit,
            last_insert_id: 0,
            row_count: -1,
            operator_budget_bytes: self.operator_budget_bytes,
            routine_package: self.routine_package.clone(),
        })
    }
}

impl From<trixdb_sql::SessionConfig> for OpenOptions {
    fn from(config: trixdb_sql::SessionConfig) -> Self {
        Self {
            dialect: config.dialect,
            schema: config.schema,
            user: config.user,
            empty_string_as_null: config.empty_string_as_null,
            autocommit: config.autocommit,
            read_only: false,
            operator_budget_bytes: config.operator_budget_bytes,
            date_format: config.date_format,
            timestamp_format: config.timestamp_format,
            time_zone_minutes: config.time_zone_minutes,
            time_zone_region: config.time_zone_region,
            session_params: config.session_params,
            routine_package: config.routine_package,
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


