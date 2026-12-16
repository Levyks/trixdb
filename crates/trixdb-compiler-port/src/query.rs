//! Parser-free executable query program port.

use std::collections::BTreeMap;
use std::sync::Arc;

use trixdb_core::cancel::Cancel;
use trixdb_core::{ColumnMeta, DbError, Value};
use trixdb_executor::ForUpdateRuntime;
use trixdb_executor::PlannedQuery;
use trixdb_ir::PlanRights;
use trixdb_ir::RuntimeSlotFrame;
use trixdb_storage::{FrozenReadView, Storage, Transaction};

use crate::bind_config::BindConfig;
use crate::bind::BindLayout;

/// Parser-free execution context for one open of a compiled query program.
/// The engine builds it from its pinned transaction, catalog cut and session
/// settings; the frontend program uses it without owning session state.
pub struct QueryContext<'a> {
    pub txn: &'a Transaction,
    pub frozen: &'a Arc<FrozenReadView>,
    pub catalog: &'a trixdb_catalog::CatalogState,
    pub config: &'a dyn BindConfig,
    pub binds: &'a [Value],
    pub layout: &'a BindLayout,
    pub instr: Option<Arc<trixdb_ir::controls::PlanInstrumentation>>,
    pub cancel: Cancel,
    pub storage: Option<Storage>,
    pub catalog_pin: Option<Arc<trixdb_catalog::CatalogState>>,
    pub pending_stat_churn: Option<&'a BTreeMap<u32, u64>>,
    pub for_update: Option<ForUpdateRuntime>,
    pub rights: Arc<dyn PlanRights>,
    pub slots: Option<&'a RuntimeSlotFrame>,
}

/// An owned executable query program produced by the compiler. It holds only
/// bound/planned operations and can be opened repeatedly with different bind
/// values; no parsed statement is recovered or executed at runtime.
pub trait QueryProgram: Send + Sync {
    /// Result columns for this program, taken from its compiled output.
    fn output_schema(&self) -> &[ColumnMeta];

    /// Describe the output against a probe context without pulling rows.
    fn describe(&self, ctx: &QueryContext<'_>) -> Result<Vec<ColumnMeta>, DbError>;

    /// Open fresh per-execution operators over the compiled physical plan.
    fn open(&self, ctx: &QueryContext<'_>) -> Result<PlannedQuery, DbError>;

    /// Accounted bytes retained by this compiled program.
    fn retained_bytes(&self) -> usize;
}
