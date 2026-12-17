//! Typed commands, session changes and profile policy operations.

use std::sync::Arc;

use trixdb_core::IsolationLevel;
use trixdb_core::Value;

use crate::dml::Mutation;
use crate::query::QueryProgram;
use crate::schema::{LockTables, SchemaCommand};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalyzeTable {
    pub schema: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TruncateTable {
    pub schema: String,
    pub name: String,
    /// Selected partition names, or `None` for every partition.
    pub partitions: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateSequence {
    pub schema: String,
    pub name: String,
    pub if_not_exists: bool,
    pub temporary: bool,
    pub has_data_type: bool,
    pub has_owned_by: bool,
    pub start: i64,
    pub increment: i64,
    pub min_value: Option<i64>,
    pub max_value: Option<i64>,
    pub cycle: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameTable {
    pub old_schema: String,
    pub old_name: String,
    pub new_schema: String,
    pub new_name: String,
    pub spelling: String,
}

/// The owned executable command an engine dispatches after compilation.
pub enum Command {
    /// Returns rows: a query, `EXPLAIN` or a `SHOW` statement.
    Query(Arc<dyn QueryProgram>),
    Mutation(Mutation),
    Schema(SchemaCommand),
    Analyze(AnalyzeTable),
    LockTables(LockTables),
}

impl std::fmt::Debug for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Query(program) => f
                .debug_struct("Query")
                .field("output", &program.output_schema())
                .finish(),
            Self::Mutation(mutation) => f.debug_tuple("Mutation").field(mutation).finish(),
            Self::Schema(command) => f.debug_tuple("Schema").field(command).finish(),
            Self::Analyze(command) => f.debug_tuple("Analyze").field(command).finish(),
            Self::LockTables(command) => f.debug_tuple("LockTables").field(command).finish(),
        }
    }
}

/// What one assignment of a MySQL `SET` changes. A missing value is `DEFAULT`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    User(String),
    System {
        scope: VariableScope,
        name: String,
    },
    /// `SET NAMES`: the value is the character set, the field the collation.
    Names(Option<String>),
    CharacterSet,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VariableScope {
    Session,
    Global,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SessionChange {
    SetCurrentSchema(String),
    SetDateFormat(Option<String>),
    SetTimestampFormat(Option<String>),
    SetDisplayParameter {
        name: String,
        value: String,
    },
    SetTimeZone {
        minutes: i16,
        region: Option<String>,
    },
    SetIsolation(IsolationLevel),
    SetAutocommit(bool),
    /// `SET`: every target, in the order written. All are checked before the
    /// first is changed.
    Assign(Vec<(Target, Option<(Value, trixdb_ir::mysql::Ty)>)>),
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

/// Parser-independent dialect policy operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialectPolicyOp {
    FoldUnquoted(String),
    DisplayParameterDefault(String),
    SystemVariableDefault(String),
    SourceSpanForMissingName(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum DialectPolicyResult {
    Name(String),
    Text(Option<String>),
    Value(Value),
    Span(Option<trixdb_core::Span>),
}

pub trait DialectPolicy: Send + Sync {
    fn apply(&self, op: DialectPolicyOp) -> Result<DialectPolicyResult, trixdb_core::Fault>;
}
