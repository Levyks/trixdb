//! SQL parser, binder, planner, executor, catalog, and partitioning.

pub use trixdb_catalog::catalog;
pub use trixdb_catalog::catalog_codec;
pub use trixdb_catalog::upgrade;
pub use trixdb_ir as ir;
pub use trixdb_ir::controls;
pub use trixdb_rowstore::keyutil;

pub mod auth;
pub mod account;
pub mod catalog_scope;
pub use catalog_scope::CatalogScope;
pub mod password;
pub mod config;
#[cfg(feature = "test-support")]
pub mod consistency;
pub mod constraints;
pub mod ddl;
pub mod dialect;
pub mod dml;
pub mod effects;
pub mod executor;
pub mod expr;
pub mod ident;
mod mutation_program;
mod definitions;
mod json_clause;
pub mod params;
pub mod parser;
pub mod partition;
pub mod planner;
pub mod plsql;
pub mod prepared;
pub mod rowstore;
pub mod seqproj;
pub mod session;
pub mod statistics;
mod program_exec;
mod simple_plan;
pub use program_exec::compile_and_execute_plan;
pub mod subquery_runner;
pub(crate) mod mysql_vars;
pub use trixdb_dialect_mysql::mysql_type;
pub mod rights;
pub(crate) mod routine;
pub(crate) mod trigger;
mod upsert;
pub mod values;
pub mod security;
pub mod sysrel;

pub use prepared::{Execution, MutationResult, Outcome, QueryCursor, StatementKind};
pub use config::{EngineOptions, LanguageState, SessionConfig};
pub use controls::{PlanControls, PlanStats, PlanStatsSnapshot};
pub use session::{Engine, IsolationLevel, Session};
