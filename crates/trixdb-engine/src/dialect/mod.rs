//! Dialect semantics and closed frontend dispatch (G14, T13).
//!
//! Both Oracle and MySQL frontends now live in their own crates:
//! `trixdb-dialect-oracle` and `trixdb-dialect-mysql`. They implement the
//! frontend operations this shared port exposes; parser-aware operations are
//! lowered by the frontend (`crate::parser`) and this module stays parser-free.

pub use trixdb_dialect_mysql as mysql;
pub use trixdb_dialect_oracle as oracle;
pub use trixdb_frontend_support::expr_bind::{BindConfig, FrontendOps};
pub use trixdb_frontend_support::script::ProceduralEntry;
pub use trixdb_ir::dialect::{DialectSemantics, ParamSlot, SEMANTICS_VERSION};

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock, OnceLock};
use trixdb_core::{DbError, Dialect, Value};

static ORACLE_FRONTEND: OnceLock<trixdb_dialect_oracle::OracleProfile> = OnceLock::new();
static MYSQL_FRONTEND: OnceLock<trixdb_dialect_mysql::MysqlProfile> = OnceLock::new();

/// The static frontend implementation of `dialect`.
pub fn frontend_ops(dialect: Dialect) -> &'static dyn FrontendOps {
    match dialect {
        Dialect::Oracle => {
            ORACLE_FRONTEND.get_or_init(trixdb_dialect_oracle::OracleProfile::default)
        }
        Dialect::MySql => MYSQL_FRONTEND.get_or_init(trixdb_dialect_mysql::MysqlProfile::default),
    }
}

/// A binding configuration built from a persisted creation context. The
/// frontend is selected by the context's dialect and the caller merges its
/// identity, formats, zone and variables on top when binding defaults/views.
#[derive(Debug, Clone)]
pub struct CreationBinding {
    context: trixdb_catalog::CreationContext,
}

impl CreationBinding {
    pub fn new(context: &trixdb_catalog::CreationContext) -> Self {
        Self {
            context: context.clone(),
        }
    }
}

/// Build a binding configuration from a creation context.
pub fn creation_binding(context: &trixdb_catalog::CreationContext) -> CreationBinding {
    CreationBinding::new(context)
}

static EMPTY_VALUES: LazyLock<BTreeMap<String, Value>> = LazyLock::new(BTreeMap::new);
static EMPTY_STRINGS: LazyLock<BTreeMap<String, String>> = LazyLock::new(BTreeMap::new);

impl BindConfig for CreationBinding {
    fn frontend(&self) -> &dyn FrontendOps {
        frontend_ops(self.context.dialect)
    }

    fn dialect(&self) -> Dialect {
        self.context.dialect
    }

    fn semantics(&self) -> DialectSemantics {
        frontend_ops(self.context.dialect).semantics()
    }

    fn offset_at(&self, utc_micros: i64) -> i16 {
        self.context
            .settings
            .time_zone_region
            .as_deref()
            .and_then(|region| trixdb_ir::zone::region_offset_minutes(region, utc_micros))
            .unwrap_or(self.context.settings.time_zone_minutes)
    }

    fn time_zone_minutes(&self) -> i16 {
        self.context.settings.time_zone_minutes
    }

    fn time_zone_region(&self) -> Option<&str> {
        self.context.settings.time_zone_region.as_deref()
    }

    fn last_insert_id(&self) -> u64 {
        0
    }

    fn row_count(&self) -> i64 {
        -1
    }

    fn user(&self) -> &str {
        &self.context.schema
    }

    fn user_id(&self) -> u64 {
        0
    }

    fn schema(&self) -> &str {
        &self.context.schema
    }

    fn empty_string_as_null(&self) -> bool {
        self.context.empty_string_as_null
    }

    fn operator_budget_bytes(&self) -> u64 {
        1 << 30
    }

    fn routine_package(&self) -> Option<&str> {
        None
    }

    fn spill(&self) -> Option<trixdb_ir::SpillPolicy> {
        None
    }

    fn system_variable(&self, name: &str) -> Result<Value, DbError> {
        let assigned = BTreeMap::new();
        trixdb_dialect_mysql::variables::system_variable(
            &trixdb_dialect_mysql::variables::SessionValues {
                assigned: &assigned,
                autocommit: false,
                last_insert_id: 0,
            },
            name,
        )
    }

    fn user_variable(&self, _name: &str) -> Value {
        Value::Null
    }

    fn user_variables(&self) -> &BTreeMap<String, Value> {
        &EMPTY_VALUES
    }

