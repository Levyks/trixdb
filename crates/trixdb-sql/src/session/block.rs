//! Anonymous PL/SQL blocks: the interpreter runs against this session, so
//! every SQL statement in a block takes the ordinary execution path.

use trixdb_core::{ColumnMeta, DbError, Row, Value};

use super::*;
use crate::plsql::{DbmsOutputBuffer, PlsqlHost, VarValue, execute_block_with_host};
use crate::prepared::{Execution, Outcome, QueryCursor, SessionStatus};

/// Savepoint that makes a failing block undo its own work only.
const BLOCK_SAVEPOINT: &str = "TRIXDB$BLOCK";

impl Session {
    pub(super) fn execute_block(
        &mut self,
        sql: &str,
        binds: &[Value],
    ) -> Result<Execution, DbError> {
        self.repair_pending_statement()?;
        // One cancellation generation covers the whole block; a block run by
        // EXECUTE IMMEDIATE shares its caller's.
        let outer = self.block_cancel.clone();
        let (cancel, slot_guard) = match &outer {
            Some(cancel) => (cancel.clone(), CancelSlotGuard(None)),
            None => {
                let (cancel, signal) = crate::cancel::Cancel::new();
                self.cancel_handle.install(signal);
                (cancel, CancelSlotGuard(Some(self.cancel_handle.clone())))
            }
        };
        let started_in = self.txn.as_ref().map(|txn| txn.txn_id());
        if started_in.is_some() {
            self.savepoint(BLOCK_SAVEPOINT)?;
        }
        self.block_cancel = Some(cancel.clone());
        let result = execute_block_with_host(
            &mut SessionHost {
                session: self,
                cancel: cancel.clone(),
            },
            sql,
            binds,
        );
        self.block_cancel = outer;
        let mut out_binds = match result {
            Ok(out_binds) => {
                if started_in.is_some() {
                    self.release_block_savepoint();
                }
                out_binds
            }
            Err(error) => {
                match started_in {
                    Some(_) if self.rollback_to_savepoint(BLOCK_SAVEPOINT).is_ok() => {
                        self.release_block_savepoint();
                    }
                    // The block rolled back to an earlier savepoint: the
                    // transaction is the caller's and stays.
                    Some(id) if self.txn.as_ref().is_some_and(|txn| txn.txn_id() == id) => {}
                    // What is left is the block's own work, also after it
                    // committed or rolled back.
                    _ => self.rollback()?,
                }
                return Err(error);
            }
        };
        if self.block_cancel.is_none() && self.effective_autocommit() {
            self.commit()?;
        }
        // A returned cursor keeps the block's cancellation generation while
        // the client fetches from it.
        let mut slot_guard = Some(slot_guard);
        for bind in &mut out_binds {
            if let VarValue::Cursor(cursor) = &mut bind.value
                && self.block_cancel.is_none()
                && let Some(flag) = cancel.flag_arc()
                && let Some(guard) = slot_guard.take()
            {
                cursor.attach_cancel(crate::prepared::CursorCancelGuard::new(
                    self.cancel_handle.clone(),
                    flag,
                ));
                guard.disarm();
            }
        }
        Ok(Execution {
            outcome: Outcome::Plsql(out_binds),
            status: SessionStatus {
                in_transaction: self.txn.is_some(),
                autocommit: self.effective_autocommit(),
                warning_count: 0,
            },
        })
    }

    fn release_block_savepoint(&mut self) {
        if let Some(txn) = self.txn.as_mut()
            && txn.release_savepoint(BLOCK_SAVEPOINT).is_ok()
            && let Some(at) = self
                .stat_savepoints
                .iter()
                .rposition(|(name, _)| name == BLOCK_SAVEPOINT)
        {
            self.stat_savepoints.truncate(at);
        }
    }

