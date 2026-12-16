//! Anonymous PL/SQL blocks: the interpreter runs against this session, so
//! every SQL statement in a block takes the ordinary execution path.

use trixdb_core::{ColumnMeta, DbError, Row, Value};

use super::*;
use crate::prepared::{Outcome, QueryCursor};
use trixdb_dialect_oracle::plsql::{
    DbmsOutputBuffer, HostCursor, PlsqlHost, PlsqlOutBind, VarValue,
};

/// Savepoint that makes a failing block undo its own work only.
pub(super) const BLOCK_SAVEPOINT: &str = "TRIXDB$BLOCK";



/// The block's OUT binds with the cursors this session opened for them.
pub(super) fn session_binds(binds: Vec<PlsqlOutBind>) -> Result<Vec<PlsqlOutBind<QueryCursor>>, DbError> {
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

pub(super) struct SessionHost<'a> {
    pub(super) session: &'a mut Session,
    pub(super) cancel: trixdb_core::cancel::Cancel,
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
        let outer = self.session.frontend.returning.replace(Vec::new());
        let executed = self.execute_sql(sql, binds);
        let rows = std::mem::replace(&mut self.session.frontend.returning, outer);
        executed?;
        Ok(rows.unwrap_or_default())
    }

    fn open_cursor(&mut self, sql: &str, binds: &[Value]) -> Result<Box<dyn HostCursor>, DbError> {
        Ok(Box::new(self.cursor(sql, binds)?))
    }

    fn dbms_output(&mut self) -> &mut DbmsOutputBuffer {
        self.session
            .frontend.function_output
            .drain_into(&mut self.session.frontend.dbms_output);
        &mut self.session.frontend.dbms_output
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
        self.session.frontend.function_output.note_origin(frame);
    }

    fn clear_origin(&mut self) {
        self.session.frontend.function_output.clear_origin();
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
