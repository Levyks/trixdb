//! Parser-independent session binding configuration contract.

use std::collections::BTreeMap;
use std::sync::Arc;

use trixdb_core::{DbError, Dialect, Release, Value};

/// Session settings and dynamic values a compiled query reads at execution
/// time. The SQL frontend layers its parser-aware binder configuration on top
/// of this contract.
pub trait BindConfig: std::fmt::Debug + Send + Sync {
    fn dialect(&self) -> Dialect;
    /// Whether TrixDB's extensions to the vendor language are hidden.
    fn strict_vendor(&self) -> bool;
    /// The vendor release the session speaks the language of.
    fn release(&self) -> Release;
    fn semantics(&self) -> trixdb_ir::dialect::DialectSemantics;
    fn offset_at(&self, utc_micros: i64) -> i16;
    fn time_zone_minutes(&self) -> i16;
    fn time_zone_region(&self) -> Option<&str>;
    fn last_insert_id(&self) -> u64;
    fn row_count(&self) -> i64;
    fn user(&self) -> &str;
    fn user_id(&self) -> u64;
    fn schema(&self) -> &str;
    /// The current schema when the client chose it, `None` while the session
    /// is on the default namespace without having selected it.
    fn selected_schema(&self) -> Option<&str>;
    fn empty_string_as_null(&self) -> bool;
    fn operator_budget_bytes(&self) -> u64;
    fn routine_package(&self) -> Option<&str>;
    fn spill(&self) -> Option<trixdb_ir::SpillPolicy>;
    fn system_variable(&self, name: &str) -> Result<Value, DbError>;
    fn user_variable(&self, name: &str) -> Value;
    fn user_variables(&self) -> &BTreeMap<String, Value>;
    fn system_variables(&self) -> &BTreeMap<String, Value>;
    fn display_params(&self) -> &BTreeMap<String, String>;
    fn display_parameter(&self, name: &str) -> Option<&str>;
    fn date_format(&self) -> Option<&str>;
    fn timestamp_format(&self) -> Option<&str>;
    fn capture_creation(&self) -> trixdb_catalog::CreationContext;
    fn capture_runtime_frame(&self) -> trixdb_ir::RuntimeSlotFrame;
    fn snapshot(&self) -> Arc<dyn BindConfig>;
    fn view_binding(&self, creation: &trixdb_catalog::CreationContext) -> Arc<dyn BindConfig>;
    fn caller_binding(&self, creation: &trixdb_catalog::CreationContext) -> Arc<dyn BindConfig>;
    fn with_dialect(&self, dialect: Dialect) -> Arc<dyn BindConfig>;
    fn scoped_config(
        &self,
        language: Option<trixdb_catalog::DefinitionLanguage>,
        schema: Option<&str>,
    ) -> Arc<dyn BindConfig>;
}
