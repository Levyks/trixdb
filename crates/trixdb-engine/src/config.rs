//! Session construction options and mutable runtime language state (G12.A).

use std::collections::BTreeMap;

pub use trixdb_catalog::CreationContext;
use trixdb_core::{DbError, Dialect, Value};
use trixdb_dialect_oracle::parameters::{display_parameter_default, is_display_parameter};
pub use trixdb_executor::spill::SpillPolicy;

/// Build a [`CreationContext`] from a session's language state or rebuild a
/// binding-only [`LanguageState`] from a persisted [`CreationContext`] (T3).
pub trait CreationContextExt {
    fn capture(config: &LanguageState) -> Self;
    /// For text whose value is stored or constrains stored data: every
    /// setting is the captured one.
    fn binding_config(&self) -> LanguageState;
    /// For defaults and views: the captured language and name scope, with the
    /// caller's identity, formats and time zone.
    fn caller_binding_config(&self, caller: &LanguageState) -> LanguageState;
}

impl CreationContextExt for CreationContext {
    fn capture(config: &LanguageState) -> Self {
        Self {
            dialect: config.dialect,
            schema: config.schema.clone(),
            empty_string_as_null: config.empty_string_as_null,
            settings: trixdb_catalog::BindSettings {
                date_format: config.date_format.clone(),
                timestamp_format: config.timestamp_format.clone(),
                time_zone_minutes: config.time_zone_minutes,
                time_zone_region: config.time_zone_region.clone(),
            },
            // The catalog stamps the owner when the record is persisted.
            owner_id: 0,
        }
    }

    fn binding_config(&self) -> LanguageState {
        let mut state = LanguageState::from_config(&SessionConfig {
            dialect: self.dialect,
            schema: self.schema.clone(),
            user: self.schema.clone(),
            empty_string_as_null: self.empty_string_as_null,
            autocommit: false,
            read_only: false,
            operator_budget_bytes: 1 << 30,
            spill: None,
        });
        state.date_format = self.settings.date_format.clone();
        state.timestamp_format = self.settings.timestamp_format.clone();
        state.time_zone_minutes = self.settings.time_zone_minutes;
        state.time_zone_region = self.settings.time_zone_region.clone();
        state
    }

    fn caller_binding_config(&self, caller: &LanguageState) -> LanguageState {
        LanguageState {
            user: caller.user.clone(),
            user_id: caller.user_id,
            date_format: caller.date_format.clone(),
            timestamp_format: caller.timestamp_format.clone(),
            time_zone_minutes: caller.time_zone_minutes,
            time_zone_region: caller.time_zone_region.clone(),
            display_params: caller.display_params.clone(),
            user_variables: caller.user_variables.clone(),
            system_variables: caller.system_variables.clone(),
            ..self.binding_config()
        }
    }
}

/// Immutable options a session is opened with and reset to (G12.A/D).
///
/// Mutable session values — current schema, zone, NLS formats, package
/// context, displayed session parameters, user/system variables, previous
/// result counters and autocommit — are owned by [`LanguageState`] on the
/// session, never by this public construction value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionConfig {
    pub dialect: Dialect,
    /// Initial schema used for unqualified object names.
    pub schema: String,
    /// The authenticated user. Empty means the schema the session opens with.
    pub user: String,
    /// Oracle-compatible normalization of `''` to SQL NULL.
    pub empty_string_as_null: bool,
    /// Initial value of the `SET autocommit` session setting.
    pub autocommit: bool,
    /// Refuse every statement that would change data or definitions. A host
    /// restriction: `Session::reset` keeps it.
    pub read_only: bool,
    /// Byte budget for one blocking operator's materialization. The estimate
    /// counts value payload bytes plus per-row overhead and is deliberately
    /// conservative.
    pub operator_budget_bytes: u64,
    /// Opt-in private spill policy; `None` fails blocking operators that
    /// exceed `operator_budget_bytes` with `ResourceExceeded`.
    pub spill: Option<SpillPolicy>,
}

