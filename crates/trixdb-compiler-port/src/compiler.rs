//! Compile request, owned program and compiler port.

use std::sync::Arc;

use trixdb_catalog::{
    CatalogState, CheckDef, CompiledSlot, CreationContext, ProgramUnitDef, TableDef, ViewDef,
};
use trixdb_core::{ColumnMeta, DataType, DbError, Dialect, Fault, Language, Span};
use trixdb_ir::Validity;
use trixdb_ir::expr::BoundExpr;

use crate::access::{AccessPlan, ViewAccess};
use crate::bind::BindLayout;
use crate::bind_config::BindConfig;
use crate::procedure::ProceduralRuntime;
use crate::profile::Command;
use crate::schema::DefinitionTables;
use crate::statement::{NormalizedText, ProceduralEntry, Statement};
use crate::trigger::TriggerCompiler;

/// One original source buffer being compiled. The compiler preserves it for
/// diagnostics and never executes a rebuilt string.
#[derive(Debug, Clone, Copy)]
pub struct Source<'a> {
    pub text: &'a str,
    pub language: Language,
}

/// One compilation against one catalog cut. Every borrow lives only for the
/// call; the returned [`Program`] owns everything it needs.
pub struct CompileInput<'a> {
    pub engine_id: u64,
    pub catalog: &'a Arc<CatalogState>,
    /// The settings, name scope and dialect the statement binds under.
    pub config: &'a dyn BindConfig,
    /// Bind slots with the types the caller declared.
    pub layout: &'a BindLayout,
    /// Read for partition metadata and by stored functions' binding; a
    /// compilation never writes.
    pub storage: &'a trixdb_storage::Storage,
    /// Rights view owners and nested definitions are checked under.
    pub rights: Arc<dyn trixdb_ir::PlanRights>,
    /// The plan controls the program is compiled under, and where its work is
    /// counted.
    pub instr: &'a Arc<trixdb_ir::controls::PlanInstrumentation>,
    /// What the compilation reports beside its program; the program keeps it.
    pub notes: std::cell::RefCell<Vec<crate::diagnostics::Condition>>,
}

/// Parser-free summary of one SQL source or script, used by adapters to
/// decode/route requests without parsing or classifying SQL themselves.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScriptAnalysis {
    /// The statement is a stored program unit DDL whose body must keep its
    /// written bind spellings.
    pub needs_raw_binds: bool,
    /// The statement requests `RETURNING` output.
    pub has_returning: bool,
    /// Every statement in the script is read-only.
    pub read_only: bool,
    /// The source is an anonymous procedural block.
    pub plsql_block: bool,
    /// The first statement is COMMIT or ROLLBACK (settles a transaction).
    pub settles_transaction: bool,
}

/// An owned compiled program. It cannot borrow the request or the session.
#[derive(Debug)]
pub struct Program {
    pub validity: Validity,
    pub command: Command,
    /// Result columns; empty for a statement that returns none.
    pub output: Arc<[ColumnMeta]>,
    /// Inferred or declared parameter types by bind slot.
    pub parameter_types: Vec<Option<DataType>>,
    pub access: AccessPlan,
    pub retained_bytes: usize,
    /// Conditions every execution of the program reports.
    pub notes: Vec<crate::diagnostics::Condition>,
    /// What the engine derives from the command and keeps with it.
    pub compiled: CompiledSlot,
    /// A write that may call a MySQL stored function, directly or through a
    /// view; the engine then forks the branch such a function writes in.
    pub may_call_mysql_routine: bool,
}

/// A column default bound for one statement.
#[derive(Debug, Clone)]
pub struct ColumnDefault {
    pub expr: BoundExpr,
    /// Nothing of the statement is in it: every execution under the same
    /// binding context gets the same expression.
    pub fixed: bool,
}

