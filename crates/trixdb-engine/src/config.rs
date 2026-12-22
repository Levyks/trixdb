//! Session construction options and mutable runtime language state (G12.A).

use std::collections::BTreeMap;
use std::sync::Arc;

pub use trixdb_catalog::CreationContext;
use trixdb_core::{DbError, Dialect, Value};
pub use trixdb_executor::spill::SpillPolicy;
use trixdb_ir::mysql::{Diagnostics, Env, Ty, UserVariables, Zone};

use crate::variables::{Consequence, Globals, Variables};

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
            strict_vendor: config.strict_vendor,
            release: config.release,
            settings: trixdb_catalog::BindSettings {
                date_format: config.date_format.clone(),
                timestamp_format: config.timestamp_format.clone(),
                time_zone_minutes: config.time_zone_minutes,
                time_zone_region: config.time_zone_region.clone(),
            },
            mysql: config.mysql_language(),
            // The catalog stamps the owner when the record is persisted.
            owner_id: 0,
        }
    }

    fn binding_config(&self) -> LanguageState {
        let mut state = LanguageState::from_config(&SessionConfig {
            dialect: self.dialect,
            schema: self.schema.clone(),
            schema_selected: true,
            user: self.schema.clone(),
            empty_string_as_null: self.empty_string_as_null,
            autocommit: false,
            read_only: false,
            strict_vendor: self.strict_vendor,
            release: self.release,
            operator_budget_bytes: 1 << 30,
            spill: None,
        });
        state.date_format = self.settings.date_format.clone();
        state.timestamp_format = self.settings.timestamp_format.clone();
        state.time_zone_minutes = self.settings.time_zone_minutes;
        state.time_zone_region = self.settings.time_zone_region.clone();
        state
            .variables
            .set_language(self.mysql.modes, self.mysql.collation);
        state
    }

    fn caller_binding_config(&self, caller: &LanguageState) -> LanguageState {
        LanguageState {
            frame_text: FrameText::default(),
            named_locks: caller.named_locks.clone(),
            user: caller.user.clone(),
            user_id: caller.user_id,
            date_format: caller.date_format.clone(),
            timestamp_format: caller.timestamp_format.clone(),
            time_zone_minutes: caller.time_zone_minutes,
            time_zone_region: caller.time_zone_region.clone(),
            display_params: caller.display_params.clone(),
            user_variables: Arc::clone(&caller.user_variables),
            diagnostics: Arc::clone(&caller.diagnostics),
            connection_id: caller.connection_id,
            variables: {
                let mut variables = caller.variables.clone();
                variables.set_language(self.mysql.modes, self.mysql.collation);
                variables
            },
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
    /// The host names `schema` as its database even if it is the default one,
    /// so `DATABASE()` answers it from the start.
    pub schema_selected: bool,
    /// The authenticated user. Empty means the schema the session opens with.
    pub user: String,
    /// Oracle-compatible normalization of `''` to SQL NULL.
    pub empty_string_as_null: bool,
    /// Initial value of the `SET autocommit` session setting.
    pub autocommit: bool,
    /// Refuse every statement that would change data or definitions. A host
    /// restriction: `Session::reset` keeps it.
    pub read_only: bool,
    /// Reject TrixDB extensions to the vendor SQL dialect.
    pub strict_vendor: bool,
    /// The vendor release whose language the session speaks. The newest one
    /// unless the host chooses otherwise.
    pub release: trixdb_core::Release,
    /// Byte budget for one blocking operator's materialization. The estimate
    /// counts value payload bytes plus per-row overhead and is deliberately
    /// conservative.
    pub operator_budget_bytes: u64,
    /// Opt-in private spill policy; `None` fails blocking operators that
    /// exceed `operator_budget_bytes` with `ResourceExceeded`.
    pub spill: Option<SpillPolicy>,
}

/// The text of the last runtime frames, shared with the next one while it is
/// unchanged. Not part of the state's value: equal states may differ here.
#[derive(Default)]
pub(crate) struct FrameText(std::sync::Mutex<[Option<Arc<str>>; 3]>);

impl Clone for FrameText {
    fn clone(&self) -> Self {
        Self(std::sync::Mutex::new(self.cached().clone()))
    }
}

impl PartialEq for FrameText {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl std::fmt::Debug for FrameText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FrameText")
    }
}

