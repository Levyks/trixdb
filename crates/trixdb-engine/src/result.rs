//! Parser-free public execution metadata, bind descriptors and results owned
//! by the engine. The SQL frontend produces these values; listeners and the
//! embedded facade consume them directly from the engine.

use std::collections::BTreeMap;
use trixdb_core::{ColumnMeta, DataType, DbError, Dialect, Domain, OwnedBind, Value};

use crate::config::LanguageState;
use crate::cursor::QueryCursor;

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
/// the argument array; the compiler's lexical [`trixdb_compiler_port::BindLayout`]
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
    /// Whether the client chose `schema`: `DATABASE()` is NULL otherwise.
    pub schema_selected: bool,
    pub empty_string_as_null: bool,
    pub strict_vendor: bool,
    pub release: trixdb_core::Release,
    pub nls_date_format: Option<String>,
    pub nls_timestamp_format: Option<String>,
    /// The session parameters the session has altered.
    pub parameters: BTreeMap<String, String>,
    pub time_zone_minutes: i16,
    pub time_zone_region: Option<String>,
    pub routine_package: Option<String>,
    pub semantics_version: u32,
    /// `sql_mode` and the collation of literals.
    pub mysql: (trixdb_core::SqlModes, trixdb_core::CollationId),
}

impl ContextFingerprint {
    /// Capture the unified binding fingerprint from a session's language state
    /// (G05.B).
    pub fn from_config(config: &LanguageState) -> Self {
        Self::from_parts(
            config.dialect,
            config.schema.clone(),
            config.schema_selected,
            config.empty_string_as_null,
            config.strict_vendor,
            config.release,
            config.date_format.clone(),
            config.timestamp_format.clone(),
            config.display_params.clone(),
            config.time_zone_minutes,
            config.time_zone_region.clone(),
            config.routine_package.clone(),
            config.variables.settings(),
        )
    }

    /// Whether `config` still has the settings this fingerprint was taken
    /// from, compared in place.
    pub fn matches(&self, config: &LanguageState) -> bool {
        let mysql = config.variables.settings();
        self.dialect == config.dialect
            && self.schema == config.schema
            && self.schema_selected == config.schema_selected
            && self.empty_string_as_null == config.empty_string_as_null
            && self.strict_vendor == config.strict_vendor
            && self.release == config.release
            && self.nls_date_format == config.date_format
            && self.nls_timestamp_format == config.timestamp_format
            && self.parameters == config.display_params
            && self.time_zone_minutes == config.time_zone_minutes
            && self.time_zone_region == config.time_zone_region
            && self.routine_package == config.routine_package
            && self.mysql == (mysql.modes, mysql.connection_collation)
    }

    /// Build the fingerprint from explicit parser-free session fields.
    #[allow(clippy::too_many_arguments)]
    pub fn from_parts(
        dialect: Dialect,
        schema: String,
        schema_selected: bool,
        empty_string_as_null: bool,
        strict_vendor: bool,
        release: trixdb_core::Release,
        nls_date_format: Option<String>,
        nls_timestamp_format: Option<String>,
        parameters: BTreeMap<String, String>,
        time_zone_minutes: i16,
        time_zone_region: Option<String>,
        routine_package: Option<String>,
        mysql: &trixdb_ir::mysql::Settings,
    ) -> Self {
        Self {
            dialect,
            schema,
            schema_selected,
            empty_string_as_null,
            strict_vendor,
            release,
            nls_date_format,
            nls_timestamp_format,
            parameters,
            time_zone_minutes,
            time_zone_region,
            routine_package,
            semantics_version: trixdb_ir::dialect::SEMANTICS_VERSION,
            mysql: (mysql.modes, mysql.connection_collation),
        }
    }

    /// The fingerprint of a binding contract, equal to [`Self::from_config`]
    /// of the settings behind it.
    pub fn of(config: &dyn trixdb_compiler_port::BindConfig) -> Self {
        Self::from_parts(
            config.dialect(),
            config.schema().to_string(),
            config.selected_schema().is_some(),
            config.empty_string_as_null(),
            config.strict_vendor(),
            config.release(),
            config.date_format().map(str::to_string),
            config.timestamp_format().map(str::to_string),
            config.display_params().clone(),
            config.time_zone_minutes(),
            config.time_zone_region().map(str::to_string),
            config.routine_package().map(str::to_string),
            config.mysql(),
        )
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
            parameters: self.parameters.clone(),
            time_zone_minutes: self.time_zone_minutes,
            time_zone_region: self.time_zone_region.clone(),
            routine_package: self.routine_package.clone(),
            semantics_version: self.semantics_version,
            language_epoch: 1,
            modes: trixdb_ir::ModeBits(
                [
                    (self.strict_vendor, trixdb_ir::ModeBits::STRICT_VENDOR),
                    (self.schema_selected, trixdb_ir::ModeBits::SCHEMA_SELECTED),
                    (
                        self.release == trixdb_core::Release::Oracle11,
                        trixdb_ir::ModeBits::ORACLE_11,
                    ),
                ]
                .into_iter()
                .filter(|(set, _)| *set)
                .fold(0, |modes, (_, bit)| modes | u64::from(bit)),
            ),
            sql_mode: self.mysql.0,
            collation: self.mysql.1,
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
    /// The first identity value generated for a row that was stored.
    pub generated_id: Option<u64>,
    /// The last value the statement supplied for an `AUTO_INCREMENT` column.
    /// MySQL reports it to the client when nothing was generated, while
    /// `LAST_INSERT_ID()` keeps its earlier value.
    pub supplied_id: Option<u64>,
}

/// What the rows of one call did, collected on request.
#[derive(Debug, Clone, Default)]
pub struct Receipts {
    /// How many rows each executed input row of a batch affected. After a
    /// failure these are the inputs that ran before it.
    pub counts: Vec<u64>,
    /// The requested key columns of the rows that were inserted and kept.
    pub keys: trixdb_executor::seqproj::InsertedKeys,
}

/// Session state reported alongside every execution.
#[derive(Debug, Clone, Copy)]
pub struct SessionStatus {
    pub in_transaction: bool,
    pub autocommit: bool,
    pub warning_count: u32,
}

/// What an execution produced.
// The cursor is held inline: boxing it would allocate on every query, which
// returns this by value once.
#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub enum Outcome {
    Rows(QueryCursor),
    Mutation(MutationResult),
    Command,
    /// An anonymous PL/SQL block executed; carries its out binds in
    /// assignment order. Cursor out binds hold the streaming cursor produced
    /// by the block's `OPEN ... FOR`.
    Plsql(Vec<trixdb_compiler_port::PlsqlOutBind<QueryCursor>>),
    /// A MySQL `CALL`, or another statement of its stored language that has
    /// something to return.
    Call(CallResult),
}

/// What a called procedure returned.
#[derive(Debug)]
pub struct CallResult {
    /// The result sets in the order they were sent.
    pub results: Vec<QueryCursor>,
    /// Rows the last statement affected.
    pub affected: u64,
    /// The placeholders an `OUT` or `INOUT` parameter wrote, by slot.
    pub binds: Vec<(usize, Value)>,
}

/// An execution result plus the session state after it.
#[derive(Debug)]
pub struct Execution {
    pub outcome: Outcome,
    pub status: SessionStatus,
}

pub use crate::cursor::BatchFailure;