    fn system_variables(&self) -> &BTreeMap<String, Value> {
        &EMPTY_VALUES
    }

    fn display_params(&self) -> &BTreeMap<String, String> {
        &EMPTY_STRINGS
    }

    fn display_parameter(&self, name: &str) -> Option<&str> {
        trixdb_dialect_oracle::parameters::display_parameter_default(name)
    }

    fn date_format(&self) -> Option<&str> {
        self.context.settings.date_format.as_deref()
    }

    fn timestamp_format(&self) -> Option<&str> {
        self.context.settings.timestamp_format.as_deref()
    }

    fn capture_creation(&self) -> trixdb_catalog::CreationContext {
        self.context.clone()
    }

    fn capture_runtime_frame(&self) -> trixdb_ir::RuntimeSlotFrame {
        let minutes = self.context.settings.time_zone_minutes;
        let sign = if minutes < 0 { '-' } else { '+' };
        let abs = minutes.unsigned_abs();
        let session_time_zone = match &self.context.settings.time_zone_region {
            Some(region) => region.clone(),
            None => format!("{sign}{:02}:{:02}", abs / 60, abs % 60),
        };
        let clock_micros = trixdb_core::datetime::now_micros();
        trixdb_ir::RuntimeSlotFrame {
            user: self.context.schema.clone(),
            user_id: 0,
            current_schema: self.context.schema.clone(),
            clock_micros,
            session_time_zone,
            time_zone_minutes: minutes,
            clock_offset_minutes: self.offset_at(clock_micros),
            last_insert_id: 0,
            previous_row_count: -1,
            user_variables: std::collections::HashMap::new(),
            system_variables: std::collections::HashMap::new(),
        }
    }

    fn snapshot(&self) -> Arc<dyn BindConfig> {
        Arc::new(self.clone())
    }

    fn view_binding(&self, creation: &trixdb_catalog::CreationContext) -> Arc<dyn BindConfig> {
        let mut binding = self.clone();
        binding.context.dialect = creation.dialect;
        binding.context.schema = creation.schema.clone();
        binding.context.empty_string_as_null = creation.empty_string_as_null;
        binding.context.owner_id = creation.owner_id;
        Arc::new(binding)
    }

    fn caller_binding(&self, creation: &trixdb_catalog::CreationContext) -> Arc<dyn BindConfig> {
        let mut binding = self.clone();
        binding.context.dialect = creation.dialect;
        binding.context.schema = creation.schema.clone();
        binding.context.empty_string_as_null = creation.empty_string_as_null;
        binding.context.settings.date_format = self.context.settings.date_format.clone();
        binding.context.settings.timestamp_format = self.context.settings.timestamp_format.clone();
        binding.context.settings.time_zone_minutes = self.context.settings.time_zone_minutes;
        binding.context.settings.time_zone_region = self.context.settings.time_zone_region.clone();
        Arc::new(binding)
    }

    fn with_dialect(&self, dialect: Dialect) -> Arc<dyn BindConfig> {
        let mut binding = self.clone();
        binding.context.dialect = dialect;
        Arc::new(binding)
    }

    fn scoped_config(
        &self,
        dialect: Option<Dialect>,
        empty_string_as_null: Option<bool>,
        schema: Option<&str>,
    ) -> Arc<dyn BindConfig> {
        let mut binding = self.clone();
        if let Some(dialect) = dialect {
            binding.context.dialect = dialect;
        }
        if let Some(empty) = empty_string_as_null {
            binding.context.empty_string_as_null = empty;
        }
        if let Some(schema) = schema {
            binding.context.schema = schema.to_string();
        }
        Arc::new(binding)
    }
}

/// Byte span of a missing object name in stored SQL under `dialect`.
pub fn source_span(sql: &str, dialect: Dialect, error: &trixdb_core::DbError) -> trixdb_core::Span {
    frontend_ops(dialect).source_span(sql, error)
}

/// Split normalized name parts into `(schema, object)`.
pub fn resolve_schema_name(parts: &[String], config: &dyn BindConfig) -> (String, String) {
    config
        .frontend()
        .resolve_schema_name(parts, config.schema())
}

/// Normalize an already available identifier string to its canonical lookup key.
pub fn fold_unquoted(name: &str, dialect: Dialect) -> String {
    frontend_ops(dialect).fold_unquoted(name)
}

/// Convenience helper retaining closed semantics dispatch for callers.
pub fn semantics_for(dialect: Dialect) -> DialectSemantics {
    frontend_ops(dialect).semantics()
}
