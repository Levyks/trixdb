//! Compile request, owned program and compiler port.

use std::sync::Arc;

use trixdb_catalog::CatalogState;
use trixdb_core::{ColumnMeta, DataType, Dialect, Fault};
use trixdb_ir::Validity;

use crate::profile::Command;

/// Declared bind shape passed to the compiler. `None` is an open slot.
pub type BindType = Option<DataType>;

/// One original source buffer being compiled. The compiler preserves it for
/// diagnostics and never executes a pretty-printed reconstruction.
#[derive(Debug, Clone, Copy)]
pub struct Source<'a> {
    pub text: &'a str,
    pub dialect: Dialect,
}

/// Read-only catalog view supplied to compilation.
pub trait CatalogRead {
    fn catalog(&self) -> &CatalogState;
}

impl CatalogRead for CatalogState {
    fn catalog(&self) -> &CatalogState {
        self
    }
}

impl CatalogRead for Arc<CatalogState> {
    fn catalog(&self) -> &CatalogState {
        self
    }
}

/// Immutable session settings that affect binding and lowering. A runtime
/// request carries only this view and the catalog cut; mutable session state
/// stays owned by the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolutionContext {
    pub dialect: Dialect,
    pub schema: String,
    pub empty_string_as_null: bool,
    pub date_format: Option<String>,
    pub timestamp_format: Option<String>,
    pub time_zone_minutes: i16,
    pub time_zone_region: Option<String>,
    pub routine_package: Option<String>,
    pub semantics_version: u32,
    pub user: String,
    pub user_id: u64,
    pub operator_budget_bytes: u64,
    /// Engine instance id stamped into prepared validity proofs.
    pub engine_id: u64,
}

impl ResolutionContext {
    pub fn new(dialect: Dialect, schema: impl Into<String>) -> Self {
        Self {
            dialect,
            schema: schema.into(),
            empty_string_as_null: dialect == Dialect::Oracle,
            date_format: None,
            timestamp_format: None,
            time_zone_minutes: 0,
            time_zone_region: None,
            routine_package: None,
            semantics_version: trixdb_ir::dialect::SEMANTICS_VERSION,
            user: String::new(),
            user_id: 0,
            operator_budget_bytes: 1 << 30,
            engine_id: 0,
        }
    }

    pub fn oracle() -> Self {
        Self::new(Dialect::Oracle, "DEFAULT")
    }

    pub fn mysql() -> Self {
        let mut context = Self::new(Dialect::MySql, "DEFAULT");
        context.empty_string_as_null = false;
        context
    }
}

/// One compilation request. Every borrow lives only for the call; the
/// returned [`Program`] owns everything it needs.
pub struct CompileInput<'a> {
    pub source: &'a Source<'a>,
    pub catalog: &'a dyn CatalogRead,
    pub context: &'a ResolutionContext,
    pub parameters: &'a [BindType],
}

/// Descriptor of one result column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnDesc {
    pub meta: ColumnMeta,
}

/// Kind reported by a prepared description.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatementKind {
    Query,
    Mutation,
    MutationReturning,
    Command,
    Invoke,
}

/// Compiler-produced statement metadata, independent of parser nodes.
#[derive(Debug, Clone, Default)]
pub struct StatementDescription {
    pub output: Vec<ColumnDesc>,
    pub kind: Option<StatementKind>,
}

/// An owned compiled program. It cannot borrow the request or the session.
pub struct Program {
    pub validity: Validity,
    pub command: Command,
    pub description: StatementDescription,
    /// Frontend-owned compiled artifact carried opaquely for the engine's plan
    /// cache. The engine never inspects or reconstructs it as SQL text.
    pub artifact: Option<Arc<dyn std::any::Any + Send + Sync>>,
}

impl std::fmt::Debug for Program {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Program")
            .field("validity", &self.validity)
            .field("command", &self.command)
            .field("description", &self.description)
            .field("has_artifact", &self.artifact.is_some())
            .finish()
    }
}

/// Parser-independent compiler port. The SQL frontend implements this trait;
/// the facade or listener composition root injects it into the engine.
pub trait Compiler: Send + Sync {
    fn compile(&self, input: CompileInput<'_>) -> Result<Arc<Program>, Fault>;
}
