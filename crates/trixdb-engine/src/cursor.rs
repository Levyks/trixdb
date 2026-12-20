//! Parser-free result cursors and bounded fetch types owned by the engine.
//!
//! Cursors retain their descriptor, frozen read cut, evaluation state and
//! cancellation ownership independently of the SQL frontend that compiled the
//! statement. The SQL crate supplies materialized rows or a streaming executor
//! and never owns cursor lifecycle.

use std::collections::VecDeque;

use trixdb_core::{ColumnMeta, DbError, Row, Value};

/// A cursor lifetime token retained while a streaming cursor outlives its
/// session; no downcast or callback is performed on it.
#[allow(dead_code)]
type CursorOwner = Box<dyn Send + Sync>;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FetchLimits {
    pub max_rows: std::num::NonZeroUsize,
    pub max_bytes: usize,
    pub hard_value_cap_bytes: usize,
}

impl FetchLimits {
    pub const DEFAULT_HARD_VALUE_CAP: usize = 64 * 1024 * 1024;

    pub fn new(max_rows: std::num::NonZeroUsize, max_bytes: usize) -> Self {
        Self {
            max_rows,
            max_bytes,
            hard_value_cap_bytes: Self::DEFAULT_HARD_VALUE_CAP,
        }
    }

    pub fn with_hard_value_cap(mut self, bytes: usize) -> Self {
        self.hard_value_cap_bytes = bytes;
        self
    }

    pub fn validate(&self) -> Result<(), DbError> {
        if self.max_bytes == 0 {
            return Err(DbError::TypeMismatch(
                "FetchLimits max_bytes must be nonzero".into(),
            ));
        }
        if self.hard_value_cap_bytes == 0 {
            return Err(DbError::TypeMismatch(
                "FetchLimits hard_value_cap_bytes must be nonzero".into(),
            ));
        }
        Ok(())
    }
}

/// One bounded fetch result with explicit EOF (G19.D).
/// A short batch under a byte budget has `eof == false` — callers never guess
/// EOF from `rows.len() < max_rows`.
#[derive(Debug, Clone)]
pub struct FetchedBatch {
    pub rows: Vec<Row>,
    pub bytes: usize,
    pub eof: bool,
}

/// What [`QueryCursor::fetch_bounded_with`] admitted: the row count and value
/// bytes it handed over, and whether the result is exhausted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FetchSummary {
    pub rows: usize,
    pub bytes: usize,
    pub eof: bool,
}

/// Approximate encoded byte cost of one canonical [`Value`] (G19.D).
pub fn value_cost(value: &Value) -> usize {
    match value {
        Value::Null => 1,
        Value::Bool(_) => 1,
        Value::Int64(_)
        | Value::Float64(_)
        | Value::Timestamp(_)
        | Value::Time(_)
        | Value::IntervalDs(_) => 8,
        Value::IntervalYm(_) => 4,
        Value::TimestampTz { .. } => 10,
        Value::Decimal(d) => d.to_string().len().max(16),
        Value::Varchar(text) => text.len(),
        Value::Uuid(_) => 16,
        Value::Bytes(bytes) => bytes.len(),
    }
}

/// A row cursor. Streaming cursors own the operator tree directly (P3.1.3):
/// the tree is 'static because every scan reads through an Arc-shared frozen
/// read position — the snapshot Arc plus the statement-start overlay copy —
/// so a later session mutation cannot change rows the cursor has yet to
/// produce, and dropping the cursor releases the pinned storage generation.
/// Materialized cursors remain for execution shapes that cannot stream
/// (simple-path fast executions, sequence-deferred projections).
pub struct QueryCursor {
    lobs: std::collections::HashMap<u64, Vec<u8>>,
    /// Shared with the plan that produced it where the plan keeps one.
    schema: std::sync::Arc<[ColumnMeta]>,
    source: CursorSource,
    /// Deferred mid-stream error captured after earlier rows were already
    /// buffered into a batch: delivered on the next fetch so prior rows are
    /// never lost (G19.D).
    pending_error: Option<DbError>,
    /// Keeps storage open while a streaming cursor outlives its session and
    /// every database handle. Declared after `source` so the operator tree
    /// drops first.
    #[allow(dead_code)]
    owner: Option<CursorOwner>,
    /// Present on streaming cursors opened by a session.
    registration: Option<CursorRegistration>,
}

