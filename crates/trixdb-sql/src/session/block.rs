//! Anonymous PL/SQL blocks: the interpreter runs against this session, so
//! every SQL statement in a block takes the ordinary execution path.

use trixdb_core::{ColumnMeta, DbError, Row, Value};

use super::*;
use crate::prepared::{Execution, Outcome, QueryCursor, SessionStatus};
use trixdb_dialect_oracle::plsql::{
    DbmsOutputBuffer, HostCursor, PlsqlHost, PlsqlOutBind, VarValue, execute_block_with_host,
};

/// Savepoint that makes a failing block undo its own work only.
const BLOCK_SAVEPOINT: &str = "TRIXDB$BLOCK";

impl Session {
    /// A block or `CALL` entered as text, through the same stages as any
    /// statement: pending-work repair, admission, authorization, then the
    /// block. Its effect is only that it may run stored code, so a read-only
    /// session or transaction still runs a block that writes nothing; each
    /// statement the block issues is admitted on its own, and a write among
    /// them is refused there. A `CALL` needs `EXECUTE` on its callee before
    /// anything runs.
    pub(super) fn execute_admitted_block(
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
    pub(super) fn names_stored_unit(&self, name: &str) -> bool {
        let catalog = self
            .txn_manager.pinned_catalog
            .clone()
            .unwrap_or_else(|| self.engine.inner.catalog.pin());
        trixdb_dialect_oracle::routine::resolve_callable(&catalog, &self.core.language.schema, name)
            .is_some()
    }

    pub(super) fn execute_block(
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
            self.function_output.clear_origin();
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
        let frames = self.definer_frames.len();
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
}

/// The block's OUT binds with the cursors this session opened for them.
fn session_binds(binds: Vec<PlsqlOutBind>) -> Result<Vec<PlsqlOutBind<QueryCursor>>, DbError> {
    binds
        .into_iter()
        .map(|bind| {
            let value = match bind.value {
                VarValue::Null => VarValue::Null,
                VarValue::Scalar(value) => VarValue::Scalar(value),
                VarValue::Cursor(cursor) => {
                    VarValue::Cursor(*cursor.into_any().downcast::<QueryCursor>().map_err(
                        |_| DbError::Internal("REF CURSOR not opened by this session".into()),
                    )?)
                }
            };
            Ok(PlsqlOutBind {
                label: bind.label,
                value,
            })
        })
        .collect()
}

struct SessionHost<'a> {
    session: &'a mut Session,
    cancel: trixdb_core::cancel::Cancel,
}

impl SessionHost<'_> {
    fn cursor(&mut self, sql: &str, binds: &[Value]) -> Result<QueryCursor, DbError> {
        match self.session.execute(sql, binds)?.outcome {
            Outcome::Rows(cursor) => Ok(cursor),
            _ => Err(DbError::PlsqlCompile(
                "PL/SQL expected a query returning rows".into(),
            )),
        }
    }
}

impl PlsqlHost for SessionHost<'_> {
    fn numbered_binds(&self) -> bool {
        self.session.core.language.semantics().numbered_binds
    }

    fn query_rows(
        &mut self,
        sql: &str,
        binds: &[Value],
    ) -> Result<(Vec<ColumnMeta>, Vec<Row>), DbError> {
        let cursor = self.cursor(sql, binds)?;
        let schema = cursor.schema().to_vec();
        Ok((schema, cursor.into_rows()?))
    }

    fn execute_sql(&mut self, sql: &str, binds: &[Value]) -> Result<u64, DbError> {
        Ok(match self.session.execute(sql, binds)?.outcome {
            Outcome::Mutation(mutation) => mutation.affected,
            Outcome::Rows(cursor) => cursor.into_rows()?.len() as u64,
            Outcome::Command | Outcome::Plsql(_) => 0,
        })
    }

    fn execute_returning(&mut self, sql: &str, binds: &[Value]) -> Result<Vec<Row>, DbError> {
        let outer = self.session.returning.replace(Vec::new());
        let executed = self.execute_sql(sql, binds);
        let rows = std::mem::replace(&mut self.session.returning, outer);
        executed?;
        Ok(rows.unwrap_or_default())
    }

    fn open_cursor(&mut self, sql: &str, binds: &[Value]) -> Result<Box<dyn HostCursor>, DbError> {
        Ok(Box::new(self.cursor(sql, binds)?))
    }

    fn dbms_output(&mut self) -> &mut DbmsOutputBuffer {
        self.session
            .function_output
            .drain_into(&mut self.session.dbms_output);
        &mut self.session.dbms_output
    }

    fn schema_name(&self) -> &str {
        &self.session.core.language.schema
    }

    fn check_cancel(&mut self) -> Result<(), DbError> {
        self.cancel.check()
    }

    fn gather_table_stats(&mut self, schema: &str, table: &str) -> Result<(), DbError> {
        self.session.gather_table_stats(schema, table)
    }

    fn enter_package(&mut self, package: Option<String>) -> Option<String> {
        std::mem::replace(&mut self.session.core.language.routine_package, package)
    }

    fn stored_subprogram(
        &mut self,
        name: &str,
    ) -> Result<Option<trixdb_dialect_oracle::plsql::StoredCode>, DbError> {
        let catalog = self
            .session
            .txn_manager.pinned_catalog
            .clone()
            .unwrap_or_else(|| self.session.engine.inner.catalog.pin());
        Ok(trixdb_dialect_oracle::routine::resolve_callable(
            &catalog,
            &self.session.core.language.schema,
            &name.to_uppercase(),
        ))
    }

    fn enter_routine(
        &mut self,
        unit: &trixdb_dialect_oracle::plsql::UnitIdentity,
    ) -> Result<(), DbError> {
        // EXECUTE is checked for the rights running now, on the grants current
        // now; the unit then runs with its owner's rights (or the caller's
        // under AUTHID CURRENT_USER), in the language it was created in.
        // USER stays the session's user.
        let cut = self
            .session
            .txn_manager.pinned_catalog
            .clone()
            .unwrap_or_else(|| self.session.engine.inner.catalog.pin());
        let context = self.session.rights_context(&cut);
        let next = context.enter(unit)?;
        self.session.push_frame(next.rights.clone());
        Ok(())
    }

    fn leave_routine(&mut self) {
        self.session.pop_frame();
    }

    fn note_origin(&mut self, frame: trixdb_core::DefinitionFrame) {
        self.session.function_output.note_origin(frame);
    }

    fn clear_origin(&mut self) {
        self.session.function_output.clear_origin();
    }

    fn materialized_view(&mut self, name: &str) -> Result<(String, String), DbError> {
        let catalog = self
            .session
            .txn_manager.pinned_catalog
            .clone()
            .unwrap_or_else(|| self.session.engine.inner.catalog.pin());
        let parts: Vec<&str> = name.split('.').collect();
        let (schema, object) = match parts.as_slice() {
            [object] => (self.session.core.language.schema.clone(), object.to_uppercase()),
            [schema, object] => (schema.to_uppercase(), object.to_uppercase()),
            _ => return Err(DbError::Syntax(format!("invalid view name `{name}`"))),
        };
        let table = catalog.table(&schema, &object);
        let query = table
            .as_ref()
            .and_then(|table| catalog.table_extras(table.id))
            .and_then(|extras| extras.materialized_query.clone());
        match (table, query) {
            (Some(table), Some(query)) => {
                Ok((format!("\"{}\".\"{}\"", table.schema, table.name), query))
            }
            _ => Err(crate::dialect::oracle::raise::materialized_view_missing(
                &schema, &object,
            )),
        }
    }
}
