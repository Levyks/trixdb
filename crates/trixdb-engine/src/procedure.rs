//! Anonymous blocks and calls: one cancellation generation, one savepoint and
//! the session services the procedural runtime calls back into. Every SQL
//! statement in a block takes the ordinary execution path.

use std::sync::Arc;

use trixdb_compiler_port::diagnostics::Condition;
use trixdb_compiler_port::procedure::{
    HostOutcome, OutputBuffer, PackageState, ProceduralHost, StoredCode, UnitIdentity,
    resolve_callable,
};
use trixdb_compiler_port::{
    Effects, HostCursor, PlsqlOutBind, SessionChange, Statement, Target, VarValue,
};
use trixdb_core::cancel::Cancel;
use trixdb_core::{ColumnMeta, DbError, DefinitionFrame, ObjectKind, Row, Value};
use trixdb_ir::mysql::Ty;

use crate::admission::AdmissionEvent;
use crate::cursor::{CursorCancelGuard, QueryCursor};
use crate::result::{Execution, Outcome};
use crate::rights::statistics_denied;
use crate::session::{CancelSlotGuard, Session};

const BLOCK_SAVEPOINT: &str = "TRIXDB$BLOCK";

impl Session {
    /// A block or `CALL` entered as text, through the same stages as any
    /// statement: pending-work repair, admission, authorization, then the
    /// block. Its effect is only that it may run stored code, so a read-only
    /// session or transaction still runs a block that writes nothing; each
    /// statement the block issues is admitted on its own, and a write among
    /// them is refused there. A `CALL` needs `EXECUTE` on its callee before
    /// anything runs.
    pub(crate) fn execute_block(
        &mut self,
        sql: &str,
        binds: &[Value],
        callee: Option<&str>,
    ) -> Result<Execution, DbError> {
        self.txn_manager.repair_pending_statement()?;
        // A dead identity runs nothing, not even the EXECUTE check of a callee,
        // and a block that issues no SQL reaches no later check.
        self.require_live_identity()?;
        self.admit(Effects::code())?;
        if let Some(callee) = callee {
            let cut = self.current_cut();
            if let Some(code) = resolve_callable(&cut, &self.core.language.schema, callee) {
                let context = self.rights_on(&cut);
                let unit = code.unit();
                context
                    .rights
                    .check_execute(&context.security, &unit.owner, &unit.name)?;
            }
        }
        self.observe(AdmissionEvent::Authorized);

        // One cancellation generation covers the whole block; a block run by
        // EXECUTE IMMEDIATE shares its caller's.
        let outer = self.core.block_cancel.clone();
        let (cancel, slot_guard) = match &outer {
            Some(cancel) => (cancel.clone(), CancelSlotGuard::none()),
            None => {
                self.function_output.clear_origin();
                self.core.open_statement_cancel()?
            }
        };
        // A guarded scope must survive a failing block, so the block savepoint
        // is taken even when the guard has run no statement yet.
        if self.core.guarded(&self.txn_manager) {
            self.core.ensure_txn(&self.engine, &mut self.txn_manager)?;
        }
        let started_in = self.txn_manager.txn.as_ref().map(|txn| txn.txn_id());
        if started_in.is_some() {
            self.savepoint(BLOCK_SAVEPOINT)?;
        }
        self.core.block_cancel = Some(cancel.clone());
        let frames = self.frames.len();
        let compiler = Arc::clone(&self.engine.inner.compiler);
        let result = compiler.procedures().run_block(
            &mut SessionHost::new(self, cancel.clone()),
            sql,
            binds,
        );
        self.unwind_frames(frames);
        self.core.block_cancel = outer;
        let returned = match result {
            Ok(returned) => {
                // The block may have ended the transaction, also through DDL.
                if started_in.is_some() && self.txn_manager.has_savepoint(BLOCK_SAVEPOINT) {
                    self.core
                        .release_savepoint_inner(&mut self.txn_manager, BLOCK_SAVEPOINT)?;
                }
                returned
            }
            Err(error) => {
                self.undo_block(started_in)?;
                return Err(error);
            }
        };
        let nested = self.core.block_cancel.is_some();
        if !nested && self.autocommit() {
            self.commit()?;
        }
        let mut returned = returned
            .into_iter()
            .map(session_bind)
            .collect::<Result<Vec<_>, _>>()?;
        // A returned cursor keeps the block's cancellation generation while the
        // client fetches from it.
        if !nested
            && let Some(flag) = cancel.flag_arc()
            && let Some(cursor) = returned.iter_mut().find_map(|bind| match &mut bind.value {
                VarValue::Cursor(cursor) => Some(cursor),
                _ => None,
            })
        {
            cursor.attach_cancel(CursorCancelGuard::new(
                self.core.cancel_handle.clone(),
                flag,
            ));
            slot_guard.disarm();
        }
        Ok(Execution {
            outcome: Outcome::Plsql(returned),
            status: self.status(),
        })
    }

