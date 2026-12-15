//! Bounded streaming, credit-based backpressure, independent status flags,
//! and accountable listener shutdown for the MySQL wire adapter (G20).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tokio::sync::mpsc;
use trixdb_core::{ColumnMeta, DbError, Row};

/// Bounded resource limits per MySQL connection (G20).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamLimits {
    /// Maximum queued batches (default: 2 = one queued + one writing).
    pub max_pending_batches: usize,
    /// Maximum rows per fetched batch.
    pub max_batch_rows: usize,
    /// Soft byte budget per batch.
    pub max_batch_bytes: usize,
    /// Hard cap for a single oversized row.
    pub hard_oversize_row_bytes: usize,
    /// Maximum prepared statements per connection.
    pub max_statements_per_conn: usize,
}

impl Default for StreamLimits {
    fn default() -> Self {
        Self {
            max_pending_batches: 2,
            max_batch_rows: 256,
            max_batch_bytes: 256 * 1024,
            hard_oversize_row_bytes: 16 * 1024 * 1024,
            max_statements_per_conn: 1024,
        }
    }
}

/// Independent MySQL OK/EOF status flags (G20).
/// Never derives `autocommit` as `!in_transaction`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MysqlStatusFlags {
    pub in_transaction: bool,
    pub autocommit: bool,
    pub warning_count: u16,
    pub last_insert_id: u64,
    pub affected_rows: u64,
}

/// One owned batch emitted by the blocking worker to the async writer.
#[derive(Debug)]
pub enum StreamBatch {
    Rows(Vec<Row>),
    Eof(MysqlStatusFlags),
    Error(DbError),
}

/// Bounded streaming handle returned by a blocking worker.
/// Dropping the handle (e.g. on client disconnect) triggers `cancel` so the
/// blocking worker stops and settles promptly.
pub struct BoundedRowStream {
    pub columns: Vec<ColumnMeta>,
    rx: mpsc::Receiver<StreamBatch>,
    cancel: Arc<AtomicBool>,
}

impl BoundedRowStream {
    pub fn channel(
        columns: Vec<ColumnMeta>,
        limits: StreamLimits,
    ) -> (mpsc::Sender<StreamBatch>, Arc<AtomicBool>, Self) {
        let cap = limits.max_pending_batches.max(1);
        let (tx, rx) = mpsc::channel(cap);
        let cancel = Arc::new(AtomicBool::new(false));
        let stream = Self {
            columns,
            rx,
            cancel: Arc::clone(&cancel),
        };
        (tx, cancel, stream)
    }

    pub async fn next_batch(&mut self) -> Option<StreamBatch> {
        self.rx.recv().await
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Drop for BoundedRowStream {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Accountable shutdown report for the MySQL listener (G20).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MysqlShutdownReport {
    pub accepted: u64,
    pub drained: u64,
    pub cancelled: u64,
    pub outstanding: u64,
    pub timed_out: bool,
    pub errors: u64,
}
