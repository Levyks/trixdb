//! Prepared statement handles and the execution surface (P2).
//!
//! A `Prepared` captures everything about a statement that is independent of
//! parameter values and execution-time state: the parsed statement, the
//! context fingerprint it was compiled under, the catalog generation it was
//! validated against, and its result metadata. It holds no snapshot, no
//! rows, no bind values, no mutable buffers and no sequence values — those
//! belong to each execution. Because the operator tree is re-bound per
//! execution in this slice, the statement clock (NOW()/SYSDATE) and sequence
//! allocations are naturally per execution; when the operator tree becomes
//! cacheable the clock must become an execution-time slot rather than a
//! bind-time literal (documented in the roadmap ledger).

use std::collections::VecDeque;
use std::sync::Arc;

use trixdb_core::{ColumnMeta, DbError, Row, Value};

use trixdb_core::Dialect;
use crate::parser::ParsedStatement;

/// What kind of statement a prepared handle represents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatementKind {
    Query,
    Mutation,
    MutationReturning,
    Command,
}

/// Metadata for one parameter placeholder.
#[derive(Debug, Clone)]
pub struct ParameterMeta {
    /// Zero-based slot in the argument array.
    pub position: usize,
    /// Type when the statement context determines it; open otherwise.
    pub data_type: Option<trixdb_core::DataType>,
}

/// Metadata for one result column.
#[derive(Debug, Clone)]
pub struct ResultColumn {
    pub meta: ColumnMeta,
}

/// Static statement metadata available without executing.
#[derive(Debug, Clone)]
pub struct Description {
    pub parameters: Vec<ParameterMeta>,
    pub columns: Vec<ResultColumn>,
    pub kind: StatementKind,
}

/// The unified compilation context a prepared handle or cached plan is valid in (G05.B).
///
/// Replaces the former split `ContextFingerprint` / `DialectFingerprint` with
/// one immutable key covering every compilation-affecting session setting.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ContextFingerprint {
    pub dialect: Dialect,
    pub schema: String,
    pub empty_string_as_null: bool,
    pub nls_date_format: Option<String>,
    pub nls_timestamp_format: Option<String>,
    pub time_zone_minutes: i16,
    pub time_zone_region: Option<String>,
    pub routine_package: Option<String>,
    pub semantics_version: u32,
}

impl ContextFingerprint {
    /// Capture the unified binding fingerprint from a session configuration (G05.B).
    pub fn from_config(config: &crate::config::SessionConfig) -> Self {
        Self {
            dialect: config.dialect,
            schema: config.schema.clone(),
            empty_string_as_null: config.empty_string_as_null,
            nls_date_format: config.date_format.clone(),
            nls_timestamp_format: config.timestamp_format.clone(),
            time_zone_minutes: config.time_zone_minutes,
            time_zone_region: config.time_zone_region.clone(),
            routine_package: config.routine_package.clone(),
            semantics_version: crate::dialect::SEMANTICS_VERSION,
        }
    }

    /// Convert to the crate-independent IR [`trixdb_ir::BindKey`].
    pub fn to_bind_key(&self) -> trixdb_ir::BindKey {
        trixdb_ir::BindKey {
            dialect: self.dialect,
            schema: self.schema.clone(),
            empty_string_as_null: self.empty_string_as_null,
            date_format: self.nls_date_format.clone(),
            timestamp_format: self.nls_timestamp_format.clone(),
            time_zone_minutes: self.time_zone_minutes,
            time_zone_region: self.time_zone_region.clone(),
            routine_package: self.routine_package.clone(),
            semantics_version: self.semantics_version,
        }
    }
}

pub(crate) struct Compiled {
    pub(crate) sql: String,
    pub(crate) parsed: Arc<ParsedStatement>,
    /// Pre-compiled simple-select artifact for queries that qualify, valid
    /// exactly while the handle's generation matches (the handle validation
    /// implies the plan's). Skips text-keyed cache lookups entirely on
    /// prepared re-execution.
    pub(crate) simple_plan: Option<Arc<crate::simple_plan::SimpleSelectPlan>>,
    /// Column usage analysis computed once at prepare.
    pub(crate) column_usage: Option<Arc<crate::planner::QueryColumnUsage>>,
    /// Reusable bind-slot logical template for queries that bypass `simple_plan`.
    pub(crate) logical_template: Option<Arc<crate::planner::CompiledQueryTemplate>>,
    /// Identity token of the engine this handle was compiled against. The
    /// strong reference keeps the comparison unambiguous for the handle's
    /// lifetime; sessions holding the engine anyway make this free.
    pub(crate) engine: Arc<crate::session::EngineInnerToken>,
    /// Catalog generation the statement was validated against. Execution
    /// compares this against the transaction-pinned generation.
    pub(crate) generation: u64,
    pub(crate) fingerprint: ContextFingerprint,
    pub(crate) description: Description,
}

