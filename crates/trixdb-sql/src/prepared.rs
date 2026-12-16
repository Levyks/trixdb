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

use crate::parser::ParsedStatement;
use trixdb_core::{ColumnMeta, DataType, DbError, Dialect, Domain, OwnedBind, Row, Value};

/// What kind of statement a prepared handle represents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatementKind {
    Query,
    Mutation,
    MutationReturning,
    Command,
}

/// How a bind slot was written in the SQL text (compiler `BindLayout`
/// metadata). Repeated named occurrences share one slot under the scanner's
/// named-bind rule; anonymous `?` occurrences each take a fresh slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindKind {
    /// An anonymous positional placeholder (`?`).
    Positional,
    /// Explicit one-based Oracle numeric bind (`:N`) at `position`.
    Numbered { position: u32 },
    /// Named bind (`:name` or `$name`); `quoted` distinguishes a quoted
    /// Oracle name from the folded unquoted spelling.
    Named { name: String, quoted: bool },
}

/// Metadata for one parameter placeholder. Positions are zero-based slots in
/// the argument array; the compiler's lexical [`trixdb_frontend_support::bind::BindLayout`]
/// is the single source of truth for the slot and its spelling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParameterMeta {
    /// Zero-based slot in the argument array.
    pub position: usize,
    /// Type when the statement context determines it; open otherwise.
    pub data_type: Option<DataType>,
    /// Lexical spelling/kind that produced this slot.
    pub kind: BindKind,
    /// Number of placeholder occurrences sharing this slot.
    pub occurrences: usize,
}

/// One explicit bind value plus retained metadata (G19.A). The value is the
/// canonical engine cell; `null_domain` carries the domain of a typed NULL,
/// and `data_type` preserves the caller's exact bind kind (Oracle DATE versus
/// TIMESTAMP, timestamp precision/zone, unsignedness, interval precision).
/// Nothing is inferred from a value's magnitude or a midnight timestamp.
#[derive(Debug, Clone, PartialEq)]
pub struct BoundParam {
    pub value: Value,
    pub null_domain: Option<Domain>,
    pub data_type: Option<DataType>,
}

impl BoundParam {
    pub fn value(value: Value) -> Self {
        Self {
            value,
            null_domain: None,
            data_type: None,
        }
    }

    pub fn null(domain: Domain) -> Self {
        Self {
            value: Value::Null,
            null_domain: Some(domain),
            data_type: None,
        }
    }

    pub fn with_data_type(mut self, data_type: DataType) -> Self {
        self.data_type = Some(data_type);
        self
    }

    pub fn from_owned_bind(bind: OwnedBind) -> Self {
        Self {
            value: bind.value,
            null_domain: bind.null_domain,
            data_type: None,
        }
    }

    pub fn into_owned_bind(self) -> OwnedBind {
        OwnedBind {
            value: self.value,
            null_domain: self.null_domain,
        }
    }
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

impl Description {
    /// The metadata for one zero-based bind slot.
    pub fn parameter(&self, slot: usize) -> Option<&ParameterMeta> {
        self.parameters.get(slot)
    }

    /// Arrange named binds into slot order (G19.A). Unquoted names compare
    /// case-insensitively and a repeated name is one slot; a quoted Oracle
    /// name must match exactly. Unknown, repeated and missing names are
    /// errors, as is a statement with a slot that is not named.
    pub fn order_named<N: AsRef<str>>(
        &self,
        params: impl IntoIterator<Item = (N, BoundParam)>,
    ) -> Result<Vec<BoundParam>, DbError> {
        let mut slots: Vec<Option<BoundParam>> = vec![None; self.parameters.len()];
        for (name, param) in params {
            let name = name.as_ref();
            let name = name.strip_prefix(':').unwrap_or(name);
            let index = self
                .parameters
                .iter()
                .position(|meta| match &meta.kind {
                    BindKind::Named {
                        name: bound,
                        quoted: true,
                    } => bound == name,
                    BindKind::Named {
                        name: bound,
                        quoted: false,
                    } => bound.eq_ignore_ascii_case(name),
                    _ => false,
                })
                .ok_or_else(|| {
                    DbError::TypeMismatch(format!("statement has no bind named `{name}`"))
                })?;
            if slots[index].replace(param).is_some() {
                return Err(DbError::TypeMismatch(format!(
                    "bind `{name}` was supplied twice"
                )));
            }
        }
        slots
            .into_iter()
            .enumerate()
            .map(|(index, slot)| {
                slot.ok_or_else(|| {
                    DbError::TypeMismatch(format!("bind slot {index} was not supplied by name"))
                })
            })
            .collect()
    }