/// Mutable per-session language, identity, display and previous-result state
/// (G12.A). It is the single owner of every field that used to live on the
/// public [`SessionConfig`] and is reset wholesale from the opening config.
#[derive(Debug, Clone, PartialEq)]
pub struct LanguageState {
    pub dialect: Dialect,
    /// Current schema used for unqualified object names.
    pub schema: String,
    /// Authenticated user name (`USER`).
    pub user: String,
    /// Stable catalog id of `user` (`UID`): the principal id of an
    /// authenticated session, else the registered namespace id, else 0.
    pub user_id: u64,
    /// `NLS_DATE_FORMAT` and `NLS_TIMESTAMP_FORMAT`, when altered.
    pub date_format: Option<String>,
    pub timestamp_format: Option<String>,
    /// The session time zone in minutes east of UTC.
    pub time_zone_minutes: i16,
    /// The IANA region name when the session zone is a named region.
    pub time_zone_region: Option<String>,
    /// Validated display-only `ALTER SESSION SET` parameters.
    pub display_params: BTreeMap<String, String>,
    /// Oracle-compatible normalization of `''` to SQL NULL.
    pub empty_string_as_null: bool,
    /// Whether each DML statement commits implicitly (`SET autocommit`).
    pub autocommit: bool,
    /// `LAST_INSERT_ID()`: first auto-increment key of the latest statement.
    pub last_insert_id: u64,
    /// `ROW_COUNT()`: rows the previous statement changed, `-1` after query.
    pub row_count: i64,
    /// SQL warning count reported in the next statement status.
    pub warning_count: u32,
    /// Byte budget for one blocking operator's materialization.
    pub operator_budget_bytes: u64,
    /// Opt-in private spill policy inherited from the opening session config.
    pub spill: Option<SpillPolicy>,
    /// Qualifier of the package whose member is running SQL.
    pub routine_package: Option<String>,
    /// MySQL user variables (`@name`), typed values keyed by upper-case name.
    pub user_variables: BTreeMap<String, Value>,
    /// MySQL system variables explicitly assigned with `SET @@name = value`.
    pub system_variables: BTreeMap<String, Value>,
}

impl crate::dialect::BindConfig for LanguageState {
    fn frontend(&self) -> &dyn crate::dialect::FrontendOps {
        crate::dialect::frontend_ops(self.dialect)
    }

    fn dialect(&self) -> Dialect {
        self.dialect
    }

    fn semantics(&self) -> trixdb_ir::dialect::DialectSemantics {
        LanguageState::semantics(self)
    }

    fn offset_at(&self, utc_micros: i64) -> i16 {
        LanguageState::offset_at(self, utc_micros)
    }

    fn time_zone_minutes(&self) -> i16 {
        self.time_zone_minutes
    }

    fn time_zone_region(&self) -> Option<&str> {
        self.time_zone_region.as_deref()
    }

    fn last_insert_id(&self) -> u64 {
        self.last_insert_id
    }

    fn row_count(&self) -> i64 {
        self.row_count
    }

    fn user(&self) -> &str {
        &self.user
    }

    fn user_id(&self) -> u64 {
        self.user_id
    }

    fn schema(&self) -> &str {
        &self.schema
    }

    fn empty_string_as_null(&self) -> bool {
        self.empty_string_as_null
    }

    fn operator_budget_bytes(&self) -> u64 {
        self.operator_budget_bytes
    }

    fn routine_package(&self) -> Option<&str> {
        self.routine_package.as_deref()
    }

    fn spill(&self) -> Option<trixdb_ir::SpillPolicy> {
        self.spill.clone()
    }

    fn system_variable(&self, name: &str) -> Result<Value, DbError> {
        LanguageState::system_variable(self, name)
    }

    fn user_variable(&self, name: &str) -> Value {
        LanguageState::user_variable(self, name)
    }

    fn user_variables(&self) -> &BTreeMap<String, Value> {
        &self.user_variables
    }

    fn system_variables(&self) -> &BTreeMap<String, Value> {
        &self.system_variables
    }

    fn display_params(&self) -> &BTreeMap<String, String> {
        &self.display_params
    }

