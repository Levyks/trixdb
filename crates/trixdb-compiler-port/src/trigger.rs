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
    pub old_alias: String,
    pub new_alias: String,
    pub when: Option<String>,
    pub body: String,
    /// The place among the triggers of the same table, event and timing.
    pub order: u32,
    /// Whether the trigger definition itself declared `DISABLE`.
    pub disabled: bool,
    pub rules: TriggerRules,
}

/// Where the languages differ in when a row trigger fires and what it sees.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TriggerRules {
    /// The body may read the table whose rows fire it.
    pub reads_own_table: bool,
    /// Rows a foreign key action changes fire it.
    pub fires_on_cascade: bool,
    /// A `BEFORE INSERT` body sees the key that was generated for the row;
    /// otherwise it sees zero.
    pub sees_generated_key: bool,
}

/// The change of one row that fires triggers.
#[derive(Debug, Clone, Copy)]
pub struct RowFire<'a> {
    pub timing: TriggerTiming,
    pub event: TriggerEvent,
    /// The columns an `UPDATE` assigns.
    pub changed: &'a [usize],
    /// The column whose value was generated for an inserted row.
    pub generated: Option<usize>,
    /// A foreign key action makes the change.
    pub cascaded: bool,
}

impl TriggerHeader {
    /// The table or view the trigger is declared on; an unqualified name is in
    /// the schema the trigger was created in.
    pub fn target(&self, creation_schema: &str) -> Option<(String, String)> {
        match self.table.as_slice() {
            [name] => Some((creation_schema.to_string(), name.clone())),
            [schema, name] => Some((schema.clone(), name.clone())),
            _ => None,
        }
    }

    /// Whether the trigger replaces `event` on a view.
    pub fn replaces(&self, event: TriggerEvent) -> bool {
        self.timing == TriggerTiming::InsteadOf
            && self.events.iter().any(|(wanted, _)| *wanted == event)
    }
}

/// A trigger body compiled from its stored definition. The opaque program is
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

/// Profile compiler service for stored triggers. Headers are compiled while
/// building the catalog-cut trigger index; bodies are compiled lazily per
/// definition the first time that trigger fires (or at CREATE). Neither step
/// re-parses a stored body during trigger execution.
pub trait TriggerCompiler: Send + Sync {
    fn compile_header(&self, unit: &ProgramUnitDef) -> Result<TriggerHeader, Fault>;
    fn compile_body(
        &self,
        unit: &ProgramUnitDef,
        header: &TriggerHeader,
        columns: Option<&[trixdb_catalog::ColumnDef]>,
    ) -> Result<CompiledTrigger, Fault>;
}
