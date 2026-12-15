//! SQL parser, binder, planner, executor, catalog, and partitioning.

pub use trixdb_ir as ir;

pub mod auth;
pub mod cancel;
pub mod account;
pub mod password;
pub mod catalog;
pub mod catalog_codec;
pub mod config;
#[cfg(feature = "test-support")]
pub mod consistency;
pub mod constraints;
pub mod controls;
pub mod datetime;
pub mod ddl;
pub mod dialect;
pub mod dml;
pub mod effects;
pub mod executor;
pub mod fault_row;
pub mod expr;
pub mod ident;
mod json_clause;
pub mod keyutil;
pub mod numeric;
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
mod simple_plan;
pub(crate) mod mysql_vars;
pub mod mysql_type;
pub(crate) mod routine;
pub(crate) mod trigger;
mod upsert;
pub mod values;
pub mod security;
pub mod sysrel;

pub use prepared::{Execution, MutationResult, Outcome, QueryCursor, StatementKind};
pub use config::{Dialect, EngineOptions, SessionConfig};
pub use controls::{PlanControls, PlanStats, PlanStatsSnapshot};
pub use session::{Engine, IsolationLevel, Session};