    fn display_parameter(&self, name: &str) -> Option<&str> {
        LanguageState::display_parameter(self, name)
    }

    fn date_format(&self) -> Option<&str> {
        self.date_format.as_deref()
    }

    fn timestamp_format(&self) -> Option<&str> {
        self.timestamp_format.as_deref()
    }

    fn capture_creation(&self) -> trixdb_catalog::CreationContext {
        CreationContext::capture(self)
    }

    fn capture_runtime_frame(&self) -> trixdb_ir::RuntimeSlotFrame {
        LanguageState::capture_runtime_frame(self)
    }

    fn snapshot(&self) -> std::sync::Arc<dyn crate::dialect::BindConfig> {
        std::sync::Arc::new(self.clone())
    }

    fn view_binding(
        &self,
        creation: &trixdb_catalog::CreationContext,
    ) -> std::sync::Arc<dyn crate::dialect::BindConfig> {
        let mut state = self.clone();
        state.dialect = creation.dialect;
        state.schema = creation.schema.clone();
        state.empty_string_as_null = creation.empty_string_as_null;
        state.autocommit = false;
        state.last_insert_id = 0;
        state.row_count = -1;
        state.warning_count = 0;
        state.operator_budget_bytes = 1 << 30;
        state.spill = None;
        state.routine_package = None;
        std::sync::Arc::new(state)
    }

    fn caller_binding(
        &self,
        creation: &trixdb_catalog::CreationContext,
    ) -> std::sync::Arc<dyn crate::dialect::BindConfig> {
        let mut state = LanguageState::from_config(&SessionConfig {
            dialect: creation.dialect,
            schema: creation.schema.clone(),
            user: creation.schema.clone(),
            empty_string_as_null: creation.empty_string_as_null,
            autocommit: false,
            read_only: false,
            operator_budget_bytes: 1 << 30,
            spill: None,
        });
        state.date_format = creation.settings.date_format.clone();
        state.timestamp_format = creation.settings.timestamp_format.clone();
        state.time_zone_minutes = creation.settings.time_zone_minutes;
        state.time_zone_region = creation.settings.time_zone_region.clone();
        state.user = self.user.clone();
        state.user_id = self.user_id;
        state.date_format = self.date_format.clone();
        state.timestamp_format = self.timestamp_format.clone();
        state.time_zone_minutes = self.time_zone_minutes;
        state.time_zone_region = self.time_zone_region.clone();
        state.display_params = self.display_params.clone();
        state.user_variables = self.user_variables.clone();
        state.system_variables = self.system_variables.clone();
        std::sync::Arc::new(state)
    }

    fn with_dialect(&self, dialect: Dialect) -> std::sync::Arc<dyn crate::dialect::BindConfig> {
        let mut state = self.clone();
        state.dialect = dialect;
        std::sync::Arc::new(state)
    }

    fn scoped_config(
        &self,
        dialect: Option<Dialect>,
        empty_string_as_null: Option<bool>,
        schema: Option<&str>,
    ) -> std::sync::Arc<dyn crate::dialect::BindConfig> {
        let mut state = self.clone();
        if let Some(dialect) = dialect {
            state.dialect = dialect;
        }
        if let Some(empty) = empty_string_as_null {
            state.empty_string_as_null = empty;
        }
        if let Some(schema) = schema {
            state.schema = schema.to_string();
        }
        std::sync::Arc::new(state)
    }
}

impl trixdb_compiler_port::BindConfig for LanguageState {
    fn dialect(&self) -> Dialect {
        self.dialect
    }

    fn semantics(&self) -> trixdb_ir::dialect::DialectSemantics {
        LanguageState::semantics(self)
    }

    fn offset_at(&self, utc_micros: i64) -> i16 {
        LanguageState::offset_at(self, utc_micros)
    }

    fn time_zone_minutes(&self) -> i16 {
        self.time_zone_minutes
    }

    fn time_zone_region(&self) -> Option<&str> {
        self.time_zone_region.as_deref()
    }

    fn last_insert_id(&self) -> u64 {
        self.last_insert_id
    }

