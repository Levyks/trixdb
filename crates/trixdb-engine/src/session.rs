//! Parser-free session runtime state owned by the engine.

use std::collections::BTreeMap;
use std::sync::Arc;

use trixdb_core::cancel::{Cancel, CancelHandle};
use trixdb_ir::controls::PlanInstrumentation;
use trixdb_storage::ConflictKey;

use crate::config::LanguageState;
use crate::cursor::CursorRegistry;

/// The identity a session was opened for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionIdentity {
    Owner,
    Development,
    Principal(u64),
}

/// Parser-free mutable session state. Engine operations, cursors, transactions
/// and cancellation all read or update this state directly; the SQL extension
/// only carries parser-specific caches and definition frames beside it.
pub struct SessionCore {
    pub language: LanguageState,
    pub identity: SessionIdentity,
    /// Zero-based row at which the last statement failed.
    pub last_fault_row: Option<u64>,
    /// Whether this session's schema has been registered in storage.
    pub namespace_ensured: Option<String>,
    /// Session-stable cancellation slot.
    pub cancel_handle: CancelHandle,
    /// Live streaming cursors counted against this session.
    pub cursor_registry: Arc<CursorRegistry>,
    pub instrumentation: Arc<PlanInstrumentation>,
    /// Rows this session holds in `ON COMMIT PRESERVE ROWS` temporary tables.
    pub temp_rows: BTreeMap<ConflictKey, Vec<u8>>,
    /// Set while an anonymous block runs: the token all its statements share.
    pub block_cancel: Option<Cancel>,
    /// The caller's token for the request being run.
    pub request_cancel: Option<Cancel>,
    /// Refuse every statement that would change data or definitions.
    pub read_only: bool,
}

impl SessionCore {
    pub fn new(
        language: LanguageState,
        cursor_registry: Arc<CursorRegistry>,
        instrumentation: Arc<PlanInstrumentation>,
        read_only: bool,
    ) -> Self {
        Self {
            language,
            identity: SessionIdentity::Owner,
            last_fault_row: None,
            namespace_ensured: None,
            cancel_handle: CancelHandle::default(),
            cursor_registry,
            instrumentation,
            temp_rows: BTreeMap::new(),
            block_cancel: None,
            request_cancel: None,
            read_only,
        }
    }
}