    /// Take back what a failed block did. The caller's own work before the
    /// block stays, also when the block left the transaction it started in.
    fn undo_block(&mut self, started_in: Option<u64>) -> Result<(), DbError> {
        let running = self.txn_manager.txn.as_ref().map(|txn| txn.txn_id());
        match started_in {
            Some(_) if self.txn_manager.has_savepoint(BLOCK_SAVEPOINT) => {
                self.rollback_to_savepoint(BLOCK_SAVEPOINT)?;
                self.core
                    .release_savepoint_inner(&mut self.txn_manager, BLOCK_SAVEPOINT)
            }
            // The block rolled back to an earlier savepoint: the transaction is
            // the caller's and stays.
            Some(_) if started_in == running => Ok(()),
            // What is left is the block's own work, also after it committed or
            // rolled back.
            _ => self.rollback(),
        }
    }

    /// `DBMS_STATS.GATHER_TABLE_STATS`: the same collection and the same
    /// admission as `ANALYZE`. The statistics are published in memory and
    /// nothing is written to storage, so read-only sessions may run either and
    /// neither commits.
    fn gather_table_stats(&mut self, schema: &str, name: &str) -> Result<(), DbError> {
        self.admit(Effects::statistics())?;
        self.core.ensure_txn(&self.engine, &mut self.txn_manager)?;
        let cut = self.current_cut();
        let (schema, name) = cut.resolve_object_name(schema, name);
        let mut plan = trixdb_compiler_port::AccessPlan::default();
        plan.require(trixdb_compiler_port::AccessRequirement::Statistics {
            schema: schema.clone(),
            name: name.clone(),
        });
        let context = self.rights_on(&cut);
        context.rights.check_plan(
            &context.security,
            self.engine.inner.compiler.as_ref(),
            &plan,
        )?;
        self.observe(AdmissionEvent::Authorized);
        if cut.table(&schema, &name).is_none() {
            return Err(statistics_denied(&schema, &name));
        }
        let cancel = self.core.block_cancel.clone().unwrap_or_else(Cancel::never);
        let txn = self.txn_manager.txn.as_mut().expect("transaction ensured");
        crate::command::execute_analyze(
            txn,
            &cut,
            &cancel,
            &trixdb_compiler_port::AnalyzeTable { schema, name },
        )
    }
}

/// The block's OUT bind with the cursor this session opened for it.
fn session_bind(bind: PlsqlOutBind) -> Result<PlsqlOutBind<QueryCursor>, DbError> {
    Ok(PlsqlOutBind {
        label: bind.label,
        value: match bind.value {
            VarValue::Null => VarValue::Null,
            VarValue::Scalar(value) => VarValue::Scalar(value),
            VarValue::Cursor(cursor) => {
                VarValue::Cursor(*cursor.into_any().downcast::<QueryCursor>().map_err(|_| {
                    DbError::Internal("REF CURSOR not opened by this session".into())
                })?)
            }
        },
    })
}

pub(crate) struct SessionHost<'a> {
    session: &'a mut Session,
    cancel: Cancel,
}

impl<'a> SessionHost<'a> {
    pub(crate) fn new(session: &'a mut Session, cancel: Cancel) -> Self {
        Self { session, cancel }
    }