    fn row_count(&self) -> i64 {
        self.row_count
    }

    fn user(&self) -> &str {
        &self.user
    }

    fn user_id(&self) -> u64 {
        self.user_id
    }

    fn schema(&self) -> &str {
        &self.schema
    }

    fn empty_string_as_null(&self) -> bool {
        self.empty_string_as_null
    }

    fn operator_budget_bytes(&self) -> u64 {
        self.operator_budget_bytes
    }

    fn routine_package(&self) -> Option<&str> {
        self.routine_package.as_deref()
    }

    fn spill(&self) -> Option<trixdb_ir::SpillPolicy> {
        self.spill.clone()
    }

    fn system_variable(&self, name: &str) -> Result<Value, DbError> {
        LanguageState::system_variable(self, name)
    }

    fn user_variable(&self, name: &str) -> Value {
        LanguageState::user_variable(self, name)
    }

    fn user_variables(&self) -> &BTreeMap<String, Value> {
        &self.user_variables
    }

    fn system_variables(&self) -> &BTreeMap<String, Value> {
        &self.system_variables
    }

    fn display_params(&self) -> &BTreeMap<String, String> {
        &self.display_params
    }

    fn display_parameter(&self, name: &str) -> Option<&str> {
        LanguageState::display_parameter(self, name)
    }

    fn date_format(&self) -> Option<&str> {
        self.date_format.as_deref()
    }

    fn timestamp_format(&self) -> Option<&str> {
        self.timestamp_format.as_deref()
    }

    fn capture_creation(&self) -> trixdb_catalog::CreationContext {
        CreationContext::capture(self)
    }

    fn capture_runtime_frame(&self) -> trixdb_ir::RuntimeSlotFrame {
        LanguageState::capture_runtime_frame(self)
    }

    fn snapshot(&self) -> std::sync::Arc<dyn trixdb_compiler_port::BindConfig> {
        std::sync::Arc::new(self.clone())
    }

    fn view_binding(
        &self,
        creation: &trixdb_catalog::CreationContext,
    ) -> std::sync::Arc<dyn trixdb_compiler_port::BindConfig> {
        let mut state = self.clone();
        state.dialect = creation.dialect;
        state.schema = creation.schema.clone();
        state.empty_string_as_null = creation.empty_string_as_null;
        state.autocommit = false;
        state.last_insert_id = 0;
        state.row_count = -1;
        state.warning_count = 0;
        state.operator_budget_bytes = 1 << 30;
        state.spill = None;
        state.routine_package = None;
        std::sync::Arc::new(state)
    }

    fn caller_binding(
        &self,
        creation: &trixdb_catalog::CreationContext,
    ) -> std::sync::Arc<dyn trixdb_compiler_port::BindConfig> {
        let mut state = LanguageState::from_config(&SessionConfig {
            dialect: creation.dialect,
            schema: creation.schema.clone(),
            user: creation.schema.clone(),
            empty_string_as_null: creation.empty_string_as_null,
            autocommit: false,
            read_only: false,
            operator_budget_bytes: 1 << 30,
            spill: None,
        });
        state.date_format = creation.settings.date_format.clone();
        state.timestamp_format = creation.settings.timestamp_format.clone();
        state.time_zone_minutes = creation.settings.time_zone_minutes;
        state.time_zone_region = creation.settings.time_zone_region.clone();
        state.user = self.user.clone();
        state.user_id = self.user_id;
        state.date_format = self.date_format.clone();
        state.timestamp_format = self.timestamp_format.clone();
        state.time_zone_minutes = self.time_zone_minutes;
        state.time_zone_region = self.time_zone_region.clone();
        state.display_params = self.display_params.clone();
        state.user_variables = self.user_variables.clone();
        state.system_variables = self.system_variables.clone();
        std::sync::Arc::new(state)
    }

    fn with_dialect(
        &self,
        dialect: Dialect,
    ) -> std::sync::Arc<dyn trixdb_compiler_port::BindConfig> {
        let mut state = self.clone();
        state.dialect = dialect;
        std::sync::Arc::new(state)
    }

