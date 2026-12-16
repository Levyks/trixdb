//! Frontend extension traits and implementations for the engine-owned session.

#![allow(clippy::too_many_arguments)]

use super::*;
use admission::Authorized;
use admission::Permit;
use crate::catalog::CatalogState;
use crate::config::LanguageState;
use crate::ddl::create_index;
use crate::ddl::create_sequence;
use crate::ddl::create_view;
use crate::ddl::drop_object;
use crate::ddl::truncate_table_partitions;
use crate::dialect::BindConfigExt as _;
use crate::dml::delete_tracked;
use crate::dml::insert_tracked;
use crate::dml::update_tracked;
use crate::frontend_compiler::QueryColumnUsage;
use crate::frontend_compiler::QueryProgram;
use crate::frontend_compiler::ReadContext;
use crate::frontend_compiler::analyze_query_column_usage;
use crate::frontend_compiler::direct::DirectOutput;
use crate::frontend_compiler::direct::DirectPlan;
use crate::frontend_compiler::direct::execute_snapshot;
use crate::frontend_compiler::direct::execute_txn;
use crate::frontend_compiler::plan_query;
use crate::mutation_program::WriteProgramSlot;
use crate::parser::ParsedStatement;
use crate::parser::StatementExtension;
use crate::parser::parse_statement;
use crate::prepared::Execution;
use crate::prepared::Outcome;
use crate::prepared::QueryCursor;
use crate::prepared::SessionStatus;
use crate::rights::EffectiveRights;
use crate::rights::NameScope;
use crate::rights::RightsContext;
use crate::rights::RightsSubject;
use crate::rights::read_only_session_error;
use crate::rights::read_only_transaction_error;
use crate::security::CatalogPrivileges as _;
use sqlparser::ast::Expr;
use sqlparser::ast::Statement;
use std::sync::Arc;
use std::sync::OnceLock;
use super::Session;
use super::SessionIdentity;
use super::execute::SqlProgramObserver;
use trixdb_compiler_port::SessionChange;
use trixdb_core::ColumnMeta;
use trixdb_core::DataType;
use trixdb_core::DbError;
use trixdb_core::Row;
use trixdb_core::Value;
use trixdb_dialect_mysql::session::SessionCommand;
use trixdb_dialect_mysql::session::like_matches;
use trixdb_dialect_mysql::session::session_command;
use trixdb_dialect_mysql::session::value_query;
use trixdb_dialect_oracle::account::AccountStatement;
use trixdb_dialect_oracle::account::IsolationSetting;
use trixdb_dialect_oracle::account::SessionSetting;
use trixdb_dialect_oracle::plsql::VarValue;
use trixdb_dialect_oracle::plsql::execute_block_with_host;
use trixdb_engine::SessionChangeAuthorization;
use trixdb_engine::transaction::CommitSettlement;
use trixdb_executor::operators::collect;
use trixdb_frontend_support::classify::Effects;
use trixdb_frontend_support::script::ProceduralEntry;
use trixdb_ir::Validity;
use trixdb_storage::Transaction;

use super::admission::*;
use super::block::*;
use super::execute::*;
use super::mysql_stmt::*;
use super::prepared::*;

pub trait SessionExt {


    fn last_fault_context(&self) -> trixdb_core::FaultContext;


    /// Current mutable session language/state (single owner, G12.A).
    fn config(&self) -> &LanguageState;


    /// Refuse statements that change data or definitions, including those
    /// reached from inside PL/SQL blocks.
    fn set_read_only(&mut self, read_only: bool);


    /// Run one client request under the caller's own token. Every statement
    /// `work` starts polls that token instead of a generation minted at the
    /// statement boundary, so a break signalled before the engine gets there
    /// is kept, and signalling it never reaches an older streaming cursor.
    /// Cursors opened by the request keep the token.
    fn run_cancellable<T>(
        &mut self,
        cancel: &trixdb_core::cancel::Cancel,
        work: impl FnOnce(&mut Session) -> T,
    ) -> T;


    /// Cancellation handle for the in-flight statement. Cloning shares the
    /// same generation slot; cancelling between statements is a no-op, and a
    /// signal never reaches into a future statement.
    fn cancellation(&self) -> trixdb_core::cancel::CancelHandle;


    /// Replace this session's execution-path controls. Test-support only:
    /// controls force alternative execution paths whose results must be
    /// identical; they are diagnostics, not tuning knobs.
    #[cfg(feature = "test-support")]
    fn set_plan_controls(&mut self, controls: crate::controls::PlanControls);


    /// Current execution-path controls.
    #[cfg(feature = "test-support")]
    fn plan_controls(&self) -> crate::controls::PlanControls;


    /// Counters of execution paths actually taken since the last reset.
    #[cfg(feature = "test-support")]
    fn plan_stats(&self) -> crate::controls::PlanStatsSnapshot;


    /// Zero this session's execution counters.
    #[cfg(feature = "test-support")]
    fn reset_plan_stats(&mut self);


    /// The isolation level the current (or next) transaction runs under.
    fn isolation_level(&self) -> IsolationLevel;


    /// Whether this session currently owns an active transaction (G12, G18).
    fn in_transaction(&self) -> bool;


    /// Typed transaction state (`Idle`, `Active{..}`, `Committing`,
    /// `InDoubt`, `Invalidated`) for callers that need more than a bool (G18.B).
    fn transaction_status(&self) -> trixdb_core::TxnState;


    /// Borrow the typed transaction state without cloning the savepoint names.
    fn transaction_state(&self) -> &trixdb_core::TxnState;


    /// The active scope identity, if any.
    fn active_scope_id(&self) -> Option<trixdb_core::ScopeId>;


    /// Begin one explicit transaction scope for an owning guard (G18.B/C).
    fn begin_explicit_transaction(&mut self) -> Result<trixdb_core::ScopeId, DbError>;


    /// Begin the explicit scope a transaction guard owns (G18.C).
    fn begin_guarded_transaction(&mut self) -> Result<trixdb_core::ScopeId, DbError>;


    /// Commit the guarded scope `scope`.
    fn commit_guarded(
        &mut self,
        scope: trixdb_core::ScopeId,
    ) -> Result<CommitSettlement, DbError>;


    /// Roll back the guarded scope `scope`.
    fn rollback_guarded(&mut self, scope: trixdb_core::ScopeId) -> Result<(), DbError>;


    /// Fence the session after a cleanup that could not complete (G18.C).
    fn invalidate(&mut self, reason: impl Into<String>);


    /// Configured autocommit setting, without transaction or batch scope (D3.6).
    fn autocommit(&self) -> bool;


    /// Set whether statements commit implicitly when no explicit transaction guard is active (G18).
    fn set_autocommit(&mut self, enabled: bool);


    fn commit(&mut self) -> Result<(), DbError>;


    fn commit_outcome(&mut self) -> Result<CommitSettlement, DbError>;


    fn rollback(&mut self) -> Result<(), DbError>;


    fn savepoint(&mut self, name: &str) -> Result<(), DbError>;


    fn rollback_to_savepoint(&mut self, name: &str) -> Result<(), DbError>;


    fn release_savepoint(&mut self, name: &str) -> Result<(), DbError>;

    /// The authenticated user (`USER`).
    fn user(&self) -> &str;


    /// The session's current schema used for unqualified names.
    fn current_schema(&self) -> &str;


    /// Return a pooled session to its opening state.
    ///
    /// `InDoubt`, `Invalidated`, and `Committing` are refused by
    /// [`trixdb_core::TxnState::check_usable`]. An active scope is rolled
    /// back, which drops its savepoint names. Caller-owned cursors are not
    /// stored on the session and are not handed to the next borrower; a
    /// streaming cursor keeps the snapshot it already opened.
    fn reset(&mut self) -> Result<(), DbError>;


    fn alter_session(&mut self, setting: &SessionSetting) -> Result<(), DbError>;


    /// Install the per-session admission recorder (test control, no global
    /// state).
    #[cfg(feature = "test-support")]
    fn set_admission_recorder(&mut self, recorder: Arc<AdmissionRecorder>);

    fn execute(
        &mut self,
        sql: &str,
        binds: &[Value],
    ) -> Result<crate::prepared::Execution, DbError>;


    /// Execute one row-producing statement and return its cursor directly
    /// (E4): the convenience surface for the dominant embedded case. Kinds
    /// are validated against the parsed statement BEFORE any execution â€”
    /// a mutation or command passed here fails without touching data,
    /// consuming sequences or opening transaction state beyond the parse
    /// preamble. The cursor is lazy exactly as `execute` cursors are.
    fn query(
        &mut self,
        sql: &str,
        binds: &[Value],
    ) -> Result<crate::prepared::QueryCursor, DbError>;


    /// Give the next statement of a READ COMMITTED transaction a new snapshot
    /// and catalog, keeping its writes and locks.
    /// Execute a prepared handle with argument values (P2). Engine identity,
    /// context fingerprint and schema generation are validated before any
    /// data access; a stale handle fails before any side effect and must be
    /// re-prepared and re-described.
    fn execute_prepared(
        &mut self,
        stmt: &crate::prepared::Prepared,
        args: &[Value],
    ) -> Result<crate::prepared::Execution, DbError>;


    /// Execute a prepared handle with owned binds. A NULL keeps the domain
    /// the caller supplied and is checked against the handle's parameter
    /// metadata before any side effect. The value stored for the cell is
    /// still [`Value::Null`].
    fn execute_prepared_typed(
        &mut self,
        stmt: &crate::prepared::Prepared,
        args: &[trixdb_core::OwnedBind],
    ) -> Result<crate::prepared::Execution, DbError>;


    /// Execute one mutation shape for many argument rows atomically (P2):
    /// one statement undo scope across the batch, one commit on complete
    /// success in autocommit mode, no partial application. On the first
    /// failure the original error is returned with the zero-based row index
    /// and every batch effect is undone; independent sequence allocations
    /// persist, matching ordinary statement atomicity.
    ///
    /// The batch is admitted once against the session restrictions (read-only
    /// session, `READ ONLY` transaction) and authorized once per catalog cut,
    /// before a transaction is opened or any sequence value, rowid or lock is
    /// taken; its rows reuse that authorization on the compiled path and on
    /// the per-row path alike.
    ///
    /// An empty batch validates the handle and returns zero affected rows. It
    /// is not admitted and has no effect: no transaction, namespace write or
    /// sequence value, and no privilege check.
    fn execute_many(
        &mut self,
        stmt: &crate::prepared::Prepared,
        rows: &[Vec<Value>],
    ) -> Result<crate::prepared::MutationResult, crate::prepared::BatchFailure>;


    /// Install the per-session batch observer (test control, no global state).
    #[cfg(feature = "test-support")]
    fn set_batch_observer(&mut self, observer: std::sync::Arc<dyn Fn() + Send + Sync>);


    fn prepare(&mut self, sql: &str) -> Result<crate::prepared::Prepared, DbError>;


    /// Prepare with the bind types the caller will declare, given as sample
    /// parameters (their values are not read). The description then types
    /// every column computed from a bind, including a bind projected as it is,
    /// which has no type of its own.
    fn prepare_typed(
        &mut self,
        sql: &str,
        params: &[crate::prepared::BoundParam],
    ) -> Result<crate::prepared::Prepared, DbError>;


    /// Execute a prepared handle with explicit bind metadata. Typed NULL
    /// domains and declared bind types are validated against the compiler's
    /// parameter description, and each value must be exactly representable in
    /// its declared type, before the ordinary prepared path runs.
    fn execute_prepared_bound(
        &mut self,
        stmt: &crate::prepared::Prepared,
        params: &[crate::prepared::BoundParam],
    ) -> Result<crate::prepared::Execution, DbError>;


    /// Execute a prepared row query after row-only preflight, returning its
    /// cursor directly. A mutation or command handle is refused before any
    /// execution side effect.
    fn query_prepared_bound(
        &mut self,
        stmt: &crate::prepared::Prepared,
        params: &[crate::prepared::BoundParam],
    ) -> Result<crate::prepared::QueryCursor, DbError>;


    /// Execute a [`crate::prepared::StatementRef`] with explicit bind metadata.
    /// Prepared handles retain full typed validation; raw SQL with typed
    /// metadata is validated through a prepared descriptor when the statement
    /// is preparable.
    fn execute_statement_ref(
        &mut self,
        statement: crate::prepared::StatementRef<'_>,
        params: &[crate::prepared::BoundParam],
    ) -> Result<crate::prepared::Execution, DbError>;


    /// Execute a [`crate::prepared::StatementRef`] as a row-only query with
    /// preflight classification and explicit bind metadata validation.
    fn query_statement_ref(
        &mut self,
        statement: crate::prepared::StatementRef<'_>,
        params: &[crate::prepared::BoundParam],
    ) -> Result<crate::prepared::QueryCursor, DbError>;


    /// Execute one mutation shape over a streaming input iterator (G19.D).
    ///
    /// [`crate::prepared::BatchMode::Atomic`] buffers the entire input, up to
    /// its byte ceiling, and runs one atomic statement scope - it never
    /// silently splits into chunks.
    /// [`crate::prepared::BatchMode::ChunkCommit`] executes and commits each
    /// chunk of at most `max_rows` rows, requires no pre-existing active
    /// transaction, stops at the first failing row (earlier chunks remain
    /// committed), and reports the global row index and the committed row
    /// count in [`crate::prepared::BatchFailure`].
    fn execute_many_stream<I>(
        &mut self,
        stmt: &crate::prepared::Prepared,
        rows: I,
        mode: crate::prepared::BatchMode,
    ) -> Result<crate::prepared::MutationResult, crate::prepared::BatchFailure>
    where
        I: IntoIterator<Item = Result<Vec<Value>, DbError>>,;

    /// Streaming typed batch input (G19.A/D): each row carries explicit bind
    /// metadata, is validated against the prepared description before any row
    /// is executed, and then follows the explicit atomic or chunk-commit mode
    /// of [`Self::execute_many_stream`]. A validation failure reports that
    /// row's global index in [`crate::prepared::BatchFailure`].
    fn execute_many_bound_stream<I>(
        &mut self,
        stmt: &crate::prepared::Prepared,
        rows: I,
        mode: crate::prepared::BatchMode,
    ) -> Result<crate::prepared::MutationResult, crate::prepared::BatchFailure>
    where
        I: IntoIterator<Item = Result<Vec<crate::prepared::BoundParam>, DbError>>,;
}

impl SessionExt for Session {


    fn last_fault_context(&self) -> trixdb_core::FaultContext {
        let mut context = trixdb_core::FaultContext::in_phase(trixdb_core::Phase::Execute);
        context.row = self.core.last_fault_row;
        context.origin = self.frontend.function_output.origin();
        context
    }

    /// Current mutable session language/state (single owner, G12.A).
    fn config(&self) -> &LanguageState {
        self.core.config()
    }

    /// Refuse statements that change data or definitions, including those
    /// reached from inside PL/SQL blocks.
    fn set_read_only(&mut self, read_only: bool) {
        self.core.set_read_only(read_only);
    }