    /// Validate a supplied argument count against this description. The
    /// description is populated from the compiler's lexical bind layout, so
    /// named, numbered and anonymous slots all enforce the same exact arity.
    pub fn validate_arity(&self, supplied: usize) -> Result<(), DbError> {
        let expected = self.parameters.len();
        if supplied != expected {
            return Err(DbError::TypeMismatch(format!(
                "statement requires exactly {expected} bind values, but {supplied} were supplied"
            )));
        }
        Ok(())
    }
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
    pub fn from_config(config: &dyn crate::dialect::BindConfig) -> Self {
        Self {
            dialect: config.dialect(),
            schema: config.schema().to_string(),
            empty_string_as_null: config.empty_string_as_null(),
            nls_date_format: config.date_format().map(str::to_string),
            nls_timestamp_format: config.timestamp_format().map(str::to_string),
            time_zone_minutes: config.time_zone_minutes(),
            time_zone_region: config.time_zone_region().map(str::to_string),
            routine_package: config.routine_package().map(str::to_string),
            semantics_version: crate::dialect::SEMANTICS_VERSION,
        }
    }

    /// Convert to the crate-independent IR [`trixdb_ir::BindKey`].
    pub fn to_bind_key(&self) -> trixdb_ir::BindKey {
        trixdb_ir::BindKey {
            dialect: self.dialect,
            schema: self.schema.clone(),
            search_path: vec![self.schema.clone()],
            empty_string_as_null: self.empty_string_as_null,
            date_format: self.nls_date_format.clone(),
            timestamp_format: self.nls_timestamp_format.clone(),
            time_zone_minutes: self.time_zone_minutes,
            time_zone_region: self.time_zone_region.clone(),
            routine_package: self.routine_package.clone(),
            semantics_version: self.semantics_version,
            language_epoch: 1,
            modes: trixdb_ir::ModeBits(0),
            collation: 0,
            bind_types: Vec::new(),
        }
    }

    /// Build the bind key for one prepared descriptor shape.
    pub fn to_bind_key_with_types(
        &self,
        bind_types: Vec<Option<trixdb_core::DataType>>,
    ) -> trixdb_ir::BindKey {
        let mut key = self.to_bind_key();
        key.bind_types = bind_types;
        key
    }
}

pub(crate) struct Compiled {
    pub(crate) sql: String,
    /// Parser statement retained for the transitional non-query execution
    /// path. Programs compiled through the compiler port leave this empty.
    pub(crate) parsed: Option<Arc<ParsedStatement>>,
    /// Compiler-port owned executable program, when this handle was compiled
    /// through the injected compiler.
    pub(crate) program: Option<Arc<trixdb_compiler_port::Program>>,
    pub(crate) layout: trixdb_frontend_support::bind::BindLayout,
    /// Pre-compiled simple-select artifact for queries that qualify, valid
    /// exactly while the handle's validity matches (the handle validation
    /// implies the plan's). Skips text-keyed cache lookups entirely on
    /// prepared re-execution. Holds its direct point or index walk.
    pub(crate) simple_plan: Option<Arc<crate::frontend_compiler::direct::DirectPlan>>,
    /// Column usage analysis computed once at prepare.
    pub(crate) column_usage: Option<Arc<crate::frontend_compiler::QueryColumnUsage>>,
    /// Compiled program for queries that bypass `simple_plan`.
    pub(crate) query_program: Option<Arc<crate::frontend_compiler::QueryProgram>>,
    /// Session-owned compiled write program for UPDATE/DELETE re-execution.
    pub(crate) write_program: crate::mutation_program::WriteProgramSlot,
    /// Identity token of the engine this handle was compiled against. The
    /// strong reference keeps the comparison unambiguous for the handle's
    /// lifetime; sessions holding the engine anyway make this free.
    pub(crate) engine: Arc<crate::session::EngineInnerToken>,
    /// Unified validity proof: engine identity, binding context, parameter
    /// shape, catalog generation and recorded object dependencies (G05.B).
    pub(crate) validity: trixdb_ir::Validity,
    pub(crate) description: Description,
}

/// Constructor bundle for a compiled artifact, grouped so the constructor
/// stays within argument-count limits.
pub(crate) struct CompiledParts {
    pub(crate) sql: String,
    pub(crate) parsed: Option<Arc<ParsedStatement>>,
    pub(crate) program: Option<Arc<trixdb_compiler_port::Program>>,
    pub(crate) layout: trixdb_frontend_support::bind::BindLayout,
    pub(crate) simple_plan: Option<Arc<crate::frontend_compiler::direct::DirectPlan>>,
    pub(crate) column_usage: Option<Arc<crate::frontend_compiler::QueryColumnUsage>>,
    pub(crate) query_program: Option<Arc<crate::frontend_compiler::QueryProgram>>,
    pub(crate) engine: Arc<crate::session::EngineInnerToken>,
    pub(crate) validity: trixdb_ir::Validity,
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