/// Constructor bundle for a compiled artifact, grouped so the constructor
/// stays within argument-count limits.
pub(crate) struct CompiledParts {
    pub(crate) sql: String,
    pub(crate) parsed: Arc<ParsedStatement>,
    pub(crate) simple_plan: Option<Arc<crate::simple_plan::SimpleSelectPlan>>,
    pub(crate) column_usage: Option<Arc<crate::planner::QueryColumnUsage>>,
    pub(crate) logical_template: Option<Arc<crate::planner::CompiledQueryTemplate>>,
    pub(crate) engine: Arc<crate::session::EngineInnerToken>,
    pub(crate) generation: u64,
    pub(crate) fingerprint: ContextFingerprint,
    pub(crate) description: Description,
}

/// A prepared statement handle. Cheap to clone; clones share the compiled
/// artifact. Independent of any text cache eviction.
#[derive(Clone)]
pub struct Prepared {
    pub(crate) inner: Arc<Compiled>,
}

impl Prepared {
    pub fn describe(&self) -> &Description {
        &self.inner.description
    }

    pub(crate) fn new(parts: CompiledParts) -> Self {
        Self {
            inner: Arc::new(Compiled {
                sql: parts.sql,
                parsed: parts.parsed,
                simple_plan: parts.simple_plan,
                column_usage: parts.column_usage,
                logical_template: parts.logical_template,
                engine: parts.engine,
                generation: parts.generation,
                fingerprint: parts.fingerprint,
                description: parts.description,
            }),
        }
    }
}

/// The outcome of one mutation.
#[derive(Debug, Clone)]
pub struct MutationResult {
    pub affected: u64,
    pub matched: Option<u64>,
    pub changed: Option<u64>,
    pub generated_id: Option<u64>,
    pub outputs: Vec<Value>,
}

/// Session state reported alongside every execution.
#[derive(Debug, Clone, Copy)]
pub struct SessionStatus {
    pub in_transaction: bool,
    pub autocommit: bool,
    pub warning_count: u32,
}

/// What an execution produced.
#[derive(Debug)]
pub enum Outcome {
    Rows(QueryCursor),
    Mutation(MutationResult),
    Command,
    /// An anonymous PL/SQL block executed; carries its out binds in
    /// assignment order. Cursor out binds hold the streaming cursor produced
    /// by the block's `OPEN ... FOR`.
    Plsql(Vec<crate::plsql::PlsqlOutBind>),
}

/// An execution result plus the session state after it.
#[derive(Debug)]
pub struct Execution {
    pub outcome: Outcome,
    pub status: SessionStatus,
}

/// A row cursor. Streaming cursors own the operator tree directly (P3.1.3):
/// the tree is 'static because every scan reads through an Arc-shared frozen
/// read position — the snapshot Arc plus the statement-start overlay copy —
/// so a later session mutation cannot change rows the cursor has yet to
/// produce, and dropping the cursor releases the pinned storage generation.
/// Materialized cursors remain for execution shapes that cannot stream
/// (simple-path fast executions, sequence-deferred projections).
#[derive(Debug)]
pub struct QueryCursor {
    schema: Vec<ColumnMeta>,
    source: CursorSource,
}

enum CursorSource {
    Materialized(VecDeque<Row>),
    Streaming {
        exec: Box<dyn crate::executor::Executor>,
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
    },
}

impl QueryCursor {
    /// Give a streaming cursor ownership of its cancellation generation.
    pub(crate) fn attach_cancel(&mut self, guard: CursorCancelGuard) {
        if let CursorSource::Streaming { cancel, .. } = &mut self.source {
            *cancel = Some(guard);
        }
    }
}

pub(crate) struct CursorCancelGuard {
    handle: trixdb_core::cancel::CancelHandle,
    flag: std::sync::Arc<trixdb_core::cancel::CancelFlag>,
}

impl CursorCancelGuard {
    pub(crate) fn new(
        handle: trixdb_core::cancel::CancelHandle,
        flag: std::sync::Arc<trixdb_core::cancel::CancelFlag>,
    ) -> Self {
        Self { handle, flag }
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
            Self::Materialized(rows) => f.debug_tuple("Materialized").field(rows).finish(),
            Self::Streaming { pending, .. } => f
                .debug_struct("Streaming")
                .field("pending", pending)
                .finish_non_exhaustive(),
        }
    }
}

impl QueryCursor {
    pub(crate) fn from_parts(schema: Vec<ColumnMeta>, rows: Vec<Row>) -> Self {
        Self {
            schema,
            source: CursorSource::Materialized(rows.into()),
        }
    }

    pub(crate) fn streaming(
        schema: Vec<ColumnMeta>,
        exec: Box<dyn crate::executor::Executor>,
        cancel: Option<CursorCancelGuard>,
    ) -> Self {
        Self {
            schema,
            source: CursorSource::Streaming {
                exec,
                pending: None,
                cancel,
            },
        }
    }

    pub fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    /// Alias for embedded clients that think in terms of result columns.
    pub fn columns(&self) -> &[ColumnMeta] {
        self.schema()
    }

