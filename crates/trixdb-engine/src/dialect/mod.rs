//! Parser-free dialect policy shared across the engine and compiler port.
//!
//! Concrete frontends live in `trixdb-sql::dialect::oracle` and
//! `trixdb-sql::dialect::mysql`; the engine consumes only plain semantics values,
//! typed binding configuration and policy helpers from `trixdb-ir` and
//! `trixdb-compiler-port`.

pub use trixdb_compiler_port::BindConfig;
pub use trixdb_ir::dialect::{DialectSemantics, ParamSlot, SEMANTICS_VERSION};

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};
use trixdb_compiler_port::policy;
use trixdb_core::{DbError, Dialect, Value};
use trixdb_ir::mysql::{Diagnostics, Env, UserVariables, Zone};

use crate::variables::Variables;

/// A binding configuration built from a persisted creation context. The
/// frontend is selected by the context's dialect and the caller merges its
/// identity, formats, zone and variables on top when binding defaults/views.
#[derive(Debug, Clone)]
pub struct CreationBinding {
    context: trixdb_catalog::CreationContext,
    variables: Variables,
}

impl CreationBinding {
    pub fn new(context: &trixdb_catalog::CreationContext) -> Self {
        let mut variables = Variables::default();
        variables.set_language(context.mysql.modes, context.mysql.collation);
        Self {
            context: context.clone(),
            variables,
        }
    }
}

impl CreationBinding {
    fn set_language(&mut self, language: trixdb_catalog::DefinitionLanguage) {
        self.context.set_language(language);
        self.variables
            .set_language(language.mysql.modes, language.mysql.collation);
    }
}

/// Build a binding configuration from a creation context.
pub fn creation_binding(context: &trixdb_catalog::CreationContext) -> CreationBinding {
    CreationBinding::new(context)
}

static NO_VARIABLES: LazyLock<Arc<UserVariables>> = LazyLock::new(Arc::default);
static NO_CONDITIONS: LazyLock<Arc<Diagnostics>> = LazyLock::new(Arc::default);
static EMPTY_STRINGS: LazyLock<BTreeMap<String, String>> = LazyLock::new(BTreeMap::new);

impl BindConfig for CreationBinding {
    fn dialect(&self) -> Dialect {
        self.context.dialect
    }

    fn strict_vendor(&self) -> bool {
        self.context.strict_vendor
    }

    fn release(&self) -> trixdb_core::Release {
        self.context.release
    }

    fn semantics(&self) -> DialectSemantics {
        semantics_for(self.context.dialect).at(self.context.release)
    }

    fn mysql(&self) -> &trixdb_ir::mysql::Settings {
        self.variables.settings()
    }

    fn user_variables(&self) -> &Arc<UserVariables> {
        &NO_VARIABLES
    }

    fn diagnostics(&self) -> &Arc<Diagnostics> {
        &NO_CONDITIONS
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

    fn selected_schema(&self) -> Option<&str> {
        Some(&self.context.schema)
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
        self.variables.read(name)
    }

    fn system_variables(&self, global: bool) -> Vec<(String, String)> {
        self.variables.list(global)
    }

    fn display_params(&self) -> &BTreeMap<String, String> {
        &EMPTY_STRINGS
    }

    fn display_parameter(&self, name: &str) -> Option<&str> {
        policy::display_parameter_default(name)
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
            Some(region) => Arc::from(region.as_str()),
            None => Arc::from(format!("{sign}{:02}:{:02}", abs / 60, abs % 60)),
        };
        let clock_micros = trixdb_core::datetime::now_micros();
        trixdb_ir::RuntimeSlotFrame {
            user: Arc::from(self.context.schema.as_str()),
            user_id: 0,
            current_schema: Arc::from(self.context.schema.as_str()),
            clock_micros,
            session_time_zone,
            time_zone_minutes: minutes,
            clock_offset_minutes: self.offset_at(clock_micros),
            last_insert_id: 0,
            previous_row_count: -1,
            found_rows: 0,
            connection_id: 0,
            env: (self.context.dialect == Dialect::MySql).then(|| {
                let zone = match &self.context.settings.time_zone_region {
                    Some(region) => Zone::Region(region.clone()),
                    None => Zone::Offset(minutes),
                };
                let settings = Arc::clone(self.variables.settings());
                Arc::new(Env::new(
                    settings,
                    zone,
                    clock_micros,
                    Arc::default(),
                    Arc::default(),
                ))
            }),
        }
    }

    fn snapshot(&self) -> Arc<dyn BindConfig> {
        Arc::new(self.clone())
    }

    fn view_binding(&self, creation: &trixdb_catalog::CreationContext) -> Arc<dyn BindConfig> {
        let mut binding = self.clone();
        binding.set_language(creation.language());
        binding.context.schema = creation.schema.clone();
        binding.context.owner_id = creation.owner_id;
        Arc::new(binding)
    }

    fn caller_binding(&self, creation: &trixdb_catalog::CreationContext) -> Arc<dyn BindConfig> {
        let mut binding = self.clone();
        binding.set_language(creation.language());
        binding.context.schema = creation.schema.clone();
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
        language: Option<trixdb_catalog::DefinitionLanguage>,
        schema: Option<&str>,
    ) -> Arc<dyn BindConfig> {
        let mut binding = self.clone();
        if let Some(language) = language {
            binding.set_language(language);
        }
        if let Some(schema) = schema {
            binding.context.schema = schema.to_string();
        }
        Arc::new(binding)
    }
}

/// Split normalized name parts into `(schema, object)`.
pub fn resolve_schema_name(parts: &[String], config: &dyn BindConfig) -> (String, String) {
    match parts {
        [name] => (config.schema().to_string(), name.clone()),
        [schema, name] => (schema.clone(), name.clone()),
        _ => (
            config.schema().to_string(),
            parts.last().cloned().unwrap_or_default(),
        ),
    }
}

/// Normalize an already available identifier string to its canonical lookup key.
pub fn fold_unquoted(name: &str, dialect: Dialect) -> String {
    trixdb_ir::dialect::fold_unquoted(name, dialect)
}

/// Convenience helper retaining parser-free semantics dispatch for callers.
pub fn semantics_for(dialect: Dialect) -> DialectSemantics {
    trixdb_ir::dialect::semantics_for(dialect)
}
