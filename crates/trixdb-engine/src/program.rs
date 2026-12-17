//! Statements the stored language runs itself: `CALL`, dynamic SQL,
//! conditions and `SELECT ... INTO`.
//!
//! Such a statement opens no savepoint of its own. Each SQL statement inside
//! it is atomic by itself and, under autocommit, commits by itself, so what ran
//! before a failure stays. Result sets are collected until the statement ends;
//! those sent before a failure stay available to the listener.

use std::any::Any;
use std::sync::Arc;

use trixdb_compiler_port::diagnostics::{Condition, ConditionLevel};
use trixdb_compiler_port::{Effects, Source, Statement, StatementAction, TxnAction};
use trixdb_core::{DbError, Value};

use crate::cursor::QueryCursor;
use crate::result::{CallResult, Execution, Outcome};
use crate::session::{CancelSlotGuard, Session};

impl Session {
    /// Run one client statement of the stored language.
    pub(crate) fn execute_program(
        &mut self,
        statement: &Statement,
        program: &Arc<dyn Any + Send + Sync>,
        binds: &[Value],
    ) -> Result<Execution, DbError> {
        self.require_live_identity()?;
        self.admit(Effects::code())?;
        let outer = self.core.block_cancel.clone();
        let nested = outer.is_some();
        let (cancel, _slot) = match &outer {
            Some(cancel) => (cancel.clone(), CancelSlotGuard::none()),
            None => {
                self.function_output.clear_origin();
                self.results.clear();
                self.core.open_statement_cancel()?
            }
        };
        let commits = self.core.block_commits;
        self.core.block_commits = !nested || commits;
        self.core.block_cancel = Some(cancel.clone());
        let frames = self.frames.len();
        let compiler = Arc::clone(&self.engine.inner.compiler);
        let ran = compiler.procedures().run_program(
            &mut crate::procedure::SessionHost::new(self, cancel),
            program.as_ref(),
            binds,
        );
        self.unwind_frames(frames);
        self.core.block_cancel = outer;
        self.core.block_commits = commits;
        let binds = ran?;
        let affected = u64::try_from(self.core.language.row_count).unwrap_or(0);
        let outcome = if nested {
            Outcome::Command
        } else {
            let results = std::mem::take(&mut self.results);
            if results.is_empty() && binds.is_empty() && affected == 0 {
                Outcome::Command
            } else {
                Outcome::Call(CallResult {
                    results,
                    affected,
                    binds,
                })
            }
        };
        let _ = statement;
        Ok(Execution {
            outcome,
            status: self.status(),
        })
    }

    /// The result sets a failed call had already produced.
    pub fn take_partial_results(&mut self) -> Vec<QueryCursor> {
        std::mem::take(&mut self.results)
    }

    /// What the last statement reported beside its result.
    pub fn conditions(&self) -> &[Condition] {
        &self.conditions
    }

    /// `COMMIT RELEASE` ran: the connection ends once it was answered.
    pub fn release_requested(&self) -> bool {
        self.core.release_requested
    }

    /// The state reported with a result.
    pub fn session_status(&self) -> crate::result::SessionStatus {
        self.status()
    }

    pub(crate) fn set_conditions(&mut self, conditions: Vec<Condition>) {
        self.core.language.warning_count = u32::try_from(conditions.len()).unwrap_or(u32::MAX);
        self.conditions = conditions;
    }

    /// A statement failed: its error is all the diagnostics area holds.
    pub(crate) fn report_failure(&mut self, error: &DbError) {
        self.conditions = vec![Condition {
            level: ConditionLevel::Error,
            error: error.clone(),
        }];
    }

    /// `PREPARE name FROM text`. An earlier statement of the name is gone even
    /// when the new text is refused.
    pub(crate) fn prepare_named(&mut self, name: &str, text: &str) -> Result<(), DbError> {
        let key = name.to_uppercase();
        self.named.remove(&key);
        let statement = self
            .engine
            .inner
            .compiler
            .parse(&Source {
                text,
                dialect: self.core.language.dialect,
            })
            .map_err(|fault| fault.condition)?;
        let allowed = match &statement.action {
            StatementAction::Transaction(action) => matches!(action, TxnAction::Commit),
            StatementAction::Program(_) => statement.preparable,
            _ => true,
        };
        if !allowed {
            return Err(DbError::Rule(trixdb_core::Rule::NotPreparable));
        }
        if statement.preparable && matches!(statement.action, StatementAction::Compiled(_)) {
            // Missing objects are reported now, not at the first execution.
            self.describe_statement(&statement)?;
        }
        self.named.insert(key, statement);
        Ok(())
    }

    pub(crate) fn named_statement(&self, name: &str) -> Result<Arc<Statement>, DbError> {
        self.named
            .get(&name.to_uppercase())
            .cloned()
            .ok_or_else(|| {
                DbError::Rule(trixdb_core::Rule::UnknownPreparedStatement {
                    name: name.to_string(),
                    verb: "EXECUTE",
                })
            })
    }

    pub(crate) fn deallocate_named(&mut self, name: &str) -> Result<(), DbError> {
        match self.named.remove(&name.to_uppercase()) {
            Some(_) => Ok(()),
            None => Err(DbError::Rule(trixdb_core::Rule::UnknownPreparedStatement {
                name: name.to_string(),
                verb: "DEALLOCATE PREPARE",
            })),
        }
    }
}