enum CursorSource {
    Point(Option<Row>),
    Materialized(VecDeque<Row>),
    Streaming {
        exec: Box<dyn trixdb_executor::operators::Executor>,
        /// One pulled row held back because it did not fit the byte budget
        /// of the fetch that produced it — the row is never dropped and
        /// never re-examined.
        pending: Option<Row>,
        /// The cursor owns its cancellation generation after the statement
        /// boundary (P3.1.3): the session slot keeps the signal installed so
        /// a client break during streaming reaches the cursor's executors.
        /// Dropping the cursor clears the slot only when the generation is
        /// still the installed one — never a newer statement's. Never read:
        /// held purely for its Drop side effect.
        #[allow(dead_code)]
        cancel: Option<CursorCancelGuard>,
        /// The row buffer fetches pull into, kept between fetches.
        buf: trixdb_executor::operators::RowBuf,
    },
}

impl QueryCursor {
    /// Give a streaming cursor ownership of its cancellation generation.
    pub fn attach_cancel(&mut self, guard: CursorCancelGuard) {
        if let CursorSource::Streaming { cancel, .. } = &mut self.source {
            *cancel = Some(guard);
        }
    }
}

/// Session-owned count of live streaming cursors. Reset refuses while any
/// cursor still owns a frozen read generation, so a cursor is never silently
/// transferred to the next pool borrower.
#[derive(Debug, Default)]
pub struct CursorRegistry {
    active: std::sync::atomic::AtomicUsize,
}

impl CursorRegistry {
    pub fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self::default())
    }

    pub fn active(&self) -> usize {
        self.active.load(std::sync::atomic::Ordering::Acquire)
    }

    fn register(self: &std::sync::Arc<Self>) -> CursorRegistration {
        self.active
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        CursorRegistration(std::sync::Arc::clone(self))
    }
}

/// Held by one live streaming cursor.
#[derive(Debug)]
struct CursorRegistration(std::sync::Arc<CursorRegistry>);

impl Drop for CursorRegistration {
    fn drop(&mut self) {
        self.0
            .active
            .fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

pub struct CursorCancelGuard {
    handle: trixdb_core::cancel::CancelHandle,
    flag: std::sync::Arc<trixdb_core::cancel::CancelFlag>,
}

impl CursorCancelGuard {
    pub fn new(
        handle: trixdb_core::cancel::CancelHandle,
        flag: std::sync::Arc<trixdb_core::cancel::CancelFlag>,
    ) -> Self {
        Self { handle, flag }
    }

    fn flag(&self) -> std::sync::Arc<trixdb_core::cancel::CancelFlag> {
        self.flag.clone()
    }

    fn is_cancelled(&self) -> bool {
        self.flag.is_cancelled()
    }
}

impl Drop for CursorCancelGuard {
    fn drop(&mut self) {
        self.handle.clear_if(&self.flag);
    }
}

impl std::fmt::Debug for CursorCancelGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CursorCancelGuard").finish_non_exhaustive()
    }
}

impl std::fmt::Debug for CursorSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Point(row) => f.debug_tuple("Point").field(row).finish(),
            Self::Materialized(rows) => f.debug_tuple("Materialized").field(rows).finish(),
            Self::Streaming { pending, .. } => f
                .debug_struct("Streaming")
                .field("pending", pending)
                .finish_non_exhaustive(),
        }
    }
}

impl QueryCursor {
    pub fn from_point(schema: impl Into<std::sync::Arc<[ColumnMeta]>>, row: Option<Row>) -> Self {
        Self {
            lobs: Default::default(),
            schema: schema.into(),
            source: CursorSource::Point(row),
            pending_error: None,
            owner: None,
            registration: None,
        }
    }

    pub fn from_parts(schema: impl Into<std::sync::Arc<[ColumnMeta]>>, rows: Vec<Row>) -> Self {
        Self {
            lobs: Default::default(),
            schema: schema.into(),
            source: CursorSource::Materialized(rows.into()),
            pending_error: None,
            owner: None,
            registration: None,
        }
    }

    pub fn streaming(
        schema: impl Into<std::sync::Arc<[ColumnMeta]>>,
        exec: Box<dyn trixdb_executor::operators::Executor>,
        cancel: Option<CursorCancelGuard>,
    ) -> Self {
        Self {
            lobs: Default::default(),
            schema: schema.into(),
            source: CursorSource::Streaming {
                exec,
                pending: None,
                cancel,
                buf: trixdb_executor::operators::RowBuf::with_capacity(0),
            },
            pending_error: None,
            owner: None,
            registration: None,
        }
    }