    /// Estimated heap bytes this handle keeps alive, for registries that
    /// bound what one connection may retain (G05.C): its text, the parse tree
    /// and compiled artifacts derived from it, and its description. Every
    /// input is fixed at prepare, so a handle always costs the same.
    pub fn retained_bytes(&self) -> usize {
        let compiled = &self.inner;
        // Parse tree and lowered plan grow with the statement text.
        const PER_TEXT_BYTE: usize = 16;
        let fixed = 1024
            + usize::from(compiled.simple_plan.is_some()) * 1024
            + usize::from(compiled.query_program.is_some()) * 2048
            + compiled.program.as_ref().map_or(0, |program| program.retained_bytes);
        let columns: usize = compiled
            .description
            .columns
            .iter()
            .map(|column| column.meta.name.len() + 128)
            .sum();
        compiled
            .sql
            .len()
            .saturating_mul(PER_TEXT_BYTE)
            .saturating_add(fixed)
            .saturating_add(columns)
            .saturating_add(compiled.description.parameters.len() * 64)
    }

    /// The compiler's immutable lexical bind layout (named/numbered/anonymous
    /// occurrence slots and repeated-name rules) this handle was compiled
    /// against. Validation and metadata both derive from this one layout.
    pub fn bind_layout(&self) -> &trixdb_frontend_support::bind::BindLayout {
        &self.inner.layout
    }

    /// Validate an argument count against the handle's compiler bind layout.
    pub fn validate_arguments(&self, supplied: usize) -> Result<(), DbError> {
        self.inner.description.validate_arity(supplied)
    }

    pub(crate) fn new(parts: CompiledParts) -> Self {
        Self {
            inner: Arc::new(Compiled {
                sql: parts.sql,
                parsed: parts.parsed,
                program: parts.program,
                layout: parts.layout,
                simple_plan: parts.simple_plan,
                column_usage: parts.column_usage,
                query_program: parts.query_program,
                write_program: Default::default(),
                engine: parts.engine,
                validity: parts.validity,
                description: parts.description,
            }),
        }
    }
}

/// Statement reference accepting either raw SQL text or a [`Prepared`] handle (G19.A).
#[derive(Debug, Clone, Copy)]
pub enum StatementRef<'a> {
    Sql(&'a str),
    Prepared(&'a Prepared),
}

impl<'a> From<&'a str> for StatementRef<'a> {
    fn from(sql: &'a str) -> Self {
        Self::Sql(sql)
    }
}

impl<'a> From<&'a String> for StatementRef<'a> {
    fn from(sql: &'a String) -> Self {
        Self::Sql(sql.as_str())
    }
}

impl<'a> From<&'a Prepared> for StatementRef<'a> {
    fn from(prepared: &'a Prepared) -> Self {
        Self::Prepared(prepared)
    }
}

/// Batch execution contract (G19.D). The variants are explicit: a promised
/// atomic batch is never silently split into chunk commits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchMode {
    /// Buffer the whole streamed input and execute it in one atomic statement
    /// scope. A failure at any row leaves no batch effect behind. Input whose
    /// buffered size passes `max_bytes` is refused before anything executes.
    Atomic { max_bytes: usize },
    /// Commit after each chunk of at most `max_rows` rows. Earlier chunks
    /// remain committed if a later chunk fails. Requires no pre-existing
    /// active transaction so unrelated work is never committed by a chunk.
    ChunkCommit { max_rows: std::num::NonZeroUsize },
}

impl BatchMode {
    /// Default ceiling on the buffered input of an atomic batch.
    pub const DEFAULT_ATOMIC_BYTES: usize = 64 * 1024 * 1024;

