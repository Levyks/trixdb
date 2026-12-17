//! Parser-free TrixDB engine runtime: configuration, authentication, shared
//! mutation pipeline, constraint/trigger enforcement, expression binding
//! utilities and catalog maintenance. The parser-aware SQL session/frontend
//! layer lives in `trixdb-sql` and consumes these services.

pub use trixdb_catalog::catalog;
pub use trixdb_catalog::catalog_codec;
pub use trixdb_catalog::upgrade;
pub use trixdb_ir as ir;
pub use trixdb_ir::controls;
pub use trixdb_rowstore::keyutil;

pub mod access;
pub mod account;
pub mod auth;
pub mod command;
pub mod config;
pub mod constraints;
pub mod cursor;
pub mod db_upgrade;
pub mod dialect;
pub mod dml;
pub mod engine;
pub mod password;
pub mod prepared;
pub mod program;
pub mod result;
pub mod rowstore;
pub mod session;
pub mod transaction;
pub mod trigger;
pub mod upsert;

pub use auth::{
    AccessMode, AuthenticatedIdentity, DevCredentials, ListenerAuth, LoginTicket, OracleVerifier,
    PrincipalLease, is_literal_loopback, next_engine_id, validate_listener_bind,
};
pub use config::{CreationContextExt, EngineOptions, LanguageState, SessionConfig};
pub use engine::{
    Engine, EngineInner, EngineInnerToken, ReadAdmissionGuard, SchemaAdmissionGate,
    SweepBarrierSlot, SweepReport, WriteAdmissionGuard,
};
pub use db_upgrade::upgrade_database_catalog;
#[cfg(feature = "redb")]
pub use db_upgrade::{
    inspect_database_directory, migrate_database_layout, upgrade_database_directory,
};
pub use dialect::fold_unquoted;
pub use prepared::{Prepared, PreparedArtifacts, PreparedInner, StatementRef};
pub use program::{
    AdmissionObserver, CompiledProgramFrontend, CompiledProgramRequest, PreparedBatchFrontend,
    ProgramAuthorization, SessionChangeAuthorization, stale_program_validity_error,
};
pub use session::{CancelSlotGuard, Session, SessionCore, SessionIdentity, TempRows};
pub use transaction::{CommitSettlement, TransactionManager};
pub use trixdb_executor::spill::SpillPolicy;
pub use trixdb_compiler_port as compiler_port;
