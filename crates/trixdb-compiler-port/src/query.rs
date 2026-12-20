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
use crate::procedure::StoredCode;

/// Engine service for a stored function invoked by a query. The engine owns
/// the statement transaction's writable branch and the nested execution
/// context; the frontend resolves the routine and passes its arguments.
pub trait QueryRoutineHost: Send + Sync {
    fn call_function(
        &self,
        code: StoredCode,
        qualified: &str,
        arguments: Vec<Value>,
    ) -> Result<Value, DbError>;
}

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
    /// Present when the statement may call a stored function that changes
    /// data; the engine's branch carries those writes and statement undo.
    pub routine_host: Option<Arc<dyn QueryRoutineHost>>,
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
    /// A point lookup produces at most one row without a result-list allocation.
    Point {
        schema: Arc<[ColumnMeta]>,
        row: Option<Row>,
    },
    /// Rows already read.
    Rows {
        schema: Arc<[ColumnMeta]>,
        rows: Vec<Row>,
    },
    /// Operators the cursor pulls.
    Stream {
        schema: Arc<[ColumnMeta]>,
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

    /// Whether opening this program may call a MySQL stored function, which
    /// can change data; the engine then supplies a routine host and finishes
    /// the query before its statement frame settles.
    fn may_call_mysql_routine(&self) -> bool {
        false
    }

    /// Accounted bytes retained by this compiled program.
    fn retained_bytes(&self) -> usize;
}
