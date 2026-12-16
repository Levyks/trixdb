//! Compile request, owned program and compiler port.

use std::sync::Arc;

use trixdb_catalog::{CatalogState, CheckDef, CreationContext, TableDef};
use trixdb_core::{ColumnMeta, DataType, Dialect, Fault};
use trixdb_ir::Validity;

use crate::bind::BindLayout;
use crate::bind_config::BindConfig;
use crate::effects::Effects;
use crate::profile::{AccessPlan, Command};

/// Declared bind shape passed to the compiler. `None` is an open slot.
pub type BindType = Option<DataType>;

/// One original source buffer being compiled. The compiler preserves it for
/// diagnostics and never executes a rebuilt string.
#[derive(Debug, Clone, Copy)]
pub struct Source<'a> {
    pub text: &'a str,
    pub dialect: Dialect,
}

/// Read-only catalog view supplied to compilation.
pub trait CatalogRead {
    fn catalog(&self) -> &CatalogState;
    fn catalog_arc(&self) -> Arc<CatalogState>;
}

impl CatalogRead for Arc<CatalogState> {
    fn catalog(&self) -> &CatalogState {
        self
    }

    fn catalog_arc(&self) -> Arc<CatalogState> {
        Arc::clone(self)
    }
}

/// Immutable session settings for this compilation, derived from the pinned
/// session state and catalog cut. Mutable session state stays in the engine.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolutionContext {
    pub engine_id: u64,
    pub dialect: Dialect,
    pub schema: String,
    pub empty_string_as_null: bool,
    pub date_format: Option<String>,
    pub timestamp_format: Option<String>,
    pub time_zone_minutes: i16,
    pub time_zone_region: Option<String>,
    pub routine_package: Option<String>,
    pub semantics_version: u32,
    pub collation_version: u32,
    pub modes: u32,
    pub user: String,
    pub user_id: u64,
    pub operator_budget_bytes: u64,
    pub rights_fingerprint: u64,
    pub last_insert_id: u64,
    pub row_count: i64,
    pub autocommit: bool,
    pub user_variables: std::collections::BTreeMap<String, trixdb_core::Value>,
    pub system_variables: std::collections::BTreeMap<String, trixdb_core::Value>,
    pub display_params: std::collections::BTreeMap<String, String>,
}

impl ResolutionContext {
    pub fn new(dialect: Dialect, schema: impl Into<String>) -> Self {
        Self {
            engine_id: 0,
            dialect,
            schema: schema.into(),
            empty_string_as_null: dialect == Dialect::Oracle,
            date_format: None,
            timestamp_format: None,
            time_zone_minutes: 0,
            time_zone_region: None,
            routine_package: None,
            semantics_version: trixdb_ir::dialect::SEMANTICS_VERSION,
            collation_version: 0,
            modes: 0,
            user: String::new(),
            user_id: 0,
            operator_budget_bytes: 1 << 30,
            rights_fingerprint: 0,
            last_insert_id: 0,
            row_count: -1,
            autocommit: false,
            user_variables: Default::default(),
            system_variables: Default::default(),
            display_params: Default::default(),
        }
    }
}

/// One compilation request. Every borrow lives only for the call; the
/// returned [`Program`] owns everything it needs.
pub struct CompileInput<'a> {
    pub source: &'a Source<'a>,
    pub catalog: &'a dyn CatalogRead,
    pub context: &'a ResolutionContext,
    pub parameters: &'a [BindType],
    /// Read-only storage handle for compilation probes (describe/subquery
    /// setup); compilation never mutates storage.
    pub storage: Option<&'a trixdb_storage::Storage>,
    /// Planner rights context for view owner checks during binding.
    pub rights: Arc<dyn trixdb_ir::PlanRights>,
}

/// Parser-free summary of one SQL source or script, used by adapters to
/// decode/route requests without parsing or classifying SQL themselves.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScriptAnalysis {
    /// The statement is a stored program unit DDL whose body must keep its
    /// written bind spellings.
    pub needs_raw_binds: bool,
    /// The statement requests `RETURNING` output.
    pub has_returning: bool,
    /// Every statement in the script is read-only.
    pub read_only: bool,
    /// The source is an anonymous procedural block.
    pub plsql_block: bool,
    /// The first statement is COMMIT or ROLLBACK (settles a transaction).
    pub settles_transaction: bool,
}

/// An owned compiled program. It cannot borrow the request or the session.
pub struct Program {
    pub validity: Validity,
    pub command: Command,
    pub output: Arc<[ColumnMeta]>,
    pub layout: BindLayout,
    /// Inferred or declared parameter types by bind slot, independent of the
    /// caller-declared layout (which records only explicit declarations).
    pub parameter_types: Vec<Option<DataType>>,
    pub effects: Effects,
    pub access: AccessPlan,
    /// Original source text retained for diagnostics and explicit
    /// invalidation only; execution never parses or replays it.
    pub source: Arc<str>,
    pub retained_bytes: usize,
}

impl std::fmt::Debug for Program {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Program")
            .field("validity", &self.validity)
            .field("command", &self.command)
            .field("output", &self.output)
            .field("effects", &self.effects)
            .field("retained_bytes", &self.retained_bytes)
            .finish_non_exhaustive()
    }
}

/// Parser-independent compiler port. The SQL frontend implements this trait;
/// the facade or listener composition root injects it into the engine.
pub trait Compiler: Send + Sync {
    fn compile(&self, input: CompileInput<'_>) -> Result<Arc<Program>, Fault>;

    /// Resolve the source's access requirements without binding or planning,
    /// so the engine can authorize a restricted preparation before any
    /// columns or objects are described.
    fn access_plan(
        &self,
        input: CompileInput<'_>,
    ) -> Result<crate::profile::AccessPlan, Fault>;

    /// Bind one stored CHECK constraint expression under its definition's
    /// creation context. The engine executes the returned bound expression; it
    /// never parses stored SQL itself.
    fn compile_check(
        &self,
        catalog: &CatalogState,
        table: &TableDef,
        check: &CheckDef,
    ) -> Result<trixdb_ir::expr::BoundExpr, Fault>;

    /// Bind one generated-column expression under its creation context.
    fn compile_generated_column(
        &self,
        catalog: &CatalogState,
        table: &TableDef,
        column: usize,
        sql: &str,
        creation: &CreationContext,
    ) -> Result<trixdb_ir::expr::BoundExpr, Fault>;

    /// Bind and instantiate one column default for this statement clock and
    /// caller session configuration.
    #[allow(clippy::too_many_arguments)]
    fn compile_column_default(
        &self,
        catalog: &CatalogState,
        table: &TableDef,
        column: usize,
        sql: &str,
        creation: &CreationContext,
        caller: &dyn BindConfig,
        clock: i64,
    ) -> Result<trixdb_ir::expr::BoundExpr, Fault>;

    /// Classify a source or script for transport adapters without exposing
    /// parser or dialect types.
    fn analyze_source(&self, source: &Source<'_>) -> Result<ScriptAnalysis, Fault>;
}