    /// What a statement inside the block left for the interpreter.
    fn outcome(executed: Execution) -> HostOutcome {
        match executed.outcome {
            Outcome::Rows(cursor) => HostOutcome::Rows(Box::new(cursor)),
            _ => HostOutcome::Done,
        }
    }

    fn cursor(&mut self, sql: &str, binds: &[Value]) -> Result<QueryCursor, DbError> {
        match self.session.execute(sql, binds)?.outcome {
            Outcome::Rows(cursor) => Ok(cursor),
            _ => Err(DbError::PlsqlCompile(
                "PL/SQL expected a query returning rows".into(),
            )),
        }
    }
}

impl ProceduralHost for SessionHost<'_> {
    fn run(&mut self, statement: &Arc<Statement>, binds: &[Value]) -> Result<HostOutcome, DbError> {
        self.session.core.language.clear_diagnostics();
        let executed = self.session.execute_statement(statement, None, binds);
        executed.map(Self::outcome)
    }

    fn evaluate(&mut self, query: &Arc<Statement>, binds: &[Value]) -> Result<Value, DbError> {
        let language = &self.session.core.language;
        let row_count = language.row_count;
        // The value belongs to the statement that asked: what it reports is
        // not a statement's own.
        let diagnostics = Arc::clone(&language.diagnostics);
        self.session.core.language.clear_diagnostics();
        let value = match self.session.execute_statement(query, None, binds) {
            Ok(Execution {
                outcome: Outcome::Rows(mut cursor),
                ..
            }) => cursor.next_row().map(|row| {
                row.and_then(|row| row.values.into_iter().next())
                    .unwrap_or(Value::Null)
            }),
            Ok(_) => Err(DbError::Internal("an expression without a value".into())),
            Err(error) => Err(error),
        };
        self.session.core.language.row_count = row_count;
        self.session.core.language.diagnostics = diagnostics;
        value
    }

    fn send_rows(&mut self, schema: Vec<ColumnMeta>, rows: Vec<Row>) -> Result<(), DbError> {
        self.session
            .results
            .push(QueryCursor::from_parts(schema, rows));
        Ok(())
    }

    fn store_value(
        &mut self,
        value: Value,
        column: &trixdb_catalog::ColumnDef,
    ) -> Result<Value, DbError> {
        let env = self.session.core.language.capture_runtime_frame().env;
        if let Some(env) = &env {
            env.set_strict_write(env.modes.strict());
        }
        trixdb_rowstore::values::coerce_column(value, column, env.as_deref())
    }

    fn user_variable(&mut self, name: &str) -> Value {
        self.session.core.language.user_variables.get(name).0
    }

    fn set_user_variable(&mut self, name: &str, value: Value) -> Result<(), DbError> {
        self.session.core.language.set_user_variable(name, value);
        Ok(())
    }

    fn set_user_variable_typed(
        &mut self,
        name: &str,
        value: Value,
        ty: trixdb_ir::mysql::Ty,
    ) -> Result<(), DbError> {
        self.session
            .core
            .language
            .set_user_variable_typed(name, value, ty);
        Ok(())
    }

    fn system_variable(&mut self, name: &str) -> Result<Value, DbError> {
        self.session.core.language.system_variable(name)
    }

    fn set_system_variable(&mut self, name: &str, value: Value) -> Result<(), DbError> {
        let ty = Ty::of_value(&value);
        self.session.change_session(SessionChange::Assign(vec![(
            Target::system(name),
            Some((value, ty)),
        )]))
    }

    fn conditions(&self) -> Vec<Condition> {
        self.session.conditions()
    }

    fn set_conditions(&mut self, conditions: Vec<Condition>) {
        self.session.set_conditions(conditions);
    }

    fn row_count(&self) -> i64 {
        self.session.core.language.row_count
    }

    fn set_row_count(&mut self, rows: i64) {
        self.session.core.language.row_count = rows;
    }

    fn prepare_statement(&mut self, name: &str, text: &str) -> Result<(), DbError> {
        self.session.prepare_named(name, text)
    }

    fn execute_prepared(&mut self, name: &str, binds: &[Value]) -> Result<HostOutcome, DbError> {
        let statement = self.session.named_statement(name)?;
        if statement.layout.arity != binds.len() {
            return Err(DbError::Rule(trixdb_core::Rule::ExecuteArguments));
        }
        self.run(&statement, binds)
    }

    fn deallocate_prepared(&mut self, name: &str) -> Result<(), DbError> {
        self.session.deallocate_named(name)
    }

    fn routine_depth(&self, unit: &UnitIdentity) -> usize {
        self.session.unit_depth(&unit.owner, &unit.name)
    }

    fn run_foreign_block(
        &mut self,
        block: &str,
        binds: &[Value],
    ) -> Result<Vec<PlsqlOutBind>, DbError> {
        // The block is one unit of work of its own language; what it leaves
        // pending is then committed as a statement would be.
        let commits = std::mem::replace(&mut self.session.core.block_commits, false);
        let executed = self.session.execute_block(block, binds, None);
        self.session.core.block_commits = commits;
        let Outcome::Plsql(returned) = executed?.outcome else {
            return Err(DbError::Internal("a block without an outcome".into()));
        };
        if self
            .session
            .core
            .effective_autocommit(&self.session.txn_manager)
        {
            self.session.commit()?;
        }
        Ok(returned
            .into_iter()
            .map(|bind| PlsqlOutBind {
                label: bind.label,
                value: match bind.value {
                    VarValue::Null => VarValue::Null,
                    VarValue::Scalar(value) => VarValue::Scalar(value),
                    VarValue::Cursor(cursor) => VarValue::Cursor(Box::new(cursor) as _),
                },
            })
            .collect())
    }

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
            Outcome::Command | Outcome::Plsql(_) | Outcome::Call(_) => 0,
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

    fn output(&mut self) -> &mut OutputBuffer {
        self.session
            .function_output
            .drain_into(&mut self.session.output);
        &mut self.session.output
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

    fn package_state(&self) -> Option<Arc<PackageState>> {
        Some(Arc::clone(&self.session.core.language.package_state))
    }

    fn stored_subprogram(&mut self, name: &str) -> Result<Option<StoredCode>, DbError> {
        Ok(resolve_callable(
            &self.session.current_cut(),
            &self.session.core.language.schema,
            &name.to_uppercase(),
        ))
    }

    fn enter_routine(&mut self, unit: &UnitIdentity) -> Result<(), DbError> {
        // EXECUTE is checked for the rights running now, on the grants current
        // now; the unit then runs with its owner's rights (or the caller's
        // under AUTHID CURRENT_USER), in the language it was created in.
        // USER stays the session's user.
        let cut = self.session.current_cut();
        let next = self.session.rights_on(&cut).enter(unit)?;
        self.session
            .push_frame(next.rights.clone(), (unit.owner.clone(), unit.name.clone()));
        Ok(())
    }

    fn leave_routine(&mut self) {
        let depth = self.session.frames.len().saturating_sub(1);
        self.session.unwind_frames(depth);
    }

    fn note_origin(&mut self, frame: DefinitionFrame) {
        self.session.function_output.note_origin(frame);
    }

    fn clear_origin(&mut self) {
        self.session.function_output.clear_origin();
    }

    fn materialized_view(&mut self, name: &str) -> Result<(String, String), DbError> {
        let catalog = self.session.current_cut();
        let parts: Vec<&str> = name.split('.').collect();
        let (schema, object) = match parts.as_slice() {
            [object] => (
                self.session.core.language.schema.clone(),
                object.to_uppercase(),
            ),
            [schema, object] => (schema.to_uppercase(), object.to_uppercase()),
            _ => return Err(DbError::Syntax(format!("invalid view name `{name}`"))),
        };
        catalog
            .table(&schema, &object)
            .and_then(|table| {
                let query = catalog.table_extras(table.id)?.materialized_query.clone()?;
                Some((format!("\"{}\".\"{}\"", table.schema, table.name), query))
            })
            .ok_or_else(|| DbError::DropTargetMissing {
                kind: ObjectKind::MaterializedView,
                name: format!("{schema}.{object}"),
            })
    }
}
