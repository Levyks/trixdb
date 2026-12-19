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
pub mod admission;
pub mod auth;
mod batch;
pub mod command;
pub mod config;
pub mod constraints;
pub mod cursor;
pub mod db_upgrade;
pub mod dialect;
pub mod dml;
pub mod engine;
pub mod events;
mod named_locks;
mod execution;
mod login;
pub mod password;
pub mod prepared;
mod procedure;
mod program;
pub mod result;
pub mod rights;
pub mod rowstore;
pub mod schema;
pub mod session;
mod settings;
mod statement_cache;
pub mod transaction;
pub mod trigger;
mod triggers;
pub mod upsert;
pub mod variables;
mod write_program;

pub use auth::{
    AccessMode, AuthenticatedIdentity, DevCredentials, ListenerAuth, LoginTicket, OracleVerifier,
    PrincipalLease, is_literal_loopback, next_engine_id, validate_listener_bind,
};
pub use config::{CreationContextExt, EngineOptions, LanguageState, SessionConfig};
pub use cursor::{
    BatchFailure, ChunkedBatch, CursorCell, FetchLimits, FetchedBatch, OwnedRowIter, QueryCursor,
    value_cost,
};
pub use db_upgrade::upgrade_database_catalog;
#[cfg(feature = "redb")]
pub use db_upgrade::{
    inspect_database_directory, migrate_database_layout, upgrade_database_directory,
};
pub use dialect::fold_unquoted;
pub use engine::{
    Engine, EngineInner, EngineInnerToken, ReadAdmissionGuard, SchemaAdmissionGate,
    SweepBarrierSlot, SweepReport, WriteAdmissionGuard,
};
pub use prepared::{Prepared, StatementRef, validate_bound_params};
pub use result::{
    BatchMode, BindKind, BoundParam, ContextFingerprint, Description, Execution, MutationResult,
    Outcome, ParameterMeta, Receipts, ResultColumn, SessionStatus, StatementKind,
};
pub use session::{CancelSlotGuard, Session, SessionCore, SessionIdentity, TempRows};
pub use statement_cache::CacheStats;
pub use transaction::{CommitSettlement, TransactionManager};
pub use trixdb_compiler_port as compiler_port;
pub use trixdb_executor::seqproj::{InsertedKeys, KeyColumns};
pub use trixdb_executor::spill::SpillPolicy;

/// One OUT value of a procedural block, with the session's cursor type.
pub type VarValue = trixdb_compiler_port::VarValue<QueryCursor>;

/// MySQL expression types and formatting used by protocol adapters.
pub mod mysql_values {
    pub use trixdb_ir::mysql::{
        Class, Diagnostics, NOT_FIXED, Ty, convert, double_text, float_text, temporal,
    };
}