    /// Run one client request under the caller's own token. Every statement
    /// `work` starts polls that token instead of a generation minted at the
    /// statement boundary, so a break signalled before the engine gets there
    /// is kept, and signalling it never reaches an older streaming cursor.
    /// Cursors opened by the request keep the token.
    fn run_cancellable<T>(
        &mut self,
        cancel: &trixdb_core::cancel::Cancel,
        work: impl FnOnce(&mut Session) -> T,
    ) -> T {
        struct Restore<'a> {
            session: &'a mut Session,
            outer: Option<trixdb_core::cancel::Cancel>,
        }
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                self.session.core.request_cancel = self.outer.take();
            }
        }
        let outer = self.core.request_cancel.replace(cancel.clone());
        let scope = Restore {
            session: self,
            outer,
        };
        work(&mut *scope.session)
    }

    /// Cancellation handle for the in-flight statement. Cloning shares the
    /// same generation slot; cancelling between statements is a no-op, and a
    /// signal never reaches into a future statement.
    fn cancellation(&self) -> trixdb_core::cancel::CancelHandle {
        self.core.cancellation()
    }

    /// Replace this session's execution-path controls. Test-support only:
    /// controls force alternative execution paths whose results must be
    /// identical; they are diagnostics, not tuning knobs.
    #[cfg(feature = "test-support")]
    fn set_plan_controls(&mut self, controls: crate::controls::PlanControls) {
        self.core.set_plan_controls(controls);
    }

    /// Current execution-path controls.
    #[cfg(feature = "test-support")]
    fn plan_controls(&self) -> crate::controls::PlanControls {
        self.core.plan_controls()
    }

    /// Counters of execution paths actually taken since the last reset.
    #[cfg(feature = "test-support")]
    fn plan_stats(&self) -> crate::controls::PlanStatsSnapshot {
        self.core.plan_stats()
    }

    /// Zero this session's execution counters.
    #[cfg(feature = "test-support")]
    fn reset_plan_stats(&mut self) {
        self.core.reset_plan_stats();
    }

    /// The isolation level the current (or next) transaction runs under.
    fn isolation_level(&self) -> IsolationLevel {
        self.effective_isolation()
    }

    /// Whether this session currently owns an active transaction (G12, G18).
    fn in_transaction(&self) -> bool {
        self.txn_manager.txn.is_some()
    }

    /// Typed transaction state (`Idle`, `Active{..}`, `Committing`,
    /// `InDoubt`, `Invalidated`) for callers that need more than a bool (G18.B).
    fn transaction_status(&self) -> trixdb_core::TxnState {
        self.txn_manager.txn_scope.clone()
    }

    /// Borrow the typed transaction state without cloning the savepoint names.
    fn transaction_state(&self) -> &trixdb_core::TxnState {
        &self.txn_manager.txn_scope
    }

    /// The active scope identity, if any.
    fn active_scope_id(&self) -> Option<trixdb_core::ScopeId> {
        self.core.active_scope_id(&self.txn_manager)
    }

    /// Begin one explicit transaction scope for an owning guard (G18.B/C).
    fn begin_explicit_transaction(&mut self) -> Result<trixdb_core::ScopeId, DbError> {
        self.core
            .begin_explicit_transaction(&mut self.txn_manager)
    }

    /// Begin the explicit scope a transaction guard owns (G18.C).
    fn begin_guarded_transaction(&mut self) -> Result<trixdb_core::ScopeId, DbError> {
        self.core
            .begin_guarded_transaction(&mut self.txn_manager)
    }

    /// Commit the guarded scope `scope`.
    fn commit_guarded(
        &mut self,
        scope: trixdb_core::ScopeId,
    ) -> Result<CommitSettlement, DbError> {
        self.core
            .commit_guarded(&self.engine, &mut self.txn_manager, scope)
    }

    /// Roll back the guarded scope `scope`.
    fn rollback_guarded(&mut self, scope: trixdb_core::ScopeId) -> Result<(), DbError> {
        self.core
            .rollback_guarded(&self.engine, &mut self.txn_manager, scope)
    }

    /// Fence the session after a cleanup that could not complete (G18.C).
    fn invalidate(&mut self, reason: impl Into<String>) {
        self.core.invalidate(&mut self.txn_manager, reason);
    }

    /// Configured autocommit setting, without transaction or batch scope (D3.6).
    fn autocommit(&self) -> bool {
        self.core.business_autocommit()
    }

    /// Set whether statements commit implicitly when no explicit transaction guard is active (G18).
    fn set_autocommit(&mut self, enabled: bool) {
        self.core.set_autocommit(enabled);
    }

    fn commit(&mut self) -> Result<(), DbError> {
        self.core.commit(&self.engine, &mut self.txn_manager)
    }

    fn commit_outcome(&mut self) -> Result<CommitSettlement, DbError> {
        self.core
            .commit_outcome(&self.engine, &mut self.txn_manager)
    }

    fn rollback(&mut self) -> Result<(), DbError> {
        self.core.rollback(&self.engine, &mut self.txn_manager)
    }

    fn savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.core
            .savepoint(&self.engine, &mut self.txn_manager, name)
    }

    fn rollback_to_savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.core
            .rollback_to_savepoint(&self.engine, &mut self.txn_manager, name)
    }

    fn release_savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.core
            .release_savepoint(&mut self.txn_manager, name)
    }
    /// The authenticated user (`USER`).
    fn user(&self) -> &str {
        &self.core.language.user
    }

    /// The session's current schema used for unqualified names.
    fn current_schema(&self) -> &str {
        &self.core.language.schema
    }

    /// Return a pooled session to its opening state.
    ///
    /// `InDoubt`, `Invalidated`, and `Committing` are refused by
    /// [`trixdb_core::TxnState::check_usable`]. An active scope is rolled
    /// back, which drops its savepoint names. Caller-owned cursors are not
    /// stored on the session and are not handed to the next borrower; a
    /// streaming cursor keeps the snapshot it already opened.
    fn reset(&mut self) -> Result<(), DbError> {
        self.core
            .reset(&self.engine, &mut self.txn_manager, &self.config)?;
        self.frontend.definer_frames.clear();
        self.clear_plan_caches();
        self.frontend.sequence_currval = trixdb_executor::seqproj::SequenceCurrval::new();
        self.frontend.dbms_output = trixdb_dialect_oracle::plsql::DbmsOutputBuffer::new();
        self.frontend.function_output = Default::default();
        Ok(())
    }

    fn alter_session(&mut self, setting: &SessionSetting) -> Result<(), DbError> {
        let change = match setting {
            SessionSetting::CurrentSchema(schema) => {
                // Inside a stored unit the schema is the unit's frame, not the
                // session's to change: names would resolve against another
                // schema than the one the statement was authorized on.
                if !self.frontend.definer_frames.is_empty() {
                    return Err(DbError::Unsupported(
                        "ALTER SESSION SET CURRENT_SCHEMA is not allowed inside a stored unit"
                            .into(),
                    ));
                }
                trixdb_compiler_port::SessionChange::SetCurrentSchema(schema.clone())
            }
            SessionSetting::DateFormat(format) => {
                trixdb_compiler_port::SessionChange::SetDateFormat(Some(format.clone()))
            }
            SessionSetting::TimestampFormat(format) => {
                trixdb_compiler_port::SessionChange::SetTimestampFormat(Some(format.clone()))
            }
            SessionSetting::Param(name, value) => {
                trixdb_compiler_port::SessionChange::SetDisplayParameter {
                    name: name.clone(),
                    value: value.clone(),
                }
            }
            SessionSetting::TimeZone(minutes, region) => {
                trixdb_compiler_port::SessionChange::SetTimeZone {
                    minutes: *minutes,
                    region: region.clone(),
                }
            }
            SessionSetting::Isolation(IsolationSetting::Serializable) => {
                trixdb_compiler_port::SessionChange::SetIsolation(IsolationLevel::Snapshot)
            }
            SessionSetting::Isolation(IsolationSetting::ReadCommitted) => {
                trixdb_compiler_port::SessionChange::SetIsolation(IsolationLevel::ReadCommitted)
            }
        };
        self.core.apply_session_change(
            &self.engine,
            &mut self.txn_manager,
            change,
            &(),
            &(),
        )?;
        self.clear_plan_caches();
        Ok(())
    }

    /// Install the per-session admission recorder (test control, no global
    /// state).
    #[cfg(feature = "test-support")]
    fn set_admission_recorder(&mut self, recorder: Arc<AdmissionRecorder>) {
        self.frontend.admission_recorder = Some(recorder);
    }
    fn execute(
        &mut self,
        sql: &str,
        binds: &[Value],
    ) -> Result<crate::prepared::Execution, DbError> {
        self.begin_call();
        self.forget_origin();
        // Blocks and calls leave for the procedural executor before any SQL
        // parsing; the detection is the frontend's and lexical. A stored unit
        // keeps its own language: a caller of another one only names it.
        let frontend = self.core.language.frontend();
        match frontend.procedural_entry(sql) {
            Some(ProceduralEntry::Block { block, callee }) => {
                return self.execute_admitted_block(&block, binds, callee);
            }
            Some(ProceduralEntry::StoredCall { block, callee })
                if self.names_stored_unit(&callee) =>
            {
                return self.execute_admitted_block(&block, binds, Some(callee));
            }
            _ => {}
        }
        if self.core.language.semantics().session_commands
            && let Some(execution) = self.try_mysql_session_statement(sql)?
        {
            return Ok(execution);
        }
        let (text, parsed, eff_binds, write_program) =
            self.prepare_execution_with_norm(sql, binds)?;
        let result = self.execute_parsed_core_with(
            &text,
            parsed.clone(),
            &eff_binds,
            Precompiled::default(),
            write_program.as_ref(),
        )?;
        Ok(self.execution_of(&parsed, result))
    }

    /// Execute one row-producing statement and return its cursor directly
    /// (E4): the convenience surface for the dominant embedded case. Kinds
    /// are validated against the parsed statement BEFORE any execution â€”
    /// a mutation or command passed here fails without touching data,
    /// consuming sequences or opening transaction state beyond the parse
    /// preamble. The cursor is lazy exactly as `execute` cursors are.
    fn query(
        &mut self,
        sql: &str,
        binds: &[Value],
    ) -> Result<crate::prepared::QueryCursor, DbError> {
        self.begin_call();
        self.forget_origin();
        // MySQL SHOW/DESCRIBE row statements are session read commands that
        // execute before the ordinary parser path. Preflight the keyword
        // first so SET/USE never executes through query(); only a row result
        // is returned, everything else is refused as a command.
        if self.core.language.semantics().session_commands {
            let keyword = sql
                .trim_start()
                .chars()
                .take_while(char::is_ascii_alphabetic)
                .collect::<String>()
                .to_ascii_uppercase();
            if matches!(keyword.as_str(), "SHOW" | "DESCRIBE" | "DESC")
                && let Some(execution) = self.try_mysql_session_statement(sql)?
            {
                return match execution.outcome {
                    crate::prepared::Outcome::Rows(cursor) => Ok(cursor),
                    _ => Err(DbError::Unsupported(format!(
                        "query() requires a row-producing statement; {keyword} command must use execute()"
                    ))),
                };
            }
        }
        let (text, parsed, eff_binds, write_program) =
            self.prepare_execution_with_norm(sql, binds)?;
        let row_producing = matches!(parsed.statement, Statement::Query(_))
            || (self.core.language.semantics().session_commands
                && matches!(
                    parsed.statement,
                    Statement::ShowTables { .. }
                        | Statement::ShowColumns { .. }
                        | Statement::ShowCreate { .. }
                ));
        if !row_producing {
            return Err(DbError::Unsupported(format!(
                "query() requires a row-producing SELECT; {} statements must use execute()",
                statement_kind_name(&parsed.statement),
            )));
        }
        let result = self.execute_parsed_core_with(
            &text,
            parsed,
            &eff_binds,
            Precompiled::default(),
            write_program.as_ref(),
        )?;
        match result {
            StatementOutput::Stream {
                exec,
                schema,
                cancel,
            } => Ok(
                crate::prepared::QueryCursor::streaming(schema, exec, cancel)
                    .tracked(&self.core.cursor_registry)
                    .owned_by(self.engine.clone()),
            ),
            StatementOutput::Done(DoneOutput::Rows { schema, rows }) => {
                Ok(crate::prepared::QueryCursor::from_parts(schema, rows))
            }
            StatementOutput::Done(DoneOutput::Affected(_) | DoneOutput::Write { .. }) => Err(
                DbError::Internal("SELECT execution produced a mutation completion".into()),
            ),
        }
    }

    /// Give the next statement of a READ COMMITTED transaction a new snapshot
    /// and catalog, keeping its writes and locks.
    /// Execute a prepared handle with argument values (P2). Engine identity,
    /// context fingerprint and schema generation are validated before any
    /// data access; a stale handle fails before any side effect and must be
    /// re-prepared and re-described.
    fn execute_prepared(
        &mut self,
        stmt: &crate::prepared::Prepared,
        args: &[Value],
    ) -> Result<crate::prepared::Execution, DbError> {
        self.begin_call();
        self.forget_origin();
        self.repair_pending_statement()?;
        self.execute_prepared_inner(stmt, args)
    }

    /// Execute a prepared handle with owned binds. A NULL keeps the domain
    /// the caller supplied and is checked against the handle's parameter
    /// metadata before any side effect. The value stored for the cell is
    /// still [`Value::Null`].
    fn execute_prepared_typed(
        &mut self,
        stmt: &crate::prepared::Prepared,
        args: &[trixdb_core::OwnedBind],
    ) -> Result<crate::prepared::Execution, DbError> {
        let params: Vec<crate::prepared::BoundParam> = args
            .iter()
            .cloned()
            .map(crate::prepared::BoundParam::from_owned_bind)
            .collect();
        self.execute_prepared_bound(stmt, &params)
    }

    /// Execute one mutation shape for many argument rows atomically (P2):
    /// one statement undo scope across the batch, one commit on complete
    /// success in autocommit mode, no partial application. On the first
    /// failure the original error is returned with the zero-based row index
    /// and every batch effect is undone; independent sequence allocations
    /// persist, matching ordinary statement atomicity.
    ///
    /// The batch is admitted once against the session restrictions (read-only
    /// session, `READ ONLY` transaction) and authorized once per catalog cut,
    /// before a transaction is opened or any sequence value, rowid or lock is
    /// taken; its rows reuse that authorization on the compiled path and on
    /// the per-row path alike.
    ///
    /// An empty batch validates the handle and returns zero affected rows. It
    /// is not admitted and has no effect: no transaction, namespace write or
    /// sequence value, and no privilege check.
    fn execute_many(
        &mut self,
        stmt: &crate::prepared::Prepared,
        rows: &[Vec<Value>],
    ) -> Result<crate::prepared::MutationResult, crate::prepared::BatchFailure> {
        self.begin_call();
        self.forget_origin();
        use crate::prepared::StatementKind;
        if !matches!(stmt.describe().kind, StatementKind::Mutation) {
            return Err(crate::prepared::BatchFailure {
                row: 0,
                error: DbError::Unsupported(
                    "execute_many supports one mutation without RETURNING".into(),
                ),
                committed_rows: 0,
            });
        }
        if rows.is_empty() {
            self.validate_handle(stmt)
                .map_err(|error| crate::prepared::BatchFailure::new(0, error))?;
            return Ok(crate::prepared::MutationResult {
                affected: 0,
                matched: None,
                changed: None,
                generated_id: None,
                outputs: Vec::new(),
            });
        }
        // Validate shape up front: every row must satisfy the arity contract
        // before any row executes.
        let arity = stmt.inner.layout.arity;
        for (index, args) in rows.iter().enumerate() {
            if args.len() != arity {
                return Err(crate::prepared::BatchFailure {
                    row: index,
                    error: DbError::TypeMismatch(format!(
                        "statement requires exactly {} bind values, but row {} supplies {}",
                        arity,
                        index,
                        args.len()
                    )),
                    committed_rows: 0,
                });
            }
            check_exact_bind_arity(arity, args)
                .map_err(|error| crate::prepared::BatchFailure::new(index, error))?;
        }
        self.repair_pending_statement()
            .map_err(|error| crate::prepared::BatchFailure::new(0, error))?;
        self.execute_batch(stmt, rows, 0)
    }

    /// Install the per-session batch observer (test control, no global state).
    #[cfg(feature = "test-support")]
    fn set_batch_observer(&mut self, observer: std::sync::Arc<dyn Fn() + Send + Sync>) {
        self.frontend.batch_observer = Some(observer);
    }

    fn prepare(&mut self, sql: &str) -> Result<crate::prepared::Prepared, DbError> {
        self.prepare_declared(sql, Vec::new())
    }

    /// Prepare with the bind types the caller will declare, given as sample
    /// parameters (their values are not read). The description then types
    /// every column computed from a bind, including a bind projected as it is,
    /// which has no type of its own.
    fn prepare_typed(
        &mut self,
        sql: &str,
        params: &[crate::prepared::BoundParam],
    ) -> Result<crate::prepared::Prepared, DbError> {
        self.prepare_declared(sql, declared_types(params))
    }

    /// Execute a prepared handle with explicit bind metadata. Typed NULL
    /// domains and declared bind types are validated against the compiler's
    /// parameter description, and each value must be exactly representable in
    /// its declared type, before the ordinary prepared path runs.
    fn execute_prepared_bound(
        &mut self,
        stmt: &crate::prepared::Prepared,
        params: &[crate::prepared::BoundParam],
    ) -> Result<crate::prepared::Execution, DbError> {
        let values = admit_bound_params(stmt.describe(), params)?;
        let projects = matches!(
            stmt.describe().kind,
            crate::prepared::StatementKind::Query
                | crate::prepared::StatementKind::MutationReturning
        );
        let declared = declared_types(params);
        // The compiled form must have been bound under exactly the caller's
        // declared bind types: an open projected bind otherwise reports its
        // placeholder type instead of the declared result type.
        let compiled_declared = &stmt.inner.layout.declared;
        let declaration_changed = declared.iter().any(Option::is_some)
            && (declared.len() != compiled_declared.len()
                || declared
                    .iter()
                    .zip(compiled_declared)
                    .any(|(declared, compiled)| declared != compiled));
        if projects && declaration_changed {
            self.execute_prepared_as(stmt, &values, declared)
        } else {
            self.execute_prepared(stmt, &values)
        }
    }

    /// Execute a prepared row query after row-only preflight, returning its
    /// cursor directly. A mutation or command handle is refused before any
    /// execution side effect.
    fn query_prepared_bound(
        &mut self,
        stmt: &crate::prepared::Prepared,
        params: &[crate::prepared::BoundParam],
    ) -> Result<crate::prepared::QueryCursor, DbError> {
        if !matches!(stmt.describe().kind, crate::prepared::StatementKind::Query) {
            return Err(DbError::Unsupported(format!(
                "query() requires a row-producing query; {:?} statements must use execute()",
                stmt.describe().kind
            )));
        }
        let execution = self.execute_prepared_bound(stmt, params)?;
        match execution.outcome {
            crate::prepared::Outcome::Rows(cursor) => Ok(cursor),
            _ => Err(DbError::Internal(
                "query preflight expected a row-producing outcome".into(),
            )),
        }
    }

    /// Execute a [`crate::prepared::StatementRef`] with explicit bind metadata.
    /// Prepared handles retain full typed validation; raw SQL with typed
    /// metadata is validated through a prepared descriptor when the statement
    /// is preparable.
    fn execute_statement_ref(
        &mut self,
        statement: crate::prepared::StatementRef<'_>,
        params: &[crate::prepared::BoundParam],
    ) -> Result<crate::prepared::Execution, DbError> {
        match statement {
            crate::prepared::StatementRef::Prepared(stmt) => {
                self.execute_prepared_bound(stmt, params)
            }
            crate::prepared::StatementRef::Sql(sql) => {
                if params
                    .iter()
                    .any(|param| param.null_domain.is_some() || param.data_type.is_some())
                {
                    match self.prepare(sql) {
                        Ok(prepared) => return self.execute_prepared_bound(&prepared, params),
                        // Direct-only statements have no descriptor; their
                        // declared types still apply to the values.
                        Err(DbError::Unsupported(_)) => {}
                        Err(error) => return Err(error),
                    }
                }
                let values = params
                    .iter()
                    .map(declared_value)
                    .collect::<Result<Vec<_>, _>>()?;
                self.execute(sql, &values)
            }
        }
    }

    /// Execute a [`crate::prepared::StatementRef`] as a row-only query with
    /// preflight classification and explicit bind metadata validation.
    fn query_statement_ref(
        &mut self,
        statement: crate::prepared::StatementRef<'_>,
        params: &[crate::prepared::BoundParam],
    ) -> Result<crate::prepared::QueryCursor, DbError> {
        match statement {
            crate::prepared::StatementRef::Prepared(stmt) => {
                self.query_prepared_bound(stmt, params)
            }
            crate::prepared::StatementRef::Sql(sql) => {
                if params
                    .iter()
                    .any(|param| param.null_domain.is_some() || param.data_type.is_some())
                {
                    let prepared = self.prepare(sql)?;
                    return self.query_prepared_bound(&prepared, params);
                }
                let values: Vec<Value> = params.iter().map(|param| param.value.clone()).collect();
                self.query(sql, &values)
            }
        }
    }

    /// Execute one mutation shape over a streaming input iterator (G19.D).
    ///
    /// [`crate::prepared::BatchMode::Atomic`] buffers the entire input, up to
    /// its byte ceiling, and runs one atomic statement scope - it never
    /// silently splits into chunks.
    /// [`crate::prepared::BatchMode::ChunkCommit`] executes and commits each
    /// chunk of at most `max_rows` rows, requires no pre-existing active
    /// transaction, stops at the first failing row (earlier chunks remain
    /// committed), and reports the global row index and the committed row
    /// count in [`crate::prepared::BatchFailure`].
    fn execute_many_stream<I>(
        &mut self,
        stmt: &crate::prepared::Prepared,
        rows: I,
        mode: crate::prepared::BatchMode,
    ) -> Result<crate::prepared::MutationResult, crate::prepared::BatchFailure>
    where
        I: IntoIterator<Item = Result<Vec<Value>, DbError>>,
    {
        use crate::prepared::{BatchFailure, BatchMode, MutationResult, StatementKind};
        match mode {
            BatchMode::Atomic { max_bytes } => {
                let mut all = Vec::new();
                let mut buffered = 0usize;
                for (index, item) in rows.into_iter().enumerate() {
                    let row = item.map_err(|error| BatchFailure::new(index, error))?;
                    let cost = row
                        .iter()
                        .map(crate::prepared::value_cost)
                        .fold(std::mem::size_of::<Vec<Value>>(), usize::saturating_add);
                    buffered = buffered.saturating_add(cost);
                    if buffered > max_bytes {
                        return Err(BatchFailure::new(
                            index,
                            DbError::ResourceExceeded(format!(
                                "atomic batch input exceeds its {max_bytes} byte ceiling"
                            )),
                        ));
                    }
                    all.push(row);
                }
                self.execute_many(stmt, &all)
            }
            BatchMode::ChunkCommit { max_rows } => {
                let mut iter = rows.into_iter().peekable();
                if iter.peek().is_none() {
                    return self.execute_many(stmt, &[]);
                }
                if self.in_transaction() || !self.txn_manager.txn_scope.is_idle() {
                    return Err(BatchFailure::new(
                        0,
                        DbError::Unsupported(
                            "chunk-commit batch requires no active transaction; commit or roll back first".into(),
                        ),
                    ));
                }
                if !matches!(stmt.describe().kind, StatementKind::Mutation) {
                    return self.execute_many(stmt, &[]);
                }
                let mut next_index = 0usize;
                let mut affected_total = 0u64;
                let mut counts_total: Option<(u64, u64)> = None;
                let mut first_generated: Option<u64> = None;
                loop {
                    // Every row before this chunk is committed.
                    let chunk_start = next_index;
                    let failed = |row, error| BatchFailure {
                        row,
                        error,
                        committed_rows: chunk_start,
                    };
                    // Grows with the input: `max_rows` may be far larger.
                    let mut chunk: Vec<Vec<Value>> = Vec::new();
                    while chunk.len() < max_rows.get() {
                        match iter.next() {
                            Some(Ok(row)) => {
                                chunk.push(row);
                                next_index += 1;
                            }
                            Some(Err(error)) => return Err(failed(next_index, error)),
                            None => break,
                        }
                    }
                    if chunk.is_empty() {
                        break;
                    }
                    let result = match self.execute_many(stmt, &chunk) {
                        Ok(result) => result,
                        Err(failure) => {
                            // No transaction preceded this batch, so the
                            // scope left open by the failed chunk is ours.
                            // A rollback failure must not hide the row error.
                            let _ = self.rollback();
                            return Err(failed(failure.row + chunk_start, failure.error));
                        }
                    };
                    if (self.in_transaction() || !self.txn_manager.txn_scope.is_idle())
                        && let Err(error) = self.commit()
                    {
                        return Err(failed(next_index.saturating_sub(1), error));
                    }
                    affected_total = affected_total.saturating_add(result.affected);
                    if let Some((matched, changed)) = result.matched.zip(result.changed) {
                        let total = counts_total.get_or_insert((0, 0));
                        total.0 = total.0.saturating_add(matched);
                        total.1 = total.1.saturating_add(changed);
                    }
                    if first_generated.is_none() {
                        first_generated = result.generated_id;
                    }
                }
                Ok(MutationResult {
                    affected: affected_total,
                    matched: counts_total.map(|counts| counts.0),
                    changed: counts_total.map(|counts| counts.1),
                    generated_id: first_generated,
                    outputs: Vec::new(),
                })
            }
        }
    }
    /// Streaming typed batch input (G19.A/D): each row carries explicit bind
    /// metadata, is validated against the prepared description before any row
    /// is executed, and then follows the explicit atomic or chunk-commit mode
    /// of [`Self::execute_many_stream`]. A validation failure reports that
    /// row's global index in [`crate::prepared::BatchFailure`].
    fn execute_many_bound_stream<I>(
        &mut self,
        stmt: &crate::prepared::Prepared,
        rows: I,
        mode: crate::prepared::BatchMode,
    ) -> Result<crate::prepared::MutationResult, crate::prepared::BatchFailure>
    where
        I: IntoIterator<Item = Result<Vec<crate::prepared::BoundParam>, DbError>>,
    {
        let description = stmt.describe().clone();
        let mapped = rows.into_iter().map(move |item| match item {
            Err(error) => Err(error),
            Ok(row) => admit_bound_params(&description, &row),
        });
        self.execute_many_stream(stmt, mapped, mode)
    }}

pub(crate) trait SessionRuntime {

    /// Where the most recent statement failed, as far as its own multi-row
    /// loop knew: the phase and the zero-based row. Valid until the next
    /// statement starts; a servers reads it while it still holds the session
    /// and hands it to a renderer together with the error.
    /// Entry of every public statement-running call: whatever the call
    /// returns, it must not carry the previous failure's row.
    fn begin_call(&mut self);


    /// Invalidate every per-session compiled artifact after a binding-affecting
    /// setting change (G05.B). Text, normalized and simple-plan entries share
    /// this one bounded cache, and prepared handles revalidate their own
    /// immutable validity proof against the execution's pinned cut.
    fn clear_plan_caches(&mut self);


    /// Open the cancellation generation of one statement and publish its
    /// signal in the session slot. Refused before any effect when the
    /// request was already cancelled.
    fn open_statement_cancel(
        &mut self,
    ) -> Result<(trixdb_core::cancel::Cancel, CancelSlotGuard), DbError>;


    fn effective_isolation(&self) -> IsolationLevel;


    /// Whether the active scope belongs to a transaction guard.
    fn guarded(&self) -> bool;


    /// Refuse an attempt to end a guarded scope other than through its guard.
    fn refuse_if_guarded(&self) -> Result<(), DbError>;

    fn merge_additive_partitions(&mut self);


    fn ensure_txn(&mut self) -> Result<(), DbError>;


    fn mark_invalidated(&mut self, error: &DbError);


    fn end_txn_scope(&mut self);


    fn enter_implicit_scope(&mut self);


    fn repair_pending_statement(&mut self) -> Result<(), DbError>;


    fn effective_autocommit(&self) -> bool;


    fn discard_ddl_private_txn(&mut self);


    fn commit_ddl_private(
        &mut self,
        txn: trixdb_storage::Transaction,
        admission: WriteAdmissionGuard,
        destructive: bool,
    ) -> Result<(), DbError>;


    fn release_savepoint_inner(&mut self, name: &str) -> Result<(), DbError>;


    fn execute_account(
        &mut self,
        permit: &Permit,
        statement: &AccountStatement,
    ) -> Result<(), DbError>;


    fn execute_account_ddl(
        &mut self,
        permit: &Permit,
        statement: &AccountStatement,
    ) -> Result<(), DbError>;

    /// Whether the session is a created user checked against its grants.
    fn restricted(&self) -> bool;


    /// The identity privilege checks are made for: the user name together
    /// with the stable principal id the session was opened for. `None` for
    /// the unrestricted owner.
    fn subject(&self) -> Option<crate::security::Subject<'_>>;


    /// The principal id of a [`SessionIdentity::Principal`] session.
    fn principal_id(&self) -> Option<u64>;


    /// Whether the session's identity still is what it was opened for on the
    /// committed catalog: a principal session needs that very principal (a
    /// same-name recreate is another one), a development session needs its
    /// name to still be unregistered. The embedded owner is always live and
    /// costs one comparison.
    fn identity_is_live(&self) -> bool;


    /// The one rule for a session whose identity is no longer live: a full
    /// `ROLLBACK` is the only thing it can do; a commit, and any other
    /// statement of any kind (including session-control statements and
    /// blocks that run no SQL), rolls the open transaction back - releasing
    /// its locks - and is refused with [`Session::dead_identity_error`].
    /// Open cursors keep the snapshot they froze and can still be fetched.
    fn require_live_identity(&mut self) -> Result<(), DbError>;


    /// Whose privileges the next statement of this session is checked
    /// against: the rights of the innermost running stored unit, or the
    /// session's own user. The restrictions are always the session's current
    /// ones, so no frame can run without them.
    fn effective_rights(&self) -> EffectiveRights;


    /// A stored unit starts running in this session with `rights`: its SQL is
    /// checked against them, parses in the language the unit was created in
    /// and resolves names in the frame's schema. Only those fields and the
    /// rights change; every exit restores them (G13.B/C).
    fn push_frame(&mut self, rights: EffectiveRights);


    /// The innermost stored unit ended.
    fn pop_frame(&mut self);


    /// Drop every frame above `depth`, whatever way they were left, and give
    /// back the scope the session had before the first of them.
    fn unwind_frames(&mut self, depth: usize);


    /// Check the session restrictions for a statement with these effects.
    /// Refusal happens before anything else: no commit, namespace write,
    /// transaction, sequence value, lock or rowid.
    fn admit(&self, effects: Effects) -> Result<Permit, DbError>;


    /// The rights this session's next statement runs with, paired with the
    /// security view over `cut` (its objects with the users and grants current
    /// now). For work that has no [`Authorized`] token of its own: a describe
    /// probe, the entry of a stored unit.
    fn rights_context(&self, cut: &CatalogState) -> Arc<RightsContext>;