    /// Pull the next row, or `None` at EOF. Streaming cursors produce rows
    /// one at a time off the operator tree; materialized cursors pop their
    /// buffer. Mid-stream errors surface here exactly as fetch errors do.
    pub fn next_row(&mut self) -> Result<Option<Row>, DbError> {
        match &mut self.source {
            CursorSource::Materialized(rows) => Ok(rows.pop_front()),
            CursorSource::Streaming { exec, pending, .. } => {
                match pending.take() {
                    Some(row) => Ok(Some(row)),
                    None => exec.next_row(),
                }
            }
        }
    }

    /// Drain every remaining row, consuming the cursor (E4): the explicit
    /// collection for callers that intentionally want the whole result.
    /// Mid-stream errors fail the collection — partial rows are never
    /// silently returned as if complete.
    pub fn into_rows(self) -> Result<Vec<Row>, DbError> {
        match self.source {
            CursorSource::Materialized(rows) => Ok(rows.into()),
            CursorSource::Streaming {
                mut exec,
                pending,
                ..
            } => {
                let mut out = Vec::new();
                if let Some(row) = pending {
                    out.push(row);
                }
                let mut buf = crate::executor::RowBuf::with_capacity(self.schema.len());
                while exec.next_into(&mut buf)? {
                    out.push(buf.to_row());
                }
                Ok(out)
            }
        }
    }

    /// Fetch up to `max_rows` rows within `max_bytes` of encoded value
    /// bytes. `max_bytes` is a soft batch limit, not a hard cap: a row that
    /// exceeds it on its own is emitted as a one-row batch so the stream
    /// always makes progress (spec P3.1.4); rows after the first defer to
    /// the next batch. A zero `max_rows` is a caller error — schema-only
    /// consumers use [`QueryCursor::schema`] without fetching.
    pub fn fetch(&mut self, max_rows: usize, max_bytes: usize) -> Result<Vec<Row>, DbError> {
        if max_rows == 0 {
            return Err(DbError::TypeMismatch(
                "fetch with max_rows = 0 makes no progress; use schema() for describe-only".into(),
            ));
        }
        let values_size = |values: &[Value]| -> usize {
            values
                .iter()
                .map(|value| match value {
                    Value::Null => 1,
                    Value::Bool(_) => 1,
                    Value::Int64(_)
                    | Value::Float64(_)
                    | Value::Timestamp(_)
                    | Value::Time(_)
                    | Value::IntervalDs(_) => 8,
                    Value::IntervalYm(_) => 4,
                    Value::TimestampTz { .. } => 10,
                    Value::Decimal(_) => 24,
                    Value::Varchar(text) => text.len(),
                    Value::Bytes(bytes) => bytes.len(),
                })
                .sum()
        };
        let mut out = Vec::new();
        let mut bytes = 0usize;
        match &mut self.source {
            CursorSource::Materialized(rows) => {
                while out.len() < max_rows {
                    let Some(row) = rows.front() else { break };
                    let row_bytes = values_size(&row.values);
                    if !out.is_empty() && bytes + row_bytes > max_bytes {
                        break;
                    }
                    // The first row of a batch always emits — even when it
                    // alone exceeds the soft byte limit (progress guarantee).
                    bytes += row_bytes;
                    out.push(rows.pop_front().expect("front row"));
                }
            }
            CursorSource::Streaming { exec, pending, .. } => {
                if out.len() < max_rows
                    && let Some(row) = pending.take()
                {
                    let row_bytes = values_size(&row.values);
                    bytes += row_bytes;
                    out.push(row);
                }
                let mut buf = crate::executor::RowBuf::with_capacity(self.schema.len());
                while out.len() < max_rows {
                    if !exec.next_into(&mut buf)? {
                        break;
                    }
                    let row_bytes = values_size(buf.values());
                    if !out.is_empty() && bytes + row_bytes > max_bytes {
                        *pending = Some(buf.to_row());
                        break;
                    }
                    // First row of the batch always emits (progress).
                    bytes += row_bytes;
                    out.push(buf.to_row());
                }
            }
        }
        Ok(out)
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

    /// Drain the cursor without fetching. Cursors hold no external resources
    /// in this slice, so closing is infallible and idempotent by
    /// construction — close consumes the handle, and dropping without close
    /// releases the same way.
    pub fn close(self) -> Result<(), DbError> {
        Ok(())
    }
}

/// A batch execution failure: the original error plus the zero-based row
/// whose execution raised it. All batch effects are undone before this is
/// returned; independent sequence allocations are not rolled back, matching
/// ordinary statement atomicity.
#[derive(Debug)]
pub struct BatchFailure {
    pub row: usize,
    pub error: DbError,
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
            trixdb_core::FaultContext::in_phase(trixdb_core::Phase::Execute).at_row(self.row as u64),
        )
    }
}

impl std::error::Error for BatchFailure {}

impl std::fmt::Debug for Compiled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Compiled")
            .field("sql", &self.sql)
            .field("generation", &self.generation)
            .field("fingerprint", &self.fingerprint)
            .field("description", &self.description)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Prepared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Prepared")
            .field("inner", &self.inner)
            .finish()
    }
}