impl FrameText {
    const USER: usize = 0;
    const SCHEMA: usize = 1;
    const ZONE: usize = 2;

    fn cached(&self) -> std::sync::MutexGuard<'_, [Option<Arc<str>>; 3]> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn share(&self, slot: usize, text: &str) -> Arc<str> {
        let mut cached = self.cached();
        match &cached[slot] {
            Some(shared) if **shared == *text => Arc::clone(shared),
            _ => {
                let shared: Arc<str> = Arc::from(text);
                cached[slot] = Some(Arc::clone(&shared));
                shared
            }
        }
    }
}

/// Mutable per-session language, identity, display and previous-result state
/// (G12.A). It is the single owner of every field that used to live on the
/// public [`SessionConfig`] and is reset wholesale from the opening config.
#[derive(Debug, Clone, PartialEq)]
pub struct LanguageState {
    pub(crate) named_locks: trixdb_ir::mysql::NamedLocks,
    pub(crate) frame_text: FrameText,
    pub dialect: Dialect,
    pub strict_vendor: bool,
    /// The vendor release whose language the session speaks.
    pub release: trixdb_core::Release,
    /// Current schema used for unqualified object names.
    pub schema: String,
    /// Whether the client chose `schema`. A session opened on the default
    /// namespace has none selected until `USE` names one.
    pub schema_selected: bool,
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
    /// `FOUND_ROWS()`.
    pub found_rows: i64,
    /// `CONNECTION_ID()`.
    pub connection_id: u64,
    /// The conditions of the current statement, which stay until another
    /// statement that can raise some begins.
    pub diagnostics: Arc<Diagnostics>,
    /// Byte budget for one blocking operator's materialization.
    pub operator_budget_bytes: u64,
    /// Opt-in private spill policy inherited from the opening session config.
    pub spill: Option<SpillPolicy>,
    /// Qualifier of the package whose member is running SQL.
    pub routine_package: Option<String>,
    /// MySQL user variables (`@name`), shared by every scope of the session.
    pub user_variables: Arc<UserVariables>,
    /// Oracle package-level variables, per session and reset with it.
    pub package_state: Arc<trixdb_compiler_port::PackageState>,
    /// MySQL system variables.
    pub variables: Variables,
}

impl trixdb_compiler_port::BindConfig for LanguageState {
    fn dialect(&self) -> Dialect {
        self.dialect
    }

    fn strict_vendor(&self) -> bool {
        self.strict_vendor
    }

    fn release(&self) -> trixdb_core::Release {
        self.release
    }

    fn semantics(&self) -> trixdb_ir::dialect::DialectSemantics {
        LanguageState::semantics(self)
    }

    fn mysql(&self) -> &trixdb_ir::mysql::Settings {
        self.variables.settings()
    }

    fn user_variables(&self) -> &Arc<UserVariables> {
        &self.user_variables
    }