    /// The token for work that passed `rights` on `cut`.
    fn issue<'cut>(
        &self,
        permit: &Permit,
        cut: &'cut CatalogState,
        rights: EffectiveRights,
    ) -> Authorized<'cut>;


    /// Check the statement against the current grants on `cut` and issue the
    /// token execution requires. The grants are read once, into the token's
    /// security view, and every nested check of this statement reuses it.
    fn authorize<'cut>(
        &self,
        permit: &Permit,
        cut: &'cut CatalogState,
        parsed: &ParsedStatement,
    ) -> Result<Authorized<'cut>, DbError>;


    /// Check a resolved access plan against current grants on `pinned`
    /// without issuing an execution token. Used to refuse a restricted
    /// preparation before planning describes any object.
    fn check_program_access_plan(
        &self,
        pinned: &CatalogState,
        plan: &trixdb_compiler_port::AccessPlan,
    ) -> Result<(), DbError>;


    /// The token for work whose privileges are system privileges (namespace
    /// DDL, where a schema is a user) or, with `None`, only the existence of the
    /// session's principal (account DDL, which checks each statement itself
    /// against the same cut). Grants are those of `cut`, which callers take
    /// fresh under exclusive schema admission.
    fn authorize_system<'cut>(
        &self,
        permit: &Permit,
        cut: &'cut CatalogState,
        privilege: Option<&str>,
    ) -> Result<Authorized<'cut>, DbError>;


    /// The token for gathering statistics on `schema.name`: the owner or
    /// `ANALYZE ANY`. `ANALYZE` and `DBMS_STATS.GATHER_TABLE_STATS` are the
    /// same operation and both come here. Statistics are published in memory
    /// and nothing is written to storage, so neither is refused by a read-only
    /// session or `READ ONLY` transaction, and neither commits.
    fn authorize_statistics<'cut>(
        &self,
        permit: &Permit,
        cut: &'cut CatalogState,
        schema: &str,
        name: &str,
    ) -> Result<Authorized<'cut>, DbError>;


    /// Refuse a statement a restricted user may not run. Objects are those of
    /// `pinned`; grants are the committed ones, so a revoke applies at once.
    /// This is the privilege check alone: it issues no token, so describing a
    /// statement (which reveals columns) can use it without being able to
    /// execute.
    fn check_privileges(
        &self,
        pinned: &CatalogState,
        parsed: &ParsedStatement,
    ) -> Result<(), DbError>;


    /// Commit the work pending before a definition statement runs.
    ///
    /// This is the one place that decides when DDL commits, and every DDL
    /// entry (a catalog definition, an account statement, a MySQL database
    /// command) orders its stages through it: parse and shape validation, then
    /// session restrictions, then this commit, then the privilege check.
    ///
    /// The resulting order is a syntax error commits nothing, while a privilege
    /// or semantic error has already committed the work before it. It follows
    /// Oracle's documented implicit commit before DDL ("Oracle Database
    /// implicitly commits the current transaction before and after every DDL
    /// statement") and has not been confirmed against a live Oracle run: that
    /// run is outstanding and the order stays provisional until it is made
    /// (the behavior is pinned by
    /// `ddl_refused_for_privilege_still_precommits_in_oracle`).
    /// MySQL implicitly commits before DDL, also when the statement then
    /// fails, as documented.
    fn precommit_before_ddl(&mut self, always: bool) -> Result<(), DbError>;


    /// A statement was refused after it had opened the transaction it would
    /// have run in. Remove that transaction again: `SET TRANSACTION` must be
    /// legal next, and nothing was written to it. Settings of the transaction
    /// that were chosen before the statement (`SET TRANSACTION READ ONLY`,
    /// isolation) are kept. A transaction that was open before the statement
    /// is not touched.
    fn discard_opened_transaction(&mut self, was_idle: bool);


    /// Register the session's namespace in storage, once. Never in a read-only
    /// session. For a restricted user callers reach it only after the
    /// statement was authorized, so a refused statement leaves no trace.
    fn register_namespace(&mut self, _permit: &Permit) -> Result<(), DbError>;


    /// Resolve `UID` for the statement about to run. A principal session keeps
    /// the id it was opened for; other sessions read the id the catalog
    /// registered for their user name, which never changes while it exists.
    fn refresh_user_id(&mut self);

    /// Record an admission event (test control, per session).
    #[cfg(feature = "test-support")]
    fn note(&self, event: AdmissionEvent);


    #[cfg(not(feature = "test-support"))]
    #[inline(always)]
    fn note(&self, _event: AdmissionEvent);


    /// Record that `rows` rows of a batch ran on `path` (test control).
    #[cfg(feature = "test-support")]
    fn note_rows(&self, path: BatchPath, rows: u64);


    #[cfg(not(feature = "test-support"))]
    #[inline(always)]
    fn note_rows(&self, _path: BatchPath, _rows: u64);

    /// A block or `CALL` entered as text, through the same stages as any
    /// statement: pending-work repair, admission, authorization, then the
    /// block. Its effect is only that it may run stored code, so a read-only
    /// session or transaction still runs a block that writes nothing; each
    /// statement the block issues is admitted on its own, and a write among
    /// them is refused there. A `CALL` needs `EXECUTE` on its callee before
    /// anything runs.
    fn execute_admitted_block(
        &mut self,
        sql: &str,
        binds: &[Value],
        callee: Option<String>,
    ) -> Result<Execution, DbError>;


    /// Whether `name` is a stored procedure, function or package member as
    /// this session resolves it.
    fn names_stored_unit(&self, name: &str) -> bool;


    fn execute_block(
        &mut self,
        sql: &str,
        binds: &[Value],
    ) -> Result<Execution, DbError>;


    fn release_block_savepoint(&mut self) -> Result<(), DbError>;


    /// `DBMS_STATS.GATHER_TABLE_STATS`: the same collection and the same
    /// admission as `ANALYZE` (`Effects::statistics`). The statistics are
    /// published in memory and nothing is written to storage, so read-only
    /// sessions may run either.
    fn gather_table_stats(&mut self, schema: &str, name: &str) -> Result<(), DbError>;


    fn publish_statistics(
        &mut self,
        authorized: &admission::Authorized<'_>,
        table: &Arc<crate::catalog::TableDef>,
    ) -> Result<(), DbError>;


    /// Drop the definition frames of an earlier request. A statement inside a
    /// block keeps them: its failure may still travel outward.
    fn forget_origin(&mut self);


    /// Wrap a finished statement's output as the public result.
    fn execution_of(
        &mut self,
        parsed: &ParsedStatement,
        result: StatementOutput,
    ) -> crate::prepared::Execution;


    /// Run a statement a session command built as syntax tree, through the
    /// same driver as text: admission, authorization and all.
    fn execute_synthetic(
        &mut self,
        parsed: ParsedStatement,
    ) -> Result<crate::prepared::Execution, DbError>;


    /// The shared preamble of text execution: single-statement validation,
    /// pending-statement repair, parse caching and bind validation.
    /// Returns the single statement text and its cached parse.
    fn prepare_execution_with_norm<'b>(
        &mut self,
        sql: &str,
        binds: &'b [Value],
    ) -> Result<PreparedExecution<'b>, DbError>;


    fn prepare_execution(&mut self, sql: &str, binds: &[Value]) -> Result<PreparedParse, DbError>;


    /// The execution core shared by text execution and prepared handles
    /// (P2): everything after parsing and bind validation â€” transaction
    /// control dispatch, DDL admission, planning, execution, statement
    /// frames and autocommit. `sql` keys the per-session plan caches.
    /// The core with optional precompiled query artifacts from a prepared
    /// handle. When present they replace the text-keyed cache lookups; the
    /// caller has already validated generation equivalence.
    fn execute_parsed_core_with(
        &mut self,
        sql: &str,
        parsed: Arc<ParsedStatement>,
        binds: &[Value],
        precompiled: Precompiled,
        write_program: &WriteProgramSlot,
    ) -> Result<StatementOutput, DbError>;


    /// The statement driver after admission: transaction control, DDL
    /// pre-commit, catalog cut, authorization, statement frame, execution and
    /// completion. `inherited` is the authorization a batch took once for its
    /// cut; it covers the first attempt of each row, and a restart on a new cut
    /// authorizes again.
    #[allow(clippy::too_many_arguments)]
    fn run_admitted(
        &mut self,
        permit: &Permit,
        inherited: Option<&Authorized<'_>>,
        st_entry_start: Option<std::time::Instant>,
        sql: &str,
        parsed: Arc<ParsedStatement>,
        binds: &[Value],
        precompiled: Precompiled,
        write_program: &WriteProgramSlot,
    ) -> Result<StatementOutput, DbError>;


    /// [`Self::execute_prepared`] with the binds read under `declared` types.
    /// The handle's compiled artifacts assume other types, so the statement is
    /// bound again from its parsed form.
    fn execute_prepared_as(
        &mut self,
        stmt: &crate::prepared::Prepared,
        args: &[Value],
        declared: Vec<Option<trixdb_core::DataType>>,
    ) -> Result<crate::prepared::Execution, DbError>;


    /// Execute one compiler-port owned query program against this session's
    /// pinned state. The engine owns admission, authorization hand-off,
    /// transaction/statement frames, autocommit, deferred projection and
    /// cursor lifetime; the SQL frontend only derives the rights snapshot and
    /// access-plan authorization from the session's parser-aware rights model.
    fn execute_compiled_program(
        &mut self,
        program: &Arc<trixdb_compiler_port::Program>,
        args: &[Value],
    ) -> Result<crate::prepared::Execution, DbError>;


    /// The checks every prepared execution shares, single or batched: the
    /// handle belongs to this engine, was compiled under this session's
    /// context and matches the catalog generation the transaction (or the next
    /// one) pins. A failing handle fails before any side effect.
    fn validate_handle(&self, stmt: &crate::prepared::Prepared) -> Result<(), DbError>;


    /// Whose handle it is: this engine, compiled under this session context.
    fn validate_handle_identity(&self, stmt: &crate::prepared::Prepared) -> Result<(), DbError>;


    /// Whether a compiled artifact's validity proof still matches `cut`.
    fn validity_matches_cut(
        &self,
        validity: &trixdb_ir::Validity,
        cut: &crate::catalog::CatalogState,
    ) -> bool;


    /// Typed stale-handle error for a proof that no longer matches `cut`.
    fn stale_validity_error(
        &self,
        validity: &trixdb_ir::Validity,
        cut: &crate::catalog::CatalogState,
    ) -> Option<DbError>;


    /// Whether the catalog the handle was compiled against is still the one the
    /// transaction (or the next one after an RC refresh) pins, and every
    /// recorded object dependency still matches that pinned cut (G05.B).
    fn validate_handle_generation(&self, stmt: &crate::prepared::Prepared) -> Result<(), DbError>;


    /// The repair-free interior of execute_prepared. `execute_many` drives
    /// its rows through this path: repair exists for futures DROPPED between
    /// operations, and a live batch driving its own statements is precisely
    /// not that â€” re-entering repair here would destroy the batch's own
    /// undo scope while the batch is still running (E2).
    fn execute_prepared_inner(
        &mut self,
        stmt: &crate::prepared::Prepared,
        args: &[Value],
    ) -> Result<crate::prepared::Execution, DbError>;


    /// An empty `declared` runs the handle as prepared.
    fn execute_prepared_declared(
        &mut self,
        stmt: &crate::prepared::Prepared,
        args: &[Value],
        declared: Vec<Option<trixdb_core::DataType>>,
    ) -> Result<crate::prepared::Execution, DbError>;


    /// Test hook (see `batch_observer`); free in production builds.
    fn notify_first_batch_write(&self, index: usize);


    /// One row of a batch that does not use the compiled insert program: the
    /// ordinary driver under the batch's admission and authorization.
    fn run_batch_row(
        &mut self,
        permit: &Permit,
        authorized: &Authorized<'_>,
        stmt: &crate::prepared::Prepared,
        args: &[Value],
    ) -> Result<BatchRow, DbError>;


    /// What a finished batch leaves in the session: the same on every path,
    /// published once. `ROW_COUNT` is the batch's total and `LAST_INSERT_ID`
    /// the first id the batch generated.
    fn publish_batch_status(&mut self, affected: u64, first_generated: Option<u64>);


    /// Publish `LAST_INSERT_ID()` without wiping `text_cache`: dynamic session
    /// values evaluate through [`trixdb_ir::RuntimeSlot::LastInsertId`] at
    /// execution time rather than being baked into cached plans (G05.B/C).
    fn publish_last_insert_id(&mut self, id: u64);


    /// Capture the per-execution dynamic session slot frame once at the
    /// statement boundary (G05.C, D10).
    fn capture_runtime_slots(&self) -> trixdb_ir::RuntimeSlotFrame;


    fn execute_batch(
        &mut self,
        stmt: &crate::prepared::Prepared,
        rows: &[Vec<Value>],
        restarts: usize,
    ) -> Result<crate::prepared::MutationResult, crate::prepared::BatchFailure>;


    /// E9d batch driver: compile the insert program once, allocate hidden
    /// rowids in one block, then bind, evaluate and write each input row
    /// inside the caller's batch statement frame. The first failing row
    /// stops the batch with its exact index; undo of every earlier row is
    /// the caller's batch-frame rollback, matching per-row dispatch exactly.
    #[allow(clippy::too_many_arguments)]
    fn drive_insert_batch(
        &mut self,
        permit: &Permit,
        authorized: &Authorized<'_>,
        parsed: &ParsedStatement,
        insert: &sqlparser::ast::Insert,
        rows: &[Vec<Value>],
        layout: &trixdb_frontend_support::bind::BindLayout,
        first_generated: &mut Option<u64>,
    ) -> Result<u64, crate::prepared::BatchFailure>;


    #[allow(clippy::too_many_arguments)]
    fn drive_insert_batch_row(
        &mut self,
        insert: &sqlparser::ast::Insert,
        program: &crate::dml::InsertProgram,
        pinned: &std::sync::Arc<crate::catalog::CatalogState>,
        args: &[Value],
        layout: &trixdb_frontend_support::bind::BindLayout,
        first_rowid: Option<i64>,
        index: usize,
        has_sequence: bool,
        constraints: &mut crate::constraints::Statement<'_>,
    ) -> Result<(), DbError>;


    #[allow(clippy::too_many_arguments)]
    fn execute_statement(
        env: &StatementEnv<'_>,
        authorized: &Authorized<'_>,
        txn: &mut Transaction,
        sequence_currval: &mut trixdb_executor::seqproj::SequenceCurrval,
        parsed: &ParsedStatement,
        binds: &[Value],
        write_program: &WriteProgramSlot,
        prepared_query: PreparedQuery<'_>,
        stat_churn_out: &mut Vec<(u32, u64)>,
    ) -> Result<(StatementOutput, Vec<u64>), DbError>;

    /// Run `sql` when it is a MySQL session statement; `None` otherwise.
    fn try_mysql_session_statement(
        &mut self,
        sql: &str,
    ) -> Result<Option<Execution>, DbError>;


    fn apply_session_change<A>(
        &mut self,
        change: SessionChange,
        authorization: &A,
        observer: &SqlProgramObserver,
    ) -> Result<(), DbError>
    where
        A: SessionChangeAuthorization + ?Sized,;


    /// The value of a `SET` expression, found by running the parsed
    /// expression as the select list of a query.
    fn scalar_of(&mut self, expression: &Expr) -> Result<Value, DbError>;


    fn session_status(&self) -> SessionStatus;


    fn session_done(&self) -> Execution;


    fn session_rows(&self, schema: Vec<ColumnMeta>, rows: Vec<Row>) -> Execution;

    fn parse_statement_cached(
        &mut self,
        key: &str,
        sql: &str,
    ) -> Result<(Arc<ParsedStatement>, Arc<WriteProgramSlot>), DbError>;


    fn query_usage_cached(
        &mut self,
        sql: &str,
        query: &sqlparser::ast::Query,
    ) -> Arc<QueryColumnUsage>;


    fn simple_plan_cached(
        &mut self,
        sql: &str,
        query: &sqlparser::ast::Query,
        layout: &trixdb_frontend_support::bind::BindLayout,
        pinned: &crate::catalog::CatalogState,
    ) -> Option<Arc<DirectPlan>>;


    fn compile_resolution_context(&self) -> trixdb_compiler_port::ResolutionContext;


    /// Compile one query through the injected compiler port. Returns `None`
    /// when the compiler does not model the statement shape yet, allowing the
    /// caller to use the transitional path for non-query statements.
    fn try_prepare_with_compiler(
        &mut self,
        sql: &str,
    ) -> Result<Option<crate::prepared::Prepared>, DbError>;


    fn prepare_declared(
        &mut self,
        sql: &str,
        declared: Vec<Option<trixdb_core::DataType>>,
    ) -> Result<crate::prepared::Prepared, DbError>;
}

impl SessionRuntime for Session {

    /// Where the most recent statement failed, as far as its own multi-row
    /// loop knew: the phase and the zero-based row. Valid until the next
    /// statement starts; a servers reads it while it still holds the session
    /// and hands it to a renderer together with the error.
    /// Entry of every public statement-running call: whatever the call
    /// returns, it must not carry the previous failure's row.
    fn begin_call(&mut self) {
        self.core.begin_call();
    }

    /// Invalidate every per-session compiled artifact after a binding-affecting
    /// setting change (G05.B). Text, normalized and simple-plan entries share
    /// this one bounded cache, and prepared handles revalidate their own
    /// immutable validity proof against the execution's pinned cut.
    fn clear_plan_caches(&mut self) {
        self.frontend.text_cache = TextCache::new();
    }

    /// Open the cancellation generation of one statement and publish its
    /// signal in the session slot. Refused before any effect when the
    /// request was already cancelled.
    fn open_statement_cancel(
        &mut self,
    ) -> Result<(trixdb_core::cancel::Cancel, CancelSlotGuard), DbError> {
        self.core.open_statement_cancel()
    }

    fn effective_isolation(&self) -> IsolationLevel {
        self.core.effective_isolation(&self.txn_manager)
    }

    /// Whether the active scope belongs to a transaction guard.
    fn guarded(&self) -> bool {
        self.core.guarded(&self.txn_manager)
    }

    /// Refuse an attempt to end a guarded scope other than through its guard.
    fn refuse_if_guarded(&self) -> Result<(), DbError> {
        self.core.refuse_if_guarded(&self.txn_manager)
    }
    fn merge_additive_partitions(&mut self) {
        self.core
            .merge_additive_partitions(&self.engine, &mut self.txn_manager);
    }

    fn ensure_txn(&mut self) -> Result<(), DbError> {
        self.core.ensure_txn(&self.engine, &mut self.txn_manager)
    }

    fn mark_invalidated(&mut self, error: &DbError) {
        self.core.mark_invalidated(&mut self.txn_manager, error);
    }

    fn end_txn_scope(&mut self) {
        self.core.end_txn_scope(&mut self.txn_manager);
    }

    fn enter_implicit_scope(&mut self) {
        self.core.enter_implicit_scope(&mut self.txn_manager);
    }

    fn repair_pending_statement(&mut self) -> Result<(), DbError> {
        self.core
            .repair_pending_statement(&mut self.txn_manager)
    }

    fn effective_autocommit(&self) -> bool {
        self.core.effective_autocommit(&self.txn_manager)
    }

    fn discard_ddl_private_txn(&mut self) {
        self.txn_manager.discard_ddl_private_txn();
    }

    fn commit_ddl_private(
        &mut self,
        txn: trixdb_storage::Transaction,
        admission: WriteAdmissionGuard,
        destructive: bool,
    ) -> Result<(), DbError> {
        self.core.commit_ddl_private(
            &self.engine,
            &mut self.txn_manager,
            txn,
            admission,
            destructive,
        )
    }

    fn release_savepoint_inner(&mut self, name: &str) -> Result<(), DbError> {
        self.core
            .release_savepoint_inner(&mut self.txn_manager, name)
    }

    fn execute_account(
        &mut self,
        permit: &Permit,
        statement: &AccountStatement,
    ) -> Result<(), DbError> {
        match statement {
            AccountStatement::AlterSession(setting) => self.alter_session(setting),
            _ => self.execute_account_ddl(permit, statement),
        }
    }

    fn execute_account_ddl(
        &mut self,
        permit: &Permit,
        statement: &AccountStatement,
    ) -> Result<(), DbError> {
        self.precommit_before_ddl(true)?;
        let admission = self.engine.inner.schema_admission.clone().write_owned();
        self.ensure_txn()?;
        self.txn_manager.ddl_private_txn = true;
        let pinned = self
            .txn_manager.pinned_catalog
            .clone()
            .unwrap_or_else(|| self.engine.inner.catalog.pin());
        // The cut is fresh under exclusive admission. Which account change the
        // user may make is decided against it inside `apply`.
        let authorized = match self.authorize_system(permit, &pinned, None) {
            Ok(token) => token,
            Err(error) => {
                self.discard_ddl_private_txn();
                return Err(error);
            }
        };
        self.note(AdmissionEvent::FirstEffect);
        // The statement is checked against the rights it runs with: the
        // session's user, or the owner of the stored unit issuing it. `USER`
        // is not touched; only the copy handed to `apply` names the principal.
        let rights = self.effective_rights();
        let subject = rights.principal.as_ref().map(|who| who.as_subject());
        let mut issuer_config = self.core.language.clone();
        if let Some(who) = &rights.principal {
            issuer_config.user = who.name.clone();
        }
        let txn = self.txn_manager.txn.as_mut().expect("transaction ensured");
        let partitions = match crate::account::apply(
            txn,
            authorized.cut(),
            &issuer_config,
            subject,
            statement,
        ) {
            Ok(partitions) => partitions,
            Err(error) => {
                self.discard_ddl_private_txn();
                return Err(error);
            }
        };
        let txn = self.txn_manager.txn.take().expect("transaction ensured");
        self.txn_manager.ddl_private_txn = false;
        self.txn_manager.pinned_catalog = None;
        self.end_txn_scope();
        // Only dropping objects can invalidate another transaction's writes.
        let destructive = matches!(statement, AccountStatement::DropUser { .. });
        if let Err(error) = self.commit_ddl_private(txn, admission, destructive) {
            if matches!(
                error,
                DbError::CommitOutcomeUnknown { .. } | DbError::RecoveryRequired(_)
            ) {
                self.mark_invalidated(&error);
            }
            return Err(error);
        }
        for partition in partitions {
            if let Err(error) = self.engine.inner.storage.mark_partition_dropped(partition) {
                tracing::warn!(partition, %error, "committed DROP USER left a partition");
            }
        }
        Ok(())
    }
    /// Whether the session is a created user checked against its grants.
    #[inline]
    fn restricted(&self) -> bool {
        matches!(self.core.identity, SessionIdentity::Principal(_))
    }

