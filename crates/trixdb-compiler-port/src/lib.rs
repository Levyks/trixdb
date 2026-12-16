//! Parser-independent compiler port contracts.
//!
//! This crate sits below both the SQL compiler (`trixdb-sql`) and the engine
//! runtime (`trixdb-engine`). It carries no parser dependency: requests borrow
//! an immutable source/catalog/settings view, and a compilation returns an
//! owned [`Program`] whose typed [`Command`] the engine dispatches. Dialect
//! policy is returned as typed operations handled by the shared engine or by
//! explicit profile services.

#![allow(clippy::result_large_err)]

pub mod compiler;
pub mod effects;
pub mod profile;
pub mod scope;
pub mod trigger;

pub use compiler::{
    BindType, CatalogRead, ColumnDesc, CompileInput, Compiler, Program, ResolutionContext, Source,
    StatementDescription, StatementKind,
};
pub use effects::Effects;
pub use profile::{
    AccessChange, CatalogDelta, Command, DialectPolicy, DialectPolicyOp, DialectPolicyResult,
    GrantChange, Invocation, MutationKind, MutationPlan, QueryPlan, SchemaChange, SessionChange,
    TxnAction,
};
pub use scope::{CatalogScope, DefinitionNotes};
pub use trigger::{
    CompiledTrigger, TriggerCompiler, TriggerEvent, TriggerHeader, TriggerTiming,
};