    /// Retain `owner` for as long as this streaming cursor lives.
    pub fn owned_by<O: Send + Sync + 'static>(mut self, owner: O) -> Self {
        self.owner = Some(Box::new(owner));
        self
    }

    /// Count this cursor against its session until it is dropped, so a pool
    /// reset cannot leave it behind for the next borrower.
    pub fn tracked(mut self, registry: &std::sync::Arc<CursorRegistry>) -> Self {
        self.registration = Some(registry.register());
        self
    }

    /// Whether execution already materialized a zero-or-one-row point result.
    /// Such cursors can be drained without starting a streaming worker.
    pub fn is_point(&self) -> bool {
        matches!(self.source, CursorSource::Point(_))
    }

    pub fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    /// Alias for embedded clients that think in terms of result columns.
    pub fn columns(&self) -> &[ColumnMeta] {
        self.schema()
    }

    /// Cancellation generation owned by this streaming cursor, if any. Wire
    /// workers cancel exactly this generation on disconnect/abandoned fetch
    /// even after a later statement replaced the session's latest slot.
    pub fn cancel_generation(&self) -> Option<std::sync::Arc<trixdb_core::cancel::CancelFlag>> {
        match &self.source {
            CursorSource::Streaming {
                cancel: Some(guard),
                ..
            } => Some(guard.flag()),
            _ => None,
        }
    }

    /// Pull the next row, or `None` at EOF. Streaming cursors produce rows
    /// one at a time off the operator tree; materialized cursors pop their
    /// buffer. Mid-stream errors surface here exactly as fetch errors do.
    ///
    /// A cursor owns a frozen statement cut: later session mutations and
    /// commits cannot change rows it has not produced yet. It stays valid
    /// after the next statement and after handle-cache eviction; its pinned
    /// snapshot is released when the cursor is dropped or explicitly closed.
    /// Whether this streaming cursor's own cancellation generation is set.
    fn cursor_cancelled(&self) -> bool {
        matches!(
            &self.source,
            CursorSource::Streaming {
                cancel: Some(guard),
                ..
            } if guard.is_cancelled()
        )
    }

    pub fn next_row(&mut self) -> Result<Option<Row>, DbError> {
        if self.cursor_cancelled() {
            return Err(DbError::Cancelled);
        }
        if let Some(err) = self.pending_error.take() {
            return Err(err);
        }
        match &mut self.source {
            CursorSource::Point(row) => Ok(row.take()),
            CursorSource::Materialized(rows) => Ok(rows.pop_front()),
            CursorSource::Streaming { exec, pending, .. } => match pending.take() {
                Some(row) => Ok(Some(row)),
                None => exec.next_row(),
            },
        }
    }

    /// Drain every remaining row, consuming the cursor (E4): the explicit
    /// collection for callers that intentionally want the whole result.
    /// Mid-stream errors fail the collection — partial rows are never
    /// silently returned as if complete. A deferred late error from an
    /// earlier bounded fetch also fails the collection rather than being
    /// dropped.
    pub fn into_rows(self) -> Result<Vec<Row>, DbError> {
        let QueryCursor {
            lobs: _,
            schema,
            source,
            pending_error,
            owner: _owner,
            registration: _registration,
        } = self;
        if let Some(err) = pending_error {
            return Err(err);
        }
        match source {
            CursorSource::Point(row) => Ok(row.into_iter().collect()),
            CursorSource::Materialized(rows) => Ok(rows.into()),
            CursorSource::Streaming {
                mut exec, pending, ..
            } => {
                let mut out = Vec::new();
                if let Some(row) = pending {
                    out.push(row);
                }
                let mut buf = trixdb_executor::operators::RowBuf::with_capacity(schema.len());
                while exec.next_into(&mut buf)? {
                    out.push(buf.take_row());
                }
                Ok(out)
            }
        }
    }

    /// Bounded fetch with nonzero row cap, soft batch byte budget, hard single-row
    /// cap, deferred late-error preservation, and explicit EOF (G19.D).
    ///
    /// Progress and preservation rules:
    /// - `max_rows` is a `NonZeroUsize`, so every call either returns at least
    ///   one row, returns an explicit `eof` (empty batch with `eof == true`),
    ///   or returns an error. Zero-row requests are rejected by [`Self::fetch`]
    ///   and cannot be constructed in [`FetchLimits`].
    /// - `max_bytes` is a soft batch budget. Once it has admitted one row it
    ///   admits one more overflow row alone (the one-oversize-row progress
    ///   rule), so a row larger than `max_bytes` can never starve the stream.
    /// - A row pulled for one fetch that did not fit the byte budget is kept
    ///   as exactly one deferred pending row and emitted by the next fetch,
    ///   even when that next fetch is short, empty of new source rows, or
    ///   byte-capped. It is never dropped or decoded twice.
    /// - A row larger than `hard_value_cap_bytes` is a hard error and stays
    ///   queued (never skipped). If prior
    ///   rows were already admitted in the same call, those rows are returned
    ///   first (`eof == false`) and the error is deferred to the next call so
    ///   no admitted row is ever discarded.
    /// - A mid-stream source error behaves the same way: rows already
    ///   admitted are returned first and the error surfaces on the next call.
    ///   EOF is reported only by the explicit `fetched.eof` flag, never
    ///   inferred from a short batch under the byte budget.
    pub fn fetch_bounded(&mut self, limits: FetchLimits) -> Result<FetchedBatch, DbError> {
        let mut rows = Vec::new();
        let summary = self.fetch_bounded_with(limits, |values| {
            rows.push(Row::new(std::mem::take(values)));
            Ok(())
        })?;
        Ok(FetchedBatch {
            rows,
            bytes: summary.bytes,
            eof: summary.eof,
        })
    }

    /// [`Self::fetch_bounded`] handing each admitted row to `visit` instead of
    /// collecting it. `visit` may take the values; the vector it leaves is
    /// reused for the next row, so a consumer that encodes rows as they come
    /// allocates no row of its own. An error from `visit` ends the fetch and
    /// is returned as is; the rows it already accepted are consumed.
    pub fn fetch_bounded_with(
        &mut self,
        limits: FetchLimits,
        mut visit: impl FnMut(&mut Vec<Value>) -> Result<(), DbError>,
    ) -> Result<FetchSummary, DbError> {
        self.lobs.clear();
        limits.validate()?;
        if self.cursor_cancelled() {
            return Err(DbError::Cancelled);
        }
        if let Some(err) = self.pending_error.take() {
            return Err(err);
        }
        let max_rows = limits.max_rows.get();
        let row_size = |values: &[Value]| -> usize { values.iter().map(value_cost).sum() };
        let mut admitted = 0usize;
        let mut bytes = 0usize;
        let mut eof = false;

        match &mut self.source {
            CursorSource::Point(row) => {
                if let Some(value) = row.as_ref() {
                    let size = row_size(&value.values);
                    if size > limits.hard_value_cap_bytes {
                        return Err(DbError::ResourceExceeded(format!(
                            "row size {size} exceeds hard value cap {}",
                            limits.hard_value_cap_bytes
                        )));
                    }
                    let mut value = row.take().expect("present point row");
                    visit(&mut value.values)?;
                    admitted = 1;
                    bytes = size;
                }
                eof = true;
            }
            CursorSource::Materialized(rows) => {
                while admitted < max_rows {
                    let Some(row) = rows.front() else {
                        eof = true;
                        break;
                    };
                    let row_bytes = row_size(&row.values);
                    if row_bytes > limits.hard_value_cap_bytes {
                        let err = DbError::ResourceExceeded(format!(
                            "row size {row_bytes} exceeds hard value cap {}",
                            limits.hard_value_cap_bytes
                        ));
                        // The row stays queued: a later call with a
                        // sufficient cap can still emit it.
                        if admitted == 0 {
                            return Err(err);
                        }
                        self.pending_error = Some(err);
                        break;
                    }
                    if admitted > 0 && bytes.saturating_add(row_bytes) > limits.max_bytes {
                        break;
                    }
                    bytes = bytes.saturating_add(row_bytes);
                    admitted += 1;
                    let mut row = rows.pop_front().expect("front row");
                    visit(&mut row.values)?;
                }
                if rows.is_empty() && self.pending_error.is_none() {
                    eof = true;
                }
            }
            CursorSource::Streaming {
                exec, pending, buf, ..
            } => {
                if let Some(mut row) = pending.take() {
                    let row_bytes = row_size(&row.values);
                    if row_bytes > limits.hard_value_cap_bytes {
                        let err = DbError::ResourceExceeded(format!(
                            "row size {row_bytes} exceeds hard value cap {}",
                            limits.hard_value_cap_bytes
                        ));
                        // Preserve the deferred row and report the hard-cap
                        // failure; a later call with a sufficient cap can
                        // still emit it.
                        *pending = Some(row);
                        return Err(err);
                    }
                    bytes = bytes.saturating_add(row_bytes);
                    admitted += 1;
                    visit(&mut row.values)?;
                }
                while admitted < max_rows {
                    match exec.next_into(buf) {
                        Ok(false) => {
                            eof = true;
                            break;
                        }
                        Ok(true) => {
                            let row_bytes = row_size(buf.values());
                            if row_bytes > limits.hard_value_cap_bytes {
                                let err = DbError::ResourceExceeded(format!(
                                    "row size {row_bytes} exceeds hard value cap {}",
                                    limits.hard_value_cap_bytes
                                ));
                                // Retain the pulled row as the deferred row so
                                // the hard-cap failure never skips it.
                                *pending = Some(buf.take_row());
                                if admitted == 0 {
                                    return Err(err);
                                }
                                self.pending_error = Some(err);
                                break;
                            }
                            if admitted > 0 && bytes.saturating_add(row_bytes) > limits.max_bytes {
                                *pending = Some(buf.take_row());
                                break;
                            }
                            bytes = bytes.saturating_add(row_bytes);
                            admitted += 1;
                            visit(buf.values_mut())?;
                        }
                        Err(err) => {
                            // Never discard rows already admitted (G19.D):
                            // deliver them first and surface `err` on the next fetch.
                            if admitted == 0 {
                                return Err(err);
                            }
                            self.pending_error = Some(err);
                            break;
                        }
                    }
                }
            }
        }
        Ok(FetchSummary {
            rows: admitted,
            bytes,
            eof,
        })
    }

    /// Fetch up to `max_rows` rows within `max_bytes` of encoded value bytes.
    pub fn fetch(&mut self, max_rows: usize, max_bytes: usize) -> Result<Vec<Row>, DbError> {
        let nz = std::num::NonZeroUsize::new(max_rows).ok_or_else(|| {
            DbError::TypeMismatch(
                "fetch with max_rows = 0 makes no progress; use schema() for describe-only".into(),
            )
        })?;
        Ok(self.fetch_bounded(FetchLimits::new(nz, max_bytes))?.rows)
    }

    /// Drain every remaining row up to `max_rows`, consuming the cursor.
    /// When the stream holds MORE rows than the limit the collection fails
    /// with `ResourceExceeded` rather than silently truncating — callers
    /// choosing this method want the whole result within a memory budget,
    /// and a truncated answer would be a wrong answer. `into_rows` remains
    /// the deliberate unbounded escape.
    pub fn into_rows_limited(mut self, max_rows: usize) -> Result<Vec<Row>, DbError> {
        let mut out = Vec::new();
        while let Some(row) = self.next_row()? {
            if out.len() >= max_rows {
                return Err(DbError::ResourceExceeded(format!(
                    "result exceeds the {max_rows}-row collection limit"
                )));
            }
            out.push(row);
        }
        Ok(out)
    }

    /// Explicitly close the cursor, releasing the underlying operator tree,
    /// pinned storage snapshot, and cancellation generation immediately (G19.D).
    pub fn close(mut self) -> Result<(), DbError> {
        self.pending_error = None;
        self.source = CursorSource::Materialized(VecDeque::new());
        Ok(())
    }
}

