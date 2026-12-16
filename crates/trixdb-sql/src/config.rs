//! Session construction options and mutable runtime language state (G12.A).

use std::collections::BTreeMap;

use trixdb_core::{Dialect, DbError, Value};
pub use trixdb_catalog::CreationContext;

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
            date_format: caller.date_format.clone(),
            timestamp_format: caller.timestamp_format.clone(),
            time_zone_minutes: caller.time_zone_minutes,
            time_zone_region: caller.time_zone_region.clone(),
            display_params: caller.display_params.clone(),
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
}

/// Separately validated registry of recorded-only `ALTER SESSION` display
/// parameters. Unknown parameters are refused by `ALTER SESSION` parsing and
/// again by [`LanguageState::set_display_parameter`]; this registry is the
/// only way the values are reflected through `NLS_SESSION_PARAMETERS`.
pub const DISPLAY_PARAMETER_DEFAULTS: &[(&str, &str)] = &[
    ("NLS_LANGUAGE", "AMERICAN"),
    ("NLS_TERRITORY", "AMERICA"),
    ("NLS_CURRENCY", "$"),
    ("NLS_NUMERIC_CHARACTERS", ".,"),
    ("NLS_SORT", "BINARY"),
    ("NLS_COMP", "BINARY"),
    ("NLS_CALENDAR", "GREGORIAN"),
    ("NLS_LENGTH_SEMANTICS", "BYTE"),
    ("NLS_TIMESTAMP_TZ_FORMAT", "YYYY-MM-DD HH24:MI:SS.FF TZH:TZM"),
    ("SQL_TRACE", "FALSE"),
    ("STATISTICS_LEVEL", "TYPICAL"),
    ("OPTIMIZER_MODE", "ALL_ROWS"),
    ("CURSOR_SHARING", "EXACT"),
    ("TRACEFILE_IDENTIFIER", ""),
    ("TIMED_STATISTICS", "FALSE"),
    ("RECYCLEBIN", "OFF"),
    ("PLSQL_WARNINGS", "DISABLE:ALL"),
    ("PLSQL_OPTIMIZE_LEVEL", "2"),
    ("SKIP_UNUSABLE_INDEXES", "FALSE"),
];

/// Whether `name` belongs to the validated display-only registry.
pub fn is_display_parameter(name: &str) -> bool {
    name.starts_with("NLS_")
        && name.len() > 4
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        || DISPLAY_PARAMETER_DEFAULTS
            .iter()
            .any(|(known, _)| *known == name)
}

/// The registered default of a display parameter, when one is documented.
pub fn display_parameter_default(name: &str) -> Option<&'static str> {
    DISPLAY_PARAMETER_DEFAULTS
        .iter()
        .find_map(|(known, default)| (*known == name).then_some(*default))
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
    /// Qualifier of the package whose member is running SQL.
    pub routine_package: Option<String>,
    /// MySQL user variables (`@name`), typed values keyed by upper-case name.
    pub user_variables: BTreeMap<String, Value>,
    /// MySQL system variables explicitly assigned with `SET @@name = value`.
    pub system_variables: BTreeMap<String, Value>,
}

impl LanguageState {
    /// Runtime state the session starts with for `config`.
    pub fn from_config(config: &SessionConfig) -> Self {
        Self {
            dialect: config.dialect,
            schema: config.schema.clone(),
            user: config.user.clone(),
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
            .and_then(|region| region_offset_minutes(region, utc_micros))
            .unwrap_or(self.time_zone_minutes)
    }

    /// Record one validated display-only session parameter.
    pub fn set_display_parameter(&mut self, name: &str, value: &str) -> Result<(), DbError> {
        if !is_display_parameter(name) {
            return Err(DbError::Unsupported(format!(
                "ALTER SESSION SET {name} is not supported"
            )));
        }
        self.display_params.insert(name.to_string(), value.to_string());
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
        self.user_variables.get(&key).cloned().unwrap_or(Value::Null)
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

/// The offset in minutes east of UTC that the IANA region `name` has at
/// `utc_micros`, or `None` for an unknown region.
pub fn region_offset_minutes(name: &str, utc_micros: i64) -> Option<i16> {
    use chrono::{Offset, TimeZone};
    let zone: chrono_tz::Tz = name.parse().ok()?;
    let instant = chrono::DateTime::from_timestamp_micros(utc_micros)?;
    let seconds = zone.offset_from_utc_datetime(&instant.naive_utc()).fix().local_minus_utc();
    i16::try_from(seconds / 60).ok()
}

impl SessionConfig {
    pub fn oracle() -> Self {
        Self {
            dialect: Dialect::Oracle,
            schema: "DEFAULT".to_string(),
            user: String::new(),
            empty_string_as_null: true,
            autocommit: false,
            read_only: false,
            operator_budget_bytes: 1 << 30,
        }
    }

    pub fn mysql() -> Self {
        Self {
            dialect: Dialect::MySql,
            schema: "DEFAULT".to_string(),
            user: String::new(),
            empty_string_as_null: false,
            autocommit: true,
            read_only: false,
            operator_budget_bytes: 1 << 30,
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
    /// Maximum guard entries tracked while building a unique index (K3.4).
    pub unique_build_budget: usize,
}

impl Default for EngineOptions {
    fn default() -> Self {
        Self {
            retention_janitor_interval: Some(std::time::Duration::from_secs(60)),
            redb_durability: trixdb_storage::RedbDurability::Immediate,
            unique_build_budget: 1_000_000,
        }
    }
}