/// What a stored expression is evaluated against.
pub enum DefinitionRole<'a> {
    /// A CHECK predicate, generated column or index key over the table's row.
    Row,
    /// A column default, with the caller's identity and one statement clock.
    Default {
        caller: &'a dyn BindConfig,
        clock: i64,
        /// The backing sequence of an identity column, which is always
        /// written in the Oracle pseudocolumn syntax.
        identity: bool,
    },
}

/// A stored expression of a table definition that may not be published yet.
pub struct DefinitionExpr<'a> {
    pub table: &'a TableDef,
    pub sql: &'a str,
    pub creation: &'a CreationContext,
    pub role: DefinitionRole<'a>,
}

/// Parser-independent compiler port. The SQL frontend implements this trait;
/// the facade or listener composition root injects it into the engine.
pub trait Compiler: Send + Sync {
    /// The number and text `SHOW ERRORS` lists `error` under.
    fn mysql_condition(&self, error: &DbError) -> (u16, String) {
        (1105, error.to_string())
    }

    /// Parse exactly one statement.
    fn parse(&self, source: &Source<'_>) -> Result<Arc<Statement>, Fault>;

    /// How `source` enters the procedural language, if it does.
    fn procedural_entry(&self, source: &Source<'_>) -> Option<ProceduralEntry>;

    /// Replace the literals of a simple query by binds. `None` when any literal
    /// could shape the statement.
    fn normalize(&self, source: &Source<'_>, empty_string_as_null: bool) -> Option<NormalizedText>;

    /// Classify a source or script for transport adapters without exposing
    /// parser or dialect types.
    fn analyze_source(&self, source: &Source<'_>) -> Result<ScriptAnalysis, Fault>;

    /// The base objects the stored query of `view` reads and calls.
    fn view_access(&self, catalog: &CatalogState, view: &ViewDef) -> Result<ViewAccess, Fault>;

    /// The tables a stored view reads, through other views.
    fn view_tables(
        &self,
        catalog: &CatalogState,
        view: &ViewDef,
    ) -> Result<DefinitionTables, Fault>;

    /// The tables the text of a stored routine may name.
    fn unit_tables(&self, catalog: &CatalogState, unit: &ProgramUnitDef) -> DefinitionTables;

    /// Bind a stored expression of a definition in the making. Nothing is
    /// cached, because no published version identifies the result.
    fn bind_definition(&self, request: DefinitionExpr<'_>) -> Result<BoundExpr, Fault>;

    /// Bind one stored CHECK constraint expression under its definition's
    /// creation context. The engine executes the returned bound expression; it
    /// never parses stored SQL itself.
    fn compile_check(
        &self,
        _catalog: &CatalogState,
        table: &TableDef,
        check: &CheckDef,
    ) -> Result<BoundExpr, Fault> {
        self.bind_definition(DefinitionExpr {
            table,
            sql: &check.expr_sql,
            creation: check.creation.as_ref().unwrap_or(&table.creation),
            role: DefinitionRole::Row,
        })
    }

    /// Bind one generated-column expression under its creation context.
    fn compile_generated_column(
        &self,
        catalog: &CatalogState,
        table: &TableDef,
        column: usize,
        sql: &str,
        creation: &CreationContext,
    ) -> Result<BoundExpr, Fault>;

    /// Bind and instantiate one column default for this statement clock and
    /// caller session configuration.
    #[allow(clippy::too_many_arguments)]
    fn compile_column_default(
        &self,
        catalog: &CatalogState,
        table: &TableDef,
        column: usize,
        sql: &str,
        creation: &CreationContext,
        caller: &dyn BindConfig,
        clock: i64,
    ) -> Result<ColumnDefault, Fault>;

    /// The service that compiles stored triggers.
    fn triggers(&self) -> &dyn TriggerCompiler;

    /// The interpreter of stored code and anonymous blocks.
    fn procedures(&self) -> &dyn ProceduralRuntime;

    /// The place in `sql` a failure of a stored definition points at.
    fn source_span(&self, sql: &str, dialect: Dialect, error: &trixdb_core::DbError) -> Span;
}