    fn scoped_config(
        &self,
        dialect: Option<Dialect>,
        empty_string_as_null: Option<bool>,
        schema: Option<&str>,
    ) -> std::sync::Arc<dyn trixdb_compiler_port::BindConfig> {
        let mut state = self.clone();
        if let Some(dialect) = dialect {
            state.dialect = dialect;
        }
        if let Some(empty) = empty_string_as_null {
            state.empty_string_as_null = empty;
        }
        if let Some(schema) = schema {
            state.schema = schema.to_string();
        }
        std::sync::Arc::new(state)
    }
}

impl LanguageState {
    /// One statement-boundary snapshot of dynamic session values. Prepared
    /// instantiation and nested trigger statements both call this so `USER`,
    /// `LAST_INSERT_ID` and the statement clock do not move mid-statement.
    pub fn capture_runtime_frame(&self) -> trixdb_ir::RuntimeSlotFrame {
        let user_id = i64::try_from(self.user_id).unwrap_or(i64::MAX);
        let session_time_zone = match &self.time_zone_region {
            Some(region) => region.clone(),
            None => {
                let minutes = self.time_zone_minutes;
                let sign = if minutes < 0 { '-' } else { '+' };
                let abs = minutes.unsigned_abs();
                format!("{sign}{:02}:{:02}", abs / 60, abs % 60)
            }
        };
        let mut user_variables = std::collections::HashMap::new();
        for (name, value) in &self.user_variables {
            if let Some(variable) = name.strip_prefix('@') {
                user_variables.insert(variable.to_string(), value.clone());
            }
        }
        let mut system_variables = std::collections::HashMap::new();
        for (name, value) in &self.system_variables {
            system_variables.insert(name.clone(), value.clone());
        }
        let clock_micros = trixdb_core::datetime::now_micros();
        trixdb_ir::RuntimeSlotFrame {
            user: self.user.clone(),
            user_id,
            current_schema: self.schema.clone(),
            clock_micros,
            session_time_zone,
            time_zone_minutes: self.time_zone_minutes,
            clock_offset_minutes: self.offset_at(clock_micros),
            last_insert_id: i64::try_from(self.last_insert_id).unwrap_or(i64::MAX),
            previous_row_count: self.row_count,
            user_variables,
            system_variables,
        }
    }

    /// The value of the system variable `name` (upper-case, without `@@`).
    pub fn system_variable(&self, name: &str) -> Result<Value, DbError> {
        trixdb_dialect_mysql::variables::system_variable(
            &trixdb_dialect_mysql::variables::SessionValues {
                assigned: &self.system_variables,
                autocommit: self.autocommit,
                last_insert_id: self.last_insert_id,
            },
            name,
        )
    }