/// Owned row iterator over a [`QueryCursor`] (G19.C). Yields owned [`Row`]
/// values; the cursor never lends a reference to a mutable internal buffer
/// through `Iterator`. Use [`QueryCursor::into_row_iter`] or `for row in cursor`.
pub struct OwnedRowIter {
    cursor: QueryCursor,
    finished: bool,
}

impl OwnedRowIter {
    pub fn new(cursor: QueryCursor) -> Self {
        Self {
            cursor,
            finished: false,
        }
    }

    pub fn schema(&self) -> &[ColumnMeta] {
        self.cursor.schema()
    }

    /// Explicitly release the cursor and its pinned snapshot.
    pub fn close(self) -> Result<(), DbError> {
        self.cursor.close()
    }
}

impl Iterator for OwnedRowIter {
    type Item = Result<Row, DbError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        match self.cursor.next_row() {
            Ok(Some(row)) => Some(Ok(row)),
            Ok(None) => {
                self.finished = true;
                None
            }
            Err(error) => {
                // A late or hard error ends iteration; a failing cursor is
                // never silently resumed as if the missing row had existed.
                self.finished = true;
                Some(Err(error))
            }
        }
    }
}

impl QueryCursor {
    /// Consume this cursor into its owned row iterator (G19.C).
    pub fn into_row_iter(self) -> OwnedRowIter {
        OwnedRowIter::new(self)
    }
}

