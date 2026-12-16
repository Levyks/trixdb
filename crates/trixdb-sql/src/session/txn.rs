//! SQL parser adapters over engine-owned session transaction lifecycle.

use trixdb_core::DbError;

use super::*;

pub use trixdb_engine::transaction::CommitSettlement;

impl Session {
    pub(super) fn merge_additive_partitions(&mut self) {
        self.core
            .merge_additive_partitions(&self.engine, &mut self.txn_manager);
    }

    pub(super) fn ensure_txn(&mut self) -> Result<(), DbError> {
        self.core.ensure_txn(&self.engine, &mut self.txn_manager)
    }

    pub(super) fn mark_invalidated(&mut self, error: &DbError) {
        self.core.mark_invalidated(&mut self.txn_manager, error);
    }

    pub(super) fn end_txn_scope(&mut self) {
        self.core.end_txn_scope(&mut self.txn_manager);
    }

    pub(super) fn enter_implicit_scope(&mut self) {
        self.core.enter_implicit_scope(&mut self.txn_manager);
    }

    pub(super) fn enter_explicit_scope(&mut self) -> Result<(), DbError> {
        self.core.enter_explicit_scope(&mut self.txn_manager)
    }

    pub(super) fn repair_pending_statement(&mut self) -> Result<(), DbError> {
        self.core
            .repair_pending_statement(&mut self.txn_manager)
    }

    pub(super) fn start_transaction(
        &mut self,
        modes: &[sqlparser::ast::TransactionMode],
    ) -> Result<(), DbError> {
        if !self.core.language.semantics().explicit_transactions {
            return Err(DbError::Unsupported(
                "START TRANSACTION is MySQL syntax; Oracle transactions begin implicitly".into(),
            ));
        }
        let supported = modes.iter().all(|mode| {
            matches!(
                mode,
                sqlparser::ast::TransactionMode::AccessMode(
                    sqlparser::ast::TransactionAccessMode::ReadWrite
                )
            )
        });
        if !supported {
            return Err(DbError::Unsupported(
                "transaction characteristics are not supported; the engine provides one read-write snapshot transaction model".into(),
            ));
        }
        self.repair_pending_statement()?;
        self.refuse_if_guarded()?;
        self.commit()?;
        self.enter_explicit_scope()?;
        Ok(())
    }

    pub(super) fn apply_autocommit_values(
        &mut self,
        values: &[sqlparser::ast::Expr],
    ) -> Result<(), DbError> {
        if !self.core.language.semantics().explicit_transactions {
            return Err(DbError::Unsupported(
                "SET autocommit is MySQL syntax".into(),
            ));
        }
        let enabled = match values {
            [sqlparser::ast::Expr::Value(v)] => match &v.value {
                sqlparser::ast::Value::Number(n, _) if n == "1" => true,
                sqlparser::ast::Value::Number(n, _) if n == "0" => false,
                sqlparser::ast::Value::Boolean(b) => *b,
                _ => return Err(DbError::Unsupported("autocommit accepts only 0/1".into())),
            },
            _ => {
                return Err(DbError::Unsupported(
                    "autocommit accepts a single 0/1 value".into(),
                ));
            }
        };
        self.repair_pending_statement()?;
        if enabled {
            self.commit()?;
            self.core.language.autocommit = true;
        } else {
            self.core.language.autocommit = false;
        }
        Ok(())
    }

    pub(super) fn effective_autocommit(&self) -> bool {
        self.core.effective_autocommit(&self.txn_manager)
    }

    pub fn commit(&mut self) -> Result<(), DbError> {
        self.core.commit(&self.engine, &mut self.txn_manager)
    }

    pub fn commit_outcome(&mut self) -> Result<CommitSettlement, DbError> {
        self.core
            .commit_outcome(&self.engine, &mut self.txn_manager)
    }

    pub(super) fn discard_ddl_private_txn(&mut self) {
        self.txn_manager.discard_ddl_private_txn();
    }

    pub(super) fn commit_ddl_private(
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

    pub fn rollback(&mut self) -> Result<(), DbError> {
        self.core.rollback(&self.engine, &mut self.txn_manager)
    }

    pub fn savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.core
            .savepoint(&self.engine, &mut self.txn_manager, name)
    }

    pub fn rollback_to_savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.core
            .rollback_to_savepoint(&self.engine, &mut self.txn_manager, name)
    }

    pub fn release_savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.core
            .release_savepoint(&mut self.txn_manager, name)
    }

    pub(super) fn release_savepoint_inner(&mut self, name: &str) -> Result<(), DbError> {
        self.core
            .release_savepoint_inner(&mut self.txn_manager, name)
    }
}
