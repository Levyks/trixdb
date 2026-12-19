//! Ordered secondary-index range access: bound encoding, the resumable walk
//! over index entries and the lazy operator on top of it.
//!
//! The walk only locates base rows. Decoding, residual filtering and
//! projection belong to the caller's [`RowDecoder`], so the SQL frontend keeps
//! its selective decoding and typed comparisons without this crate naming them.

use std::collections::VecDeque;
use std::ops::ControlFlow;
use std::sync::Arc;

use trixdb_catalog::TableDef;
use trixdb_core::cancel::Cancel;
use trixdb_core::{ColumnMeta, DataType, DbError, Row, Value};
use trixdb_ir::access::RangeProgram;
use trixdb_storage::{FrozenReadView, key_codec};

use crate::volcano::{Executor, READ_AHEAD_BYTES, RowBuf};
use crate::{PointRead, read_row_bytes_with};

/// Outcome of encoding a range program's bounds for one execution.
pub enum RangeBinding {
    /// A NULL or contradictory bound: no row can match.
    Empty,
    /// A bound has no exact key form; the caller must use a scan.
    Unrepresentable,
    Walk(IndexWalk),
}

/// Position of one ordered walk. Owned by a single execution or cursor.
pub struct IndexWalk {
    table_id: u32,
    index_id: u32,
    index_columns: Vec<(DataType, bool)>,
    start: Vec<u8>,
    end: Vec<u8>,
    reverse: bool,
    done: bool,
    examined: u64,
    row_key: Vec<u8>,
}

impl IndexWalk {
    /// Encode `range`'s bounds against `table`. `probe` supplies the value of
    /// each bound slot for this execution, and is called in the order
    /// equality, lower, upper, stopping at the first bound that decides the
    /// outcome.
    pub fn bind(
        range: &RangeProgram,
        table: &TableDef,
        probe: &mut dyn FnMut(usize) -> Result<Value, DbError>,
    ) -> Result<RangeBinding, DbError> {
        if table.partition.is_some() {
            return Err(DbError::Unsupported(
                "program index range requires an unpartitioned table".into(),
            ));
        }
        let index = table
            .indexes
            .iter()
            .find(|index| index.id == range.index_id)
            .ok_or_else(|| {
                DbError::Internal(format!(
                    "program references missing index id {}",
                    range.index_id
                ))
            })?;
        if !index.is_physical_secondary() {
            return Err(DbError::Unsupported(
                "program IndexRange requires a physical secondary index".into(),
            ));
        }
        let first = index
            .columns
            .first()
            .ok_or_else(|| DbError::Internal(format!("index {} has no columns", index.id)))?;
        let column = &table.columns[first.column_idx];
        let base = key_codec::index_prefix(table.id, index.id);

        // `None`: NULL bound. `Some(None)`: no exact key form.
        let mut encode = |slot: usize| -> Result<Option<Option<Vec<u8>>>, DbError> {
            let value = probe(slot)?;
            if value.is_null() {
                return Ok(None);
            }
            let Some(canon) = column.probe_key(&value) else {
                return Ok(Some(None));
            };
            let mut key = base.clone();
            key_codec::encode_key_component_into(&canon, first.desc, &mut key);
            Ok(Some(Some(key)))
        };
        macro_rules! bound {
            ($slot:expr) => {
                match encode($slot)? {
                    None => return Ok(RangeBinding::Empty),
                    Some(None) => return Ok(RangeBinding::Unrepresentable),
                    Some(Some(key)) => key,
                }
            };
        }

        let (start, end) = if let Some(slot) = range.eq {
            let start = bound!(slot);
            let mut end = Vec::with_capacity(start.len());
            if !key_codec::prefix_successor_into(&start, &mut end) {
                return Ok(RangeBinding::Unrepresentable);
            }
            (start, end)
        } else {
            let start = match &range.lower {
                Some(lower) => {
                    let key = bound!(lower.probe);
                    if lower.inclusive {
                        key
                    } else {
                        let mut successor = Vec::with_capacity(key.len());
                        if !key_codec::prefix_successor_into(&key, &mut successor) {
                            return Ok(RangeBinding::Empty);
                        }
                        successor
                    }
                }
                None => {
                    let mut start = base.clone();
                    if !first.desc && range.skip_nulls {
                        start.push(key_codec::KEY_TAG_NON_NULL);
                    }
                    start
                }
            };
            let end = match &range.upper {
                Some(upper) => {
                    let key = bound!(upper.probe);
                    if upper.inclusive {
                        let mut successor = Vec::with_capacity(key.len());
                        if key_codec::prefix_successor_into(&key, &mut successor) {
                            successor
                        } else {
                            key_codec::row_prefix_end(table.id)
                        }
                    } else {
                        key
                    }
                }
                None => {
                    let mut successor = Vec::with_capacity(base.len());
                    if !key_codec::prefix_successor_into(&base, &mut successor) {
                        return Ok(RangeBinding::Unrepresentable);
                    }
                    successor
                }
            };
            (start, end)
        };
        if start >= end {
            return Ok(RangeBinding::Empty);
        }
        Ok(RangeBinding::Walk(IndexWalk {
            table_id: table.id,
            index_id: index.id,
            index_columns: index
                .columns
                .iter()
                .map(|c| (table.columns[c.column_idx].key_data_type(), c.desc))
                .collect(),
            start,
            end,
            reverse: range.reverse,
            done: false,
            examined: 0,
            row_key: Vec::with_capacity(32),
        }))
    }