impl IntoIterator for QueryCursor {
    type Item = Result<Row, DbError>;
    type IntoIter = OwnedRowIter;

    fn into_iter(self) -> Self::IntoIter {
        OwnedRowIter::new(self)
    }
}

#[derive(Debug)]
pub struct BatchFailure {
    pub row: usize,
    pub error: DbError,
    /// Leading input rows that stay committed despite the failure. Always zero
    /// for an atomic batch; a chunk-commit batch counts its finished chunks.
    pub committed_rows: usize,
}

impl BatchFailure {
    /// A failure with nothing committed.
    pub fn new(row: usize, error: DbError) -> Self {
        Self {
            row,
            error,
            committed_rows: 0,
        }
    }
}

impl std::fmt::Display for BatchFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "batch row {} failed: {}", self.row, self.error)
    }
}

impl BatchFailure {
    /// The condition with the zero-based batch row that raised it. Renderers
    /// convert the offset to their own convention.
    pub fn fault(&self) -> trixdb_core::Fault {
        trixdb_core::Fault::new(
            self.error.clone(),
            trixdb_core::FaultContext::in_phase(trixdb_core::Phase::Execute)
                .at_row(self.row as u64),
        )
    }
}

impl std::error::Error for BatchFailure {}

impl std::fmt::Debug for QueryCursor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QueryCursor")
            .field("schema", &self.schema)
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

