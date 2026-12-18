//! Parser-independent compiler port contracts.
//!
//! This crate sits below both the SQL compiler (`trixdb-sql`) and the engine
//! runtime (`trixdb-engine`). It carries no parser dependency: requests borrow
//! an immutable source/catalog/settings view, and a compilation returns an
//! owned [`Program`] whose executable command the engine dispatches. Dialect
//! policy is returned as typed operations handled by the shared engine or by
//! explicit profile services.

#![allow(clippy::result_large_err)]

pub mod access;
pub mod account;
pub mod bind;
pub mod bind_config;
pub mod compiler;
pub mod cursor;
pub mod diagnostics;
pub mod dml;
pub mod effects;
pub mod frame;
pub mod plsql;
pub mod policy;
pub mod procedure;
pub mod profile;
pub mod query;
pub mod schema;
pub mod scope;
pub mod statement;
pub mod trigger;

pub use access::{AccessPlan, AccessRequirement, ViewAccess};
pub use bind::{BindInputs, BindLabel, BindLayout, MAX_BIND_SLOTS, Occurrence};
pub use bind_config::BindConfig;
pub use compiler::{
    ColumnDefault, CompileInput, Compiler, DefinitionExpr, DefinitionRole, Program, ScriptAnalysis,
    Source,
};
pub use cursor::HostCursor;
pub use dml::Mutation;
pub use effects::Effects;
pub use frame::Frame;
pub use plsql::{PlsqlOutBind, VarValue};
pub use policy::{DISPLAY_PARAMETER_DEFAULTS, display_parameter_default, is_display_parameter};
pub use procedure::{PackageState, ProceduralHost, ProceduralRuntime, TriggerRun};
pub use profile::{
    AnalyzeTable, Command, CreateSequence, DialectPolicy, DialectPolicyOp, DialectPolicyResult,
    RenameTable, SessionChange, SettingScope, Target, TruncateTable, TxnAction, VariableScope,
};
pub use query::{QueryContext, QueryOutput, QueryProgram, QueryRoutineHost, SnapshotRead};
pub use schema::{
    LockTables, SchemaCommand, SessionLockTables, SessionTableLock,
};
pub use scope::{CatalogScope, DefinitionNotes};
pub use statement::{
    Assigned, NormalizedText, ProceduralEntry, SessionStatement, Statement, StatementAction,
    StatementClass, StatementSource,
};
pub use trigger::{
    CompiledTrigger, CompoundTriggerSections, RowFire, TriggerCompiler, TriggerEvent,
    TriggerHeader, TriggerPhase, TriggerRules, TriggerTiming,
};
