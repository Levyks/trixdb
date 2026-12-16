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
use trixdb_core::DbError;

pub use trixdb_engine::cursor::{
    BatchFailure, FetchLimits, FetchedBatch, OwnedRowIter, QueryCursor, value_cost,
};
pub use trixdb_engine::result::{
    BatchMode, BindKind, BoundParam, ContextFingerprint, Description, Execution, MutationResult,
    Outcome, ParameterMeta, ResultColumn, SessionStatus, StatementKind,
};
pub(crate) use trixdb_engine::cursor::{CursorCancelGuard, CursorRegistry};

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
