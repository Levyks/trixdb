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
    /// The settings of a MySQL session.
    fn mysql(&self) -> &trixdb_ir::mysql::Settings;
    /// The session's user variables (`@name`).
    fn user_variables(&self) -> &Arc<trixdb_ir::mysql::UserVariables>;
    /// The conditions of the statement `SHOW WARNINGS` reports on.
    fn diagnostics(&self) -> &Arc<trixdb_ir::mysql::Diagnostics>;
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
    /// The names and values `SHOW VARIABLES` lists.
    fn system_variables(&self, global: bool) -> Vec<(String, String)>;
    fn display_params(&self) -> &BTreeMap<String, String>;
    fn display_parameter(&self, name: &str) -> Option<&str>;
    fn date_format(&self) -> Option<&str>;
    fn timestamp_format(&self) -> Option<&str>;
    fn capture_creation(&self) -> trixdb_catalog::CreationContext;
    fn capture_runtime_frame(&self) -> trixdb_ir::RuntimeSlotFrame;
    /// The MySQL evaluation environment of a statement starting at `clock`,
    /// when this session speaks MySQL.
    fn mysql_env_at(&self, _clock: i64) -> Option<Arc<trixdb_ir::mysql::Env>> {
        None
    }
    fn snapshot(&self) -> Arc<dyn BindConfig>;
    /// The session's package-level variable state, when it has one.
    fn package_state(&self) -> Option<Arc<crate::procedure::PackageState>> {
        None
    }
    fn view_binding(&self, creation: &trixdb_catalog::CreationContext) -> Arc<dyn BindConfig>;
    fn caller_binding(&self, creation: &trixdb_catalog::CreationContext) -> Arc<dyn BindConfig>;
    fn with_dialect(&self, dialect: Dialect) -> Arc<dyn BindConfig>;
    fn scoped_config(
        &self,
        language: Option<trixdb_catalog::DefinitionLanguage>,
        schema: Option<&str>,
    ) -> Arc<dyn BindConfig>;
}