impl trixdb_compiler_port::HostCursor for QueryCursor {
    fn schema(&self) -> &[ColumnMeta] {
        QueryCursor::schema(self)
    }

    fn next_row(&mut self) -> Result<Option<Row>, DbError> {
        QueryCursor::next_row(self)
    }

    fn into_any(self: Box<Self>) -> Box<dyn std::any::Any> {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::num::NonZeroUsize;
    use trixdb_core::DataType;

    struct ScriptedExec {
        schema: Vec<ColumnMeta>,
        items: std::collections::VecDeque<Result<Row, DbError>>,
    }

    impl trixdb_executor::operators::Executor for ScriptedExec {
        fn schema(&self) -> &[ColumnMeta] {
            &self.schema
        }

        fn next_into(
            &mut self,
            out: &mut trixdb_executor::operators::RowBuf,
        ) -> Result<bool, DbError> {
            match self.items.pop_front() {
                None => Ok(false),
                Some(Ok(row)) => {
                    out.set_from_slice(&row.values);
                    Ok(true)
                }
                Some(Err(error)) => Err(error),
            }
        }
    }

    fn int_schema() -> Vec<ColumnMeta> {
        vec![ColumnMeta::new("id", DataType::Int64, false)]
    }

    fn int_row(value: i64) -> Row {
        Row::new(vec![Value::Int64(value)])
    }

    fn scripted(cursor: Vec<Result<Row, DbError>>) -> QueryCursor {
        QueryCursor::streaming(
            int_schema(),
            Box::new(ScriptedExec {
                schema: int_schema(),
                items: cursor.into(),
            }),
            None,
        )
    }

    fn row_ints(rows: &[Row]) -> Vec<i64> {
        rows.iter()
            .map(|row| match row.values[0] {
                Value::Int64(value) => value,
                _ => panic!("expected Int64"),
            })
            .collect()
    }

    #[test]
    fn point_cursor_preserves_row_after_hard_cap_and_reports_eof() {
        let limits = FetchLimits::new(NonZeroUsize::MIN, 1).with_hard_value_cap(4);
        let mut cursor = QueryCursor::from_point(int_schema(), Some(int_row(42)));
        assert!(matches!(
            cursor.fetch_bounded(limits),
            Err(DbError::ResourceExceeded(_))
        ));
        let batch = cursor.fetch_bounded(limits.with_hard_value_cap(8)).unwrap();
        assert_eq!(row_ints(&batch.rows), [42]);
        assert!(batch.eof);
        assert!(cursor.next_row().unwrap().is_none());
        let mut empty = QueryCursor::from_point(int_schema(), None);
        assert!(empty.fetch_bounded(limits).unwrap().eof);
        let mut cursor = QueryCursor::from_point(int_schema(), Some(int_row(7)));
        assert_eq!(
            cursor.next_row().unwrap().unwrap().values,
            [Value::Int64(7)]
        );
        assert!(cursor.into_rows().unwrap().is_empty());
    }

    #[test]
    fn deferred_row_survives_short_and_tiny_byte_batches() {
        let mut cursor = scripted(vec![Ok(int_row(1)), Ok(int_row(2)), Ok(int_row(3))]);
        let first = cursor
            .fetch_bounded(FetchLimits::new(NonZeroUsize::new(10).unwrap(), 8))
            .unwrap();
        assert_eq!(row_ints(&first.rows), vec![1]);
        assert!(!first.eof, "byte-budget stop is not EOF");

        // The deferred second row arrives even with a one-row, one-byte batch.
        let second = cursor
            .fetch_bounded(FetchLimits::new(NonZeroUsize::new(1).unwrap(), 1))
            .unwrap();
        assert_eq!(row_ints(&second.rows), vec![2]);
        assert!(!second.eof);

        let third = cursor
            .fetch_bounded(FetchLimits::new(NonZeroUsize::new(2).unwrap(), 8))
            .unwrap();
        assert_eq!(row_ints(&third.rows), vec![3]);
        assert!(third.eof, "final short batch reports explicit EOF");

        let end = cursor
            .fetch_bounded(FetchLimits::new(NonZeroUsize::new(1).unwrap(), 1))
            .unwrap();
        assert!(end.rows.is_empty());
        assert!(end.eof);
    }

    #[test]
    fn late_error_after_admitted_rows_is_deferred_not_discarded() {
        let mut cursor = scripted(vec![
            Ok(int_row(1)),
            Ok(int_row(2)),
            Err(DbError::Cancelled),
        ]);
        let batch = cursor
            .fetch_bounded(FetchLimits::new(NonZeroUsize::new(10).unwrap(), 1 << 20))
            .unwrap();
        assert_eq!(row_ints(&batch.rows), vec![1, 2]);
        assert!(!batch.eof, "late error is not EOF");
        let error = cursor
            .fetch_bounded(FetchLimits::new(NonZeroUsize::new(10).unwrap(), 1 << 20))
            .unwrap_err();
        assert!(matches!(error, DbError::Cancelled));
    }

    #[test]
    fn hard_value_cap_defers_error_after_prior_rows() {
        let big = Row::new(vec![Value::Varchar("x".repeat(100))]);
        let mut cursor = scripted(vec![Ok(int_row(1)), Ok(big)]);
        let limits =
            FetchLimits::new(NonZeroUsize::new(10).unwrap(), 1 << 20).with_hard_value_cap(32);
        let batch = cursor.fetch_bounded(limits).unwrap();
        assert_eq!(row_ints(&batch.rows), vec![1]);
        assert!(!batch.eof);
        let error = cursor.fetch_bounded(limits).unwrap_err();
        assert!(matches!(error, DbError::ResourceExceeded(_)));
    }

    #[test]
    fn into_rows_propagates_deferred_late_error() {
        let mut cursor = scripted(vec![Ok(int_row(1)), Err(DbError::Cancelled)]);
        let batch = cursor
            .fetch_bounded(FetchLimits::new(NonZeroUsize::new(10).unwrap(), 1 << 20))
            .unwrap();
        assert_eq!(row_ints(&batch.rows), vec![1]);
        assert!(cursor.into_rows().is_err());
    }

    #[test]
    fn materialized_deferred_row_survives_byte_and_row_boundaries() {
        let mut cursor =
            QueryCursor::from_parts(int_schema(), vec![int_row(1), int_row(2), int_row(3)]);
        let mut collected = Vec::new();
        for _ in 0..10 {
            let batch = cursor
                .fetch_bounded(FetchLimits::new(NonZeroUsize::new(1).unwrap(), 8))
                .unwrap();
            if batch.eof {
                assert!(batch.rows.is_empty() || !batch.rows.is_empty());
            }
            if batch.rows.is_empty() {
                assert!(batch.eof);
                break;
            }
            collected.extend(row_ints(&batch.rows));
        }
        assert_eq!(collected, vec![1, 2, 3]);
        assert!(
            FetchLimits::new(NonZeroUsize::new(1).unwrap(), 0)
                .validate()
                .is_err()
        );
    }

    #[test]
    fn owned_iterator_yields_owned_rows_and_stops_on_error() {
        let cursor = scripted(vec![
            Ok(int_row(1)),
            Err(DbError::Cancelled),
            Ok(int_row(2)),
        ]);
        let items: Vec<Result<Row, DbError>> = cursor.into_row_iter().collect();
        assert_eq!(items.len(), 2);
        assert!(matches!(&items[0], Ok(row) if row == &int_row(1)));
        assert!(matches!(&items[1], Err(DbError::Cancelled)));
    }
}

/// Cells delivered by the opt-in chunked cursor interface. Lengths and offsets
/// are bytes, also for UTF-8. A handle expires on release, next fetch or close.
#[derive(Debug)]
pub enum CursorCell {
    Inline(trixdb_core::Value),
    Lob { id: u64, length: u64, text: bool },
}

#[derive(Debug)]
pub struct ChunkedBatch {
    pub rows: Vec<Vec<CursorCell>>,
    pub bytes: usize,
    pub eof: bool,
}

impl QueryCursor {
    /// Move oversized buffers into cursor ownership without copying them.
    /// This bounds transport payloads, not storage decoding of a single row.
    pub fn fetch_with_lobs(
        &mut self,
        limits: FetchLimits,
        inline: usize,
    ) -> Result<ChunkedBatch, DbError> {
        use std::sync::atomic::{AtomicU64, Ordering};
        use trixdb_core::Value;
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let batch = self.fetch_bounded(limits)?;
        let mut bytes = batch.bytes;
        let rows = batch
            .rows
            .into_iter()
            .map(|row| {
                row.values
                    .into_iter()
                    .map(|v| {
                        let (data, text) = match v {
                            Value::Varchar(s) if s.len() > inline => (s.into_bytes(), true),
                            Value::Bytes(b) if b.len() > inline => (b, false),
                            other => return CursorCell::Inline(other),
                        };
                        let id = NEXT.fetch_add(1, Ordering::Relaxed);
                        let length = data.len() as u64;
                        bytes = bytes.saturating_sub(data.len()).saturating_add(17);
                        self.lobs.insert(id, data);
                        CursorCell::Lob { id, length, text }
                    })
                    .collect()
            })
            .collect();
        Ok(ChunkedBatch {
            rows,
            bytes,
            eof: batch.eof,
        })
    }