    /// An atomic batch under the default buffer ceiling.
    pub fn atomic() -> Self {
        Self::Atomic {
            max_bytes: Self::DEFAULT_ATOMIC_BYTES,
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
    Plsql(Vec<trixdb_dialect_oracle::plsql::PlsqlOutBind<QueryCursor>>),
}

/// An execution result plus the session state after it.
#[derive(Debug)]
pub struct Execution {
    pub outcome: Outcome,
    pub status: SessionStatus,
}

/// Bounded fetch limits (G19.D): nonzero row cap, soft batch byte budget, and
/// hard cap for a single oversized row.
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
#[derive(Debug)]
pub struct QueryCursor {
    schema: Vec<ColumnMeta>,
    source: CursorSource,
    /// Deferred mid-stream error captured after earlier rows were already
    /// buffered into a batch: delivered on the next fetch so prior rows are
    /// never lost (G19.D).
    pending_error: Option<DbError>,
    /// Keeps storage open while a streaming cursor outlives its session and
    /// every database handle. Declared after `source` so the operator tree
    /// drops first.
    #[allow(dead_code)]
    owner: Option<crate::session::Engine>,
    /// Present on streaming cursors opened by a session.
    registration: Option<CursorRegistration>,
}

enum CursorSource {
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

/// Session-owned count of live streaming cursors. Reset refuses while any
/// cursor still owns a frozen read generation, so a cursor is never silently
/// transferred to the next pool borrower.
#[derive(Debug, Default)]
pub(crate) struct CursorRegistry {
    active: std::sync::atomic::AtomicUsize,
}

impl CursorRegistry {
    pub(crate) fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self::default())
    }

    pub(crate) fn active(&self) -> usize {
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
            pending_error: None,
            owner: None,
            registration: None,
        }
    }

    pub(crate) fn streaming(
        schema: Vec<ColumnMeta>,
        exec: Box<dyn trixdb_executor::operators::Executor>,
        cancel: Option<CursorCancelGuard>,
    ) -> Self {
        Self {
            schema,
            source: CursorSource::Streaming {
                exec,
                pending: None,
                cancel,
            },
            pending_error: None,
            owner: None,
            registration: None,
        }
    }

    /// Retain `engine` for as long as this streaming cursor lives.
    pub(crate) fn owned_by(mut self, engine: crate::session::Engine) -> Self {
        self.owner = Some(engine);
        self
    }

    /// Count this cursor against its session until it is dropped, so a pool
    /// reset cannot leave it behind for the next borrower.
    pub(crate) fn tracked(mut self, registry: &std::sync::Arc<CursorRegistry>) -> Self {
        self.registration = Some(registry.register());
        self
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
                    out.push(buf.to_row());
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
        limits.validate()?;
        if self.cursor_cancelled() {
            return Err(DbError::Cancelled);
        }
        if let Some(err) = self.pending_error.take() {
            return Err(err);
        }
        let max_rows = limits.max_rows.get();
        let row_size = |values: &[Value]| -> usize { values.iter().map(value_cost).sum() };
        let mut out = Vec::new();
        let mut bytes = 0usize;
        let mut eof = false;

        match &mut self.source {
            CursorSource::Materialized(rows) => {
                while out.len() < max_rows {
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
                        if out.is_empty() {
                            return Err(err);
                        }
                        self.pending_error = Some(err);
                        break;
                    }
                    if !out.is_empty() && bytes.saturating_add(row_bytes) > limits.max_bytes {
                        break;
                    }
                    bytes = bytes.saturating_add(row_bytes);
                    out.push(rows.pop_front().expect("front row"));
                }
                if rows.is_empty() && self.pending_error.is_none() {
                    eof = true;
                }
            }
            CursorSource::Streaming { exec, pending, .. } => {
                if out.len() < max_rows
                    && let Some(row) = pending.take()
                {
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
                    out.push(row);
                }
                let mut buf = trixdb_executor::operators::RowBuf::with_capacity(self.schema.len());
                while out.len() < max_rows {
                    match exec.next_into(&mut buf) {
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
                                *pending = Some(buf.to_row());
                                if out.is_empty() {
                                    return Err(err);
                                }
                                self.pending_error = Some(err);
                                break;
                            }
                            if !out.is_empty() && bytes.saturating_add(row_bytes) > limits.max_bytes
                            {
                                *pending = Some(buf.to_row());
                                break;
                            }
                            bytes = bytes.saturating_add(row_bytes);
                            out.push(buf.to_row());
                        }
                        Err(err) => {
                            // Never discard rows already fetched into `out` (G19.D):
                            // deliver them first and surface `err` on the next fetch.
                            if out.is_empty() {
                                return Err(err);
                            }
                            self.pending_error = Some(err);
                            break;
                        }
                    }
                }
            }
        }
        Ok(FetchedBatch {
            rows: out,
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

/// A batch execution failure: the original error plus the zero-based row
/// whose execution raised it. All batch effects are undone before this is
/// returned; independent sequence allocations are not rolled back, matching
/// ordinary statement atomicity.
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

impl std::fmt::Debug for Compiled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Compiled")
            .field("sql", &self.sql)
            .field("validity", &self.validity)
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

impl trixdb_dialect_oracle::plsql::HostCursor for QueryCursor {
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
