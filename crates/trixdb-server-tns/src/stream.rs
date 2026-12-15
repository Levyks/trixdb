//! Bounded streaming, credit-based backpressure, and worker settlement for
//! the Oracle TNS wire adapter across both Tokio and smol runtimes (G20).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use trixdb_core::{ColumnMeta, DbError, Row};

/// Bounded resource limits per TNS wire session (G20).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TnsStreamLimits {
    /// Maximum pending batches per connection (default: 2 = one queued + one writing).
    pub max_pending_batches: usize,
    /// Maximum rows per fetch batch.
    pub max_batch_rows: usize,
    /// Soft byte budget per fetch batch.
    pub max_batch_bytes: usize,
    /// Hard cap for a single oversized row.
    pub hard_oversize_row_bytes: usize,
    /// Maximum open cursors per wire session.
    pub max_open_cursors: usize,
}

impl Default for TnsStreamLimits {
    fn default() -> Self {
        Self {
            max_pending_batches: 2,
            max_batch_rows: 256,
            max_batch_bytes: 256 * 1024,
            hard_oversize_row_bytes: 16 * 1024 * 1024,
            max_open_cursors: 300,
        }
    }
}

/// Runtime-agnostic cancellation and settlement handle for a blocking TNS worker.
/// Dropping the handle signals cancellation so an abandoned stream never leaves
/// an uncancelled blocking worker running.
#[derive(Debug)]
pub struct TnsWorkerGuard {
    cancel: Arc<AtomicBool>,
    generation: u64,
    active_workers: Arc<AtomicU64>,
}

impl TnsWorkerGuard {
    pub fn start(generation: u64, active_workers: Arc<AtomicU64>) -> (Self, Arc<AtomicBool>) {
        active_workers.fetch_add(1, Ordering::AcqRel);
        let cancel = Arc::new(AtomicBool::new(false));
        (
            Self {
                cancel: Arc::clone(&cancel),
                generation,
                active_workers,
            },
            cancel,
        )
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn request_cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Drop for TnsWorkerGuard {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.active_workers.fetch_sub(1, Ordering::AcqRel);
    }
}

/// One owned batch produced by a TNS cursor fetch.
#[derive(Debug)]
pub struct TnsFetchBatch {
    pub columns: Arc<[ColumnMeta]>,
    pub rows: Vec<Row>,
    pub eof: bool,
    pub error: Option<DbError>,
}
