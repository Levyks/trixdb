//! Leaf scan and in-memory vector executors.


use std::collections::VecDeque;
use std::sync::Arc;

use trixdb_core::{ColumnMeta, DbError, Row};

use crate::rowstore::{LazyScan, RowLocation};

use super::{Executor, RowBuf};

pub struct VecExec {
    schema: Vec<ColumnMeta>,
    rows: VecExecRows,
}

enum VecExecRows {
    Owned(VecDeque<Row>),
    Shared {
        rows: Arc<Vec<Row>>,
        position: usize,
    },
}

impl VecExec {
    pub fn new(schema: Vec<ColumnMeta>, rows: Vec<Row>) -> Self {
        Self {
            schema,
            rows: VecExecRows::Owned(rows.into()),
        }
    }

    /// Share immutable input rows with join planning. Rows are cloned only if
    /// execution actually reaches them, avoiding a second full up-front copy
    /// of the outer join input.
    pub fn shared(schema: Vec<ColumnMeta>, rows: Arc<Vec<Row>>) -> Self {
        Self {
            schema,
            rows: VecExecRows::Shared { rows, position: 0 },
        }
    }
}

impl Executor for VecExec {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        match &mut self.rows {
            VecExecRows::Owned(rows) => match rows.pop_front() {
                Some(row) => {
                    *out.values_mut() = row.values;
                    Ok(true)
                }
                None => Ok(false),
            },
            VecExecRows::Shared { rows, position } => match rows.get(*position) {
                Some(row) => {
                    *position += 1;
                    out.set_from_slice(&row.values);
                    Ok(true)
                }
                None => Ok(false),
            },
        }
    }
}

/// Executor adapter over [`LazyScan`] (P3.3): yields decoded rows in scan
/// order with the table's schema. Pulling one row never materializes more
/// than a bounded chunk of the range behind it.
pub(crate) struct ScanExec {
    scan: LazyScan,
    schema: Vec<trixdb_core::ColumnMeta>,
    cancel: trixdb_core::cancel::Cancel,
    examined: u64,
}

impl ScanExec {
    pub(crate) fn with_row_loc_tracker(
        mut self,
        tracker: std::sync::Arc<std::sync::Mutex<Option<RowLocation>>>,
    ) -> Self {
        self.scan = self.scan.with_row_loc_tracker(tracker);
        self
    }
}

impl ScanExec {
    pub(crate) fn new(
        scan: LazyScan,
        schema: Vec<trixdb_core::ColumnMeta>,
        cancel: trixdb_core::cancel::Cancel,
    ) -> Self {
        Self {
            scan,
            schema,
            cancel,
            examined: 0,
        }
    }
}

impl Executor for ScanExec {
    fn schema(&self) -> &[trixdb_core::ColumnMeta] {
        &self.schema
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        // Cancellation is polled at least every 256 examined rows, counting
        // every consumed input row — including ones a parent filter will
        // drop, since the scan itself does the examining here.
        self.examined += 1;
        if self.examined.is_multiple_of(256) {
            self.cancel.check()?;
        }
        self.scan.next_row_into(out.values_mut())
    }

    fn drain(
        &mut self,
        sink: &mut dyn FnMut(&mut trixdb_core::Row) -> Result<(), DbError>,
    ) -> Result<(), DbError> {
        // Scratch-reusing push walk (P3.2): one row buffer for the whole
        // scan — no per-row allocation, no chunked intermediate copies, no
        // per-row virtual dispatch layers. Cancellation counting is
        // identical to the pull path: every examined row, checked every 256.
        let mut examined = self.examined;
        let cancel = self.cancel.clone();
        self.scan.scan_each(&mut |row: &mut trixdb_core::Row| {
            examined += 1;
            if examined.is_multiple_of(256) {
                cancel.check()?;
            }
            sink(row)
        })?;
        self.examined = examined;
        Ok(())
    }

    /// Scan output counting needs no decode at all (J2): rows the scan
    /// yields are exactly the visible entries in its ranges — the scan
    /// count walks them with the same visitors and visibility, counting
    /// instead of materializing. Predicates the range does not enforce
    /// never reach this operator as residuals — the planner keeps those in
    /// a filter above, which does not forward the count.
    fn count_output_exact(&mut self) -> Result<Option<u64>, DbError> {
        if self.scan.has_filter() {
            return Ok(None);
        }
        let count = self.scan.count_rows_exact()?;
        self.examined = self.examined.saturating_add(count);
        self.cancel.check()?;
        Ok(Some(count))
    }
}