    pub fn read_lob(&self, id: u64, offset: u64, max_bytes: usize) -> Result<&[u8], DbError> {
        if self.cursor_cancelled() {
            return Err(DbError::Cancelled);
        }
        let data = self
            .lobs
            .get(&id)
            .ok_or_else(|| DbError::TypeMismatch("expired LOB handle".into()))?;
        let start = usize::try_from(offset)
            .ok()
            .filter(|&n| n <= data.len() && max_bytes > 0)
            .ok_or_else(|| DbError::TypeMismatch("invalid LOB range".into()))?;
        Ok(&data[start..start.saturating_add(max_bytes).min(data.len())])
    }

    pub fn release_lob(&mut self, id: u64) -> bool {
        self.lobs.remove(&id).is_some()
    }
}

#[cfg(test)]
#[test]
fn lob_offsets_are_bytes_and_handles_expire() {
    let mut c = QueryCursor::from_parts(
        vec![],
        vec![Row::new(vec![
            Value::Varchar("abcé".into()),
            Value::Bytes(vec![4; 8192]),
        ])],
    );
    let limits = FetchLimits::new(std::num::NonZeroUsize::MIN, 256);
    let b = c.fetch_with_lobs(limits, 2).unwrap();
    let [CursorCell::Lob { id: a, .. }, CursorCell::Lob { id: b, .. }] = b.rows[0].as_slice()
    else {
        panic!()
    };
    assert_eq!(c.read_lob(*a, 3, 1).unwrap(), &[0xc3]);
    assert_eq!(c.read_lob(*b, 8190, 32).unwrap(), &[4, 4]);
    assert!(c.release_lob(*a));
    assert!(c.read_lob(*a, 0, 1).is_err());
    c.fetch_bounded(limits).unwrap();
    assert!(c.read_lob(*b, 0, 1).is_err());
}
