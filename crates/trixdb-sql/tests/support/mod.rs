#![allow(dead_code)]

//! Shared test fixture and comparison helpers for trixdb-sql integration
//! suites.
//!
//! The fixture owns an engine with the background retention janitor disabled
//! so tests are deterministic; retention behavior under test uses the
//! explicit-clock entry points. File fixtures keep the `TempDir` alive until
//! drop so reopen exercises real on-disk state. Two independent sessions are
//! provided because several suites need reader/writer interleavings.

#[allow(unused_imports)]
use std::path::PathBuf;

use trixdb_core::{ColumnMeta, DbError, Value};
use trixdb_engine::result::{Execution, Outcome};
use trixdb_sql::{Engine, EngineOptions, Session, SessionConfig};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Memory,
    File,
}

pub struct Fixture {
    pub backend: Backend,
    path: Option<PathBuf>,
    // Held until drop so the directory outlives every engine re-open.
    _tempdir: Option<tempfile::TempDir>,
    pub engine: Engine,
    pub alice: Session,
    pub bob: Session,
}

impl Fixture {
    pub fn new(backend: Backend) -> Self {
        let options = EngineOptions {
            retention_janitor_interval: None,
            ..EngineOptions::default()
        };
        let (engine, path, tempdir) = match backend {
            Backend::Memory => (Engine::in_memory_with_options(options).unwrap(), None, None),
            Backend::File => {
                let tempdir = tempfile::tempdir().unwrap();
                let path = tempdir.path().join("fixture");
                (
                    Engine::open_with_options(&path, options).unwrap(),
                    Some(path),
                    Some(tempdir),
                )
            }
        };
        let alice = engine.session(SessionConfig::oracle());
        let bob = engine.session(SessionConfig::oracle());
        Self {
            backend,
            path,
            _tempdir: tempdir,
            engine,
            alice,
            bob,
        }
    }

    /// Close every session and the engine, then reopen the same files. Only
    /// meaningful for file fixtures; memory fixtures reopen empty and tests
    /// must not rely on surviving state.
    pub fn reopen(&mut self) {
        let options = EngineOptions {
            retention_janitor_interval: None,
            ..EngineOptions::default()
        };
        // Drop order matters: sessions hold engine internals alive, and the
        // redb file lock is only released once the storage is fully dropped.
        // A throwaway in-memory engine provides replacement sessions so the
        // old ones can be dropped before reopening the same path.
        let placeholder = Engine::in_memory().unwrap();
        let old_alice = std::mem::replace(
            &mut self.alice,
            placeholder.session(SessionConfig::oracle()),
        );
        let old_bob =
            std::mem::replace(&mut self.bob, placeholder.session(SessionConfig::oracle()));
        drop(old_alice);
        drop(old_bob);
        let old_engine = std::mem::replace(&mut self.engine, placeholder);
        let _ = old_engine.sync();
        drop(old_engine);
        self.engine = match self.backend {
            Backend::Memory => Engine::in_memory_with_options(options).unwrap(),
            Backend::File => {
                Engine::open_with_options(self.path.clone().unwrap(), options).unwrap()
            }
        };
        self.alice = self.engine.session(SessionConfig::oracle());
        self.bob = self.engine.session(SessionConfig::oracle());
    }
}

/// Typed row values in arrival order. Comparison is by `Value` equality,
/// preserving NULL versus empty bytes/varchar distinctions.
pub fn rows(result: Execution) -> Vec<Vec<Value>> {
    let Outcome::Rows(mut rows) = result.outcome else {
        panic!("expected rows, got {result:?}")
    };
    let mut out = Vec::new();
    while let Some(row) = rows.next_row().unwrap() {
        out.push(row.values);
    }
    out
}

/// Full result: schema metadata plus typed rows.
pub fn rows_and_schema(result: Execution) -> (Vec<ColumnMeta>, Vec<Vec<Value>>) {
    let Outcome::Rows(mut rows) = result.outcome else {
        panic!("expected rows, got {result:?}")
    };
    let schema = rows.schema().to_vec();
    let mut out = Vec::new();
    while let Some(row) = rows.next_row().unwrap() {
        out.push(row.values);
    }
    (schema, out)
}

pub fn affected(result: Execution) -> u64 {
    match result.outcome {
        Outcome::Mutation(mutation) => mutation.affected,
        other => panic!("expected mutation count, got {other:?}"),
    }
}

