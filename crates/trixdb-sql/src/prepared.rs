//! SQL prepared artifacts and public handle aliases.
//!
//! The parser-free handle, validity proof and public metadata live in
//! `trixdb_engine::prepared`; this module owns only the parser-aware compiled
//! artifacts that the SQL frontend attaches to a handle.

use std::sync::Arc;

use crate::parser::ParsedStatement;

pub use trixdb_engine::cursor::{
    BatchFailure, FetchLimits, FetchedBatch, OwnedRowIter, QueryCursor, value_cost,
};
pub use trixdb_engine::prepared::BindLayout;
pub use trixdb_engine::result::{
    BatchMode, BindKind, BoundParam, ContextFingerprint, Description, Execution, MutationResult,
    Outcome, ParameterMeta, ResultColumn, SessionStatus, StatementKind,
};
pub(crate) use trixdb_engine::cursor::{CursorCancelGuard, CursorRegistry};

/// Parser-aware compiled artifacts held by a prepared handle.
#[derive(Default)]
pub struct SqlPreparedArtifacts {
    /// Parser statement retained for the transitional non-query execution
    /// path. Programs compiled through the compiler port leave this empty.
    pub(crate) parsed: Option<Arc<ParsedStatement>>,
    /// Pre-compiled simple-select artifact for queries that qualify.
    pub(crate) simple_plan: Option<Arc<crate::frontend_compiler::direct::DirectPlan>>,
    /// Column usage analysis computed once at prepare.
    pub(crate) column_usage: Option<Arc<crate::frontend_compiler::QueryColumnUsage>>,
    /// Compiled program for queries that bypass `simple_plan`.
    pub(crate) query_program: Option<Arc<crate::frontend_compiler::QueryProgram>>,
    /// Session-owned compiled write program for UPDATE/DELETE re-execution.
    pub(crate) write_program: crate::mutation_program::WriteProgramSlot,
}

impl trixdb_engine::PreparedArtifacts for SqlPreparedArtifacts {
    fn retained_bytes(&self) -> usize {
        usize::from(self.simple_plan.is_some()) * 1024
            + usize::from(self.query_program.is_some()) * 2048
    }
}

impl std::fmt::Debug for SqlPreparedArtifacts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqlPreparedArtifacts")
            .field("parsed", &self.parsed.is_some())
            .field("simple_plan", &self.simple_plan.is_some())
            .field("query_program", &self.query_program.is_some())
            .finish()
    }
}

/// A prepared statement handle. Cheap to clone; clones share the compiled
/// artifact. Independent of any text cache eviction.
pub type Prepared = trixdb_engine::Prepared<SqlPreparedArtifacts>;

/// Statement reference accepting either raw SQL text or a [`Prepared`] handle.
pub type StatementRef<'a> = trixdb_engine::StatementRef<'a, SqlPreparedArtifacts>;

/// Constructor bundle for a compiled SQL artifact.
pub(crate) struct CompiledParts {
    pub(crate) sql: String,
    pub(crate) parsed: Option<Arc<ParsedStatement>>,
    pub(crate) program: Option<Arc<trixdb_compiler_port::Program>>,
    pub(crate) layout: trixdb_engine::prepared::BindLayout,
    pub(crate) simple_plan: Option<Arc<crate::frontend_compiler::direct::DirectPlan>>,
    pub(crate) column_usage: Option<Arc<crate::frontend_compiler::QueryColumnUsage>>,
    pub(crate) query_program: Option<Arc<crate::frontend_compiler::QueryProgram>>,
    pub(crate) engine: Arc<crate::session::EngineInnerToken>,
    pub(crate) validity: trixdb_ir::Validity,
    pub(crate) description: Description,
}

pub(crate) fn new_prepared(parts: CompiledParts) -> Prepared {
    Prepared::new(trixdb_engine::PreparedInner {
        sql: parts.sql,
        program: parts.program,
        layout: parts.layout,
        engine: parts.engine,
        validity: parts.validity,
        description: parts.description,
        artifacts: SqlPreparedArtifacts {
            parsed: parts.parsed,
            simple_plan: parts.simple_plan,
            column_usage: parts.column_usage,
            query_program: parts.query_program,
            write_program: Default::default(),
        },
    })
}
