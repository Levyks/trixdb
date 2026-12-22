//! Probes that mostly move forward through the rows of a table.
//!
//! An outer side read in key order asks a child table for one run of
//! neighbours after another. Seeking each costs far more than reading it, so
//! a probe also reads what follows, and the next one looks there first. What
//! was read is only a shortcut: a key outside it is sought as ever.

use std::sync::Arc;

use trixdb_core::{DbError, PartitionId, Value};
use trixdb_ir::controls::PlanInstrumentation;
use trixdb_storage::{FrozenReadView, Visit};

use crate::scan::decode_accepted;
use crate::volcano::READ_AHEAD_BYTES;

/// Rows the first probe of a run reads at least, and any probe at most.
const FIRST_ROWS: usize = 16;
const MOST_ROWS: usize = 256;
/// Probes in a row that did not find their key ahead before reading ahead
/// stops, and how many go by until it is tried again.
const MISSES: u32 = 4;
const PAUSE: u32 = 512;

struct Stored {
    key: usize,
    row: usize,
    end: usize,
    /// The row was too large to read ahead; only its key is kept.
    deferred: bool,
}

pub(crate) struct ReadAhead {
    read: Arc<FrozenReadView>,
    partition: PartitionId,
    needed: Option<Vec<bool>>,
    instr: Option<Arc<PlanInstrumentation>>,
    /// The end of the table: nothing is read past it.
    limit: Vec<u8>,
    /// Stored rows, one after the other, each led by its key. They are all
    /// the rows from `from` to the last of them, or to the end of the table
    /// if `complete`.
    bytes: Vec<u8>,
    rows: Vec<Stored>,
    from: Vec<u8>,
    complete: bool,
    /// Every row of the current probe was read, though not those after it.
    drained: bool,
    /// The next row to hand out.
    at: usize,
    /// Where the current probe ends.
    end: Vec<u8>,
    ahead: usize,
    misses: u32,
    pause: u32,
}

impl ReadAhead {
    pub(crate) fn new(
        read: Arc<FrozenReadView>,
        partition: PartitionId,
        needed: Option<Vec<bool>>,
        instr: Option<Arc<PlanInstrumentation>>,
        limit: Vec<u8>,
    ) -> Self {
        Self {
            read,
            partition,
            needed,
            instr,
            limit,
            bytes: Vec::new(),
            rows: Vec::new(),
            from: Vec::new(),
            complete: false,
            drained: false,
            at: 0,
            end: Vec::new(),
            ahead: FIRST_ROWS,
            misses: 0,
            pause: 0,
        }
    }

    fn key(&self, row: &Stored) -> &[u8] {
        &self.bytes[row.key..row.row]
    }

    /// Whether probes find their rows already read.
    pub(crate) fn pays(&self) -> bool {
        self.ahead > FIRST_ROWS && self.pause == 0
    }

    /// Hand out the rows from `start` up to `end` next.
    pub(crate) fn aim(&mut self, start: &[u8], end: &[u8]) -> Result<(), DbError> {
        self.end.clear();
        self.end.extend_from_slice(end);
        let covered = self.from.as_slice() <= start
            && !self.from.is_empty()
            && (self.complete || self.rows.last().is_some_and(|last| self.key(last) >= start));
        if covered {
            // Usually the row after those of the probe before.
            let behind = self.at > 0 && self.key(&self.rows[self.at - 1]) >= start;
            let from = if behind { 0 } else { self.at };
            let ahead = &self.rows[from..];
            if ahead.first().is_some_and(|row| self.key(row) < start) {
                self.at = from + ahead.partition_point(|row| self.key(row) < start);
            } else {
                self.at = from;
            }
            self.drained = false;
            self.misses = 0;
            return Ok(());
        }
        if self.pause > 0 {
            self.pause -= 1;
        } else if !self.from.is_empty() {
            // The key right after what was read is no miss: the run was only
            // too short.
            if self.at == self.rows.len() && self.misses == 0 && !self.rows.is_empty() {
                self.ahead = (self.ahead * 2).min(MOST_ROWS);
                self.misses = 1;
            } else {
                self.misses += 1;
                self.ahead = FIRST_ROWS;
                if self.misses > MISSES {
                    self.misses = 0;
                    self.pause = PAUSE;
                }
            }
        }
        self.from.clear();
        self.from.extend_from_slice(start);
        self.fill()
    }

    /// Replace what was read by the rows from `from` on.
    fn fill(&mut self) -> Result<(), DbError> {
        self.bytes.clear();
        self.rows.clear();
        self.at = 0;
        let (bytes, rows) = (&mut self.bytes, &mut self.rows);
        let alone = self.pause > 0;
        let limit = if alone { &self.end } else { &self.limit };
        let most = if alone { MOST_ROWS } else { self.ahead };
        let mut stopped = false;
        if let Some(instr) = &self.instr {
            instr.stats.count(&instr.stats.scan_visit_calls, 1);
        }
        self.read
            .scan_visit(self.partition, &self.from, limit, &mut |key, row| {
                let deferred = row.len() > READ_AHEAD_BYTES;
                let start = bytes.len();
                bytes.extend_from_slice(key);
                let row_start = bytes.len();
                if !deferred {
                    bytes.extend_from_slice(row);
                }
                rows.push(Stored {
                    key: start,
                    row: row_start,
                    end: bytes.len(),
                    deferred,
                });
                stopped = rows.len() >= most || bytes.len() >= READ_AHEAD_BYTES;
                Ok(if stopped {
                    Visit::Stop
                } else {
                    Visit::Continue
                })
            })?;
        // Up to the end of the probe alone says nothing of the rows after it.
        self.complete = !stopped && !alone;
        self.drained = !stopped && alone;
        Ok(())
    }

    pub(crate) fn next_row_into(&mut self, out: &mut Vec<Value>) -> Result<bool, DbError> {
        if self.at == self.rows.len() {
            if self.complete || self.drained {
                return Ok(false);
            }
            let Some(last) = self.rows.last() else {
                return Ok(false);
            };
            // The rows of this probe may go on past what was read.
            let mut next = std::mem::take(&mut self.from);
            next.clear();
            next.extend_from_slice(self.key(last));
            next.push(0);
            self.from = next;
            if self.from >= self.end {
                return Ok(false);
            }
            self.ahead = (self.ahead * 2).min(MOST_ROWS);
            self.fill()?;
            if self.rows.is_empty() {
                return Ok(false);
            }
        }
        let row = &self.rows[self.at];
        let key = self.key(row);
        if key >= self.end.as_slice() {
            return Ok(false);
        }
        let (needed, instr) = (self.needed.as_deref(), self.instr.as_deref());
        if let Some(instr) = instr {
            instr.examined(1);
        }
        if row.deferred {
            self.read.get_with(self.partition, key, &mut |bytes| {
                decode_accepted(None, bytes, needed, instr, out).map(|_| ())
            })?;
        } else {
            decode_accepted(None, &self.bytes[row.row..row.end], needed, instr, out)?;
        }
        self.at += 1;
        Ok(true)
    }
}