/// Stable error category name independent of message text. The differential
/// suite compares categories, because message wording is not part of the
/// engine contract.
pub fn error_category(error: &DbError) -> &'static str {
    match error {
        DbError::Syntax(_) => "syntax",
        DbError::TableNotFound(_) => "table_not_found",
        DbError::InvalidObject(_) => "invalid_object",
        DbError::TableAlreadyExists(_) => "table_already_exists",
        DbError::ColumnNotFound(_) => "column_not_found",
        DbError::UniqueViolation(_) => "unique_violation",
        DbError::NotNullViolation(_) => "not_null_violation",
        DbError::TypeMismatch(_) => "type_mismatch",
        DbError::SerializationConflict => "serialization_conflict",
        DbError::ResourceBusy(_) => "resource_busy",
        DbError::DeadlockDetected => "deadlock_detected",
        DbError::LockWaitTimeout => "lock_wait_timeout",
        DbError::Partition(_) => "partition",
        DbError::PartitionMoveDisabled => "partition_move_disabled",
        DbError::Storage(_) => "storage",
        DbError::AuthenticationFailed => "authentication_failed",
        DbError::CreateSessionDenied(_) => "create_session_denied",
        DbError::InsufficientPrivileges(_) => "insufficient_privileges",
        DbError::UnknownPrincipal(_) => "unknown_principal",
        DbError::UnknownSchema(_) => "unknown_schema",
        DbError::NameConflict(_) => "name_conflict",
        DbError::NotGranted(_) => "not_granted",
        DbError::Unsupported(_) => "unsupported",
        DbError::Internal(_) => "internal",
        DbError::CommitOutcomeUnknown { .. } => "commit_outcome_unknown",
        DbError::Cancelled => "cancelled",
        DbError::ResourceExceeded(_) => "resource_exceeded",
        DbError::RecoveryRequired(_) => "recovery_required",
        DbError::ConnectByLoop => "connect_by_loop",
        DbError::SingleRowSubqueryMultiRow => "single_row_subquery_multi_row",
        DbError::SubqueryTooManyColumns { .. } => "subquery_too_many_columns",
        DbError::SetOperationColumnCount { .. } => "set_operation_column_count",
        DbError::SetOperationTypeMismatch { .. } => "set_operation_type_mismatch",
        DbError::DistinctOrderByNotSelected(_) => "distinct_order_by_not_selected",
        DbError::PlsqlCompile(_) => "plsql_compile",
        DbError::Oracle { .. } => "oracle",
        DbError::Mysql { .. } | DbError::Raised(_) => "mysql",
        DbError::ForeignKeyParentMissing(_) => "foreign_key_parent_missing",
        DbError::ForeignKeyChildExists(_) => "foreign_key_child_exists",
        DbError::SetNullOnNotNull { .. } => "set_null_on_not_null",
        DbError::CheckViolation { .. } => "check_violation",
        DbError::OutOfRange { .. } => "out_of_range",
        DbError::NumericOverflow { .. } => "numeric_overflow",
        DbError::ValueTooLong { .. } => "value_too_long",
        DbError::AggregateOutputTooLong { .. } => "aggregate_output_too_long",
        DbError::DivisionByZero => "division_by_zero",
        DbError::InvalidNumber { .. } => "invalid_number",
        DbError::InvalidTemporal { .. } => "invalid_temporal",
        DbError::WindowArgument { .. } => "window_argument",
        DbError::ColumnCountMismatch { .. } => "column_count_mismatch",
        DbError::DuplicateColumn(_) => "duplicate_column",
        DbError::DropTargetMissing { .. } => "drop_target_missing",
        DbError::ReferencedKeyInUse { .. } => "referenced_key_in_use",
        DbError::ConstraintMissing { .. } => "constraint_missing",
        DbError::ConstraintNameInUse(_) => "constraint_name_in_use",
        DbError::PrimaryKeyExists => "primary_key_exists",
        DbError::ColumnHasNulls { .. } => "column_has_nulls",
        DbError::CannotDropAllColumns => "cannot_drop_all_columns",
        DbError::ColumnAlreadyExists(_) => "column_already_exists",
        DbError::IndexAlreadyExists(_) => "index_already_exists",
        DbError::Sequence { .. } => "sequence",
        DbError::DmlInQuery => "dml_in_query",
        DbError::ReadOnlyTransaction => "read_only_transaction",
        DbError::UnknownTimeZone(_) => "unknown_time_zone",
        DbError::SessionInvalidated { .. } => "session_invalidated",
        DbError::SavepointMissing(_) => "savepoint_missing",
        DbError::Rule(_) => "rule",
        DbError::Identity(_) => "identity",
        DbError::SessionPoisoned => "session_poisoned",
        DbError::ProgramUnitNotFound(_) => "program_unit_not_found",
        DbError::StaleStatement(_) => "stale_statement",
        DbError::WrongEngine(_) => "wrong_engine",
        DbError::Function(_) => "function",
        DbError::OutputBufferOverflow { .. } => "output_buffer_overflow",
        DbError::UnknownSystemVariable(_) => "unknown_system_variable",
        DbError::Variable(_) => "variable",
        DbError::Evaluator(_) => "evaluator",
        DbError::DatabaseExists(_) => "database_exists",
        DbError::DatabaseMissing(_) => "database_missing",
    }
}

/// Log in as a created user the way a listener does: verify the password
/// against the stored verifiers, then open the session that proof allows.
pub fn login_as(
    engine: &Engine,
    user: &str,
    password: &str,
    config: SessionConfig,
) -> Result<Session, DbError> {
    engine.open_authenticated(engine.authenticate(user, password)?, config)
}

use trixdb_sql::EngineExt as _;