    pub fn is_done(&self) -> bool {
        self.done
    }

    /// Pass base rows to `on_row` in index order until it returns `Break` or
    /// the range is exhausted. A later call resumes after the last entry.
    pub fn advance(
        &mut self,
        read: PointRead<'_>,
        cancel: &Cancel,
        on_row: &mut RowVisitor<'_>,
    ) -> Result<(), DbError> {
        if self.done {
            return Ok(());
        }
        let Self {
            table_id,
            index_id,
            index_columns,
            start,
            end,
            reverse,
            done,
            examined,
            row_key,
        } = self;
        if start.as_slice() >= end.as_slice() {
            *done = true;
            return Ok(());
        }
        let (table_id, index_id, reverse) = (*table_id, *index_id, *reverse);
        let mut last_key = Vec::new();
        let mut stopped = false;
        let mut walk_err: Option<DbError> = None;
        {
            let mut visitor =
                |key: &[u8], _value: &[u8]| -> Result<trixdb_storage::Visit, DbError> {
                    *examined += 1;
                    let outcome: Result<ControlFlow<()>, DbError> = (|| {
                        if examined.is_multiple_of(256) {
                            cancel.check()?;
                        }
                        let suffix = trixdb_rowstore::keyutil::index_key_pk_suffix_slice(
                            key,
                            table_id,
                            index_id,
                            index_columns,
                        )?;
                        row_key.clear();
                        row_key.extend_from_slice(&table_id.to_be_bytes());
                        row_key.push(key_codec::KIND_ROW);
                        row_key.extend_from_slice(suffix);
                        let mut flow = ControlFlow::Continue(());
                        read_row_bytes_with(read, 0, row_key, cancel, &mut |bytes| {
                            flow = on_row(bytes)?;
                            Ok(())
                        })?;
                        Ok(flow)
                    })();
                    match outcome {
                        Ok(ControlFlow::Continue(())) => Ok(trixdb_storage::Visit::Continue),
                        Ok(ControlFlow::Break(())) => {
                            stopped = true;
                            last_key.extend_from_slice(key);
                            Ok(trixdb_storage::Visit::Stop)
                        }
                        Err(error) => {
                            walk_err = Some(error);
                            Ok(trixdb_storage::Visit::Stop)
                        }
                    }
                };
            if reverse {
                read.scan_visit_reverse(0, start, end, &mut visitor)?;
            } else {
                read.scan_visit(0, start, end, &mut visitor)?;
            }
        }
        if let Some(error) = walk_err {
            return Err(error);
        }
        if !stopped {
            *done = true;
        } else if reverse {
            // The range end is exclusive.
            *end = last_key;
        } else {
            last_key.push(0);
            *start = last_key;
        }
        Ok(())
    }
}