    /// `DBMS_STATS.GATHER_TABLE_STATS`: the same collection `ANALYZE` runs.
    /// It changes no data, so read-only sessions may run it.
    fn gather_table_stats(&mut self, schema: &str, name: &str) -> Result<(), DbError> {
        self.ensure_txn()?;
        let catalog = self
            .pinned_catalog
            .clone()
            .unwrap_or_else(|| self.engine.inner.catalog.pin());
        let (schema, name) = catalog.resolve_object_name(schema, name);
        let live = self.engine.inner.catalog.pin();
        let allowed = !self.restricted
            || schema == self.config.user
            || crate::security::Access::of(&live, &self.config.user)
                .is_some_and(|access| access.has_system("ANALYZE ANY"));
        let Some(table) = catalog.table(&schema, &name).filter(|_| allowed) else {
            return Err(DbError::Oracle {
                code: 20000,
                message: format!(
                    "Unable to analyze TABLE \"{schema}\".\"{name}\", insufficient privileges or does not exist"
                ),
            });
        };
        let cancel = self
            .block_cancel
            .clone()
            .unwrap_or_else(crate::cancel::Cancel::never);
        let txn = self.txn.as_mut().expect("transaction ensured");
        let gathered = crate::statistics::gather(txn, &catalog, &table, &cancel)?;
        catalog.statistics().publish(table.id, gathered);
        Ok(())
    }
}

struct SessionHost<'a> {
    session: &'a mut Session,
    cancel: crate::cancel::Cancel,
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

    fn open_cursor(&mut self, sql: &str, binds: &[Value]) -> Result<QueryCursor, DbError> {
        self.cursor(sql, binds)
    }

    fn dbms_output(&mut self) -> &mut DbmsOutputBuffer {
        &mut self.session.dbms_output
    }

    fn schema_name(&self) -> &str {
        &self.session.config.schema
    }

    fn check_cancel(&mut self) -> Result<(), DbError> {
        self.cancel.check()
    }

    fn gather_table_stats(&mut self, schema: &str, table: &str) -> Result<(), DbError> {
        self.session.gather_table_stats(schema, table)
    }

    fn stored_subprogram(&mut self, name: &str) -> Result<Option<String>, DbError> {
        use crate::catalog::ProgramUnitKind::{Function, Procedure};
        let catalog = self
            .session
            .pinned_catalog
            .clone()
            .unwrap_or_else(|| self.session.engine.inner.catalog.pin());
        let parts: Vec<&str> = name.split('.').collect();
        let (schema, object) = match parts.as_slice() {
            [object] => (self.session.config.schema.clone(), (*object).to_uppercase()),
            [schema, object] => ((*schema).to_uppercase(), (*object).to_uppercase()),
            _ => return Ok(None),
        };
        Ok([Procedure, Function]
            .into_iter()
            .find_map(|kind| catalog.program_unit(&schema, kind, &object))
            .map(|unit| unit.source.clone()))
    }

    fn materialized_view(&mut self, name: &str) -> Result<(String, String), DbError> {
        let catalog = self
            .session
            .pinned_catalog
            .clone()
            .unwrap_or_else(|| self.session.engine.inner.catalog.pin());
        let parts: Vec<&str> = name.split('.').collect();
        let (schema, object) = match parts.as_slice() {
            [object] => (self.session.config.schema.clone(), object.to_uppercase()),
            [schema, object] => (schema.to_uppercase(), object.to_uppercase()),
            _ => return Err(DbError::Syntax(format!("invalid view name `{name}`"))),
        };
        let table = catalog.table(&schema, &object);
        let query = table
            .as_ref()
            .and_then(|table| catalog.table_extras(table.id))
            .and_then(|extras| extras.materialized_query.clone());
        match (table, query) {
            (Some(table), Some(query)) => Ok((
                format!("\"{}\".\"{}\"", table.schema, table.name),
                query,
            )),
            _ => Err(DbError::Oracle {
                code: 23401,
                message: format!("materialized view \"{schema}\".\"{object}\" does not exist"),
            }),
        }
    }
}
