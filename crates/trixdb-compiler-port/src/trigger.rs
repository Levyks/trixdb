//! Parser-independent trigger metadata and creation-time compilation port.

use std::any::Any;
use std::sync::Arc;

use trixdb_catalog::ProgramUnitDef;
use trixdb_core::Fault;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TriggerEvent {
    Insert,
    Update,
    Delete,
}

impl TriggerEvent {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Insert => "INSERT",
            Self::Update => "UPDATE",
            Self::Delete => "DELETE",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TriggerTiming {
    Before,
    After,
    InsteadOf,
}

/// Compiled trigger header supplied by the definition-language compiler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerHeader {
    /// Target table name parts as written (unqualified or `schema.table`).
    pub table: Vec<String>,
    /// Firing events with their optional column lists.
    pub events: Vec<(TriggerEvent, Vec<String>)>,
    pub timing: TriggerTiming,
    pub for_each_row: bool,
}

/// A trigger compiled once from its stored definition. The opaque program is
/// executed by the profile driver that created it; engine trigger dispatch
/// reads only the parser-independent header metadata.
#[derive(Clone)]
pub struct CompiledTrigger {
    pub header: TriggerHeader,
    pub program: Arc<dyn Any + Send + Sync>,
}

impl std::fmt::Debug for CompiledTrigger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompiledTrigger")
            .field("header", &self.header)
            .finish_non_exhaustive()
    }
}

/// Creation-time trigger compiler supplied by the frontend/profile service.
/// Implementations may cache on the catalog definition; compilation never
/// re-parses a stored body during trigger execution.
pub trait TriggerCompiler: Send + Sync {
    fn compile_trigger(&self, unit: &ProgramUnitDef) -> Result<CompiledTrigger, Fault>;
}
