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

use std::sync::Arc;

use crate::parser::ParsedStatement;
use trixdb_core::{ColumnMeta, DataType, DbError, Dialect, Domain, OwnedBind, Value};

pub use trixdb_engine::cursor::{
    BatchFailure, FetchLimits, FetchedBatch, OwnedRowIter, QueryCursor, value_cost,
};
pub(crate) use trixdb_engine::cursor::{CursorCancelGuard, CursorRegistry};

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