    /// The frontend this state speaks.
    pub fn frontend(&self) -> &'static dyn crate::dialect::FrontendOps {
        crate::dialect::frontend_ops(self.dialect)
    }

    /// The semantics of the frontend this state speaks.
    pub fn semantics(&self) -> trixdb_ir::dialect::DialectSemantics {
        crate::dialect::semantics_for(self.dialect)
    }

    /// Runtime state the session starts with for `config`.
    pub fn from_config(config: &SessionConfig) -> Self {
        Self {
            dialect: config.dialect,
            schema: config.schema.clone(),
            user: config.user.clone(),
            user_id: 0,
            date_format: None,
            timestamp_format: None,
            time_zone_minutes: 0,
            time_zone_region: None,
            display_params: BTreeMap::new(),
            empty_string_as_null: config.empty_string_as_null,
            autocommit: config.autocommit,
            last_insert_id: 0,
            row_count: -1,
            warning_count: 0,
            operator_budget_bytes: config.operator_budget_bytes,
            spill: config.spill.clone(),
            routine_package: None,
            user_variables: BTreeMap::new(),
            system_variables: BTreeMap::new(),
        }
    }

    pub fn oracle() -> Self {
        Self::from_config(&SessionConfig::oracle())
    }

    pub fn mysql() -> Self {
        Self::from_config(&SessionConfig::mysql())
    }

    /// The session zone's offset at `utc_micros`, following DST for regions.
    pub fn offset_at(&self, utc_micros: i64) -> i16 {
        self.time_zone_region
            .as_deref()
            .and_then(|region| trixdb_ir::zone::region_offset_minutes(region, utc_micros))
            .unwrap_or(self.time_zone_minutes)
    }

    /// Record one validated display-only session parameter.
    pub fn set_display_parameter(&mut self, name: &str, value: &str) -> Result<(), DbError> {
        if !is_display_parameter(name) {
            return Err(DbError::Unsupported(format!(
                "ALTER SESSION SET {name} is not supported"
            )));
        }
        self.display_params
            .insert(name.to_string(), value.to_string());
        Ok(())
    }

    /// A recorded display parameter, else its registered default.
    pub fn display_parameter(&self, name: &str) -> Option<&str> {
        self.display_params
            .get(name)
            .map(String::as_str)
            .or_else(|| display_parameter_default(name))
    }

    /// Store a typed MySQL user variable; `name` may carry its leading `@`.
    pub fn set_user_variable(&mut self, name: &str, value: Value) {
        let key = format!("@{}", name.trim_start_matches('@').to_uppercase());
        self.user_variables.insert(key, value);
    }

    /// Read a typed MySQL user variable, `NULL` when never assigned.
    pub fn user_variable(&self, name: &str) -> Value {
        let key = format!("@{}", name.trim_start_matches('@').to_uppercase());
        self.user_variables
            .get(&key)
            .cloned()
            .unwrap_or(Value::Null)
    }

    /// Assign a typed MySQL system variable (upper-case without `@@`).
    pub fn set_system_variable(&mut self, name: &str, value: Value) {
        let key = name
            .trim_start_matches("@@")
            .rsplit('.')
            .next()
            .unwrap_or(name)
            .to_uppercase();
        self.system_variables.insert(key, value);
    }
}

impl SessionConfig {
    pub fn oracle() -> Self {
        Self {
            dialect: Dialect::Oracle,
            schema: "DEFAULT".to_string(),
            user: String::new(),
            empty_string_as_null: trixdb_dialect_oracle::SEMANTICS.empty_string_as_null,
            autocommit: false,
            read_only: false,
            operator_budget_bytes: 1 << 30,
            spill: None,
        }
    }

    pub fn mysql() -> Self {
        Self {
            dialect: Dialect::MySql,
            schema: "DEFAULT".to_string(),
            user: String::new(),
            empty_string_as_null: trixdb_dialect_mysql::SEMANTICS.empty_string_as_null,
            autocommit: true,
            read_only: false,
            operator_budget_bytes: 1 << 30,
            spill: None,
        }
    }

    /// Refuse options that would silently degrade a session (G18.A/B).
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
        if let Some(spill) = &self.spill
            && let Err(error) = spill.validate()
        {
            return Err(DbError::TypeMismatch(format!(
                "session spill policy: {error}"
            )));
        }
        Ok(())
    }
}

/// Engine-wide background maintenance configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineOptions {
    /// Interval for the automatic interval-partition retention janitor.
    pub retention_janitor_interval: Option<std::time::Duration>,
    /// Durability for ordinary persistent redb commits.
    pub redb_durability: trixdb_storage::RedbDurability,
    /// Explicit persistent storage layout. `None` (the default) opens an
    /// existing store in its persisted, validated layout and creates a new
    /// store in the default single-file layout. `Some(layout)` creates a new
    /// store in that layout or requires an existing store to match exactly;
    /// mismatches are refused and existing stores are never converted
    /// implicitly.
    pub storage_layout: Option<trixdb_storage::StorageLayout>,
    /// Maximum guard entries tracked while building a unique index (K3.4).
    pub unique_build_budget: usize,
}

impl Default for EngineOptions {
    fn default() -> Self {
        Self {
            retention_janitor_interval: Some(std::time::Duration::from_secs(60)),
            redb_durability: trixdb_storage::RedbDurability::Immediate,
            storage_layout: None,
            unique_build_budget: 1_000_000,
        }
    }
}
