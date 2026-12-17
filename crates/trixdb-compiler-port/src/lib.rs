//! Parser-independent compiler port contracts.
//!
//! This crate sits below both the SQL compiler (`trixdb-sql`) and the engine
//! runtime (`trixdb-engine`). It carries no parser dependency: requests borrow
//! an immutable source/catalog/settings view, and a compilation returns an
//! owned [`Program`] whose executable command the engine dispatches. Dialect
//! policy is returned as typed operations handled by the shared engine or by
//! explicit profile services.

#![allow(clippy::result_large_err)]

pub mod account;
pub mod bind;
pub mod bind_config;
pub mod compiler;
pub mod cursor;
pub mod dml;
pub mod effects;
pub mod plsql;
pub mod policy;
pub mod profile;
pub mod query;
pub mod scope;
pub mod trigger;

pub use bind::{BindInputs, BindLabel, BindLayout, MAX_BIND_SLOTS, Occurrence};
pub use bind_config::BindConfig;
pub use compiler::{
    BindType, CatalogRead, CompileInput, Compiler, Program, ResolutionContext, Source,
    ScriptAnalysis,
};
pub use cursor::HostCursor;
pub use plsql::{PlsqlOutBind, VarValue};
pub use policy::{
    DISPLAY_PARAMETER_DEFAULTS, MysqlSessionValues, display_parameter_default,
    is_display_parameter, mysql_system_variable,
};
pub use effects::Effects;
pub use profile::{
    AccessAction, AccessPlan, AccessTarget, AnalyzeTable, Command, CreateSequence, DialectPolicy, DialectPolicyOp,
    DialectPolicyResult, RenameTable, SessionChange, TruncateTable, TxnAction,
};
pub use query::{QueryContext, QueryProgram};
pub use scope::{CatalogScope, DefinitionNotes};
pub use trigger::{
    CompiledTrigger, TriggerCompiler, TriggerEvent, TriggerHeader, TriggerTiming,
};
