//! One parsed statement, before any catalog is looked at.

use std::sync::Arc;

use trixdb_core::{DataType, DbError, Value};

use crate::access::AccessPlan;
use crate::account::AccountStatement;
use crate::bind::BindLayout;
use crate::compiler::{CompileInput, Program};
use crate::effects::Effects;
use crate::profile::{SessionChange, Target, TxnAction};

/// What a statement is, computed once by the frontend that parsed it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StatementClass {
    /// What it can do.
    pub effects: Effects,
    /// Defines, alters or drops a definition, or gathers statistics.
    pub ddl: bool,
    /// Defines or drops a session-local temporary table. It is DDL for
    /// privilege and trigger rules but neither implicitly commits nor runs in
    /// a private DDL transaction.
    pub temporary_ddl: bool,
    /// Controls transaction boundaries.
    pub tx_control: bool,
    /// Mutates session-wide state.
    pub session_state: bool,
    /// Reports a row count.
    pub dml: bool,
    /// Asks for the rows it writes.
    pub returning: bool,
    /// Returns rows without writing any.
    pub query: bool,
}

/// A statement the engine runs on session state alone.
#[derive(Debug, Clone)]
pub enum SessionStatement {
    Change(SessionChange),
    /// `SET`: each value is the one cell its statement returns.
    Assign(Vec<(Target, Assigned)>),
    /// `SHOW WARNINGS` or, with `errors`, `SHOW ERRORS`; `count` asks for the
    /// number alone.
    ShowConditions {
        errors: bool,
        count: bool,
        skip: u64,
        limit: Option<u64>,
    },
    ShowDatabases {
        /// Keeps a name when it matches the `LIKE` pattern.
        pattern: Option<String>,
    },
    /// `DO expr, ...`: each expression is evaluated and its value discarded.
    Do(Vec<Arc<Statement>>),
}

/// The right side of one `SET` assignment.
#[derive(Debug, Clone)]
pub enum Assigned {
    Default,
    /// A value written out.
    Literal(trixdb_core::Value),
    Query(Arc<Statement>),
}

/// What running a statement means.
#[derive(Clone)]
pub enum StatementAction {
    Transaction(TxnAction),
    Account(AccountStatement),
    Session(SessionStatement),
    /// A statement the interpreter of the stored language runs, such as a call;
    /// the frontend's runtime knows the program.
    Program(Arc<dyn std::any::Any + Send + Sync>),
    /// Compiled against the catalog cut it runs on.
    Compiled(Arc<dyn StatementSource>),
}

impl std::fmt::Debug for StatementAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Transaction(_) => "Transaction",
            // Account statements may hold a password.
            Self::Account(_) => "Account",
            Self::Session(_) => "Session",
            Self::Program(_) => "Program",
            Self::Compiled(_) => "Compiled",
        })
    }
}

/// The catalog-dependent half of compilation. The implementation owns the
/// syntax; the engine asks it for the privileges a cut requires and then for
/// the program that runs on that cut.
pub trait StatementSource: Send + Sync {
    /// The privileges the statement needs, without binding it: a refusal must
    /// not depend on what the objects look like.
    fn access(&self, input: &CompileInput<'_>) -> Result<AccessPlan, DbError>;

    fn compile(&self, input: &CompileInput<'_>) -> Result<Program, DbError>;

    /// The relations the statement names, resolved on the cut.
    fn relations(&self, input: &CompileInput<'_>) -> Vec<(String, String)>;

    /// Whether the statement's definition change addresses session-local
    /// temporary tables only and therefore must not implicitly commit.
    fn temporary_ddl(
        &self,
        _catalog: &trixdb_catalog::CatalogState,
        _config: &dyn crate::BindConfig,
    ) -> bool {
        false
    }
}

/// A parsed statement. It is immutable, independent of session and catalog,
/// and shared by the text cache and by prepared handles.
#[derive(Debug, Clone)]
pub struct Statement {
    /// The single statement as written, kept for diagnostics and stored
    /// definitions. Execution never reads it again.
    pub source: Arc<str>,
    pub layout: BindLayout,
    pub class: StatementClass,
    /// The statement family, for refusals that name it.
    pub family: &'static str,
    /// Whether the statement can be prepared and described.
    pub preparable: bool,
    pub action: StatementAction,
}

impl Statement {
    /// The same statement with the bind types its caller declares. They change
    /// how it compiles, so the result shares no compiled program with `self`.
    pub fn declaring(&self, types: Vec<Option<DataType>>) -> Result<Self, DbError> {
        if types.len() != self.layout.arity {
            return Err(DbError::TypeMismatch(format!(
                "statement has {} parameters, but {} types were declared",
                self.layout.arity,
                types.len()
            )));
        }
        let mut statement = self.clone();
        statement.layout.declared = types;
        Ok(statement)
    }

    /// Bytes a cached or prepared copy of this statement keeps alive.
    pub fn retained_bytes(&self) -> usize {
        const TREE_BYTES_PER_TEXT_BYTE: usize = 16;
        512 + self.source.len() * (1 + TREE_BYTES_PER_TEXT_BYTE)
            + self.layout.occurrences.len() * 64
    }
}

/// A request text that enters execution as a block instead of a statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProceduralEntry {
    pub block: String,
    /// The catalog key of the unit a call statement names.
    pub callee: Option<String>,
}

/// A query whose literals were replaced by binds, so texts that differ only in
/// those literals share one statement.
#[derive(Debug, Clone, PartialEq)]
pub struct NormalizedText {
    pub text: String,
    pub binds: Vec<Value>,
}
