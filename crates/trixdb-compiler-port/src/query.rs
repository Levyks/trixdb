//! Parser-free executable query program port.

use std::collections::BTreeMap;
use std::sync::Arc;

use trixdb_core::cancel::Cancel;
use trixdb_core::{ColumnMeta, DbError, Row, Value};
use trixdb_executor::ForUpdateRuntime;
use trixdb_executor::PlannedQuery;
use trixdb_executor::operators::Executor;
use trixdb_ir::PlanRights;
use trixdb_ir::RuntimeSlotFrame;
use trixdb_ir::controls::PlanInstrumentation;
use trixdb_storage::KvSnapshot;
use trixdb_storage::{FrozenReadView, Storage, Transaction};

use crate::bind::BindLayout;
use crate::bind_config::BindConfig;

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
    pub instr: Option<Arc<PlanInstrumentation>>,
    pub cancel: Cancel,
    pub storage: Option<Storage>,
    pub catalog_pin: Option<Arc<trixdb_catalog::CatalogState>>,
    pub pending_stat_churn: Option<&'a BTreeMap<u32, u64>>,
    pub for_update: Option<ForUpdateRuntime>,
    pub rights: Arc<dyn PlanRights>,
    pub slots: Option<&'a RuntimeSlotFrame>,
}

/// One autocommit read taken straight from a committed snapshot, for programs
/// that need no transaction around them.
pub struct SnapshotRead<'a> {
    pub snapshot: &'a Arc<dyn KvSnapshot>,
    pub sequence: u64,
    pub catalog: &'a trixdb_catalog::CatalogState,
    pub config: &'a dyn BindConfig,
    pub binds: &'a [Value],
    pub instr: &'a Arc<PlanInstrumentation>,
    pub cancel: &'a Cancel,
}

/// What one open of a query program produced.
pub enum QueryOutput {
    /// Rows already read.
    Rows {
        schema: Vec<ColumnMeta>,
        rows: Vec<Row>,
    },
    /// Operators the cursor pulls.
    Stream {
        schema: Vec<ColumnMeta>,
        exec: Box<dyn Executor>,
    },
    /// Operators whose final projection may allocate sequence values.
    Planned(PlannedQuery),
}

/// An owned executable query program produced by the compiler. It holds only
/// bound/planned operations and can be opened repeatedly with different bind
/// values; no parsed statement is recovered or executed at runtime.
pub trait QueryProgram: Send + Sync {
    /// Result columns for this program, taken from its compiled output.
    fn output_schema(&self) -> &[ColumnMeta];

    /// Open fresh per-execution state over the compiled physical plan.
    fn open(&self, ctx: &QueryContext<'_>) -> Result<QueryOutput, DbError>;

    /// Run against a committed snapshot without a transaction. `None` when the
    /// program, or the values of this execution, need [`Self::open`].
    fn open_snapshot(&self, _read: &SnapshotRead<'_>) -> Result<Option<QueryOutput>, DbError> {
        Ok(None)
    }

    /// Whether the statement locks the rows it returns. `Some(wait)` carries
    /// the wait in seconds the statement asked for, if any.
    fn row_locks(&self) -> Option<Option<u64>> {
        None
    }

    /// Result columns that are a bind projected as it is, with its slot. Their
    /// type is the type of the value bound.
    fn bound_columns(&self) -> &[(usize, usize)] {
        &[]
    }

    /// Accounted bytes retained by this compiled program.
    fn retained_bytes(&self) -> usize;
}