    fn diagnostics(&self) -> &Arc<Diagnostics> {
        &self.diagnostics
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

    fn selected_schema(&self) -> Option<&str> {
        self.schema_selected.then_some(self.schema.as_str())
    }

    fn last_insert_id(&self) -> u64 {
        self.diagnostics.insert_id().unwrap_or(self.last_insert_id)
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

    fn system_variables(&self, global: bool) -> Vec<(String, String)> {
        self.variables.list(global)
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

    fn mysql_env_at(&self, clock: i64) -> Option<std::sync::Arc<trixdb_ir::mysql::Env>> {
        (self.dialect == Dialect::MySql).then(|| LanguageState::mysql_env(self, clock))
    }

    fn snapshot(&self) -> std::sync::Arc<dyn trixdb_compiler_port::BindConfig> {
        std::sync::Arc::new(self.clone())
    }

    fn package_state(&self) -> Option<std::sync::Arc<trixdb_compiler_port::PackageState>> {
        Some(std::sync::Arc::clone(&self.package_state))
    }

    fn view_binding(
        &self,
        creation: &trixdb_catalog::CreationContext,
    ) -> std::sync::Arc<dyn trixdb_compiler_port::BindConfig> {
        let mut state = self.clone();
        state.set_definition_language(creation.language());
        state.schema = creation.schema.clone();
        state.autocommit = false;
        state.last_insert_id = 0;
        state.row_count = -1;
        state.operator_budget_bytes = 1 << 30;
        state.spill = None;
        state.routine_package = None;
        std::sync::Arc::new(state)
    }

    fn caller_binding(
        &self,
        creation: &trixdb_catalog::CreationContext,
    ) -> std::sync::Arc<dyn trixdb_compiler_port::BindConfig> {
        std::sync::Arc::new(creation.caller_binding_config(self))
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
        language: Option<trixdb_catalog::DefinitionLanguage>,
        schema: Option<&str>,
    ) -> std::sync::Arc<dyn trixdb_compiler_port::BindConfig> {
        let mut state = self.clone();
        if let Some(language) = language {
            state.set_definition_language(language);
        }
        if let Some(schema) = schema {
            state.schema = schema.to_string();
        }
        std::sync::Arc::new(state)
    }
}

impl LanguageState {
    pub(crate) fn set_definition_language(&mut self, language: trixdb_catalog::DefinitionLanguage) {
        self.dialect = language.dialect;
        self.empty_string_as_null = language.empty_string_as_null;
        self.strict_vendor = language.strict_vendor;
        self.release = language.release;
        self.variables
            .set_language(language.mysql.modes, language.mysql.collation);
    }

    pub(crate) fn mysql_language(&self) -> trixdb_catalog::MySqlLanguage {
        let settings = self.variables.settings();
        trixdb_catalog::MySqlLanguage {
            modes: settings.modes,
            collation: settings.connection_collation,
            client: settings.client.default_collation(),
        }
    }

    /// What expressions of a MySQL statement that starts at `clock` read.
    fn mysql_env(&self, clock: i64) -> Arc<Env> {
        let zone = match &self.time_zone_region {
            Some(region) => Zone::Region(region.clone()),
            None => Zone::Offset(self.time_zone_minutes),
        };
        let mut env = Env::new(
            Arc::clone(self.variables.settings()),
            zone,
            clock,
            Arc::clone(&self.diagnostics),
            Arc::clone(&self.user_variables),
        );
        env.named_locks = self.named_locks.clone();
        Arc::new(env)
    }

    /// Start a diagnostics area for a new statement.
    pub fn clear_diagnostics(&mut self) {
        // A streaming query may evaluate `LAST_INSERT_ID(expr)` while its
        // rows are fetched, after the statement boundary already settled.
        if let Some(id) = self.diagnostics.insert_id() {
            self.last_insert_id = id;
        }
        let fresh = Diagnostics::new(self.variables.settings().limits);
        // Reset in place unless a streaming cursor still shares the area.
        match Arc::get_mut(&mut self.diagnostics) {
            Some(diagnostics) => *diagnostics = fresh,
            None => self.diagnostics = Arc::new(fresh),
        }
    }

    /// One statement-boundary snapshot of dynamic session values. Prepared
    /// instantiation and nested trigger statements both call this so `USER`,
    /// `LAST_INSERT_ID` and the statement clock do not move mid-statement.
    pub fn capture_runtime_frame(&self) -> trixdb_ir::RuntimeSlotFrame {
        let user_id = i64::try_from(self.user_id).unwrap_or(i64::MAX);
        let text = &self.frame_text;
        let session_time_zone = match &self.time_zone_region {
            Some(region) => text.share(FrameText::ZONE, region),
            None => {
                let minutes = self.time_zone_minutes;
                let abs = minutes.unsigned_abs();
                let (hours, minutes_part) = ((abs / 60) as u8, (abs % 60) as u8);
                let offset = [
                    if minutes < 0 { b'-' } else { b'+' },
                    b'0' + hours / 10 % 10,
                    b'0' + hours % 10,
                    b':',
                    b'0' + minutes_part / 10,
                    b'0' + minutes_part % 10,
                ];
                let offset = std::str::from_utf8(&offset).expect("ASCII offset");
                text.share(FrameText::ZONE, offset)
            }
        };
        let clock_micros = match (self.dialect, self.variables.clock()) {
            (Dialect::MySql, Some(fixed)) => fixed,
            _ => trixdb_core::datetime::now_micros(),
        };
        trixdb_ir::RuntimeSlotFrame {
            user: text.share(FrameText::USER, &self.user),
            user_id,
            current_schema: text.share(FrameText::SCHEMA, &self.schema),
            clock_micros,
            session_time_zone,
            time_zone_minutes: self.time_zone_minutes,
            clock_offset_minutes: self.offset_at(clock_micros),
            last_insert_id: i64::try_from(
                self.diagnostics.insert_id().unwrap_or(self.last_insert_id),
            )
            .unwrap_or(i64::MAX),
            previous_row_count: self.row_count,
            found_rows: self.found_rows,
            connection_id: i64::try_from(self.connection_id).unwrap_or(i64::MAX),
            env: (self.dialect == Dialect::MySql).then(|| self.mysql_env(clock_micros)),
        }
    }

    /// The value of the system variable `name` (without `@@`).
    pub fn system_variable(&self, name: &str) -> Result<Value, DbError> {
        Ok(match name.to_ascii_lowercase().as_str() {
            "autocommit" | "session.autocommit" | "local.autocommit" => {
                Value::Int64(i64::from(self.autocommit))
            }
            "last_insert_id" | "identity" => {
                Value::Int64(i64::try_from(self.last_insert_id).unwrap_or(i64::MAX))
            }
            "warning_count" => Value::Int64(self.diagnostics.total() as i64),
            "error_count" => Value::Int64(self.diagnostics.errors() as i64),
            "pseudo_thread_id" => Value::Int64(self.connection_id as i64),
            _ => self.variables.read(name)?,
        })
    }

    /// How long this session's statements wait for a lock: MySQL's
    /// `innodb_lock_wait_timeout`. `None` keeps the engine's own limit.
    pub fn lock_wait(&self) -> Option<std::time::Duration> {
        if !self.semantics().explicit_transactions {
            return None;
        }
        match self.variables.read_lowercase("innodb_lock_wait_timeout") {
            Ok(Value::Int64(seconds)) => u64::try_from(seconds)
                .ok()
                .map(std::time::Duration::from_secs),
            _ => None,
        }
    }

    /// The series generated keys are taken from; `None` is every integer. An
    /// offset past the increment counts as none, as in InnoDB.
    pub fn key_series(&self) -> Option<(i64, i64)> {
        let settings = self.variables.settings();
        let increment = settings.auto_increment_increment;
        let offset = settings.auto_increment_offset;
        let offset = if offset > increment { 1 } else { offset };
        (increment > 1).then_some((increment, offset))
    }

    /// The semantics of the frontend this state speaks.
    pub fn semantics(&self) -> trixdb_ir::dialect::DialectSemantics {
        crate::dialect::semantics_for(self.dialect).at(self.release)
    }

    /// What the session's statements parse as.
    pub fn source_language(&self) -> trixdb_core::Language {
        trixdb_core::Language {
            dialect: self.dialect,
            release: self.release,
            modes: self.variables.settings().modes,
        }
    }

    /// Runtime state the session starts with for `config`.
    pub fn from_config(config: &SessionConfig) -> Self {
        Self {
            named_locks: Default::default(),
            frame_text: FrameText::default(),
            dialect: config.dialect,
            strict_vendor: config.strict_vendor,
            release: config.release,
            schema: config.schema.clone(),
            schema_selected: config.schema_selected || config.schema != "DEFAULT",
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
            found_rows: 0,
            connection_id: 0,
            diagnostics: Arc::default(),
            operator_budget_bytes: config.operator_budget_bytes,
            spill: config.spill.clone(),
            routine_package: None,
            user_variables: Arc::default(),
            package_state: Arc::default(),
            variables: Variables::default(),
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
        if !trixdb_compiler_port::policy::is_display_parameter(name) {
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
            .or_else(|| trixdb_compiler_port::policy::display_parameter_default(name))
    }

    /// Assign the MySQL user variable `name`.
    pub fn set_user_variable(&mut self, name: &str, value: Value) {
        let ty = Ty::of_value(&value);
        self.user_variables.set(name, value, ty);
    }

    /// Assign the MySQL user variable `name` with a declared source type.
    pub fn set_user_variable_typed(&mut self, name: &str, value: Value, ty: Ty) {
        self.user_variables.set(name, value, ty);
    }

    /// Start with the global values of the MySQL variables.
    /// Returns the transaction isolation they set.
    pub fn inherit(&mut self, globals: &Arc<Globals>) -> Option<trixdb_core::IsolationLevel> {
        let (variables, consequences) = Variables::new(Arc::clone(globals));
        self.variables = variables;
        let mut isolation = None;
        for consequence in consequences {
            match consequence {
                Consequence::TimeZone(zone) => self.set_zone(zone),
                Consequence::Isolation(level) => isolation = Some(level),
                Consequence::Autocommit(enabled) => self.autocommit = enabled,
                Consequence::None | Consequence::InsertId(_) | Consequence::ReadOnly(_) => {}
            }
        }
        isolation
    }

    pub(crate) fn set_zone(&mut self, zone: Zone) {
        (self.time_zone_minutes, self.time_zone_region) = match zone {
            Zone::Offset(minutes) => (minutes, None),
            Zone::Region(name) => (0, Some(name)),
        };
    }
}

impl SessionConfig {
    pub fn oracle() -> Self {
        Self {
            dialect: Dialect::Oracle,
            schema: "DEFAULT".to_string(),
            schema_selected: false,
            user: String::new(),
            empty_string_as_null: trixdb_ir::dialect::ORACLE_SEMANTICS.empty_string_as_null,
            autocommit: false,
            read_only: false,
            strict_vendor: false,
            release: trixdb_core::Release::default(),
            operator_budget_bytes: 1 << 30,
            spill: None,
        }
    }

    pub fn mysql() -> Self {
        Self {
            dialect: Dialect::MySql,
            schema: "DEFAULT".to_string(),
            schema_selected: false,
            user: String::new(),
            empty_string_as_null: trixdb_ir::dialect::MYSQL_SEMANTICS.empty_string_as_null,
            autocommit: true,
            read_only: false,
            strict_vendor: false,
            release: trixdb_core::Release::default(),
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
    /// Bytes of pages that each open file keeps in memory. An in-memory
    /// database has none.
    pub page_cache_bytes: usize,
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

impl EngineOptions {
    #[cfg(feature = "redb")]
    pub(crate) fn store(&self) -> trixdb_storage::StoreOptions {
        trixdb_storage::StoreOptions {
            durability: self.redb_durability,
            page_cache_bytes: self.page_cache_bytes,
        }
    }
}

impl Default for EngineOptions {
    fn default() -> Self {
        Self {
            retention_janitor_interval: Some(std::time::Duration::from_secs(60)),
            redb_durability: trixdb_storage::RedbDurability::Immediate,
            page_cache_bytes: trixdb_storage::DEFAULT_PAGE_CACHE_BYTES,
            storage_layout: None,
            unique_build_budget: 1_000_000,
        }
    }
}
