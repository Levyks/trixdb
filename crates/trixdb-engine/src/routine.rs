//! Runtime invocation of stored PL/SQL functions called from SQL.

use std::sync::Arc;

use trixdb_core::{ColumnMeta, DbError, Row, Value};
use trixdb_dialect_oracle::plsql::{DbmsOutputBuffer, PlsqlHost, StoredCode, UnitIdentity};
use trixdb_dialect_oracle::routine::{GET_DDL, resolve_callable};

use crate::planner::ReadContext;
use crate::subquery_runner::ScalarSubqueryRuntime;

/// Run the stored function `qualified` with `args` against the read view the
/// running statement holds.
pub(crate) fn call_function(
    runtime: &ScalarSubqueryRuntime,
    txn: &trixdb_storage::Transaction,
    qualified: &str,
    args: Vec<Value>,
) -> Result<Value, DbError> {
    let mut host = ReadOnlyHost {
        runtime,
        txn,
        output: DbmsOutputBuffer::new(),
        frames: crate::rights::Frames::new(runtime.rights.sql_call()?),
    };
    if qualified == GET_DDL {
        let text = |index: usize| -> Option<String> {
            match args.get(index) {
            Some(Value::Null) | None => None,
            Some(Value::Varchar(text)) => Some(text.clone()),
            Some(other) => Some(format!("{other:?}")),
            }
        };
        let (Some(kind), Some(name)) = (text(0), text(1)) else {
            return Ok(Value::Null);
        };
        let ddl = trixdb_dialect_oracle::plsql::try_dbms_metadata_get_ddl(&mut host, &kind, &name, text(2).as_deref())?;
        return Ok(Value::Varchar(ddl));
    }
    let result = trixdb_dialect_oracle::plsql::call_function_with_host(&mut host, qualified, args);
    // Lines a function wrote stay even when it failed.
    runtime.rights.output.deliver(host.output);
    result
}

/// A PL/SQL host that can query but not modify, so a function called from SQL
/// cannot change the data its own statement is reading.
struct ReadOnlyHost<'a> {
    runtime: &'a ScalarSubqueryRuntime,
    txn: &'a trixdb_storage::Transaction,
    output: DbmsOutputBuffer,
    /// The rights of the unit running now, innermost last; the first is the
    /// calling statement's. Each unit's SQL is checked against its own, and
    /// its names resolve in the schema of its frame.
    frames: crate::rights::Frames,
}

impl PlsqlHost for ReadOnlyHost<'_> {
    fn numbered_binds(&self) -> bool {
        self.frames
            .config(&self.runtime.config)
            .semantics()
            .numbered_binds
    }

    fn query_rows(
        &mut self,
        sql: &str,
        binds: &[Value],
    ) -> Result<(Vec<ColumnMeta>, Vec<Row>), DbError> {
        // The SQL of a stored function parses and binds under the running
        // definition's language/schema context, independent of the caller's
        // dialect (G13.B/C).
        let frame = Arc::clone(self.frames.current());
        let config = self.frames.config(&self.runtime.config);
        let parsed = crate::parser::parse_statement(sql, config.dialect)?;
        let sqlparser::ast::Statement::Query(query) = &parsed.statement else {
            return Err(DbError::DmlInQuery);
        };
        // The SQL of a stored function is checked against the rights of the
        // function's owner, on the security view of the calling statement.
        frame
            .rights
            .check_statement(&frame.security, &parsed, &config)?;
        let ctx = ReadContext {
            txn: self.txn,
            frozen: &self.runtime.frozen,
            catalog: &self.runtime.catalog,
            config: &config,
            binds,
            layout: &parsed.bind_layout,
            partition_trace: None,
            explain_only: false,
            view_path: &[],
            instr: None,
            cancel: self.runtime.cancel.clone(),
            subquery_outer: None,
            outer_used_out: None,
            storage: Some(self.runtime.storage.clone()),
            catalog_pin: Some(self.runtime.catalog.clone()),
            pending_stat_churn: None,
            for_update: None,
            cte_rows: &[],
            rights: frame,
            slots: None,
        };
        crate::planner::collect_planned(query, &ctx)
    }

    fn execute_sql(&mut self, _sql: &str, _binds: &[Value]) -> Result<u64, DbError> {
        Err(DbError::DmlInQuery)
    }

    fn execute_returning(&mut self, _sql: &str, _binds: &[Value]) -> Result<Vec<Row>, DbError> {
        Err(DbError::DmlInQuery)
    }

    fn dbms_output(&mut self) -> &mut DbmsOutputBuffer {
        &mut self.output
    }

    fn check_cancel(&mut self) -> Result<(), DbError> {
        self.runtime.cancel.check()
    }

    fn schema_name(&self) -> &str {
        self.frames.schema(&self.runtime.config.schema)
    }

    fn stored_subprogram(&mut self, name: &str) -> Result<Option<StoredCode>, DbError> {
        Ok(resolve_callable(
            &self.runtime.catalog,
            self.frames.schema(&self.runtime.config.schema),
            &name.to_uppercase(),
        ))
    }

    fn enter_routine(&mut self, unit: &UnitIdentity) -> Result<(), DbError> {
        self.frames.enter(unit)
    }

    fn leave_routine(&mut self) {
        self.frames.leave();
    }

    fn note_origin(&mut self, frame: trixdb_core::DefinitionFrame) {
        self.runtime.rights.output.note_origin(frame);
    }

    fn clear_origin(&mut self) {
        self.runtime.rights.output.clear_origin();
    }
}