    /// The identity privilege checks are made for: the user name together
    /// with the stable principal id the session was opened for. `None` for
    /// the unrestricted owner.
    #[inline]
    fn subject(&self) -> Option<crate::security::Subject<'_>> {
        self.principal_id().map(|id| crate::security::Subject {
            name: &self.core.language.user,
            id: Some(id),
        })
    }

    /// The principal id of a [`SessionIdentity::Principal`] session.
    #[inline]
    fn principal_id(&self) -> Option<u64> {
        match self.core.identity {
            SessionIdentity::Principal(id) => Some(id),
            _ => None,
        }
    }

    /// Whether the session's identity still is what it was opened for on the
    /// committed catalog: a principal session needs that very principal (a
    /// same-name recreate is another one), a development session needs its
    /// name to still be unregistered. The embedded owner is always live and
    /// costs one comparison.
    fn identity_is_live(&self) -> bool {
        self.core.identity_is_live(&self.engine)
    }

    /// The one rule for a session whose identity is no longer live: a full
    /// `ROLLBACK` is the only thing it can do; a commit, and any other
    /// statement of any kind (including session-control statements and
    /// blocks that run no SQL), rolls the open transaction back - releasing
    /// its locks - and is refused with [`Session::dead_identity_error`].
    /// Open cursors keep the snapshot they froze and can still be fetched.
    fn require_live_identity(&mut self) -> Result<(), DbError> {
        self.core
            .require_live_identity(&self.engine, &mut self.txn_manager)
    }

    /// Whose privileges the next statement of this session is checked
    /// against: the rights of the innermost running stored unit, or the
    /// session's own user. The restrictions are always the session's current
    /// ones, so no frame can run without them.
    fn effective_rights(&self) -> EffectiveRights {
        let base = match self.frontend.definer_frames.last() {
            Some(frame) => frame.rights.clone(),
            None => EffectiveRights::caller(
                self.subject()
                    .map(|who| RightsSubject::new(who.name, who.id)),
                self.core.read_only,
                self.txn_manager.txn_read_only,
            ),
        };
        base.with_restrictions(self.core.read_only, self.txn_manager.txn_read_only)
    }

    /// A stored unit starts running in this session with `rights`: its SQL is
    /// checked against them, parses in the language the unit was created in
    /// and resolves names in the frame's schema. Only those fields and the
    /// rights change; every exit restores them (G13.B/C).
    fn push_frame(&mut self, rights: EffectiveRights) {
        let outer = NameScope::of(&self.core.language);
        if let Some(scope) = rights.scope_change(&self.core.language) {
            scope.apply(&mut self.core.language);
        }
        self.frontend.definer_frames
            .push(super::DefinerFrame { rights, outer });
    }

    /// The innermost stored unit ended.
    fn pop_frame(&mut self) {
        self.unwind_frames(self.frontend.definer_frames.len().saturating_sub(1));
    }

    /// Drop every frame above `depth`, whatever way they were left, and give
    /// back the scope the session had before the first of them.
    fn unwind_frames(&mut self, depth: usize) {
        if self.frontend.definer_frames.len() > depth {
            let outer = self.frontend.definer_frames[depth].outer.clone();
            self.frontend.definer_frames.truncate(depth);
            outer.apply(&mut self.core.language);
        }
    }

    /// Check the session restrictions for a statement with these effects.
    /// Refusal happens before anything else: no commit, namespace write,
    /// transaction, sequence value, lock or rowid.
    #[inline]
    fn admit(&self, effects: Effects) -> Result<Permit, DbError> {
        if self.core.read_only && effects.refused_by_read_only_session() {
            self.note(AdmissionEvent::Denied);
            return Err(read_only_session_error());
        }
        if self.txn_manager.txn_read_only && effects.refused_by_read_only_transaction() {
            self.note(AdmissionEvent::Denied);
            return Err(read_only_transaction_error());
        }
        self.note(AdmissionEvent::Admitted);
        Ok(Permit { effects })
    }

    /// The rights this session's next statement runs with, paired with the
    /// security view over `cut` (its objects with the users and grants current
    /// now). For work that has no [`Authorized`] token of its own: a describe
    /// probe, the entry of a stored unit.
    fn rights_context(&self, cut: &CatalogState) -> Arc<RightsContext> {
        let rights = self.effective_rights();
        let live = self.engine.inner.catalog.pin();
        let security = if cut.generation() == live.generation() {
            live
        } else {
            Arc::new(cut.with_security_of(&live))
        };
        Arc::new(RightsContext {
            rights,
            security,
            output: Arc::clone(&self.frontend.function_output),
        })
    }

    /// The token for work that passed `rights` on `cut`.
    fn issue<'cut>(
        &self,
        permit: &Permit,
        cut: &'cut CatalogState,
        rights: EffectiveRights,
    ) -> Authorized<'cut> {
        Authorized {
            effects: permit.effects,
            cut,
            generation: cut.generation(),
            rights,
            live: self.engine.inner.catalog.pin(),
            context: OnceLock::new(),
            output: Arc::clone(&self.frontend.function_output),
        }
    }

    /// Check the statement against the current grants on `cut` and issue the
    /// token execution requires. The grants are read once, into the token's
    /// security view, and every nested check of this statement reuses it.
    fn authorize<'cut>(
        &self,
        permit: &Permit,
        cut: &'cut CatalogState,
        parsed: &ParsedStatement,
    ) -> Result<Authorized<'cut>, DbError> {
        let token = self.issue(permit, cut, self.effective_rights());
        if token.rights.is_restricted() {
            let context = token.context();
            token
                .rights
                .check_statement(&context.security, parsed, &self.core.language)?;
        }
        self.note(AdmissionEvent::Authorized);
        Ok(token)
    }

    /// Check a resolved access plan against current grants on `pinned`
    /// without issuing an execution token. Used to refuse a restricted
    /// preparation before planning describes any object.
    fn check_program_access_plan(
        &self,
        pinned: &CatalogState,
        plan: &trixdb_compiler_port::AccessPlan,
    ) -> Result<(), DbError> {
        let rights = self.effective_rights();
        let Some(subject) = rights.principal.as_ref() else {
            return Ok(());
        };
        let live = self.engine.inner.catalog.pin();
        let security = Arc::new(pinned.with_security_of(&live));
        let access = crate::security::Access::of_subject(&security, subject.as_subject())
            .ok_or_else(|| crate::rights::no_longer_exists(&subject.name))?;
        for target in &plan.relations {
            let action = match target.action {
                trixdb_compiler_port::AccessAction::Select => crate::security::Action::Select,
                trixdb_compiler_port::AccessAction::Insert => crate::security::Action::Insert,
                trixdb_compiler_port::AccessAction::Update => crate::security::Action::Update,
                trixdb_compiler_port::AccessAction::Delete => crate::security::Action::Delete,
                trixdb_compiler_port::AccessAction::Execute => {
                    return Err(DbError::InsufficientPrivileges(format!(
                        "EXECUTE on {}.{}",
                        target.schema, target.name
                    )));
                }
            };
            if let Some(object) = security.relation_ref(&target.schema, &target.name) {
                access.require(&object, action)?;
            }
        }
        for target in &plan.sequences {
            if let Some(object) = security.sequence_ref(&target.schema, &target.name) {
                access.require(&object, crate::security::Action::Select)?;
            }
        }
        for target in &plan.units {
            rights.check_execute(&security, &target.schema, &target.name)?;
        }
        Ok(())
    }

    /// The token for work whose privileges are system privileges (namespace
    /// DDL, where a schema is a user) or, with `None`, only the existence of the
    /// session's principal (account DDL, which checks each statement itself
    /// against the same cut). Grants are those of `cut`, which callers take
    /// fresh under exclusive schema admission.
    fn authorize_system<'cut>(
        &self,
        permit: &Permit,
        cut: &'cut CatalogState,
        privilege: Option<&str>,
    ) -> Result<Authorized<'cut>, DbError> {
        let rights = self.effective_rights();
        if let Some(who) = &rights.principal {
            let access = crate::security::Access::of_subject(cut, who.as_subject())
                .ok_or_else(|| crate::rights::no_longer_exists(&who.name))?;
            if let Some(privilege) = privilege
                && !access.has_system(privilege)
            {
                return Err(DbError::InsufficientPrivileges(privilege.to_string()));
            }
        }
        self.note(AdmissionEvent::Authorized);
        Ok(self.issue(permit, cut, rights))
    }

    /// The token for gathering statistics on `schema.name`: the owner or
    /// `ANALYZE ANY`. `ANALYZE` and `DBMS_STATS.GATHER_TABLE_STATS` are the
    /// same operation and both come here. Statistics are published in memory
    /// and nothing is written to storage, so neither is refused by a read-only
    /// session or `READ ONLY` transaction, and neither commits.
    fn authorize_statistics<'cut>(
        &self,
        permit: &Permit,
        cut: &'cut CatalogState,
        schema: &str,
        name: &str,
    ) -> Result<Authorized<'cut>, DbError> {
        let rights = self.effective_rights();
        let allowed = match &rights.principal {
            None => true,
            Some(who) => {
                schema == who.name || {
                    let live = self.engine.inner.catalog.pin();
                    crate::security::Access::of_subject(&live, who.as_subject())
                        .is_some_and(|access| access.has_system("ANALYZE ANY"))
                }
            }
        };
        if !allowed {
            return Err(crate::rights::statistics_denied(schema, name));
        }
        self.note(AdmissionEvent::Authorized);
        Ok(self.issue(permit, cut, rights))
    }

    /// Refuse a statement a restricted user may not run. Objects are those of
    /// `pinned`; grants are the committed ones, so a revoke applies at once.
    /// This is the privilege check alone: it issues no token, so describing a
    /// statement (which reveals columns) can use it without being able to
    /// execute.
    fn check_privileges(
        &self,
        pinned: &CatalogState,
        parsed: &ParsedStatement,
    ) -> Result<(), DbError> {
        let rights = self.effective_rights();
        if !rights.is_restricted() {
            return Ok(());
        };
        let live = self.engine.inner.catalog.pin();
        let catalog = pinned.with_security_of(&live);
        rights.check_statement(&catalog, parsed, &self.core.language)
    }

    /// Commit the work pending before a definition statement runs.
    ///
    /// This is the one place that decides when DDL commits, and every DDL
    /// entry (a catalog definition, an account statement, a MySQL database
    /// command) orders its stages through it: parse and shape validation, then
    /// session restrictions, then this commit, then the privilege check.
    ///
    /// The resulting order is a syntax error commits nothing, while a privilege
    /// or semantic error has already committed the work before it. It follows
    /// Oracle's documented implicit commit before DDL ("Oracle Database
    /// implicitly commits the current transaction before and after every DDL
    /// statement") and has not been confirmed against a live Oracle run: that
    /// run is outstanding and the order stays provisional until it is made
    /// (the behavior is pinned by
    /// `ddl_refused_for_privilege_still_precommits_in_oracle`).
    /// MySQL implicitly commits before DDL, also when the statement then
    /// fails, as documented.
    fn precommit_before_ddl(&mut self, always: bool) -> Result<(), DbError> {
        self.refuse_if_guarded()?;
        if always || self.txn_manager.txn.is_some() {
            self.note(AdmissionEvent::PreCommit);
            self.commit()?;
        }
        // DDL pre-commit policy is recorded through the same transition
        // model (Idle -> Idle, CommitFinished).
        self.txn_manager.txn_scope
            .apply_event(trixdb_core::TxnEvent::DdlPrecommit)?;
        Ok(())
    }

    /// A statement was refused after it had opened the transaction it would
    /// have run in. Remove that transaction again: `SET TRANSACTION` must be
    /// legal next, and nothing was written to it. Settings of the transaction
    /// that were chosen before the statement (`SET TRANSACTION READ ONLY`,
    /// isolation) are kept. A transaction that was open before the statement
    /// is not touched.
    fn discard_opened_transaction(&mut self, was_idle: bool) {
        self.core
            .discard_opened_transaction(&mut self.txn_manager, was_idle);
    }

    /// Register the session's namespace in storage, once. Never in a read-only
    /// session. For a restricted user callers reach it only after the
    /// statement was authorized, so a refused statement leaves no trace.
    fn register_namespace(&mut self, _permit: &Permit) -> Result<(), DbError> {
        if self.core.read_only
            || self.core.namespace_ensured.as_deref() == Some(self.core.language.schema.as_str())
        {
            return Ok(());
        }
        let needs_note = self
            .engine
            .catalog()
            .pin()
            .namespace_user_id(&self.core.language.schema)
            .is_none();
        self.core
            .register_namespace(&self.engine, &mut self.txn_manager)?;
        if needs_note {
            self.note(AdmissionEvent::NamespaceWrite);
        }
        Ok(())
    }

    /// Resolve `UID` for the statement about to run. A principal session keeps
    /// the id it was opened for; other sessions read the id the catalog
    /// registered for their user name, which never changes while it exists.
    fn refresh_user_id(&mut self) {
        self.core.refresh_user_id(&self.engine);
    }
    /// Record an admission event (test control, per session).
    #[cfg(feature = "test-support")]
    #[inline]
    fn note(&self, event: AdmissionEvent) {
        if let Some(recorder) = &self.frontend.admission_recorder {
            recorder.push(event);
        }
    }

    #[cfg(not(feature = "test-support"))]
    #[inline(always)]
    fn note(&self, _event: AdmissionEvent) {}

    /// Record that `rows` rows of a batch ran on `path` (test control).
    #[cfg(feature = "test-support")]
    #[inline]
    fn note_rows(&self, path: BatchPath, rows: u64) {
        if let Some(recorder) = &self.frontend.admission_recorder {
            recorder.push_rows(path, rows);
        }
    }

    #[cfg(not(feature = "test-support"))]
    #[inline(always)]
    fn note_rows(&self, _path: BatchPath, _rows: u64) {}
    /// A block or `CALL` entered as text, through the same stages as any
    /// statement: pending-work repair, admission, authorization, then the
    /// block. Its effect is only that it may run stored code, so a read-only
    /// session or transaction still runs a block that writes nothing; each
    /// statement the block issues is admitted on its own, and a write among
    /// them is refused there. A `CALL` needs `EXECUTE` on its callee before
    /// anything runs.
    fn execute_admitted_block(
        &mut self,
        sql: &str,
        binds: &[Value],
        callee: Option<String>,
    ) -> Result<Execution, DbError> {
        self.repair_pending_statement()?;
        // A dead identity runs nothing, not even the EXECUTE check of a callee:
        // the rule rolls the open transaction back and refuses.
        self.require_live_identity()?;
        let _permit = self.admit(trixdb_frontend_support::classify::Effects::code())?;
        if let Some(callee) = callee {
            let rights = self.effective_rights();
            if rights.is_restricted() {
                let live = self.engine.inner.catalog.pin();
                let cut = self
                    .txn_manager.pinned_catalog
                    .clone()
                    .unwrap_or_else(|| Arc::clone(&live));
                let security = cut.with_security_of(&live);
                if let Some(code) = trixdb_dialect_oracle::routine::resolve_callable(
                    &cut,
                    &self.core.language.schema,
                    &callee,
                ) {
                    let unit = code.unit();
                    rights.check_execute(&security, &unit.owner, &unit.name)?;
                }
            }
        }
        self.note(AdmissionEvent::Authorized);
        self.execute_block(sql, binds)
    }

    /// Whether `name` is a stored procedure, function or package member as
    /// this session resolves it.
    fn names_stored_unit(&self, name: &str) -> bool {
        let catalog = self
            .txn_manager.pinned_catalog
            .clone()
            .unwrap_or_else(|| self.engine.inner.catalog.pin());
        trixdb_dialect_oracle::routine::resolve_callable(&catalog, &self.core.language.schema, name)
            .is_some()
    }

    fn execute_block(
        &mut self,
        sql: &str,
        binds: &[Value],
    ) -> Result<Execution, DbError> {
        self.repair_pending_statement()?;
        // A block that runs no SQL reaches no privilege check; the identity
        // rule refuses it here.
        self.require_live_identity()?;
        // One cancellation generation covers the whole block; a block run by
        // EXECUTE IMMEDIATE shares its caller's.
        let outer = self.core.block_cancel.clone();
        if outer.is_none() {
            self.frontend.function_output.clear_origin();
        }
        let (cancel, slot_guard) = match &outer {
            Some(cancel) => (cancel.clone(), CancelSlotGuard::none()),
            None => self.open_statement_cancel()?,
        };
        // A guarded scope must survive a failing block, so the block savepoint
        // is taken even when the guard has run no statement yet.
        if self.guarded() {
            self.ensure_txn()?;
        }
        let started_in = self.txn_manager.txn.as_ref().map(|txn| txn.txn_id());
        if started_in.is_some() {
            self.savepoint(BLOCK_SAVEPOINT)?;
        }
        self.core.block_cancel = Some(cancel.clone());
        let frames = self.frontend.definer_frames.len();
        let result = execute_block_with_host(
            &mut SessionHost {
                session: self,
                cancel: cancel.clone(),
            },
            sql,
            binds,
        );
        // Whatever the block did, the rights of its stored units end with it.
        self.unwind_frames(frames);
        self.core.block_cancel = outer;
        let out_binds = match result {
            Ok(out_binds) => {
                if started_in.is_some() {
                    self.release_block_savepoint()?;
                }
                out_binds
            }
            Err(error) => {
                match started_in {
                    Some(_) if self.rollback_to_savepoint(BLOCK_SAVEPOINT).is_ok() => {
                        if let Err(release_error) = self.release_block_savepoint() {
                            self.invalidate(format!(
                                "block savepoint release failed: {release_error}"
                            ));
                            return Err(release_error);
                        }
                    }
                    // The block rolled back to an earlier savepoint: the
                    // transaction is the caller's and stays.
                    Some(id) if self.txn_manager.txn.as_ref().is_some_and(|txn| txn.txn_id() == id) => {}
                    // What is left is the block's own work, also after it
                    // committed or rolled back.
                    _ => self.rollback()?,
                }
                return Err(error);
            }
        };
        if self.core.block_cancel.is_none() && self.effective_autocommit() {
            self.commit()?;
        }
        // A returned cursor keeps the block's cancellation generation while
        // the client fetches from it.
        let mut slot_guard = Some(slot_guard);
        let mut out_binds = session_binds(out_binds)?;
        for bind in &mut out_binds {
            if let VarValue::Cursor(cursor) = &mut bind.value
                && self.core.block_cancel.is_none()
                && let Some(flag) = cancel.flag_arc()
                && let Some(guard) = slot_guard.take()
            {
                cursor.attach_cancel(crate::prepared::CursorCancelGuard::new(
                    self.core.cancel_handle.clone(),
                    flag,
                ));
                guard.disarm();
            }
        }
        Ok(Execution {
            outcome: Outcome::Plsql(out_binds),
            status: SessionStatus {
                in_transaction: self.txn_manager.txn.is_some(),
                autocommit: self.effective_autocommit(),
                warning_count: self.core.language.warning_count,
            },
        })
    }

    fn release_block_savepoint(&mut self) -> Result<(), DbError> {
        self.release_savepoint_inner(BLOCK_SAVEPOINT)
    }

    /// `DBMS_STATS.GATHER_TABLE_STATS`: the same collection and the same
    /// admission as `ANALYZE` (`Effects::statistics`). The statistics are
    /// published in memory and nothing is written to storage, so read-only
    /// sessions may run either.
    fn gather_table_stats(&mut self, schema: &str, name: &str) -> Result<(), DbError> {
        let permit = self.admit(trixdb_frontend_support::classify::Effects::statistics())?;
        self.ensure_txn()?;
        let catalog = self
            .txn_manager.pinned_catalog
            .clone()
            .unwrap_or_else(|| self.engine.inner.catalog.pin());
        let (schema, name) = catalog.resolve_object_name(schema, name);
        let authorized = self.authorize_statistics(&permit, &catalog, &schema, &name)?;
        let Some(table) = catalog.table(&schema, &name) else {
            return Err(crate::rights::statistics_denied(&schema, &name));
        };
        self.publish_statistics(&authorized, &table)
    }

    fn publish_statistics(
        &mut self,
        authorized: &admission::Authorized<'_>,
        table: &Arc<crate::catalog::TableDef>,
    ) -> Result<(), DbError> {
        let catalog = authorized.cut();
        let cancel = self
            .core.block_cancel
            .clone()
            .unwrap_or_else(trixdb_core::cancel::Cancel::never);
        let txn = self.txn_manager.txn.as_mut().expect("transaction ensured");
        let gathered = trixdb_executor::statistics::gather(txn, catalog, table, &cancel)?;
        catalog.statistics().publish(table.id, gathered);
        Ok(())
    }

    /// Drop the definition frames of an earlier request. A statement inside a
    /// block keeps them: its failure may still travel outward.
    fn forget_origin(&mut self) {
        if self.core.block_cancel.is_none() {
            self.frontend.function_output.clear_origin();
        }
    }

    /// Wrap a finished statement's output as the public result.
    fn execution_of(
        &mut self,
        parsed: &ParsedStatement,
        result: StatementOutput,
    ) -> crate::prepared::Execution {
        let status = crate::prepared::SessionStatus {
            in_transaction: self.txn_manager.txn.is_some(),
            autocommit: self.effective_autocommit(),
            warning_count: self.core.language.warning_count,
        };
        let outcome = match result {
            StatementOutput::Stream {
                exec,
                schema,
                cancel,
            } => crate::prepared::Outcome::Rows(
                crate::prepared::QueryCursor::streaming(schema, exec, cancel)
                    .tracked(&self.core.cursor_registry)
                    .owned_by(self.engine.clone()),
            ),
            StatementOutput::Done(DoneOutput::Rows { schema, rows }) => {
                crate::prepared::Outcome::Rows(crate::prepared::QueryCursor::from_parts(
                    schema, rows,
                ))
            }
            StatementOutput::Done(DoneOutput::Affected(affected)) => {
                if parsed.is_dml() {
                    crate::prepared::Outcome::Mutation(crate::prepared::MutationResult {
                        affected,
                        matched: None,
                        changed: None,
                        generated_id: self.frontend.sequence_currval.generated_id.take(),
                        outputs: Vec::new(),
                    })
                } else {
                    crate::prepared::Outcome::Command
                }
            }
            StatementOutput::Done(DoneOutput::Write {
                affected,
                matched,
                changed,
            }) => {
                if parsed.is_dml() {
                    crate::prepared::Outcome::Mutation(crate::prepared::MutationResult {
                        affected,
                        matched,
                        changed,
                        generated_id: self.frontend.sequence_currval.generated_id.take(),
                        outputs: Vec::new(),
                    })
                } else {
                    crate::prepared::Outcome::Command
                }
            }
        };
        crate::prepared::Execution { outcome, status }
    }

    /// Run a statement a session command built as syntax tree, through the
    /// same driver as text: admission, authorization and all.
    fn execute_synthetic(
        &mut self,
        parsed: ParsedStatement,
    ) -> Result<crate::prepared::Execution, DbError> {
        self.repair_pending_statement()?;
        let parsed = Arc::new(parsed);
        let write_program = Arc::new(WriteProgramSlot::default());
        let result = self.execute_parsed_core_with(
            &parsed.original_sql,
            Arc::clone(&parsed),
            &[],
            Precompiled::default(),
            write_program.as_ref(),
        )?;
        Ok(self.execution_of(&parsed, result))
    }

    /// The shared preamble of text execution: single-statement validation,
    /// pending-statement repair, parse caching and bind validation.
    /// Returns the single statement text and its cached parse.
    fn prepare_execution_with_norm<'b>(
        &mut self,
        sql: &str,
        binds: &'b [Value],
    ) -> Result<PreparedExecution<'b>, DbError> {
        use std::borrow::Cow;
        if !self.core.instrumentation.controls.disable_cache {
            if let Some((parsed, text, norm_binds, write_program)) = self
                .frontend.text_cache
                .probe_with_binds(sql, super::prepared::parse_language(&self.core.language))
            {
                self.core.instrumentation
                    .stats
                    .count(&self.core.instrumentation.stats.parse_cache_hits, 1);
                if let Some(nb) = norm_binds.clone()
                    && binds.is_empty()
                {
                    self.repair_pending_statement()?;
                    return Ok((text, parsed, Cow::Owned(nb.to_vec()), write_program));
                }
                // A text that was normalized had no placeholders of its own: the
                // arity of the text the client sent is zero, whatever the
                // normalized parse needs.
                let sent_arity = if norm_binds.is_some() {
                    0
                } else {
                    parsed.bind_layout.arity
                };
                check_exact_bind_arity(sent_arity, binds)?;
                self.repair_pending_statement()?;
                return Ok((text, parsed, Cow::Borrowed(binds), write_program));
            }
            if binds.is_empty()
                && let Some((norm_sql, norm_binds)) =
                    crate::session::prepared::try_normalize_literals(
                        sql,
                        self.core.language.dialect,
                        self.core.language.empty_string_as_null,
                    )
            {
                self.repair_pending_statement()?;
                let (parsed, norm_text, write_program) = if let Some(hit) = self
                    .frontend.text_cache
                    .probe_norm(&norm_sql, super::prepared::parse_language(&self.core.language))
                {
                    hit
                } else {
                    let parsed = Arc::new(crate::parser::parse_statement(
                        &norm_sql,
                        self.core.language.dialect,
                    )?);
                    let (text, slot) = if parsed.account.is_none() {
                        self.frontend.text_cache.insert_norm(
                            &norm_sql,
                            super::prepared::parse_language(&self.core.language),
                            &parsed,
                        )
                    } else {
                        (
                            Arc::from(norm_sql.as_str()),
                            Arc::new(WriteProgramSlot::default()),
                        )
                    };
                    (parsed, text, slot)
                };
                let nb: Arc<[Value]> = Arc::from(norm_binds.clone());
                if parsed.account.is_none() {
                    self.frontend.text_cache.insert_normalized_exact(
                        sql,
                        super::prepared::parse_language(&self.core.language),
                        Arc::clone(&norm_text),
                        &parsed,
                        nb,
                        Arc::clone(&write_program),
                    );
                }
                return Ok((norm_text, parsed, Cow::Owned(norm_binds), write_program));
            }
        }
        let (text, parsed, write_program) = self.prepare_execution(sql, binds)?;
        Ok((text, parsed, Cow::Borrowed(binds), write_program))
    }

    fn prepare_execution(&mut self, sql: &str, binds: &[Value]) -> Result<PreparedParse, DbError> {
        // Probe the exact original text before allocating anything (P2/E9a):
        // a hit means this identical text already passed single-statement
        // validation and parsing, so the hot path performs one hash lookup
        // and no string copies. Repair and bind validation below run
        // regardless of hits.
        if !self.core.instrumentation.controls.disable_cache
            && let Some((parsed, text, write_program)) = self
                .frontend.text_cache
                .probe(sql, super::prepared::parse_language(&self.core.language))
        {
            self.core.instrumentation
                .stats
                .count(&self.core.instrumentation.stats.parse_cache_hits, 1);
            check_exact_bind_arity(parsed.bind_layout.arity, binds)?;
            self.repair_pending_statement()?;
            return Ok((text, parsed, write_program));
        }
        let statements = self.core.language.frontend().split_statements(sql)?;
        if statements.len() != 1 {
            return Err(DbError::Syntax(format!(
                "expected one SQL statement, got {}",
                statements.len()
            )));
        }
        self.repair_pending_statement()?;
        // Parse once before sequence substitution so syntax errors do not
        // consume sequence values. CREATE TABLE is the important exception:
        // column defaults are stored as expression text and must remain
        // symbolic (`seq.NEXTVAL`) rather than being baked into a literal at
        // DDL time. Defaults are evaluated per inserted row by DML.
        //
        // Parsing deliberately happens BEFORE any transaction work (D3.6):
        // transaction-control statements are session operations dispatched
        // without opening a storage snapshot first.
        let (initially_parsed, write_program) = self.parse_statement_cached(sql, &statements[0])?;
        // Verify exact bind arity before any engine side effect â€” including
        // sequence number consumption and the implicit DDL commit. The
        // embedded boundary is exact (E4): wire-protocol extras are
        // normalized away in the TNS adapter, never tolerated here. The
        // initial parse's layout is authoritative because the sequence
        // rewrite only substitutes literals and cannot add occurrences.
        // Non-finite floats cannot participate in any comparison domain and
        // are rejected at the bind boundary rather than leaking into storage,
        // keys or expression evaluation.
        check_exact_bind_arity(initially_parsed.bind_layout.arity, binds)?;
        // Sequence pseudocolumn references no longer rewrite the SQL text:
        // they bind as typed references and allocate per row at the async
        // statement boundary (Q2.2).
        let parsed = initially_parsed;

        Ok((Arc::from(statements[0].as_str()), parsed, write_program))
    }

    /// The execution core shared by text execution and prepared handles
    /// (P2): everything after parsing and bind validation â€” transaction
    /// control dispatch, DDL admission, planning, execution, statement
    /// frames and autocommit. `sql` keys the per-session plan caches.
    /// The core with optional precompiled query artifacts from a prepared
    /// handle. When present they replace the text-keyed cache lookups; the
    /// caller has already validated generation equivalence.
    fn execute_parsed_core_with(
        &mut self,
        sql: &str,
        parsed: Arc<ParsedStatement>,
        binds: &[Value],
        precompiled: Precompiled,
        write_program: &WriteProgramSlot,
    ) -> Result<StatementOutput, DbError> {
        let st_entry_start = st_clock();
        // Admission comes first: a refusal precedes the namespace write, any
        // commit, the transaction, sequence values, locks and rowids.
        let permit = self.admit(parsed.effects())?;
        self.run_admitted(
            &permit,
            None,
            st_entry_start,
            sql,
            parsed,
            binds,
            precompiled,
            write_program,
        )
    }

    /// The statement driver after admission: transaction control, DDL
    /// pre-commit, catalog cut, authorization, statement frame, execution and
    /// completion. `inherited` is the authorization a batch took once for its
    /// cut; it covers the first attempt of each row, and a restart on a new cut
    /// authorizes again.
    #[allow(clippy::too_many_arguments)]
    fn run_admitted(
        &mut self,
        permit: &Permit,
        inherited: Option<&Authorized<'_>>,
        st_entry_start: Option<std::time::Instant>,
        sql: &str,
        parsed: Arc<ParsedStatement>,
        binds: &[Value],
        precompiled: Precompiled,
        write_program: &WriteProgramSlot,
    ) -> Result<StatementOutput, DbError> {
        let Precompiled {
            usage: precompiled_usage,
            plan: precompiled_plan,
            program: precompiled_program,
            validity: precompiled_validity,
        } = precompiled;
        // One cancellation generation per statement. The signal half lives in
        // the session slot for the wire layer; the token half threads into
        // every executor this statement builds. The slot clears when the
        // boundary exits by any path, so a break can never cancel the wrong
        // generation.
        // A statement inside a PL/SQL block shares the block's generation.
        let in_block = self.core.block_cancel.is_some();
        if !in_block {
            self.core.last_fault_row = None;
            self.frontend.function_output.clear_origin();
        }
        let (cancel, slot_guard) = match self.core.block_cancel.clone() {
            Some(cancel) => (cancel, CancelSlotGuard::none()),
            None => self.open_statement_cancel()?,
        };
        // Stable namespace identity: the session schema is registered once
        // per database through a metadata mini-transaction (invisible to user
        // transactions exactly like counter allocation), so dictionary user
        // ids never renumber when unrelated schemas appear. A restricted user
        // registers only after its statement was authorized, below.
        if !self.restricted() {
            self.register_namespace(permit)?;
        }
        self.refresh_user_id();
        // A full ROLLBACK and COMMIT reach their own checks (commit() applies
        // the identity rule under the commit's own schema admission).
        if !matches!(
            parsed.statement,
            Statement::Commit { .. }
                | Statement::Rollback {
                    savepoint: None,
                    ..
                }
        ) {
            self.require_live_identity()?;
        }
        // SQL transaction-control statements are session operations rather
        // than ordinary savepoint-wrapped work (D3.6). The frontend only maps
        // syntax to a parser-free `TxnAction`; the engine owns its dispatch
        // and semantics before any transaction snapshot is opened.
        if let Some(action) = transaction_action(&parsed.statement)? {
            self.core
                .apply_txn_action(&self.engine, &mut self.txn_manager, action)?;
            return Ok(StatementOutput::Done(DoneOutput::Affected(0)));
        }
        if let Some(account) = &parsed.account {
            self.execute_account(permit, account)?;
            return Ok(StatementOutput::Done(DoneOutput::Affected(0)));
        }

        // Ordinary statements open the storage snapshot lazily here. A fresh
        // snapshot in Idle scope is an implicit transaction (D3.6).
        // Ordinary statements open the storage snapshot lazily here. A fresh
        // snapshot in Idle scope is an implicit transaction (D3.6).
        let scope_was_idle = self.txn_manager.txn.is_none();
        if scope_was_idle
            && self.effective_autocommit()
            && !self.restricted()
            && self.core.temp_rows.is_empty()
            && self.txn_manager.batch_scope.is_none()
            && !in_block
            && !self.core.instrumentation.controls.generic_only
            && !self.core.instrumentation.controls.force_base_scan
            && let Statement::Query(query) = &parsed.statement
            && query.locks.is_empty()
        {
            let catalog = &self.engine.inner.catalog;
            let (snapshot_seq, snapshot, pinned) = self
                .engine
                .inner
                .storage
                .read_snapshot_with(|| catalog.pin())?;
            let handle_valid_on_cut = precompiled_validity
                .as_ref()
                .is_none_or(|validity| self.validity_matches_cut(validity, &pinned));
            let fast_plan = precompiled_plan
                .clone()
                .or_else(|| self.simple_plan_cached(sql, query, &parsed.bind_layout, &pinned));
            if let Some(plan) = fast_plan
                && handle_valid_on_cut
                && plan.catalog_generation == pinned.generation()
            {
                if let Some(st_entry_end) = st_clock()
                    && let Some(start) = st_entry_start
                {
                    st_add(
                        &ST_ENTRY,
                        st_entry_end.duration_since(start).as_nanos() as u64,
                    );
                }
                st_add(&ST_COUNT, 1);
                if let Some(fast) = execute_snapshot(
                    &plan,
                    &snapshot,
                    snapshot_seq,
                    &pinned,
                    &self.core.language,
                    binds,
                    Some(&self.core.instrumentation),
                    &cancel,
                )? {
                    self.core.instrumentation
                        .stats
                        .count(&self.core.instrumentation.stats.simple_selects, 1);
                    let st_exec_end = st_clock();
                    st_add(&ST_EXEC, st_elapsed(st_entry_start));
                    let out = match fast {
                        DirectOutput::Rows(schema, rows) => {
                            StatementOutput::Done(DoneOutput::Rows { schema, rows })
                        }
                        DirectOutput::Stream(exec, schema) => {
                            let cancel_guard = cancel.flag_arc().map(|flag| {
                                slot_guard.disarm();
                                crate::prepared::CursorCancelGuard::new(
                                    self.core.cancel_handle.clone(),
                                    flag,
                                )
                            });
                            StatementOutput::Stream {
                                exec,
                                schema,
                                cancel: cancel_guard,
                            }
                        }
                    };
                    st_add(&ST_CLOSE, st_elapsed(st_exec_end));
                    return Ok(out);
                }
            }
        }
        self.ensure_txn()?;
        if scope_was_idle && self.txn_manager.txn_scope.is_idle() {
            self.enter_implicit_scope();
        }
        // Statement boundary through the authoritative TxnState model: READ
        // COMMITTED records its statement cut refresh, snapshot holds its
        // transaction cut. A failed statement later records StatementFailed.
        self.txn_manager.txn_scope
            .apply_event(trixdb_core::TxnEvent::StatementStart)?;

        // Oracle DDL performs an implicit commit before and after the DDL
        // statement. Start the DDL in a fresh transaction so a later rollback
        // cannot remove the object just created.
        let is_ddl = parsed.is_ddl();
        if is_ddl {
            // Oracle implicit pre-commit of preceding user work. This is a
            // normal DML commit: shared admission and staleness validation
            // apply to it. The ordering lives in one place:
            // `Session::precommit_before_ddl`.
            self.precommit_before_ddl(true)?;
        }
        // Destructive DDL holds exclusive schema admission across the fresh
        // snapshot, the whole build/backfill and the publishing commit. No
        // row write can commit in that window, so the backfill snapshot is
        // complete at publication time; no second DDL can interleave either.
        let schema_admission = self.engine.inner.schema_admission.clone();
        let mut schema_write = if is_ddl {
            Some(schema_admission.write_owned())
        } else {
            None
        };
        if is_ddl {
            self.ensure_txn()?;
            // The transaction opened here is private to this DDL statement:
            // the implicit precommit already finished all user work, so the
            // buffer can only ever hold this statement's own writes.
            self.txn_manager.ddl_private_txn = true;
        }

        let is_read_committed =
            !is_ddl && self.effective_isolation() == IsolationLevel::ReadCommitted;
        // A batch reads one cut, taken when it starts.
        if !scope_was_idle && is_read_committed && self.txn_manager.batch_scope.is_none() {
            self.core.refresh_read_committed(&self.engine, &mut self.txn_manager)?;
        }

        let is_prepared = precompiled_usage.is_some();
        let query_usage = match &parsed.statement {
            Statement::Query(query) => {
                Some(precompiled_usage.unwrap_or_else(|| self.query_usage_cached(sql, query)))
            }
            _ => None,
        };
        let cut_pin = self
            .txn_manager.pinned_catalog
            .clone()
            .unwrap_or_else(|| self.engine.inner.catalog.pin());
        let simple_plan = match &parsed.statement {
            Statement::Query(query) => precompiled_plan
                .or_else(|| self.simple_plan_cached(sql, query, &parsed.bind_layout, &cut_pin)),
            _ => None,
        };
        let bind_key =
            crate::prepared::ContextFingerprint::from_config(&self.core.language).to_bind_key();
        let (query_program, compile_program) = match &parsed.statement {
            Statement::Query(_) => {
                if is_prepared {
                    (precompiled_program, false)
                } else if self.core.instrumentation.controls.disable_cache
                    || simple_plan.as_ref().is_some_and(|p| p.uniquely_bounded)
                {
                    (None, false)
                } else {
                    let generation = cut_pin.generation();
                    match self
                        .frontend.text_cache
                        .query_program_get(sql, generation, &bind_key)
                    {
                        Some(cached) => (cached, false),
                        None => (None, true),
                    }
                }
            }
            _ => (None, false),
        };

        self.frontend.sequence_currval.generated_id = None;
        // A batch row adds to its batch's count; a statement starts its own.
        if inherited.is_none() {
            self.frontend.sequence_currval.warnings = 0;
            self.core.language.warning_count = 0;
        }
        let warnings_before = self.frontend.sequence_currval.warnings;
        let mut attempt = 0usize;
        loop {
            // The catalog cut of this attempt, then the privilege check against
            // current grants on it. A refusal precedes the statement frame, so
            // an open transaction, its savepoints and pending rows stay as
            // they were.
            let pinned = self
                .txn_manager.pinned_catalog
                .clone()
                .unwrap_or_else(|| self.engine.inner.catalog.pin());
            // Revalidate the prepared handle against the cut actually pinned
            // for this attempt, before authorization, frames or any effect.
            if let Some(validity) = precompiled_validity.as_ref()
                && let Some(error) = self.stale_validity_error(validity, &pinned)
            {
                self.core.instrumentation
                    .stats
                    .count(&self.core.instrumentation.stats.program_validation_failures, 1);
                if is_ddl {
                    self.discard_ddl_private_txn();
                } else {
                    self.discard_opened_transaction(scope_was_idle);
                }
                return Err(error);
            }
            let fresh;
            // A batch's token covers its rows only on the cut it was issued
            // for. A row that restarts, or follows a restart that took a new
            // cut (READ COMMITTED refreshes the pin), authorizes again.
            let authorized: &Authorized<'_> = match inherited {
                Some(batch) if attempt == 0 && batch.covers(&pinned) => batch,
                _ => match self.authorize(permit, &pinned, &parsed) {
                    Ok(token) => {
                        fresh = token;
                        &fresh
                    }
                    Err(error) => {
                        // Refused: the transaction this statement opened is
                        // gone again, one that held work before it is as it
                        // was.
                        if is_ddl {
                            self.discard_ddl_private_txn();
                        } else {
                            self.discard_opened_transaction(scope_was_idle);
                        }
                        return Err(error);
                    }
                },
            };
            if self.restricted() {
                self.register_namespace(permit)?;
            }
            let frame_token = self
                .txn_manager.txn
                .as_mut()
                .expect("transaction ensured")
                .push_statement_frame();
            self.txn_manager.pending_statement_frame = Some(frame_token);
            let stale_txn = self.txn_manager.txn_generation
                != self
                    .engine
                    .inner
                    .schema_generation
                    .load(std::sync::atomic::Ordering::Acquire);
            let saved_controls = self.core.instrumentation.controls;
            if stale_txn && let Some(instr) = std::sync::Arc::get_mut(&mut self.core.instrumentation) {
                instr.controls.force_base_scan = true;
            }
            if attempt == 0 {
                let st_entry_end = st_clock();
                if let (Some(end), Some(start)) = (st_entry_end, st_entry_start) {
                    st_add(&ST_ENTRY, end.duration_since(start).as_nanos() as u64);
                }
                st_add(&ST_COUNT, 1);
            }
            let saved_churn = self.txn_manager.pending_stat_churn.clone();
            if self.txn_manager.batch_scope.is_none() {
                self.txn_manager.saved_stat_churn = Some(saved_churn.clone());
            }
            let mut stmt_churn: Vec<(u32, u64)> = Vec::new();
            let rc_retry = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            if inherited.is_none() && authorized.effects().has_effect() {
                self.note(AdmissionEvent::FirstEffect);
            }
            let mut newly_compiled_program: Option<Option<Arc<QueryProgram>>> = None;
            let failed_row;
            let statement_slots = self.capture_runtime_slots();
            // Only trigger bodies read the session's `CURRVAL` through here.
            let nested = std::cell::RefCell::new(if crate::trigger::any_triggers(
                &pinned,
                crate::trigger_compiler::compiler(),
            ) {
                NestedState::seeded(&self.frontend.sequence_currval)
            } else {
                NestedState::default()
            });
            // Outside stored code the client itself receives the rows.
            let client_returning = self.frontend.returning.is_none() && parsed.has_returning();
            nested.borrow_mut().returning =
                (self.frontend.returning.is_some() || client_returning).then(Vec::new);
            let result = {
                let txn = self.txn_manager.txn.as_mut().expect("transaction ensured");
                let snapshot_seq = txn.snapshot_seq();
                let sequence_currval = &mut self.frontend.sequence_currval;
                let pending_stat_churn = &self.txn_manager.pending_stat_churn;
                let env = StatementEnv {
                    engine: &self.engine,
                    config: &self.core.language,
                    catalog: &pinned,
                    catalog_pin: &pinned,
                    cancel: cancel.clone(),
                    pending_stat_churn,
                    read_committed: is_read_committed,
                    snapshot_seq,
                    rc_retry: std::sync::Arc::clone(&rc_retry),
                    trigger_depth: std::cell::Cell::new(0),
                    fault_row: std::cell::Cell::new(None),
                    slots: &statement_slots,
                    nested: &nested,
                };
                let outcome = Self::execute_statement(
                    &env,
                    authorized,
                    txn,
                    sequence_currval,
                    &parsed,
                    binds,
                    write_program,
                    PreparedQuery {
                        column_usage: query_usage.as_deref(),
                        simple_plan: simple_plan.clone(),
                        query_program: query_program.clone(),
                        compile_program,
                        compiled_program_out: &mut newly_compiled_program,
                        instr: &self.core.instrumentation,
                    },
                    &mut stmt_churn,
                );
                failed_row = env.fault_row.take();
                outcome
            };
            // Output and allocated values stay even when the statement failed.
            let mut nested = nested.into_inner();
            let mut client_rows = None;
            if self.frontend.returning.is_some() {
                self.frontend.returning = Some(nested.returning.take().unwrap_or_default());
            } else if client_returning {
                client_rows = Some((
                    std::mem::take(&mut nested.returning_schema),
                    nested.returning.take().unwrap_or_default(),
                ));
            }
            nested.merge_into(&mut self.frontend.dbms_output, &mut self.frontend.sequence_currval);
            self.frontend.function_output.drain_into(&mut self.frontend.dbms_output);
            let result = result.and_then(|value| {
                if is_read_committed {
                    let txn = self.txn_manager.txn.as_mut().expect("transaction ensured");
                    if lock_new_writes(txn, &self.engine.inner, frame_token)? {
                        rc_retry.store(true, std::sync::atomic::Ordering::Release);
                        return Err(DbError::SerializationConflict);
                    }
                }
                Ok(value)
            });
            // The row belongs to the attempt that ended the statement: a
            // restart that later succeeds, or a nested statement, leaves none.
            if !in_block {
                self.core.last_fault_row = if result.is_err() { failed_row } else { None };
            }
            if compile_program && let Some(compiled_program) = newly_compiled_program {
                self.frontend.text_cache.set_query_program(
                    sql,
                    pinned.generation(),
                    crate::prepared::ContextFingerprint::from_config(&self.core.language).to_bind_key(),
                    compiled_program,
                );
            }
            let st_exec_end = st_clock();
            if attempt == 0 {
                st_add(&ST_EXEC, st_elapsed(st_entry_start));
            }
            if result.is_ok() {
                if inherited.is_none() {
                    self.note(AdmissionEvent::Executed);
                }
                self.merge_additive_partitions();
            }
            if self.core.instrumentation.controls.force_base_scan != saved_controls.force_base_scan
                && let Some(instr) = std::sync::Arc::get_mut(&mut self.core.instrumentation)
            {
                instr.controls = saved_controls;
            }
            self.txn_manager.pending_statement_frame = None;
            let autocommit_active = self.effective_autocommit();
            let txn = self.txn_manager.txn.as_mut().expect("transaction ensured");
            match result {
                Ok((mut result, physical_partitions)) => {
                    if let Err(error) = txn.commit_statement_frame(frame_token) {
                        self.txn_manager.poisoned = true;
                        return Err(error);
                    }
                    // The statement's catalog writes are complete: derive the
                    // dependency edges they leave before the DDL commits.
                    if is_ddl && let Err(error) = crate::ddl::refresh_dependency_edges(txn) {
                        self.discard_ddl_private_txn();
                        return Err(error);
                    }
                    for (table_id, rows) in stmt_churn {
                        if rows > 0 {
                            *self.txn_manager.pending_stat_churn.entry(table_id).or_default() += rows;
                        }
                    }
                    if self.txn_manager.batch_scope.is_none() {
                        self.txn_manager.saved_stat_churn = None;
                    }
                    if is_ddl {
                        let ddl_txn = self.txn_manager.txn.take().expect("DDL transaction ensured");
                        self.txn_manager.ddl_private_txn = false;
                        self.txn_manager.pinned_catalog = None;
                        self.end_txn_scope();
                        self.txn_manager.txn_isolation = None;
                        self.txn_manager.txn_read_only = false;
                        let admission = schema_write.take().expect("DDL admission held");
                        let ddl_commit = self.commit_ddl_private(ddl_txn, admission, true);
                        if let Err(error) = &ddl_commit {
                            if matches!(
                                error,
                                DbError::CommitOutcomeUnknown { .. } | DbError::RecoveryRequired(_)
                            ) {
                                self.mark_invalidated(error);
                            }
                            return Err(ddl_commit.expect_err("error branch"));
                        }
                        for partition in physical_partitions {
                            if let Err(error) =
                                self.engine.inner.storage.mark_partition_dropped(partition)
                            {
                                tracing::warn!(
                                    partition,
                                    %error,
                                    "committed DROP could not unlink a physical partition"
                                );
                            }
                        }
                    } else if self.effective_autocommit() {
                        self.commit()?;
                    }
                    // A row of a batch publishes nothing: the batch publishes
                    // its total once, the same way on every path.
                    if inherited.is_none() {
                        self.core.language.row_count = match &result {
                            StatementOutput::Done(DoneOutput::Affected(n)) => {
                                i64::try_from(*n).unwrap_or(i64::MAX)
                            }
                            StatementOutput::Done(DoneOutput::Write { affected, .. }) => {
                                i64::try_from(*affected).unwrap_or(i64::MAX)
                            }
                            _ => -1,
                        };
                        if let Some(id) = self.frontend.sequence_currval.generated_id {
                            self.publish_last_insert_id(id);
                        }
                        self.core.language.warning_count = self.frontend.sequence_currval.warnings;
                    }
                    if let StatementOutput::Stream { cancel: slot, .. } = &mut result
                        && !in_block
                        && let Some(flag) = cancel.flag_arc()
                    {
                        *slot = Some(crate::prepared::CursorCancelGuard::new(
                            self.core.cancel_handle.clone(),
                            flag,
                        ));
                        slot_guard.disarm();
                    }
                    st_add(&ST_CLOSE, st_elapsed(st_exec_end));
                    if let Some((schema, rows)) = client_rows {
                        return Ok(StatementOutput::Done(DoneOutput::Rows { schema, rows }));
                    }
                    if let Statement::Query(query) = &parsed.statement {
                        retype_projected_bind_columns(
                            query,
                            &parsed.bind_layout,
                            binds,
                            &mut result,
                        );
                    }
                    return Ok(result);
                }
                Err(DbError::SerializationConflict)
                    if is_read_committed
                        && rc_retry.load(std::sync::atomic::Ordering::Acquire)
                        && attempt < MAX_READ_COMMITTED_RESTARTS =>
                {
                    if let Err(undo_error) = txn.rollback_statement_frame(frame_token) {
                        self.txn_manager.poisoned = true;
                        return Err(undo_error);
                    }
                    self.txn_manager.pending_stat_churn = if self.txn_manager.batch_scope.is_none() {
                        self.txn_manager.saved_stat_churn.take().unwrap_or(saved_churn)
                    } else {
                        saved_churn
                    };
                    self.core.refresh_read_committed(&self.engine, &mut self.txn_manager)?;
                    self.frontend.sequence_currval.warnings = warnings_before;
                    // Ids generated by the undone attempt are not reported.
                    self.frontend.sequence_currval.generated_id = None;
                    attempt += 1;
                    continue;
                }
                Err(error) => {
                    let _ = self
                        .txn_manager.txn_scope
                        .apply_event(trixdb_core::TxnEvent::StatementFailed);
                    if is_ddl {
                        self.discard_ddl_private_txn();
                        return Err(error);
                    }
                    if autocommit_active {
                        // The rollback is an entry point of its own and
                        // clears the row; this failure's row survives it.
                        let row = self.core.last_fault_row;
                        self.rollback()?;
                        self.core.last_fault_row = row;
                        return Err(error);
                    }
                    match txn.rollback_statement_frame(frame_token) {
                        Ok(()) => {
                            self.txn_manager.pending_stat_churn = if self.txn_manager.batch_scope.is_none() {
                                self.txn_manager.saved_stat_churn.take().unwrap_or(saved_churn)
                            } else {
                                saved_churn
                            };
                            return Err(error);
                        }
                        Err(undo_error) => {
                            self.txn_manager.poisoned = true;
                            return Err(undo_error);
                        }
                    }
                }
            }
        }
    }

    /// [`Self::execute_prepared`] with the binds read under `declared` types.
    /// The handle's compiled artifacts assume other types, so the statement is
    /// bound again from its parsed form.
    fn execute_prepared_as(
        &mut self,
        stmt: &crate::prepared::Prepared,
        args: &[Value],
        declared: Vec<Option<trixdb_core::DataType>>,
    ) -> Result<crate::prepared::Execution, DbError> {
        self.begin_call();
        self.forget_origin();
        self.repair_pending_statement()?;
        self.execute_prepared_declared(stmt, args, declared)
    }

    /// Execute one compiler-port owned query program against this session's
    /// pinned state. The engine owns admission, authorization hand-off,
    /// transaction/statement frames, autocommit, deferred projection and
    /// cursor lifetime; the SQL frontend only derives the rights snapshot and
    /// access-plan authorization from the session's parser-aware rights model.
    fn execute_compiled_program(
        &mut self,
        program: &Arc<trixdb_compiler_port::Program>,
        args: &[Value],
    ) -> Result<crate::prepared::Execution, DbError> {
        self.repair_pending_statement()?;
        let observer = SqlProgramObserver::new(
            #[cfg(feature = "test-support")]
            self.frontend.admission_recorder.clone(),
        );
        let authorization = CompiledProgramAuthorization {
            rights: self.effective_rights(),
            output: Arc::clone(&self.frontend.function_output),
            live: self.engine.inner.catalog.pin(),
        };
        let request = trixdb_engine::CompiledProgramRequest {
            engine: &self.engine,
            program,
            args,
            authorization: &authorization,
        };
        self.core.execute_compiled_program(
            &mut self.txn_manager,
            &mut self.frontend.sequence_currval,
            request,
            &observer,
        )
    }

    /// The checks every prepared execution shares, single or batched: the
    /// handle belongs to this engine, was compiled under this session's
    /// context and matches the catalog generation the transaction (or the next
    /// one) pins. A failing handle fails before any side effect.
    fn validate_handle(&self, stmt: &crate::prepared::Prepared) -> Result<(), DbError> {
        self.validate_handle_identity(stmt)?;
        self.validate_handle_generation(stmt)
    }

    /// Whose handle it is: this engine, compiled under this session context.
    fn validate_handle_identity(&self, stmt: &crate::prepared::Prepared) -> Result<(), DbError> {
        let bind = crate::prepared::ContextFingerprint::from_config(&self.core.language).to_bind_key();
        if let Err(error) = stmt.validate_identity(&self.engine, &bind) {
            self.core.instrumentation
                .stats
                .count(&self.core.instrumentation.stats.program_validation_failures, 1);
            return Err(error);
        }
        Ok(())
    }

    /// Whether a compiled artifact's validity proof still matches `cut`.
    fn validity_matches_cut(
        &self,
        validity: &trixdb_ir::Validity,
        cut: &crate::catalog::CatalogState,
    ) -> bool {
        let bind = crate::prepared::ContextFingerprint::from_config(&self.core.language).to_bind_key();
        validity.matches_with_objects(
            self.engine.inner.engine_id,
            &bind,
            cut.generation(),
            |object| trixdb_engine::prepared::object_version_matches(object, cut),
        )
    }

    /// Typed stale-handle error for a proof that no longer matches `cut`.
    fn stale_validity_error(
        &self,
        validity: &trixdb_ir::Validity,
        cut: &crate::catalog::CatalogState,
    ) -> Option<DbError> {
        if self.validity_matches_cut(validity, cut) {
            return None;
        }
        let bind = crate::prepared::ContextFingerprint::from_config(&self.core.language).to_bind_key();
        if !validity.bind.same_context(&bind) {
            Some(DbError::StaleStatement(
                trixdb_core::StaleReason::ContextChanged,
            ))
        } else {
            Some(DbError::StaleStatement(
                trixdb_core::StaleReason::CatalogChanged {
                    compiled: validity.catalog_generation,
                    pinned: cut.generation(),
                },
            ))
        }
    }

    /// Whether the catalog the handle was compiled against is still the one the
    /// transaction (or the next one after an RC refresh) pins, and every
    /// recorded object dependency still matches that pinned cut (G05.B).
    fn validate_handle_generation(&self, stmt: &crate::prepared::Prepared) -> Result<(), DbError> {
        let cut = if self.txn_manager.txn.is_some()
            && self.effective_isolation() == IsolationLevel::ReadCommitted
            && self.txn_manager.batch_scope.is_none()
        {
            self.engine.inner.catalog.pin()
        } else {
            self.txn_manager.pinned_catalog
                .clone()
                .unwrap_or_else(|| self.engine.inner.catalog.pin())
        };
        let bind = crate::prepared::ContextFingerprint::from_config(&self.core.language).to_bind_key();
        if let Err(error) = stmt.validate_cut(&bind, self.engine.inner.engine_id, &cut) {
            self.core.instrumentation
                .stats
                .count(&self.core.instrumentation.stats.program_validation_failures, 1);
            return Err(error);
        }
        Ok(())
    }

    /// The repair-free interior of execute_prepared. `execute_many` drives
    /// its rows through this path: repair exists for futures DROPPED between
    /// operations, and a live batch driving its own statements is precisely
    /// not that â€” re-entering repair here would destroy the batch's own
    /// undo scope while the batch is still running (E2).
    fn execute_prepared_inner(
        &mut self,
        stmt: &crate::prepared::Prepared,
        args: &[Value],
    ) -> Result<crate::prepared::Execution, DbError> {
        self.execute_prepared_declared(stmt, args, Vec::new())
    }

    /// An empty `declared` runs the handle as prepared.
    fn execute_prepared_declared(
        &mut self,
        stmt: &crate::prepared::Prepared,
        args: &[Value],
        declared: Vec<Option<trixdb_core::DataType>>,
    ) -> Result<crate::prepared::Execution, DbError> {
        self.validate_handle(stmt)?;
        let compiled = &stmt.inner;
        check_exact_bind_arity(compiled.layout.arity, args)?;
        if let Some(program) = compiled.program.clone() {
            if !declared.is_empty() {
                let sql = compiled.sql.clone();
                let typed = self.prepare_declared(&sql, declared)?;
                return self.execute_prepared_declared(&typed, args, Vec::new());
            }
            return self.execute_compiled_program(&program, args);
        }
        let parsed = compiled
            .parsed
            .as_ref()
            .ok_or_else(|| DbError::Internal("prepared handle has no executable program".into()))?;
        let mut parsed = Arc::clone(parsed);
        let declared_slot;
        let mut precompiled = Precompiled {
            usage: compiled.column_usage.clone(),
            plan: compiled.simple_plan.clone(),
            program: compiled.query_program.clone(),
            validity: Some(compiled.validity.clone()),
        };
        let write_program = if !declared.is_empty() {
            let mut declaring = parsed.as_ref().clone();
            declaring.bind_layout.declared = declared;
            parsed = Arc::new(declaring);
            precompiled.plan = None;
            precompiled.program = None;
            declared_slot = WriteProgramSlot::default();
            &declared_slot
        } else {
            &compiled.write_program
        };
        let result =
            self.execute_parsed_core_with(&compiled.sql, parsed, args, precompiled, write_program)?;
        let status = crate::prepared::SessionStatus {
            in_transaction: self.txn_manager.txn.is_some(),
            autocommit: self.effective_autocommit(),
            warning_count: self.core.language.warning_count,
        };
        let outcome = match result {
            StatementOutput::Stream {
                exec,
                schema,
                cancel,
            } => crate::prepared::Outcome::Rows(
                crate::prepared::QueryCursor::streaming(schema, exec, cancel)
                    .tracked(&self.core.cursor_registry)
                    .owned_by(self.engine.clone()),
            ),
            StatementOutput::Done(DoneOutput::Rows { schema, rows }) => {
                crate::prepared::Outcome::Rows(crate::prepared::QueryCursor::from_parts(
                    schema, rows,
                ))
            }
            StatementOutput::Done(DoneOutput::Affected(affected)) => match stmt.describe().kind {
                crate::prepared::StatementKind::Mutation
                | crate::prepared::StatementKind::MutationReturning => {
                    crate::prepared::Outcome::Mutation(crate::prepared::MutationResult {
                        affected,
                        matched: None,
                        changed: None,
                        generated_id: self.frontend.sequence_currval.generated_id.take(),
                        outputs: Vec::new(),
                    })
                }
                _ => crate::prepared::Outcome::Command,
            },
            StatementOutput::Done(DoneOutput::Write {
                affected,
                matched,
                changed,
            }) => match stmt.describe().kind {
                crate::prepared::StatementKind::Mutation
                | crate::prepared::StatementKind::MutationReturning => {
                    crate::prepared::Outcome::Mutation(crate::prepared::MutationResult {
                        affected,
                        matched,
                        changed,
                        generated_id: self.frontend.sequence_currval.generated_id.take(),
                        outputs: Vec::new(),
                    })
                }
                _ => crate::prepared::Outcome::Command,
            },
        };
        Ok(crate::prepared::Execution { outcome, status })
    }

    /// Test hook (see `batch_observer`); free in production builds.
    #[inline]
    fn notify_first_batch_write(&self, index: usize) {
        if index == 0 {
            self.note(AdmissionEvent::FirstEffect);
        }
        #[cfg(feature = "test-support")]
        if index == 0
            && let Some(observer) = &self.frontend.batch_observer
        {
            observer();
        }
        #[cfg(not(feature = "test-support"))]
        let _ = index;
    }

    /// One row of a batch that does not use the compiled insert program: the
    /// ordinary driver under the batch's admission and authorization.
    fn run_batch_row(
        &mut self,
        permit: &Permit,
        authorized: &Authorized<'_>,
        stmt: &crate::prepared::Prepared,
        args: &[Value],
    ) -> Result<BatchRow, DbError> {
        if args
            .iter()
            .any(|value| matches!(value, Value::Float64(v) if !v.is_finite()))
        {
            return Err(DbError::TypeMismatch(
                "non-finite FLOAT bind values are not supported".to_string(),
            ));
        }
        let compiled = &stmt.inner;
        let output = self.run_admitted(
            permit,
            Some(authorized),
            st_clock(),
            &compiled.sql,
            Arc::clone(
                compiled
                    .parsed
                    .as_ref()
                    .expect("mutation prepared handle has a parsed statement"),
            ),
            args,
            Precompiled {
                usage: compiled.column_usage.clone(),
                plan: compiled.simple_plan.clone(),
                program: compiled.query_program.clone(),
                validity: Some(compiled.validity.clone()),
            },
            &compiled.write_program,
        )?;
        let generated = self.frontend.sequence_currval.generated_id.take();
        self.note_rows(BatchPath::PerStatement, 1);
        let (affected, counts) = match output {
            StatementOutput::Done(DoneOutput::Affected(affected)) => (affected, None),
            StatementOutput::Done(DoneOutput::Write {
                affected,
                matched,
                changed,
            }) => (affected, matched.zip(changed)),
            _ => (0, None),
        };
        Ok(BatchRow {
            affected,
            counts,
            generated,
        })
    }

    /// What a finished batch leaves in the session: the same on every path,
    /// published once. `ROW_COUNT` is the batch's total and `LAST_INSERT_ID`
    /// the first id the batch generated.
    fn publish_batch_status(&mut self, affected: u64, first_generated: Option<u64>) {
        self.core.language.row_count = i64::try_from(affected).unwrap_or(i64::MAX);
        self.core.language.warning_count = self.frontend.sequence_currval.warnings;
        if let Some(id) = first_generated {
            self.publish_last_insert_id(id);
        }
    }

    /// Publish `LAST_INSERT_ID()` without wiping `text_cache`: dynamic session
    /// values evaluate through [`trixdb_ir::RuntimeSlot::LastInsertId`] at
    /// execution time rather than being baked into cached plans (G05.B/C).
    fn publish_last_insert_id(&mut self, id: u64) {
        self.core.language.last_insert_id = id;
    }

    /// Capture the per-execution dynamic session slot frame once at the
    /// statement boundary (G05.C, D10).
    fn capture_runtime_slots(&self) -> trixdb_ir::RuntimeSlotFrame {
        self.core.language.capture_runtime_frame()
    }

    fn execute_batch(
        &mut self,
        stmt: &crate::prepared::Prepared,
        rows: &[Vec<Value>],
        restarts: usize,
    ) -> Result<crate::prepared::MutationResult, crate::prepared::BatchFailure> {
        // Batch undo scope: one statement frame spanning all rows. Autocommit
        // is suppressed for the inner statements so nothing commits
        // mid-batch; the batch commits once at the end when autocommit is
        // effective.
        let autocommit = self.effective_autocommit();
        self.frontend.sequence_currval.generated_id = None;
        self.frontend.sequence_currval.warnings = 0;
        let fail = |error| crate::prepared::BatchFailure::new(0, error);
        // Admission precedes the transaction: a refused batch opens nothing.
        let effects = stmt
            .inner
            .program
            .as_ref()
            .map(|program| program.effects)
            .unwrap_or_else(|| {
                stmt.inner
                    .parsed
                    .as_ref()
                    .expect("mutation prepared handle has a parsed statement")
                    .effects()
            });
        let permit = self.admit(effects).map_err(fail)?;
        // The namespace registers exactly as the per-statement driver does it:
        // before the cut for the embedded owner, after authorization for a
        // restricted user.
        if !self.restricted() {
            self.register_namespace(&permit).map_err(fail)?;
        }
        let read_committed = self.effective_isolation() == IsolationLevel::ReadCommitted;
        let had_txn = self.txn_manager.txn.is_some();
        self.ensure_txn().map_err(fail)?;
        if had_txn && read_committed {
            self.core.refresh_read_committed(&self.engine, &mut self.txn_manager).map_err(fail)?;
        }
        if self.txn_manager.txn_scope.is_idle() {
            self.enter_implicit_scope();
        }
        let suppress_batch_undo =
            !had_txn && autocommit && !read_committed && self.core.temp_rows.is_empty();
        if suppress_batch_undo {
            self.txn_manager.txn
                .as_mut()
                .expect("transaction ensured")
                .set_suppress_statement_undo(true);
        }
        let batch_frame = self
            .txn_manager.txn
            .as_mut()
            .expect("transaction ensured")
            .push_statement_frame();
        self.txn_manager.pending_statement_frame = None;
        self.txn_manager.batch_scope = Some(batch_frame);
        let saved_batch_churn = self.txn_manager.pending_stat_churn.clone();
        self.txn_manager.saved_stat_churn = Some(saved_batch_churn.clone());
        let mut affected_total = 0u64;
        // Matched and changed totals, for statements that report them.
        let mut counts_total: Option<(u64, u64)> = None;
        let mut first_generated: Option<u64> = None;
        let mut failure: Option<crate::prepared::BatchFailure> = None;
        // The same handle checks as a single execution, then one privilege
        // check for the batch's catalog cut. Both execution paths below run
        // under it, so a concurrent revoke gives the same result on either.
        // Staleness is judged after authorization, as it always was for
        // batches: a REVOKE makes every handle stale, and the revoked user
        // must be told it lost access, not that its handle is old.
        if let Err(error) = self.validate_handle_identity(stmt) {
            failure = Some(fail(error));
        }
        let pinned = self
            .txn_manager.pinned_catalog
            .clone()
            .unwrap_or_else(|| self.engine.inner.catalog.pin());
        let authorized = if failure.is_none() {
            let parsed = stmt
                .inner
                .parsed
                .as_ref()
                .expect("mutation prepared handle has a parsed statement");
            match self.authorize(&permit, &pinned, parsed) {
                Ok(token) => match self.validate_handle_generation(stmt) {
                    Ok(()) => Some(token),
                    Err(error) => {
                        failure = Some(fail(error));
                        None
                    }
                },
                Err(error) => {
                    failure = Some(fail(error));
                    None
                }
            }
        } else {
            None
        };
        if authorized.is_some()
            && self.restricted()
            && let Err(error) = self.register_namespace(&permit)
        {
            failure = Some(fail(error));
        }
        if failure.is_none()
            && let Some(authorized) = &authorized
        {
            // E9d fast path: a single-row VALUES insert drives the whole batch
            // through one compiled program: table resolution, target columns
            // and default expressions compile once, and rows share one
            // statement scope instead of a full prepared dispatch per row.
            // Eligibility is exact; every other shape falls back to per-row
            // dispatch.
            let parsed = stmt
                .inner
                .parsed
                .as_ref()
                .expect("mutation prepared handle has a parsed statement");
            let insert_ast = match &parsed.statement {
                Statement::Insert(insert)
                    if batch_insert_eligible(insert)
                        && insert.returning.is_none()
                        && !insert_target_triggered(&pinned, &self.core.language, insert) =>
                {
                    Some(insert.clone())
                }
                _ => None,
            };
            if let Some(insert) = insert_ast {
                let layout = stmt.inner.layout.clone();
                match self.drive_insert_batch(
                    &permit,
                    authorized,
                    parsed,
                    &insert,
                    rows,
                    &layout,
                    &mut first_generated,
                ) {
                    // Plain inserts: every row is matched and changed.
                    Ok(affected) => {
                        affected_total = affected;
                        counts_total = Some((affected, affected));
                    }
                    Err(batch_failure) => failure = Some(batch_failure),
                }
            } else {
                for (index, args) in rows.iter().enumerate() {
                    // Executor fairness across long batches (G): each row is
                    // one statement generation, so cancellation is observed
                    // inside the row in flight when the break lands, but the
                    // loop itself must yield or the wire task never gets to
                    // read the break packet off the socket in the first place.
                    if index % 256 == 0 && index != 0 {
                        std::thread::yield_now();
                    }
                    match self.run_batch_row(&permit, authorized, stmt, args) {
                        Ok(row) => {
                            affected_total = affected_total.saturating_add(row.affected);
                            if let Some((matched, changed)) = row.counts {
                                let total = counts_total.get_or_insert((0, 0));
                                total.0 = total.0.saturating_add(matched);
                                total.1 = total.1.saturating_add(changed);
                            }
                            if first_generated.is_none() {
                                first_generated = row.generated;
                            }
                            self.notify_first_batch_write(index);
                        }
                        Err(error) => {
                            failure = Some(crate::prepared::BatchFailure::new(index, error));
                            break;
                        }
                    }
                }
            }
        }
        self.txn_manager.batch_scope = None;
        let txn = self.txn_manager.txn.as_mut().expect("transaction ensured");
        txn.set_suppress_statement_undo(false);
        if read_committed && failure.is_none() {
            match lock_new_writes(txn, &self.engine.inner, batch_frame) {
                Ok(false) => {}
                Ok(true) if restarts < MAX_READ_COMMITTED_RESTARTS => {
                    if let Err(error) = txn.rollback_statement_frame(batch_frame) {
                        self.txn_manager.poisoned = true;
                        return Err(fail(error));
                    }
                    self.txn_manager.pending_stat_churn =
                        self.txn_manager.saved_stat_churn.take().unwrap_or(saved_batch_churn);
                    self.discard_opened_transaction(!had_txn);
                    return self.execute_batch(stmt, rows, restarts + 1);
                }
                Ok(true) => failure = Some(fail(DbError::SerializationConflict)),
                Err(error) => failure = Some(fail(error)),
            }
        }
        match failure {
            Some(failure) => {
                if !suppress_batch_undo
                    && let Err(undo_error) = txn.rollback_statement_frame(batch_frame)
                {
                    self.txn_manager.poisoned = true;
                    return Err(crate::prepared::BatchFailure {
                        row: failure.row,
                        error: undo_error,
                        committed_rows: 0,
                    });
                }
                self.txn_manager.pending_stat_churn = self.txn_manager.saved_stat_churn.take().unwrap_or(saved_batch_churn);
                // Rolling back the batch frame leaves the transaction empty; one
                // this batch opened has no reason to exist, whether or not
                // autocommit is on. A transaction that was open before the
                // batch keeps its work.
                self.discard_opened_transaction(!had_txn);
                Err(failure)
            }
            None => {
                if let Err(error) = txn.commit_statement_frame(batch_frame) {
                    self.txn_manager.poisoned = true;
                    return Err(crate::prepared::BatchFailure::new(0, error));
                }
                self.txn_manager.saved_stat_churn = None;
                self.note(AdmissionEvent::Executed);
                self.publish_batch_status(affected_total, first_generated);
                if autocommit && let Err(error) = self.commit() {
                    return Err(crate::prepared::BatchFailure::new(0, error));
                }
                Ok(crate::prepared::MutationResult {
                    affected: affected_total,
                    // Paths that count neither wrote only new rows.
                    matched: Some(counts_total.map_or(affected_total, |counts| counts.0)),
                    changed: Some(counts_total.map_or(affected_total, |counts| counts.1)),
                    generated_id: first_generated,
                    outputs: Vec::new(),
                })
            }
        }
    }

    /// E9d batch driver: compile the insert program once, allocate hidden
    /// rowids in one block, then bind, evaluate and write each input row
    /// inside the caller's batch statement frame. The first failing row
    /// stops the batch with its exact index; undo of every earlier row is
    /// the caller's batch-frame rollback, matching per-row dispatch exactly.
    #[allow(clippy::too_many_arguments)]
    fn drive_insert_batch(
        &mut self,
        permit: &Permit,
        authorized: &Authorized<'_>,
        parsed: &ParsedStatement,
        insert: &sqlparser::ast::Insert,
        rows: &[Vec<Value>],
        layout: &trixdb_frontend_support::bind::BindLayout,
        first_generated: &mut Option<u64>,
    ) -> Result<u64, crate::prepared::BatchFailure> {
        // The handle was validated and the batch authorized for this cut by
        // `execute_batch`; those per-statement constants cover every row. If
        // the transaction's cut has moved since, the batch is authorized again
        // on the cut it runs on instead of failing.
        let pinned = self
            .txn_manager.pinned_catalog
            .clone()
            .unwrap_or_else(|| self.engine.inner.catalog.pin());
        if !authorized.covers(&pinned) {
            self.authorize(permit, &pinned, parsed)
                .map_err(|error| crate::prepared::BatchFailure::new(0, error))?;
        }
        let program = (|| {
            let lowering = crate::frontend_compiler::dml::InsertLowering::new(insert);
            let target = lowering.lower_target_plan(&pinned, &self.core.language)?;
            crate::dml::InsertProgram::compile_target(
                &pinned,
                &self.core.language,
                &target,
                self.frontend.function_output.as_ref(),
                self.engine.inner.compiler.as_ref(),
            )
        })()
        .map_err(|error| crate::prepared::BatchFailure::new(0, error))?;
        // Hidden rowids allocate in one block for the whole batch, exactly as
        // a multi-row VALUES statement allocates once per statement.
        let first_rowid = if program.needs_rowid && !rows.is_empty() {
            Some(
                crate::catalog::allocate_table_rowids(
                    &self.engine.inner.storage,
                    program.table.id,
                    u64::try_from(rows.len()).map_err(|_| crate::prepared::BatchFailure {
                        row: 0,
                        error: DbError::Internal("insert row count overflow".into()),
                        committed_rows: 0,
                    })?,
                )
                .map_err(|error| crate::prepared::BatchFailure::new(0, error))?,
            )
        } else {
            None
        };
        let (cancel, _slot_guard) = self
            .open_statement_cancel()
            .map_err(|error| crate::prepared::BatchFailure::new(0, error))?;
        let has_sequence = insert_values_has_sequence(insert);
        if !has_sequence
            && let Some(batch_cells) = compile_batch_insert_cells(
                insert,
                program.target_columns.len(),
                &self.core.language,
                layout,
            )
        {
            use crate::dml::InputCell;
            let mut constraints = crate::constraints::Statement::new(
                &pinned,
                &program.table,
                self.frontend.function_output.as_ref(),
                self.engine.inner.compiler.as_ref(),
            )
            .map_err(|error| crate::prepared::BatchFailure::new(0, error))?;
            let has_partitions = program.table.partition.is_some();
            let empty_as_null = self.core.language.empty_string_as_null;
            let mut input: Vec<InputCell> = Vec::with_capacity(batch_cells.len());
            let mut assign_buf: Vec<InputCell> = Vec::new();
            let mut row_buf: Vec<Value> = Vec::new();
            let mut write_scratch = crate::rowstore::WriteScratch::default();
            let mut affected = 0u64;
            for (index, args) in rows.iter().enumerate() {
                if index % 256 == 0 {
                    cancel
                        .check()
                        .map_err(|error| crate::prepared::BatchFailure::new(index, error))?;
                    if index != 0 {
                        std::thread::yield_now();
                    }
                }
                let row_result = (|| {
                    if args
                        .iter()
                        .any(|value| matches!(value, Value::Float64(v) if !v.is_finite()))
                    {
                        return Err(DbError::TypeMismatch(
                            "non-finite FLOAT bind values are not supported".to_string(),
                        ));
                    }
                    input.clear();
                    for cell in &batch_cells {
                        match cell {
                            BatchInsertCell::DefaultKeyword => {
                                input.push(InputCell::DefaultKeyword);
                            }
                            BatchInsertCell::Static(val) => {
                                input.push(InputCell::Supplied(val.clone()));
                            }
                            BatchInsertCell::BindSlot(slot) => {
                                let Some(val) = args.get(*slot) else {
                                    return Err(DbError::TypeMismatch(format!(
                                        "bind slot {slot} requires value, but only {} values were supplied",
                                        args.len()
                                    )));
                                };
                                let normalized = match val {
                                    Value::Varchar(s) if empty_as_null && s.is_empty() => {
                                        Value::Null
                                    }
                                    other => other.clone(),
                                };
                                input.push(InputCell::Supplied(normalized));
                            }
                        }
                    }
                    let rowid = first_rowid
                        .map(|first| {
                            first
                                .checked_add(
                                    i64::try_from(index).expect("batch row index fits i64"),
                                )
                                .ok_or_else(|| DbError::Internal("rowid counter overflow".into()))
                        })
                        .transpose()?;
                    program.prepare_row_into(
                        &self.engine.inner.storage,
                        &pinned,
                        &input,
                        rowid,
                        &mut self.frontend.sequence_currval,
                        &mut assign_buf,
                        &mut row_buf,
                    )?;
                    let txn = self.txn_manager.txn.as_mut().expect("batch transaction ensured");
                    crate::dml::insert_row_effects_parts(
                        txn,
                        &self.engine.inner.storage,
                        &pinned,
                        self.engine.inner.catalog.as_ref(),
                        &program.table,
                        &row_buf,
                        false,
                        0,
                        None,
                        &mut constraints,
                        Some(&mut write_scratch),
                    )?;
                    constraints.verify_written(txn)
                })();
                match row_result {
                    Ok(()) => {
                        affected += 1;
                        if first_generated.is_none() {
                            *first_generated = self.frontend.sequence_currval.generated_id.take();
                        }
                        self.note_rows(BatchPath::CompiledCells, 1);
                        self.notify_first_batch_write(index);
                    }
                    Err(error) => {
                        return Err(crate::prepared::BatchFailure::new(index, error));
                    }
                }
                if has_partitions {
                    self.merge_additive_partitions();
                }
            }
            if affected > 0 {
                *self.txn_manager.pending_stat_churn.entry(program.table.id).or_default() += affected;
            }
            return Ok(affected);
        }
        let mut constraints = crate::constraints::Statement::new(
            &pinned,
            &program.table,
            self.frontend.function_output.as_ref(),
            self.engine.inner.compiler.as_ref(),
        )
        .map_err(|error| crate::prepared::BatchFailure::new(0, error))?;
        let mut affected = 0u64;
        for (index, args) in rows.iter().enumerate() {
            // Cancellation + executor fairness at the batch level (G): the
            // batch is one cancellation scope â€” a client break mid-batch
            // aborts the batch, and long batches yield so the wire task
            // racing the break can observe it at all. The token was always
            // installed for this purpose; wiring it is the fix.
            if index % 256 == 0 {
                cancel
                    .check()
                    .map_err(|error| crate::prepared::BatchFailure::new(index, error))?;
                if index != 0 {
                    std::thread::yield_now();
                }
            }
            let row_result = self
                .drive_insert_batch_row(
                    insert,
                    &program,
                    &pinned,
                    args,
                    layout,
                    first_rowid,
                    index,
                    has_sequence,
                    &mut constraints,
                )
                // Each row of an array insert is its own statement.
                .and_then(|()| {
                    let txn = self.txn_manager.txn.as_mut().expect("batch transaction ensured");
                    constraints.verify_written(txn)
                });
            match row_result {
                Ok(()) => {
                    affected += 1;
                    if first_generated.is_none() {
                        *first_generated = self.frontend.sequence_currval.generated_id.take();
                    }
                    self.note_rows(BatchPath::CompiledProgram, 1);
                    self.notify_first_batch_write(index);
                }
                Err(error) => {
                    return Err(crate::prepared::BatchFailure::new(index, error));
                }
            }
            // Interval partitions created lazily by this row fold into the
            // transaction pin before the next row resolves its target.
            self.merge_additive_partitions();
        }
        if affected > 0 {
            *self.txn_manager.pending_stat_churn.entry(program.table.id).or_default() += affected;
        }
        Ok(affected)
    }

    #[allow(clippy::too_many_arguments)]
    fn drive_insert_batch_row(
        &mut self,
        insert: &sqlparser::ast::Insert,
        program: &crate::dml::InsertProgram,
        pinned: &std::sync::Arc<crate::catalog::CatalogState>,
        args: &[Value],
        layout: &trixdb_frontend_support::bind::BindLayout,
        first_rowid: Option<i64>,
        index: usize,
        has_sequence: bool,
        constraints: &mut crate::constraints::Statement<'_>,
    ) -> Result<(), DbError> {
        use crate::dml::InputCell;
        let Some(source) = &insert.source else {
            return Err(DbError::Syntax("INSERT requires a source query".into()));
        };
        let sqlparser::ast::SetExpr::Values(values) = source.body.as_ref() else {
            return Err(DbError::Unsupported(
                "batch fast path requires INSERT VALUES".into(),
            ));
        };
        let ast_row = &values.rows[0];
        if ast_row.content.len() != program.target_columns.len() {
            return Err(DbError::TypeMismatch(format!(
                "INSERT row has {} values but target expects {}",
                ast_row.content.len(),
                program.target_columns.len()
            )));
        }
        // The bind-boundary validations of the ordinary dispatch apply per
        // row: non-finite floats can never enter storage, keys or
        // comparisons.
        if args
            .iter()
            .any(|value| matches!(value, Value::Float64(v) if !v.is_finite()))
        {
            return Err(DbError::TypeMismatch(
                "non-finite FLOAT bind values are not supported".to_string(),
            ));
        }
        // Bind this row's values into the shared AST shape, then evaluate at
        // the row boundary. Sequence identities resolve once per row here â€”
        // binding rebuilds the tree per row â€” and allocation still happens
        // exactly once per row in first-use order (Q2.2).
        let mut binder = trixdb_frontend_support::expr_bind::Binder::new(args, &self.core.language, crate::dialect::frontend_ops_static(self.core.language.dialect), layout);
        binder.allow_sequence_refs = true;
        let empty_scope = trixdb_ir::Scope::default();
        let mut cells: Vec<Option<trixdb_ir::expr::BoundExpr>> =
            Vec::with_capacity(ast_row.content.len());
        for expr in &ast_row.content {
            if let sqlparser::ast::Expr::Identifier(ident) = expr
                && ident.quote_style.is_none()
                && ident.value.eq_ignore_ascii_case("DEFAULT")
            {
                cells.push(None);
                continue;
            }
            cells.push(Some(binder.bind(expr, &empty_scope)?));
        }
        let bound: Vec<trixdb_ir::expr::BoundExpr> =
            cells.iter().filter_map(|cell| cell.clone()).collect();
        let bound = if has_sequence {
            trixdb_executor::seqproj::resolve_dml_sequence_refs(bound, pinned)?
        } else {
            bound
        };
        let materialized = trixdb_executor::seqproj::allocate_for_row_exprs(
            &self.engine.inner.storage,
            pinned,
            &bound,
            &mut self.frontend.sequence_currval,
        )?;
        let mut expr_iter = materialized.iter();
        let empty_row = Row::new(Vec::new());
        let mut input = Vec::with_capacity(ast_row.content.len());
        for cell in &cells {
            match cell {
                None => input.push(InputCell::DefaultKeyword),
                Some(_) => {
                    let expr = expr_iter.next().expect("one materialized per expr");
                    input.push(InputCell::Supplied(expr.eval(&empty_row)?));
                }
            }
        }
        let rowid = first_rowid
            .map(|first| {
                first
                    .checked_add(i64::try_from(index).expect("batch row index fits i64"))
                    .ok_or_else(|| DbError::Internal("rowid counter overflow".into()))
            })
            .transpose()?;
        let row = program.prepare_row(
            &self.engine.inner.storage,
            pinned,
            &input,
            rowid,
            &mut self.frontend.sequence_currval,
        )?;
        let txn = self.txn_manager.txn.as_mut().expect("batch transaction ensured");
        crate::dml::insert_row_effects_parts(
            txn,
            &self.engine.inner.storage,
            pinned,
            self.engine.inner.catalog.as_ref(),
            &program.table,
            &row,
            false,
            0,
            None,
            constraints,
            None,
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_statement(
        env: &StatementEnv<'_>,
        authorized: &Authorized<'_>,
        txn: &mut Transaction,
        sequence_currval: &mut trixdb_executor::seqproj::SequenceCurrval,
        parsed: &ParsedStatement,
        binds: &[Value],
        write_program: &WriteProgramSlot,
        prepared_query: PreparedQuery<'_>,
        stat_churn_out: &mut Vec<(u32, u64)>,
    ) -> Result<(StatementOutput, Vec<u64>), DbError> {
        // Names resolve in the schema of the frame the statement runs in (the
        // owner's inside a definer unit), whatever host issued it.
        let scoped_config = authorized.rights().scoped_config(env.config);
        let scoped_env;
        let env = match &scoped_config {
            std::borrow::Cow::Owned(config) => {
                scoped_env = env.with_config(config);
                &scoped_env
            }
            std::borrow::Cow::Borrowed(_) => env,
        };
        let engine = env.engine;
        let config = env.config;
        let catalog_state = env.catalog;
        // Execution requires the token of the cut it runs on.
        if !authorized.covers(catalog_state) {
            return Err(DbError::StaleStatement(
                trixdb_core::StaleReason::CutMismatch,
            ));
        }
        // Statement-level read consistency (P3.1.3): scan operators read one
        // frozen position captured at statement start; the capture is lazy per
        // branch so the simple OLTP fast path (which scans directly) does not
        // pay for it. Writes the statement itself performs never feed back
        // into its scans.
        let triggers = SessionTriggers { env, authorized };
        // Taken, so that statements triggers run do not add to it.
        let returned = env
            .nested
            .borrow_mut()
            .returning
            .take()
            .map(std::cell::RefCell::new);
        let returned_schema = std::cell::RefCell::new(Vec::new());
        let dml_host = crate::subquery_runner::EngineDmlHost::new(authorized.context());
        let write_env = crate::dml::WriteEnv {
            storage: &engine.inner.storage,
            catalog: catalog_state,
            live_catalog: engine.inner.catalog.as_ref(),
            cancel: env.cancel.clone(),
            read_committed: env.read_committed,
            snapshot_seq: env.snapshot_seq,
            retry_flag: Some(env.rc_retry.as_ref()),
            triggers: Some(&triggers),
            fault_row: (env.trigger_depth.get() == 0).then_some(&env.fault_row),
            services: &dml_host,
            compiler: engine.inner.compiler.as_ref(),
            engine_id: engine.inner.engine_id,
            slots: env.slots,
            returning: returned.as_ref(),
            returning_schema: &returned_schema,
        };
        match parsed.extension.as_deref() {
            Some(StatementExtension::Ddl(command)) => {
                let physical_partitions = crate::ddl::execute_oracle_ddl_command(
                    txn,
                    &engine.inner.storage,
                    catalog_state,
                    config,
                    command,
                    &parsed.original_sql,
                    engine.inner.compiler.as_ref(),
                )?;
                return Ok((
                    StatementOutput::Done(DoneOutput::Affected(0)),
                    physical_partitions,
                ));
            }
            Some(StatementExtension::InsertAll) => {
                let insert_all =
                    crate::frontend_compiler::dml::insert_all_source(&parsed.original_sql)?;
                let (churn, affected) = crate::dml::try_execute_insert_all(
                    txn,
                    &write_env,
                    config,
                    binds,
                    &parsed.bind_layout,
                    insert_all.as_deref(),
                    sequence_currval,
                )?
                .ok_or_else(|| DbError::Internal("multitable insert expected".into()))?;
                stat_churn_out.extend(churn);
                return Ok((
                    StatementOutput::Done(DoneOutput::Write {
                        affected,
                        matched: Some(affected),
                        changed: Some(affected),
                    }),
                    Vec::new(),
                ));
            }
            None => {}
        }
        match &parsed.statement {
            // MySQL SHOW meta-grammar (architecture invariant 3, dialect
            // frontend): executes over canonical catalog state through the
            // MySQL system provider module. Oracle sessions never reach
            // this â€” sqlparser's Oracle dialect does not even produce these
            // statement shapes, and the gate is explicit regardless.
            Statement::ShowTables { .. }
            | Statement::ShowColumns { .. }
            | Statement::ShowCreate { .. }
                if config.semantics().session_commands =>
            {
                let scan_ctx = crate::sysrel::ScanContext {
                    catalog: catalog_state,
                    txn,
                    session: config,
                    catalog_pin: Some(env.catalog_pin.clone()),
                    cancel: env.cancel.clone(),
                    rights: authorized.context(),
                };
                let (schema, rows) = crate::sysrel::with_host(&scan_ctx, |host| {
                    trixdb_dialect_mysql::dictionary::execute_show(
                        &parsed.statement,
                        catalog_state,
                        host,
                    )
                })?;
                Ok((
                    StatementOutput::Done(DoneOutput::Rows { schema, rows }),
                    Vec::new(),
                ))
            }
            Statement::Query(query) => {
                let instr = prepared_query.instr;
                if let Some(plan) = prepared_query.simple_plan.as_ref()
                    && query.locks.is_empty()
                    && !instr.controls.generic_only
                    && !instr.controls.force_base_scan
                    && let Some(fast) = execute_txn(
                        plan,
                        txn,
                        catalog_state,
                        config,
                        binds,
                        Some(instr),
                        &env.cancel,
                    )?
                {
                    instr.stats.count(&instr.stats.simple_selects, 1);
                    return Ok((
                        match fast {
                            DirectOutput::Rows(schema, rows) => {
                                StatementOutput::Done(DoneOutput::Rows { schema, rows })
                            }
                            DirectOutput::Stream(exec, schema) => StatementOutput::Stream {
                                exec,
                                schema,
                                cancel: None,
                            },
                        },
                        Vec::new(),
                    ));
                }
                instr.stats.count(&instr.stats.generic_selects, 1);
                let has_locks = !query.locks.is_empty();
                let lock_handle = if has_locks {
                    Some(txn.lock_handle())
                } else {
                    None
                };
                let for_update = lock_handle.as_ref().map(|handle| {
                    let own_write_keys = if txn.is_empty() {
                        std::sync::Arc::new(std::collections::HashSet::new())
                    } else {
                        std::sync::Arc::new(
                            txn.context()
                                .write_buf
                                .iter()
                                .flat_map(|(pid, m)| m.keys().map(move |k| (*pid, k.clone())))
                                .collect(),
                        )
                    };
                    trixdb_executor::ForUpdateRuntime {
                        wait_secs: parsed.for_update_wait,
                        lock_handle: handle.clone(),
                        snapshot_seq: env.snapshot_seq,
                        storage: engine.inner.storage.clone(),
                        retry_flag: std::sync::Arc::clone(&env.rc_retry),
                        own_write_keys,
                    }
                });
                let frozen = std::sync::Arc::new(trixdb_storage::FrozenReadView::capture(txn));
                let ctx = ReadContext {
                    txn,
                    frozen: &frozen,
                    catalog: catalog_state,
                    config,
                    binds,
                    layout: &parsed.bind_layout,
                    partition_trace: None,
                    explain_only: false,
                    view_path: &[],
                    instr: Some(std::sync::Arc::clone(instr)),
                    cancel: env.cancel.clone(),
                    subquery_outer: None,
                    outer_used_out: None,
                    storage: Some(env.engine.inner.storage.clone()),
                    catalog_pin: Some(env.catalog_pin.clone()),
                    pending_stat_churn: Some(env.pending_stat_churn),
                    for_update,
                    cte_rows: &[],
                    rights: authorized.context(),
                    slots: Some(env.slots),
                    virtual_relation: crate::sysrel::open_relation,
                    subquery_runner: crate::subquery_runner::build_subquery_runner,
                };
                if let Some(handle) = lock_handle {
                    let drain_res: Result<StatementOutput, DbError> = (|| {
                        let planned = prepared_query.plan(query, &ctx)?;
                        let trixdb_executor::PlannedQuery { exec, deferred } = planned;
                        if let Some(deferred) = deferred {
                            let (_, input_rows) = collect(exec)?;
                            let rows = trixdb_executor::seqproj::evaluate_deferred_projection(
                                &engine.inner.storage,
                                catalog_state,
                                &deferred,
                                input_rows,
                                sequence_currval,
                            )?;
                            Ok(StatementOutput::Done(DoneOutput::Rows {
                                schema: deferred.schema.clone(),
                                rows,
                            }))
                        } else {
                            let (schema, rows) = collect(exec)?;
                            Ok(StatementOutput::Done(DoneOutput::Rows { schema, rows }))
                        }
                    })();
                    return match drain_res {
                        Ok(out) => {
                            txn.adopt_locks(&handle);
                            Ok((out, Vec::new()))
                        }
                        Err(error) => {
                            handle.rollback_acquired();
                            Err(error)
                        }
                    };
                }
                let planned = prepared_query.plan(query, &ctx)?;
                let trixdb_executor::PlannedQuery { exec, deferred } = planned;
                if let Some(deferred) = deferred {
                    // Sequence-projection queries allocate values across the
                    // whole input before projecting; they stay materialized.
                    let (_, input_rows) = collect(exec)?;
                    let rows = trixdb_executor::seqproj::evaluate_deferred_projection(
                        &engine.inner.storage,
                        catalog_state,
                        &deferred,
                        input_rows,
                        sequence_currval,
                    )?;
                    return Ok((
                        StatementOutput::Done(DoneOutput::Rows {
                            schema: deferred.schema.clone(),
                            rows,
                        }),
                        Vec::new(),
                    ));
                }
                // Plain planned queries stream (P3.1.3): the operator tree
                // owns its frozen read position and escapes into the cursor.
                let schema = exec.schema().to_vec();
                Ok((
                    StatementOutput::Stream {
                        exec,
                        schema,
                        cancel: None,
                    },
                    Vec::new(),
                ))
            }
            Statement::Explain {
                describe_alias: _,
                analyze,
                verbose,
                query_plan: _,
                estimate,
                statement,
                format,
                options,
            } => {
                if *estimate || options.is_some() {
                    return Err(DbError::Unsupported(
                        "EXPLAIN ESTIMATE and utility options are not supported".into(),
                    ));
                }
                let format = match format.as_ref() {
                    None => ExplainOutputFormat::Text,
                    Some(sqlparser::ast::AnalyzeFormatKind::Keyword(
                        sqlparser::ast::AnalyzeFormat::TEXT,
                    ))
                    | Some(sqlparser::ast::AnalyzeFormatKind::Assignment(
                        sqlparser::ast::AnalyzeFormat::TEXT,
                    ))
                    | Some(sqlparser::ast::AnalyzeFormatKind::Keyword(
                        sqlparser::ast::AnalyzeFormat::TRADITIONAL,
                    ))
                    | Some(sqlparser::ast::AnalyzeFormatKind::Assignment(
                        sqlparser::ast::AnalyzeFormat::TRADITIONAL,
                    ))
                    | Some(sqlparser::ast::AnalyzeFormatKind::Keyword(
                        sqlparser::ast::AnalyzeFormat::TREE,
                    ))
                    | Some(sqlparser::ast::AnalyzeFormatKind::Assignment(
                        sqlparser::ast::AnalyzeFormat::TREE,
                    )) => ExplainOutputFormat::Text,
                    Some(sqlparser::ast::AnalyzeFormatKind::Keyword(
                        sqlparser::ast::AnalyzeFormat::JSON,
                    ))
                    | Some(sqlparser::ast::AnalyzeFormatKind::Assignment(
                        sqlparser::ast::AnalyzeFormat::JSON,
                    )) => ExplainOutputFormat::Json,
                    Some(other) => {
                        return Err(DbError::Unsupported(format!(
                            "EXPLAIN format {other} is not supported"
                        )));
                    }
                };
                let Statement::Query(query) = statement.as_ref() else {
                    return Err(DbError::Unsupported(
                        "EXPLAIN currently supports SELECT queries".into(),
                    ));
                };
                let before = prepared_query.instr.stats.snapshot();
                #[cfg(not(target_arch = "wasm32"))]
                let started = std::time::Instant::now();
                let trace = std::sync::Mutex::new(Vec::new());
                let mut actual_rows = None;
                {
                    let frozen = std::sync::Arc::new(trixdb_storage::FrozenReadView::capture(txn));
                    let ctx = ReadContext {
                        txn,
                        frozen: &frozen,
                        catalog: catalog_state,
                        config,
                        binds,
                        layout: &parsed.bind_layout,
                        partition_trace: Some(&trace),
                        explain_only: !*analyze,
                        view_path: &[],
                        instr: Some(std::sync::Arc::clone(prepared_query.instr)),
                        cancel: env.cancel.clone(),
                        subquery_outer: None,
                        outer_used_out: None,
                        storage: Some(env.engine.inner.storage.clone()),
                        catalog_pin: Some(env.catalog_pin.clone()),
                        pending_stat_churn: Some(env.pending_stat_churn),
                        for_update: None,
                        cte_rows: &[],
                        rights: authorized.context(),
                        slots: Some(env.slots),
                        virtual_relation: crate::sysrel::open_relation,
                        subquery_runner: crate::subquery_runner::build_subquery_runner,
                    };
                    if *analyze {
                        if !query.locks.is_empty() {
                            return Err(DbError::Unsupported(
                                "EXPLAIN ANALYZE does not execute locking reads".into(),
                            ));
                        }
                        let planned = plan_query(query, &ctx)?;
                        if planned.deferred.is_some() {
                            return Err(DbError::Unsupported(
                                "EXPLAIN ANALYZE cannot run sequence-allocating projections".into(),
                            ));
                        }
                        let (_, rows) = collect(planned.exec)?;
                        actual_rows = Some(rows.len());
                    } else {
                        // Build and validate the ordinary physical plan, including
                        // access-path selection and pruning, but do not pull rows.
                        drop(plan_query(query, &ctx)?);
                    }
                }
                #[cfg(not(target_arch = "wasm32"))]
                let elapsed_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
                #[cfg(target_arch = "wasm32")]
                let elapsed_us = 0;
                let after = prepared_query.instr.stats.snapshot();
                let trace = trace
                    .into_inner()
                    .unwrap_or_else(|error| error.into_inner());
                let text = if matches!(format, ExplainOutputFormat::Json) {
                    explain_json(
                        statement,
                        trace,
                        *analyze,
                        *verbose,
                        actual_rows,
                        elapsed_us,
                        before,
                        after,
                    )
                } else {
                    let mut lines = vec!["TRIXDB QUERY PLAN v1".to_string()];
                    if *verbose {
                        lines.push(format!("STATEMENT {}", statement));
                    }
                    if trace.is_empty() {
                        lines.push("NO PHYSICAL TABLE SCAN".to_string());
                    }
                    for scan in trace {
                        let names = if scan.selected_partition_names.is_empty() {
                            "<none>".to_string()
                        } else {
                            scan.selected_partition_names.join(",")
                        };
                        let estimate = match scan.estimated_rows {
                            Some(rows) => format!(
                                " estimated_rows={} estimated_bytes={} stats_generation={} sample_seed={} confidence_bps={}",
                                rows,
                                scan.estimated_bytes.unwrap_or(0),
                                scan.statistics_generation
                                    .map(|value| value.to_string())
                                    .unwrap_or_else(|| "unavailable".to_string()),
                                scan.statistics_sample_seed
                                    .map(|value| value.to_string())
                                    .unwrap_or_else(|| "unavailable".to_string()),
                                scan.statistics_confidence_bps
                                    .map(|value| value.to_string())
                                    .unwrap_or_else(|| "unavailable".to_string()),
                            ),
                            None => " estimated_rows=unavailable".to_string(),
                        };
                        lines.push(format!(
                            "PARTITION SCAN table={}.{} selected_partitions={} total_partitions={} partitions={}{}",
                            scan.schema,
                            scan.table,
                            scan.selected_partitions,
                            scan.total_partitions,
                            names,
                            estimate
                        ));
                    }
                    lines.push(format!(
                        "ACTUAL rows={} elapsed_us={}",
                        actual_rows
                            .map(|rows| rows.to_string())
                            .unwrap_or_else(|| "not_executed".to_string()),
                        elapsed_us
                    ));
                    let delta = |a: u64, b: u64| b.saturating_sub(a);
                    lines.push(format!(
                        "COUNTERS point_scans={} index_scans={} covering_index_scans={} full_scans={} scan_visit_calls={} partitions_pruned={} rows={} fallbacks={}",
                        delta(before.point_scans, after.point_scans),
                        delta(before.index_scans, after.index_scans),
                        delta(before.covering_index_scans, after.covering_index_scans),
                        delta(before.full_scans, after.full_scans),
                        delta(before.scan_visit_calls, after.scan_visit_calls),
                        delta(before.partitions_pruned, after.partitions_pruned),
                        actual_rows.unwrap_or(0),
                        delta(before.program_fallbacks, after.program_fallbacks),
                    ));
                    lines.join("\n")
                };
                let rows = vec![Row::new(vec![Value::Varchar(text)])];
                Ok((
                    StatementOutput::Done(DoneOutput::Rows {
                        schema: vec![ColumnMeta::new(
                            "PLAN_OUTPUT",
                            DataType::Varchar {
                                max_len: Some(DataType::CLOB_LENGTH),
                            },
                            false,
                        )],
                        rows,
                    }),
                    Vec::new(),
                ))
            }
            Statement::Insert(statement)
                if instead_of_targets(catalog_state, config, statement)?.is_some() =>
            {
                let (view_schema, view_name) =
                    instead_of_targets(catalog_state, config, statement)?.expect("checked above");
                let affected = instead_of_insert(
                    env,
                    &triggers,
                    txn,
                    statement,
                    (&view_schema, &view_name),
                    &parsed.bind_layout,
                    binds,
                )?;
                Ok((
                    StatementOutput::Done(DoneOutput::Affected(affected)),
                    Vec::new(),
                ))
            }
            Statement::Insert(statement) => {
                let source = crate::frontend_compiler::dml::InsertLowering::new(statement);
                let (table_id, counts) = insert_tracked(
                    txn,
                    &write_env,
                    config,
                    trixdb_frontend_support::bind::BindInputs::new(binds, &parsed.bind_layout),
                    &source,
                    sequence_currval,
                )?;
                give_back(env, returned, &returned_schema);
                stat_churn_out.push((table_id, counts.affected));
                Ok((
                    StatementOutput::Done(DoneOutput::Write {
                        affected: counts.affected,
                        matched: Some(counts.matched),
                        changed: Some(counts.changed),
                    }),
                    Vec::new(),
                ))
            }
            Statement::Update(statement)
                if instead_of_view_target(
                    catalog_state,
                    config,
                    &statement.table,
                    trixdb_compiler_port::TriggerEvent::Update,
                )?
                .is_some() =>
            {
                let (view_schema, view_name) = instead_of_view_target(
                    catalog_state,
                    config,
                    &statement.table,
                    trixdb_compiler_port::TriggerEvent::Update,
                )?
                .expect("checked above");
                let affected = instead_of_update(
                    env,
                    &triggers,
                    txn,
                    statement,
                    (&view_schema, &view_name),
                    &parsed.bind_layout,
                    binds,
                )?;
                Ok((
                    StatementOutput::Done(DoneOutput::Affected(affected)),
                    Vec::new(),
                ))
            }
            Statement::Update(statement) => {
                let source = crate::frontend_compiler::dml::UpdateLowering::new(statement);
                let (table_id, counts) = update_tracked(
                    txn,
                    &write_env,
                    config,
                    trixdb_frontend_support::bind::BindInputs::new(binds, &parsed.bind_layout),
                    &source,
                    write_program,
                    sequence_currval,
                )?;
                give_back(env, returned, &returned_schema);
                stat_churn_out.push((table_id, counts.affected));
                Ok((
                    StatementOutput::Done(DoneOutput::Write {
                        affected: counts.affected,
                        matched: Some(counts.matched),
                        changed: Some(counts.changed),
                    }),
                    Vec::new(),
                ))
            }
            Statement::Delete(statement)
                if instead_of_delete_view_target(catalog_state, config, statement)?.is_some() =>
            {
                let (view_schema, view_name) =
                    instead_of_delete_view_target(catalog_state, config, statement)?
                        .expect("checked above");
                let affected = instead_of_delete(
                    env,
                    &triggers,
                    txn,
                    statement,
                    (&view_schema, &view_name),
                    &parsed.bind_layout,
                    binds,
                )?;
                Ok((
                    StatementOutput::Done(DoneOutput::Affected(affected)),
                    Vec::new(),
                ))
            }
            Statement::Delete(statement) => {
                let source = crate::frontend_compiler::dml::DeleteLowering::new(statement);
                let (table_id, counts) = delete_tracked(
                    txn,
                    &write_env,
                    config,
                    trixdb_frontend_support::bind::BindInputs::new(binds, &parsed.bind_layout),
                    &source,
                    write_program,
                )?;
                give_back(env, returned, &returned_schema);
                stat_churn_out.push((table_id, counts.affected));
                Ok((
                    StatementOutput::Done(DoneOutput::Write {
                        affected: counts.affected,
                        matched: Some(counts.matched),
                        changed: Some(counts.changed),
                    }),
                    Vec::new(),
                ))
            }
            Statement::Merge(merge) => {
                let source = crate::frontend_compiler::dml::MergeLowering::new(merge);
                let (table_id, counts) = crate::dml::merge_tracked(
                    txn,
                    &write_env,
                    config,
                    trixdb_frontend_support::bind::BindInputs::new(binds, &parsed.bind_layout),
                    &source,
                    sequence_currval,
                )?;
                give_back(env, returned, &returned_schema);
                stat_churn_out.push((table_id, counts.affected));
                Ok((
                    StatementOutput::Done(DoneOutput::Write {
                        affected: counts.affected,
                        matched: Some(counts.matched),
                        changed: Some(counts.changed),
                    }),
                    Vec::new(),
                ))
            }
            Statement::CreateTable(create) => {
                crate::ddl::create_table_with_hints(
                    txn,
                    &engine.inner.storage,
                    catalog_state,
                    config,
                    &authorized.context(),
                    create,
                    parsed.partition_clause.as_ref(),
                    Some(&parsed.create_hints),
                    &parsed.original_sql,
                    engine.inner.compiler.as_ref(),
                )?;
                // The cache is rebuilt from committed catalog state after the
                // implicit DDL commit. Installing objects here would expose
                // them before commit and risk phantoms if commit failed.
                Ok((StatementOutput::Done(DoneOutput::Affected(0)), Vec::new()))
            }
            Statement::CreateView(create) if create.materialized => {
                crate::ddl::create_materialized_view(
                    txn,
                    &engine.inner.storage,
                    catalog_state,
                    config,
                    &authorized.context(),
                    create,
                    &parsed.original_sql,
                    engine.inner.compiler.as_ref(),
                )?;
                Ok((StatementOutput::Done(DoneOutput::Affected(0)), Vec::new()))
            }
            Statement::CreateView(create) => {
                create_view(
                    txn,
                    &engine.inner.storage,
                    catalog_state,
                    config,
                    &authorized.context(),
                    create,
                    &parsed.original_sql,
                )?;
                Ok((StatementOutput::Done(DoneOutput::Affected(0)), Vec::new()))
            }
            Statement::CreateIndex(create) => {
                create_index(
                    txn,
                    catalog_state,
                    config,
                    create,
                    engine.inner.unique_build_budget,
                    &env.cancel,
                    &parsed.original_sql,
                )?;
                Ok((StatementOutput::Done(DoneOutput::Affected(0)), Vec::new()))
            }
            Statement::CreateSequence {
                temporary,
                if_not_exists,
                name,
                data_type,
                sequence_options,
                owned_by,
            } => {
                create_sequence(
                    txn,
                    &engine.inner.storage,
                    catalog_state,
                    config,
                    *temporary,
                    *if_not_exists,
                    name,
                    data_type.as_ref(),
                    sequence_options,
                    owned_by.as_ref(),
                )?;
                Ok((StatementOutput::Done(DoneOutput::Affected(0)), Vec::new()))
            }
            Statement::Drop {
                object_type,
                if_exists,
                names,
                cascade,
                ..
            } => {
                let dropped = drop_object(
                    txn,
                    catalog_state,
                    config,
                    object_type,
                    *if_exists,
                    names,
                    *cascade,
                )?;
                let physical_partitions = dropped
                    .iter()
                    .flat_map(|object| object.physical_partitions.iter().copied())
                    .collect();
                Ok((
                    StatementOutput::Done(DoneOutput::Affected(0)),
                    physical_partitions,
                ))
            }
            Statement::AlterTable(alter) => {
                let physical_partitions = crate::ddl::alter_table(
                    txn,
                    &engine.inner.storage,
                    catalog_state,
                    config,
                    alter,
                    &parsed.original_sql,
                    engine.inner.compiler.as_ref(),
                )?;
                Ok((
                    StatementOutput::Done(DoneOutput::Affected(0)),
                    physical_partitions,
                ))
            }
            Statement::RenameTable(renames) => {
                crate::ddl::rename_tables(txn, catalog_state, config, renames)?;
                Ok((StatementOutput::Done(DoneOutput::Affected(0)), Vec::new()))
            }
            Statement::Truncate(truncate) => {
                if truncate.table_names.len() != 1
                    || truncate.table_names[0].only
                    || truncate.table_names[0].has_asterisk
                {
                    return Err(DbError::Unsupported(
                        "TRUNCATE supports exactly one plain table name".into(),
                    ));
                }
                let affected = truncate_table_partitions(
                    txn,
                    catalog_state,
                    config,
                    &truncate.table_names[0].name,
                    truncate.partitions.as_deref(),
                )?;
                Ok((
                    StatementOutput::Done(DoneOutput::Affected(affected)),
                    Vec::new(),
                ))
            }
            Statement::Analyze(analyze) => {
                // ANALYZE gathers optimizer statistics. Statistics are cost
                // inputs only â€” they never change query results â€” and this
                // engine's planner does not consume them, so the statement
                // is a semantic no-op here rather than invented data. The
                // named table must still resolve, exactly like Oracle's
                // ORA-00942 for a missing object; dictionary statistics
                // columns honestly remain NULL.
                let Some(table_name) = &analyze.table_name else {
                    return Err(DbError::Unsupported(
                        "ANALYZE without a table target is not supported".into(),
                    ));
                };
                let parts = &table_name.0;
                let (schema, name) = match parts.as_slice() {
                    [one] => {
                        let ident = one.as_ident().ok_or_else(|| {
                            DbError::Unsupported("dynamic ANALYZE table name".into())
                        })?;
                        (
                            config.schema.clone(),
                            crate::parser::normalize_ident(ident, config.dialect),
                        )
                    }
                    [schema_part, name_part] => {
                        let schema_ident = schema_part.as_ident().ok_or_else(|| {
                            DbError::Unsupported("dynamic ANALYZE table name".into())
                        })?;
                        let name_ident = name_part.as_ident().ok_or_else(|| {
                            DbError::Unsupported("dynamic ANALYZE table name".into())
                        })?;
                        (
                            crate::parser::normalize_ident(schema_ident, config.dialect),
                            crate::parser::normalize_ident(name_ident, config.dialect),
                        )
                    }
                    _ => {
                        return Err(DbError::Unsupported(
                            "too many qualification parts in ANALYZE table name".into(),
                        ));
                    }
                };
                let Some(table) = catalog_state.table(&schema, &name) else {
                    return Err(DbError::TableNotFound(format!("{schema}.{name}")));
                };
                let gathered =
                    trixdb_executor::statistics::gather(txn, catalog_state, &table, &env.cancel)?;
                catalog_state.statistics().publish(table.id, gathered);
                Ok((StatementOutput::Done(DoneOutput::Affected(0)), Vec::new()))
            }
            other => Err(DbError::Unsupported(format!(
                "unsupported SQL statement `{other}`"
            ))),
        }
    }
    /// Run `sql` when it is a MySQL session statement; `None` otherwise.
    fn try_mysql_session_statement(
        &mut self,
        sql: &str,
    ) -> Result<Option<Execution>, DbError> {
        let Some(command) = session_command(sql) else {
            return Ok(None);
        };
        // These run before the statement driver's identity gate.
        self.require_live_identity()?;
        let observer = SqlProgramObserver::new(
            #[cfg(feature = "test-support")]
            self.frontend.admission_recorder.clone(),
        );
        let authorization = MysqlSessionAuthorization {
            rights: self.effective_rights(),
        };
        let done = match command {
            SessionCommand::Assign { name, value } => {
                let evaluated = self.scalar_of(&value)?;
                let change = if name
                    .strip_prefix('@')
                    .is_some_and(|n| !n.starts_with('@'))
                {
                    SessionChange::SetUserVariable {
                        name,
                        value: evaluated,
                    }
                } else {
                    SessionChange::SetSystemVariable {
                        name,
                        value: evaluated,
                    }
                };
                self.apply_session_change(change, &authorization, &observer)?;
                self.session_done()
            }
            SessionCommand::SetNames => {
                self.apply_session_change(SessionChange::SetNames, &authorization, &observer)?;
                self.session_done()
            }
            SessionCommand::Use(name) => {
                let schema = crate::parser::object_last_name(&name, self.core.language.dialect)?;
                self.apply_session_change(
                    SessionChange::UseSchema(schema),
                    &authorization,
                    &observer,
                )?;
                self.session_done()
            }
            SessionCommand::ShowDatabases { pattern } => {
                let mut names = self.core.mysql_database_names(&self.engine);
                if let Some(pattern) = pattern.as_deref() {
                    names.retain(|name| like_matches(pattern, name));
                }
                let schema = vec![ColumnMeta::new(
                    "Database",
                    DataType::Varchar { max_len: None },
                    false,
                )];
                let rows = names
                    .into_iter()
                    .map(|n| Row {
                        values: vec![Value::Varchar(n)],
                    })
                    .collect();
                self.session_rows(schema, rows)
            }
            SessionCommand::CreateDatabase {
                name,
                if_not_exists,
            } => {
                let schema = crate::parser::object_last_name(&name, self.core.language.dialect)?;
                self.apply_session_change(
                    SessionChange::CreateDatabase {
                        name: schema,
                        if_not_exists,
                    },
                    &authorization,
                    &observer,
                )?;
                self.session_done()
            }
            SessionCommand::DropDatabase { name, if_exists } => {
                let schema = crate::parser::object_last_name(&name, self.core.language.dialect)?;
                self.apply_session_change(
                    SessionChange::DropDatabase {
                        name: schema,
                        if_exists,
                    },
                    &authorization,
                    &observer,
                )?;
                self.session_done()
            }
            SessionCommand::Describe { statement, sql } => {
                return self
                    .execute_synthetic(ParsedStatement::synthetic(*statement, &sql))
                    .map(Some);
            }
            SessionCommand::Refused(error) => return Err(error),
        };
        Ok(Some(done))
    }

    fn apply_session_change<A>(
        &mut self,
        change: SessionChange,
        authorization: &A,
        observer: &SqlProgramObserver,
    ) -> Result<(), DbError>
    where
        A: SessionChangeAuthorization + ?Sized,
    {
        self.core.apply_session_change(
            &self.engine,
            &mut self.txn_manager,
            change,
            authorization,
            observer,
        )?;
        self.clear_plan_caches();
        Ok(())
    }

    /// The value of a `SET` expression, found by running the parsed
    /// expression as the select list of a query.
    fn scalar_of(&mut self, expression: &Expr) -> Result<Value, DbError> {
        let statement = value_query(expression)?;
        // The text is only the plan-cache key; no statement can be spelled so.
        let key = format!("\u{1}SET {expression}");
        let execution = self.execute_synthetic(ParsedStatement::synthetic(statement, &key))?;
        let Outcome::Rows(mut cursor) = execution.outcome else {
            return Ok(Value::Null);
        };
        Ok(cursor
            .next_row()?
            .and_then(|row| row.values.into_iter().next())
            .unwrap_or(Value::Null))
    }

    fn session_status(&self) -> SessionStatus {
        SessionStatus {
            in_transaction: self.txn_manager.txn.is_some(),
            autocommit: self.effective_autocommit(),
            warning_count: self.core.language.warning_count,
        }
    }

    fn session_done(&self) -> Execution {
        Execution {
            outcome: Outcome::Command,
            status: self.session_status(),
        }
    }

    fn session_rows(&self, schema: Vec<ColumnMeta>, rows: Vec<Row>) -> Execution {
        Execution {
            outcome: Outcome::Rows(QueryCursor::from_parts(schema, rows)),
            status: self.session_status(),
        }
    }
    fn parse_statement_cached(
        &mut self,
        key: &str,
        sql: &str,
    ) -> Result<(Arc<ParsedStatement>, Arc<WriteProgramSlot>), DbError> {
        if self.core.instrumentation.controls.disable_cache {
            return Ok((
                Arc::new(parse_statement(sql, self.core.language.dialect)?),
                Arc::new(WriteProgramSlot::default()),
            ));
        }
        let language = parse_language(&self.core.language);
        if let Some((parsed, slot)) = self.frontend.text_cache.parsed_with_slot(key, language) {
            self.core.instrumentation
                .stats
                .count(&self.core.instrumentation.stats.parse_cache_hits, 1);
            return Ok((parsed, slot));
        }
        let parsed = Arc::new(parse_statement(sql, self.core.language.dialect)?);
        let write_program = Arc::new(WriteProgramSlot::default());
        // Account statements can carry a password; keep no copy of their text.
        if parsed.account.is_none() {
            self.frontend.text_cache.insert(
                key,
                language,
                Arc::from(sql),
                &parsed,
                Arc::clone(&write_program),
            );
        }
        Ok((parsed, write_program))
    }

    fn query_usage_cached(
        &mut self,
        sql: &str,
        query: &sqlparser::ast::Query,
    ) -> Arc<QueryColumnUsage> {
        if self.core.instrumentation.controls.disable_cache {
            return Arc::new(analyze_query_column_usage(query, self.core.language.dialect));
        }
        self.frontend.text_cache.usage(sql, query, &self.core.language)
    }

    fn simple_plan_cached(
        &mut self,
        sql: &str,
        query: &sqlparser::ast::Query,
        layout: &trixdb_frontend_support::bind::BindLayout,
        pinned: &crate::catalog::CatalogState,
    ) -> Option<Arc<DirectPlan>> {
        if self.core.instrumentation.controls.disable_cache
            || self.core.instrumentation.controls.generic_only
            // A direct plan reads bind values without their declared types.
            || !layout.declared.is_empty()
        {
            return None;
        }
        let instr = &self.core.instrumentation;
        // Compiled for the schema the statement is authorized on: the frame's.
        let rights = (!self.frontend.definer_frames.is_empty()).then(|| self.effective_rights());
        let config = match &rights {
            Some(rights) => rights.scoped_config(&self.core.language),
            None => std::borrow::Cow::Borrowed(&self.core.language),
        };
        let cut_rights = self.rights_context(pinned);
        let storage = &self.engine.inner.storage;
        self.frontend.text_cache
            .simple_plan(sql, &config, pinned, || {
                // Binding reads no rows; the transaction only completes the
                // binder's context.
                let probe = storage.begin().ok()?;
                let frozen = std::sync::Arc::new(trixdb_storage::FrozenReadView::capture(&probe));
                let nulls: Vec<Value> = vec![Value::Null; layout.arity];
                let ctx = ReadContext {
                    txn: &probe,
                    frozen: &frozen,
                    catalog: pinned,
                    config: config.as_ref(),
                    binds: &nulls,
                    layout,
                    partition_trace: None,
                    explain_only: false,
                    view_path: &[],
                    instr: None,
                    cancel: trixdb_core::cancel::Cancel::never(),
                    subquery_outer: None,
                    outer_used_out: None,
                    storage: None,
                    catalog_pin: None,
                    pending_stat_churn: None,
                    for_update: None,
                    cte_rows: &[],
                    rights: cut_rights,
                    slots: None,
                    virtual_relation: crate::sysrel::open_relation,
                    subquery_runner: crate::subquery_runner::build_subquery_runner,
                };
                compile_direct_plan(query, &ctx)
            })
            .inspect(|_| {
                instr.stats.count(&instr.stats.simple_plan_cache_hits, 1);
            })
    }

    fn compile_resolution_context(&self) -> trixdb_compiler_port::ResolutionContext {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.core.language.user.hash(&mut hasher);
        self.core.language.user_id.hash(&mut hasher);
        self.core.language.schema.hash(&mut hasher);
        self.core.language.dialect.hash(&mut hasher);
        self.core.read_only.hash(&mut hasher);
        self.txn_manager.txn_read_only.hash(&mut hasher);
        self.identity_is_live().hash(&mut hasher);
        trixdb_compiler_port::ResolutionContext {
            engine_id: self.engine.inner.engine_id,
            dialect: self.core.language.dialect,
            schema: self.core.language.schema.clone(),
            empty_string_as_null: self.core.language.empty_string_as_null,
            date_format: self.core.language.date_format.clone(),
            timestamp_format: self.core.language.timestamp_format.clone(),
            time_zone_minutes: self.core.language.time_zone_minutes,
            time_zone_region: self.core.language.time_zone_region.clone(),
            routine_package: self.core.language.routine_package.clone(),
            semantics_version: crate::dialect::SEMANTICS_VERSION,
            collation_version: 0,
            modes: 0,
            user: self.core.language.user.clone(),
            user_id: self.core.language.user_id,
            operator_budget_bytes: self.core.language.operator_budget_bytes,
            rights_fingerprint: hasher.finish(),
            last_insert_id: self.core.language.last_insert_id,
            row_count: self.core.language.row_count,
            autocommit: self.core.language.autocommit,
            user_variables: self.core.language.user_variables.clone(),
            system_variables: self.core.language.system_variables.clone(),
            display_params: self.core.language.display_params.clone(),
        }
    }

    /// Compile one query through the injected compiler port. Returns `None`
    /// when the compiler does not model the statement shape yet, allowing the
    /// caller to use the transitional path for non-query statements.
    fn try_prepare_with_compiler(
        &mut self,
        sql: &str,
    ) -> Result<Option<crate::prepared::Prepared>, DbError> {
        let pin = self.engine.inner.catalog.pin();
        let context = self.compile_resolution_context();
        let source = trixdb_compiler_port::Source {
            text: sql,
            dialect: self.core.language.dialect,
        };
        let compiler = Arc::clone(&self.engine.inner.compiler);
        if self.restricted() {
            let input = trixdb_compiler_port::CompileInput {
                source: &source,
                catalog: &pin,
                context: &context,
                parameters: &[],
                storage: Some(&self.engine.inner.storage),
                rights: crate::rights::as_plan_rights(self.rights_context(&pin)),
            };
            match compiler.access_plan(input) {
                Ok(plan) => self.check_program_access_plan(&pin, &plan)?,
                Err(fault) => {
                    return match fault.condition {
                        DbError::Unsupported(_) => Ok(None),
                        error => Err(error),
                    };
                }
            }
        }
        let rights = crate::rights::as_plan_rights(self.rights_context(&pin));
        let input = trixdb_compiler_port::CompileInput {
            source: &source,
            catalog: &pin,
            context: &context,
            parameters: &[],
            storage: Some(&self.engine.inner.storage),
            rights,
        };
        let program = match compiler.compile(input) {
            Ok(program) => program,
            Err(fault) => {
                return match fault.condition {
                    DbError::Unsupported(_) => Ok(None),
                    error => Err(error),
                };
            }
        };
        self.core.instrumentation
            .stats
            .count(&self.core.instrumentation.stats.program_compiles, 1);
        Ok(Some(crate::prepared::Prepared::from_program(
            &self.engine,
            sql.to_string(),
            program,
            crate::prepared::SqlPreparedArtifacts::default(),
        )))
    }

    fn prepare_declared(
        &mut self,
        sql: &str,
        declared: Vec<Option<trixdb_core::DataType>>,
    ) -> Result<crate::prepared::Prepared, DbError> {
        self.begin_call();
        use crate::prepared::{
            ContextFingerprint, ParameterMeta, ResultColumn, StatementKind,
        };

        if matches!(
            self.core.language.frontend().procedural_entry(sql),
            Some(ProceduralEntry::Block { callee: None, .. })
        ) {
            return Err(DbError::Unsupported(
                "PL/SQL blocks are direct-only and cannot be prepared; execute them as text".into(),
            ));
        }
        let statements = self.core.language.frontend().split_statements(sql)?;
        if statements.len() != 1 {
            return Err(DbError::Syntax(format!(
                "expected one SQL statement, got {}",
                statements.len()
            )));
        }
        if !declared.iter().any(Option::is_some)
            && let Some(prepared) = self.try_prepare_with_compiler(&statements[0])?
        {
            return Ok(prepared);
        }
        let (mut parsed, _) = self.parse_statement_cached(&statements[0], &statements[0])?;
        let typed = declared.iter().any(Option::is_some);
        if typed {
            if declared.len() != parsed.bind_layout.arity {
                return Err(DbError::TypeMismatch(format!(
                    "statement has {} parameters, but {} types were declared",
                    parsed.bind_layout.arity,
                    declared.len()
                )));
            }
            let mut declaring = parsed.as_ref().clone();
            declaring.bind_layout.declared = declared;
            parsed = Arc::new(declaring);
        }
        let mut parameters: Vec<ParameterMeta> = (0..parsed.bind_layout.arity)
            .map(|position| ParameterMeta {
                position,
                data_type: None,
                kind: crate::prepared::BindKind::Positional,
                occurrences: 0,
            })
            .collect();
        for occurrence in &parsed.bind_layout.occurrences {
            let Some(meta) = parameters.get_mut(occurrence.slot as usize) else {
                continue;
            };
            meta.occurrences += 1;
            if meta.occurrences == 1 {
                meta.kind = match &occurrence.label {
                    trixdb_frontend_support::bind::BindLabel::Numbered(position) => {
                        crate::prepared::BindKind::Numbered {
                            position: *position,
                        }
                    }
                    trixdb_frontend_support::bind::BindLabel::Named { spelling, quoted } => {
                        crate::prepared::BindKind::Named {
                            name: spelling.clone(),
                            quoted: *quoted,
                        }
                    }
                    trixdb_frontend_support::bind::BindLabel::Anonymous => {
                        crate::prepared::BindKind::Positional
                    }
                };
            }
        }
        let pin = self.engine.inner.catalog.pin();
        // Describing a statement reveals objects and columns, so it needs the
        // privileges running it does, and is checked before anything is
        // planned: a refusal must not depend on what the objects look like.
        // Statements that cannot be prepared are refused as such below.
        let describable = match parsed.extension.as_deref() {
            Some(extension) => matches!(extension, crate::parser::StatementExtension::InsertAll),
            None => matches!(
                parsed.statement,
                Statement::Query(_)
                    | Statement::Insert(_)
                    | Statement::Update(_)
                    | Statement::Delete(_)
                    | Statement::Merge(_)
            ),
        };
        if describable {
            self.check_privileges(&pin, &parsed)?;
        }
        let mut prepared_usage: Option<Arc<QueryColumnUsage>> = None;
        let mut prepared_simple: Option<Arc<DirectPlan>> = None;
        let mut prepared_program: Option<Arc<QueryProgram>> = None;
        let (kind, columns) = match &parsed.statement {
            _ if matches!(
                parsed.extension.as_deref(),
                Some(crate::parser::StatementExtension::InsertAll)
            ) =>
            {
                (StatementKind::Mutation, Vec::new())
            }
            _ if parsed.extension.is_some() => {
                return Err(DbError::Unsupported(
                    "this statement is direct-only and cannot be prepared; execute it as text"
                        .into(),
                ));
            }
            Statement::Query(query) => {
                // Result metadata comes from the compiled program's typed
                // output, against a throwaway snapshot: nothing is written
                // and no partition is created. Only a query with no program
                // is described from operators, which are never pulled.
                let mut probe = self.engine.inner.storage.begin()?;
                let nulls: Vec<Value> = vec![Value::Null; parsed.bind_layout.arity];
                let probe_frozen =
                    std::sync::Arc::new(trixdb_storage::FrozenReadView::capture(&probe));
                let ctx = ReadContext {
                    txn: &mut probe,
                    frozen: &probe_frozen,
                    catalog: &pin,
                    config: &self.core.language,
                    binds: &nulls,
                    layout: &parsed.bind_layout,
                    partition_trace: None,
                    explain_only: false,
                    view_path: &[],
                    instr: None,
                    // Describe probes never pull a row; cancellation is
                    // irrelevant and the token is inert.
                    cancel: trixdb_core::cancel::Cancel::never(),
                    subquery_outer: None,
                    outer_used_out: None,
                    storage: Some(self.engine.inner.storage.clone()),
                    catalog_pin: Some(Arc::clone(&pin)),
                    pending_stat_churn: None,
                    for_update: None,
                    cte_rows: &[],
                    // The probe plans with what running the statement would.
                    rights: self.rights_context(&pin),
                    slots: None,
                    virtual_relation: crate::sysrel::open_relation,
                    subquery_runner: crate::subquery_runner::build_subquery_runner,
                };
                let usage = Arc::new(analyze_query_column_usage(query, self.core.language.dialect));
                // Also kept beside a direct path, for the values it declines.
                let program = {
                    let _span = trixdb_core::stage::enter(trixdb_core::stage::Stage::Lowering);
                    QueryProgram::compile_body(query, &ctx, &usage)?.map(Arc::new)
                };
                // The probe context carries no instrumentation.
                let stats = &self.core.instrumentation.stats;
                let counter = if program.is_some() {
                    &stats.program_compiles
                } else {
                    &stats.program_uncacheable
                };
                stats.count(counter, 1);
                // Lowering here keeps the physical plan the first execution
                // opens.
                let schema = match &program {
                    Some(program) => program.describe(&ctx)?,
                    None => {
                        let planned = plan_query(query, &ctx)?;
                        match &planned.deferred {
                            Some(deferred) => deferred.schema.clone(),
                            None => planned.exec.schema().to_vec(),
                        }
                    }
                };
                prepared_usage = Some(usage);
                prepared_simple = program
                    .as_ref()
                    .and_then(|program| program.direct_select())
                    // A direct plan reads bind values without their declared types.
                    .filter(|_| !typed)
                    .map(Arc::new);
                prepared_program = program;
                drop(probe);
                (
                    StatementKind::Query,
                    schema
                        .into_iter()
                        .map(|meta| ResultColumn { meta })
                        .collect::<Vec<_>>(),
                )
            }
            Statement::Insert(insert) => {
                let kind = if insert.returning.is_some() {
                    StatementKind::MutationReturning
                } else {
                    StatementKind::Mutation
                };
                (kind, Vec::new())
            }
            Statement::Update(update) => {
                let kind = if update.returning.is_some() {
                    StatementKind::MutationReturning
                } else {
                    StatementKind::Mutation
                };
                (kind, Vec::new())
            }
            Statement::Merge(merge) => {
                let kind = if merge.output.is_some() {
                    StatementKind::MutationReturning
                } else {
                    StatementKind::Mutation
                };
                (kind, Vec::new())
            }
            Statement::Delete(delete) => {
                let kind = if delete.returning.is_some() {
                    StatementKind::MutationReturning
                } else {
                    StatementKind::Mutation
                };
                (kind, Vec::new())
            }
            other => {
                return Err(DbError::Unsupported(format!(
                    "{} statements are direct-only and cannot be prepared; execute them as text",
                    statement_kind_name(other)
                )));
            }
        };
        if let Some(plan) = &prepared_simple {
            let inferred_types = plan.bind_data_types(parameters.len());
            for (meta, data_type) in parameters.iter_mut().zip(inferred_types) {
                if meta.data_type.is_none() {
                    meta.data_type = data_type;
                }
            }
        }
        super::bind_types::infer(&parsed, &self.core.language, &pin, &mut parameters);
        for meta in &mut parameters {
            if meta.data_type.is_none() {
                meta.data_type = parsed.bind_layout.declared_type(meta.position).cloned();
            }
        }
        let fingerprint = ContextFingerprint::from_config(&self.core.language);
        let bind_types = parameters
            .iter()
            .map(|parameter| parameter.data_type.clone())
            .collect::<Vec<_>>();
        let objects = collect_object_versions(&parsed.statement, &self.core.language, &pin);
        let validity = Validity {
            engine_id: self.engine.inner.engine_id,
            bind: fingerprint.to_bind_key_with_types(bind_types),
            catalog_generation: pin.generation(),
            objects: Arc::from(objects),
        };
        let (simple_plan, column_usage, query_program) =
            (prepared_simple, prepared_usage, prepared_program);
        Ok(crate::prepared::new_prepared(crate::prepared::CompiledParts {
            sql: statements[0].clone(),
            layout: parsed.bind_layout.clone(),
            parsed: Some(parsed),
            program: None,
            simple_plan,
            column_usage,
            query_program,
            engine: Arc::clone(&self.engine.inner),
            validity,
            description: crate::prepared::Description {
                parameters,
                columns,
                kind,
            },
        }))
    }}
