//! Typed commands and profile policy operations.

use std::sync::Arc;

use trixdb_catalog::CreationContext;
use trixdb_core::{DataType, IsolationLevel, Value};
use trixdb_ir::Scope;

use crate::effects::Effects;

/// The owned command an engine dispatches after compilation.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Query(QueryPlan),
    Mutation(MutationPlan),
    Schema(CatalogDelta),
    Access(GrantChange),
    Session(SessionChange),
    Transaction(TxnAction),
    Invoke(Invocation),
}

/// Shape and output of a compiled query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryPlan {
    pub output: Vec<String>,
    pub effects: Effects,
    pub read_committed_retryable: bool,
}

/// One compiled mutation branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutationPlan {
    pub kind: MutationKind,
    pub returning: bool,
    pub effects: Effects,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MutationKind {
    Insert,
    Update,
    Delete,
    Merge,
    InsertAll,
    Replace,
    Upsert,
}

/// A catalog/definition change produced by lowering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogDelta {
    pub change: SchemaChange,
    pub objects: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaChange {
    CreateTable,
    CreateView,
    CreateMaterializedView,
    CreateIndex,
    CreateSequence,
    CreateProgramUnit,
    CreateSynonym,
    AlterTable,
    AlterSequence,
    Drop,
    Truncate,
    Rename,
    Comment,
    Analyze,
}

/// An account or grant change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantChange {
    pub change: AccessChange,
    pub subject: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessChange {
    CreateUser,
    AlterUser,
    DropUser,
    CreateRole,
    DropRole,
    Grant,
    Revoke,
    AlterSession,
    BootstrapAdmin,
}

/// A session-state change with no data effect. The shared engine applies it.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionChange {
    SetCurrentSchema(String),
    SetDateFormat(Option<String>),
    SetTimestampFormat(Option<String>),
    SetDisplayParameter { name: String, value: String },
    SetTimeZone {
        minutes: i16,
        region: Option<String>,
    },
    SetIsolation(IsolationLevel),
    SetAutocommit(bool),
    SetUserVariable { name: String, value: Value },
    SetSystemVariable { name: String, value: Value },
    SetNames,
    UseSchema(String),
    CreateDatabase {
        name: String,
        if_not_exists: bool,
    },
    DropDatabase {
        name: String,
        if_exists: bool,
    },
}

/// Transaction control lowered to a typed action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TxnAction {
    Commit,
    Rollback,
    RollbackToSavepoint(String),
    Savepoint(String),
    ReleaseSavepoint(String),
    Begin {
        read_only: bool,
        isolation: Option<IsolationLevel>,
    },
    SetTransaction {
        read_only: bool,
        isolation: Option<IsolationLevel>,
    },
    SetAutocommit(bool),
}

/// Stored or procedural invocation under its definition profile.
#[derive(Debug, Clone, PartialEq)]
pub struct Invocation {
    pub source: Arc<str>,
    pub creation: CreationContext,
    pub callee: Option<String>,
    pub out_binds: Vec<(String, DataType)>,
    pub scope: Scope,
}

/// Parser-independent dialect policy operation returned by compilation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialectPolicyOp {
    FoldUnquoted(String),
    DisplayParameterDefault(String),
    SystemVariableDefault(String),
    SourceSpanForMissingName(String),
}

/// Result of one typed dialect policy operation.
#[derive(Debug, Clone, PartialEq)]
pub enum DialectPolicyResult {
    Name(String),
    Text(Option<String>),
    /// A typed session value, never rendered to text.
    Value(trixdb_core::Value),
    Span(Option<trixdb_core::Span>),
}

/// Explicit profile service for dialect policy; implemented by the composed
/// frontend and called only through typed operations.
pub trait DialectPolicy: Send + Sync {
    fn apply(&self, op: DialectPolicyOp) -> Result<DialectPolicyResult, trixdb_core::Fault>;
}