/// Turns one base row into an output row.
pub trait RowDecoder: Send {
    /// Decode, apply the residual and project into `out`, which holds an
    /// earlier row's values to reuse. `false` rejects the row.
    fn decode(&mut self, bytes: &[u8], out: &mut Vec<Value>) -> Result<bool, DbError>;

    /// Called once per ordered walk batch, for execution counters.
    fn batch_started(&mut self) {}
}

/// Collect at most `limit` rows from a walk in one batch.
pub fn collect_index_range<D: RowDecoder>(
    walk: &mut IndexWalk,
    read: PointRead<'_>,
    cancel: &Cancel,
    limit: usize,
    decoder: &mut D,
) -> Result<Vec<Row>, DbError> {
    let mut rows = Vec::with_capacity(limit.min(32));
    if limit == 0 {
        return Ok(rows);
    }
    decoder.batch_started();
    let mut values = Vec::new();
    walk.advance(read, cancel, &mut |bytes| {
        if decoder.decode(bytes, &mut values)? {
            rows.push(Row::new(std::mem::take(&mut values)));
        }
        Ok(if rows.len() >= limit {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        })
    })?;
    Ok(rows)
}

/// Lazy index range over a frozen view. Batches grow so a short fetch reads
/// little and a long drain makes few walks.
type RowVisitor<'a> = dyn FnMut(&[u8]) -> Result<ControlFlow<()>, DbError> + 'a;

pub struct IndexRangeExec<D> {
    view: Arc<FrozenReadView>,
    walk: IndexWalk,
    decoder: D,
    schema: std::sync::Arc<[ColumnMeta]>,
    cancel: Cancel,
    batch: usize,
    queue: VecDeque<Row>,
    /// Row vectors consumers gave back, decoded into again.
    spare: Vec<Vec<Value>>,
}

impl<D: RowDecoder> IndexRangeExec<D> {
    const FIRST_BATCH: usize = 64;
    const MAX_BATCH: usize = 4096;

    pub fn new(
        view: Arc<FrozenReadView>,
        walk: IndexWalk,
        decoder: D,
        schema: std::sync::Arc<[ColumnMeta]>,
        cancel: Cancel,
    ) -> Self {
        Self {
            view,
            walk,
            decoder,
            schema,
            cancel,
            batch: Self::FIRST_BATCH,
            queue: VecDeque::with_capacity(Self::FIRST_BATCH),
            spare: Vec::new(),
        }
    }

    fn refill(&mut self) -> Result<(), DbError> {
        let target = self.batch;
        self.batch = (target * 4).min(Self::MAX_BATCH);
        self.decoder.batch_started();
        let Self {
            view,
            walk,
            decoder,
            cancel,
            queue,
            spare,
            ..
        } = self;
        let mut read_ahead = 0usize;
        let mut values = spare.pop().unwrap_or_default();
        let advanced = walk.advance(PointRead::Frozen(view.as_ref()), cancel, &mut |bytes| {
            if decoder.decode(bytes, &mut values)? {
                let next = spare.pop().unwrap_or_default();
                queue.push_back(Row::new(std::mem::replace(&mut values, next)));
                read_ahead = read_ahead.saturating_add(bytes.len());
            }
            Ok(if queue.len() >= target || read_ahead >= READ_AHEAD_BYTES {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            })
        });
        spare.push(values);
        advanced
    }
}

impl<D: RowDecoder> Executor for IndexRangeExec<D> {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        loop {
            if let Some(mut row) = self.queue.pop_front() {
                // The consumer's previous values come back for a later decode.
                std::mem::swap(out.values_mut(), &mut row.values);
                if self.spare.len() < Self::MAX_BATCH {
                    self.spare.push(row.values);
                }
                return Ok(true);
            }
            if self.walk.is_done() {
                return Ok(false);
            }
            self.cancel.check()?;
            self.refill()?;
        }
    }
}
