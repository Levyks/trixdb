//! Session dialect configuration.

/// SQL dialect mode for a session.
///
/// Oracle is the fully supported mode. `MySql` is reserved for the future
/// network adapter and currently only selects parser/identifier defaults; it
/// does not imply MySQL wire-protocol support.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Dialect {
    Oracle,
    MySql,
}

impl Dialect {
    /// Default ORDER BY NULL placement when the statement does not say
    /// NULLS FIRST/LAST explicitly (D3.4). Oracle sorts NULLs as the largest
    /// value — last ascending, first descending — while MySQL treats them as
    /// smaller than every value — first ascending, last descending. This is
    /// a positional rule resolved once at plan time, never a comparison
    /// property, so it is not itself reversed by DESC.
    pub fn default_nulls_first(self, desc: bool) -> bool {
        match self {
            Dialect::Oracle => desc,
            Dialect::MySql => !desc,
        }
    }
}

/// The language context under which a stored object was created (D3.5).
/// Persisted with views and tables so stored expressions — view query text
/// and column defaults — always re-parse and re-bind under their definition
/// context rather than silently adopting the caller's dialect, schema or
/// empty-string policy. Collation and conversion policy are not separate
/// knobs in the current subset; the dialect field carries the whole
/// language decision, and extending this struct is a catalog-format
/// version decision owned by K1.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CreationContext {
    pub dialect: Dialect,
    pub schema: String,
    pub empty_string_as_null: bool,
}

impl CreationContext {
    pub fn capture(config: &SessionConfig) -> Self {
        Self {
            dialect: config.dialect,
            schema: config.schema.clone(),
            empty_string_as_null: config.empty_string_as_null,
        }
    }

    /// Rebuild the session-equivalent configuration for re-binding stored
    /// expressions. Caller authorization and transaction behavior stay with
    /// the calling session; only the language context comes from here.
    pub fn binding_config(&self) -> SessionConfig {
        SessionConfig {
            dialect: self.dialect,
            schema: self.schema.clone(),
            user: self.schema.clone(),
            date_format: None,
            timestamp_format: None,
            time_zone_minutes: 0,
            time_zone_region: None,
            session_params: std::collections::BTreeMap::new(),
            empty_string_as_null: self.empty_string_as_null,
            autocommit: false,
            last_insert_id: 0,
            row_count: -1,
            // CreationContext is language-only; rebinding stored expressions
            // uses the stock operator budget.
            operator_budget_bytes: 1 << 30,
            routine_package: None,
        }
    }
}

/// Per-session behavior knobs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionConfig {
    pub dialect: Dialect,
    /// Default schema used for unqualified object names.
    pub schema: String,
    /// The authenticated user. Empty means the schema the session opens with.
    pub user: String,
    /// `NLS_DATE_FORMAT` and `NLS_TIMESTAMP_FORMAT`, when altered.
    pub date_format: Option<String>,
    pub timestamp_format: Option<String>,
    /// The session time zone in minutes east of UTC.
    pub time_zone_minutes: i16,
    /// The IANA region name when the session zone is a named region; the
    /// offset then varies with the instant (see [`Self::offset_at`]).
    pub time_zone_region: Option<String>,
    /// `ALTER SESSION SET` parameters this engine records without acting on
    /// (NLS names and tuning/tracing switches), keyed by upper-case name.
    /// They are only reflected back through `NLS_SESSION_PARAMETERS`.
    pub session_params: std::collections::BTreeMap<String, String>,
    /// Oracle-compatible normalization of `''` to SQL NULL.
    pub empty_string_as_null: bool,
    /// Whether each DML statement commits implicitly.
    pub autocommit: bool,
    /// `LAST_INSERT_ID()`: the first key `AUTO_INCREMENT` generated in the
    /// latest statement that generated one.
    pub last_insert_id: u64,
    /// `ROW_COUNT()`: rows the previous statement changed, `-1` after a query.
    pub row_count: i64,
    /// Byte budget for one blocking operator's materialization — sort input,
    /// hash-join build side, hash aggregate or distinct workspace. Blocking
    /// operators may need their full input; exceeding the budget fails the
    /// statement with an explicit resource error rather than exhausting
    /// memory, until spilling is implemented. The estimate counts value
    /// payload bytes plus per-row overhead and is deliberately conservative.
    pub operator_budget_bytes: u64,
    /// The qualifier of the package whose member is running SQL, so a bare
    /// function name in that SQL resolves to a sibling member first.
    pub routine_package: Option<String>,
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
    /// The session zone's offset at `utc_micros`, following DST for regions.
    pub fn offset_at(&self, utc_micros: i64) -> i16 {
        self.time_zone_region
            .as_deref()
            .and_then(|region| region_offset_minutes(region, utc_micros))
            .unwrap_or(self.time_zone_minutes)
    }

    pub fn oracle() -> Self {
        Self {
            dialect: Dialect::Oracle,
            schema: "DEFAULT".to_string(),
            user: String::new(),
            date_format: None,
            timestamp_format: None,
            time_zone_minutes: 0,
            time_zone_region: None,
            session_params: std::collections::BTreeMap::new(),
            empty_string_as_null: true,
            autocommit: false,
            last_insert_id: 0,
            row_count: -1,
            operator_budget_bytes: 1 << 30,
            routine_package: None,
        }
    }

    pub fn mysql() -> Self {
        Self {
            dialect: Dialect::MySql,
            schema: "DEFAULT".to_string(),
            user: String::new(),
            date_format: None,
            timestamp_format: None,
            time_zone_minutes: 0,
            time_zone_region: None,
            session_params: std::collections::BTreeMap::new(),
            empty_string_as_null: false,
            autocommit: true,
            last_insert_id: 0,
            row_count: -1,
            operator_budget_bytes: 1 << 30,
            routine_package: None,
        }
    }
}

/// Engine-wide background maintenance configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineOptions {
    /// Interval for the automatic interval-partition retention janitor. The
    /// default is 60 seconds, matching the design contract. Set to `None` to
    /// disable the background task while retaining `run_retention_now`.
    pub retention_janitor_interval: Option<std::time::Duration>,
    /// Durability for ordinary persistent redb commits when opening through
    /// [`crate::Engine::open_with_options`]. The default `Immediate` mode
    /// preserves commit durability. `Eventual` is an explicit relaxed-durability
    /// latency mode and can lose recently acknowledged single-file transactions
    /// in a crash; multi-file atomic batches still use immediate ordering.
    /// Caller-constructed storage passed to `Engine::new_with_options` keeps
    /// the durability selected when that storage was opened.
    pub redb_durability: trixdb_storage::RedbDurability,
    /// Maximum guard entries tracked while building a unique index (K3.4).
    /// The duplicate-detection workspace is exact guard bytes in a hash set;
    /// exceeding the budget fails the build with an explicit resource error
    /// rather than exhausting memory or chunking the index into independently
    /// visible fragments.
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
