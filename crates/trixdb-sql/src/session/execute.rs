//! Direct and prepared statement execution paths.

use crate::dialect::BindConfig as _;
use crate::dialect::BindConfigExt as _;
use std::sync::Arc;

use sqlparser::ast::Statement;
use trixdb_core::{ColumnMeta, DataType, DbError, Row, Value};
use trixdb_storage::Transaction;

use super::*;
use crate::config::LanguageState;
use crate::ddl::{
    create_index, create_sequence, create_view, drop_object, truncate_table_partitions,
};
use crate::dml::{delete_tracked, insert_tracked, update_tracked};
use crate::frontend_compiler::direct::{DirectOutput, DirectPlan, execute_snapshot, execute_txn};
use crate::frontend_compiler::{
    QueryColumnUsage, QueryProgram, ReadContext, plan_query, plan_query_with_column_usage,
};
use crate::mutation_program::WriteProgramSlot;
use crate::parser::{ParsedStatement, StatementExtension};
use trixdb_executor::operators::collect;
use trixdb_frontend_support::script::ProceduralEntry;

/// Completed non-streaming statement output: either materialized rows
/// (the simple fast path and sequence-deferred projections) or a mutation
/// count. Crate-private â€” the public surface is `prepared::Outcome`.
type PreparedExecution<'b> = (
    Arc<str>,
    Arc<ParsedStatement>,
    std::borrow::Cow<'b, [Value]>,
    Arc<WriteProgramSlot>,
);

type PreparedParse = (Arc<str>, Arc<ParsedStatement>, Arc<WriteProgramSlot>);

pub(crate) enum DoneOutput {
    Rows {
        schema: Vec<ColumnMeta>,
        rows: Vec<Row>,
    },
    Affected(u64),
    /// Mutation completion carrying matched/changed counts when the
    /// frontend distinguishes them (G17.C).
    Write {
        affected: u64,
        matched: Option<u64>,
        changed: Option<u64>,
    },
}

pub(crate) enum StatementOutput {
    Done(DoneOutput),
    Stream {
        cancel: Option<crate::prepared::CursorCancelGuard>,
        exec: Box<dyn trixdb_executor::operators::Executor>,
        schema: Vec<trixdb_core::ColumnMeta>,
    },
}

/// Query artifacts a prepared handle compiled once; the caller has already
/// validated that they belong to the current generation.
#[derive(Default)]
pub(crate) struct Precompiled {
    pub(crate) usage: Option<Arc<QueryColumnUsage>>,
    pub(crate) plan: Option<Arc<DirectPlan>>,
    pub(crate) program: Option<Arc<QueryProgram>>,
    /// Prepared-handle validity proof rechecked against the statement's
    /// actual pinned cut immediately before effects (G05.B).
    pub(crate) validity: Option<trixdb_ir::Validity>,
}

pub(crate) struct PreparedQuery<'a> {
    pub(crate) column_usage: Option<&'a QueryColumnUsage>,
    pub(crate) simple_plan: Option<Arc<DirectPlan>>,
    pub(crate) query_program: Option<Arc<QueryProgram>>,
    pub(crate) compile_program: bool,
    pub(crate) compiled_program_out: &'a mut Option<Option<Arc<QueryProgram>>>,
    pub(crate) instr: &'a std::sync::Arc<crate::controls::PlanInstrumentation>,
}

impl PreparedQuery<'_> {
    /// Operators for one execution of `query`: opened from the compiled
    /// program when one applies to this catalog cut, compiling it first if
    /// this statement's cache entry asks for one, otherwise planned from the
    /// syntax tree.
    fn plan(
        self,
        query: &sqlparser::ast::Query,
        ctx: &ReadContext<'_, '_>,
    ) -> Result<trixdb_executor::PlannedQuery, DbError> {
        let generation = ctx.catalog.generation();
        if let Some(program) = self
            .query_program
            .as_ref()
            .filter(|program| program.is_current(generation))
        {
            return program.open(ctx);
        }
        let Some(usage) = self.column_usage else {
            return plan_query(query, ctx);
        };
        if self.compile_program {
            let compiled = QueryProgram::compile(query, ctx, usage)?.map(Arc::new);
            *self.compiled_program_out = Some(compiled.clone());
            if let Some(program) = compiled {
                return program.open(ctx);
            }
        }
        plan_query_with_column_usage(query, ctx, usage)
    }
}

/// Immutable execution environment for one statement (C3): engine handle,
/// session configuration and the transaction-pinned catalog cut.
pub(crate) struct StatementEnv<'a> {
    pub(crate) engine: &'a Engine,
    pub(crate) config: &'a LanguageState,
    pub(crate) catalog: &'a crate::catalog::CatalogState,
    /// The pinned catalog cut as an Arc: scalar-subquery evaluation operators
    /// are 'static and capture this for runtime re-planning.
    pub(crate) catalog_pin: &'a std::sync::Arc<crate::catalog::CatalogState>,
    /// Cooperative cancellation token of the executing statement, threaded
    /// into scan and blocking operators.
    pub(crate) cancel: trixdb_core::cancel::Cancel,
    /// Uncommitted table churn in this transaction, visible only to the owning session.
    pub(crate) pending_stat_churn: &'a std::collections::BTreeMap<u32, u64>,
    pub(crate) read_committed: bool,
    pub(crate) snapshot_seq: u64,
    pub(crate) rc_retry: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Nesting of trigger bodies that issued DML which fired further triggers.
    pub(crate) trigger_depth: std::cell::Cell<usize>,
    /// Zero-based row the statement's own DML loop was processing when it
    /// failed; fresh for every attempt.
    pub(crate) fault_row: std::cell::Cell<Option<u64>>,
    /// Session values captured once for this statement. Nested statements
    /// receive their own frame.
    pub(crate) slots: &'a trixdb_ir::RuntimeSlotFrame,
    /// Session state that nested executions of this statement add to.
    pub(crate) nested: &'a std::cell::RefCell<NestedState>,
}

/// What trigger bodies share with the statement that fired them (G13.C): the
/// `DBMS_OUTPUT` buffer and `CURRVAL` state, handed from each nested frame to
/// the next and merged into the session when the statement ends.
#[derive(Default)]
pub(crate) struct NestedState {
    output: trixdb_dialect_oracle::plsql::DbmsOutputBuffer,
    sequence_currval: trixdb_executor::seqproj::SequenceCurrval,
    /// `CURRVAL` as the session had it when the statement started.
    seeded: std::collections::HashMap<u32, i64>,
    /// Present when the caller of the running statement wants its `RETURNING`
    /// rows, which it then holds.
    returning: Option<Vec<Row>>,
    /// Descriptors of those rows.
    returning_schema: Vec<ColumnMeta>,
    /// Tables whose row-level trigger is currently running; a nested body
    /// may not read them (ORA-04091).
    mutating_tables: Vec<(String, String)>,
}

impl NestedState {
    fn seeded(session: &trixdb_executor::seqproj::SequenceCurrval) -> Self {
        let mut state = Self::default();
        state.seeded.clone_from(session);
        state.sequence_currval.clone_from(session);
        state
    }

    /// Apply what nested executions produced; sequences they did not move keep
    /// the value the statement itself left in the session.
    fn merge_into(
        self,
        output: &mut trixdb_dialect_oracle::plsql::DbmsOutputBuffer,
        currval: &mut trixdb_executor::seqproj::SequenceCurrval,
    ) {
        output.absorb(self.output);
        for (sequence, value) in self.sequence_currval.iter() {
            if self.seeded.get(sequence) != Some(value) {
                currval.insert(*sequence, *value);
            }
        }
    }
}

impl<'a> StatementEnv<'a> {
    /// The same environment with another session configuration (the schema of
    /// a stored unit's frame). The trigger nesting depth carries over.
    fn with_config<'b>(&'b self, config: &'b LanguageState) -> StatementEnv<'b> {
        StatementEnv {
            engine: self.engine,
            config,
            catalog: self.catalog,
            catalog_pin: self.catalog_pin,
            cancel: self.cancel.clone(),
            pending_stat_churn: self.pending_stat_churn,
            read_committed: self.read_committed,
            snapshot_seq: self.snapshot_seq,
            rc_retry: std::sync::Arc::clone(&self.rc_retry),
            trigger_depth: std::cell::Cell::new(self.trigger_depth.get()),
            fault_row: std::cell::Cell::new(None),
            slots: self.slots,
            nested: self.nested,
        }
    }
}

/// Runs trigger bodies for one statement: each body's SQL executes through
/// [`Session::execute_statement`] in the triggering statement's transaction.
struct SessionTriggers<'a, 'e> {
    env: &'a StatementEnv<'e>,
    /// The parent statement's authorization; nested statements derive theirs
    /// from it.
    authorized: &'a Authorized<'a>,
}

impl crate::dml::DmlTriggerHost for SessionTriggers<'_, '_> {
    fn table_triggers<'t>(
        &'t self,
        catalog: &trixdb_catalog::CatalogState,
        table: &trixdb_catalog::TableDef,
    ) -> Result<Option<Box<dyn crate::dml::DmlTableTriggers + 't>>, DbError> {
        crate::trigger::table_triggers(
            self,
            crate::trigger_compiler::compiler(),
            catalog,
            table,
        )
    }
}

impl crate::trigger::TriggerDriver for SessionTriggers<'_, '_> {
    fn observe_sequences(&self, allocated: std::collections::HashMap<u32, i64>) {
        let mut nested = self.env.nested.borrow_mut();
        for (sequence, value) in allocated {
            nested.sequence_currval.insert(sequence, value);
        }
    }

    fn run(
        &self,
        txn: &mut Transaction,
        unit: &crate::catalog::ProgramUnitDef,
        trigger: &trixdb_compiler_port::CompiledTrigger,
        event: trixdb_compiler_port::TriggerEvent,
        old: Option<Vec<(String, Value)>>,
        new: Option<Vec<(String, Value)>>,
    ) -> Result<Option<Vec<(String, Value)>>, DbError> {
        const MAX_DEPTH: usize = 32;
        let depth = self.env.trigger_depth.get();
        if depth >= MAX_DEPTH {
            return Err(DbError::Rule(trixdb_core::Rule::RecursionDepth(
                MAX_DEPTH as u32,
            )));
        }
        self.env.trigger_depth.set(depth + 1);
        // A trigger body always runs with the rights of the schema that owns
        // the trigger, in the language it was created in, on the security view
        // of the firing statement. Session restrictions carry over.
        let frame =
            self.authorized
                .context()
                .trigger_frame(&unit.schema, unit.owner_id, &unit.creation);
        let (output, sequence_currval) = {
            let mut nested = self.env.nested.borrow_mut();
            (
                std::mem::take(&mut nested.output),
                std::mem::take(&mut nested.sequence_currval),
            )
        };
        let mut host = TriggerHost {
            env: self.env,
            authorized: self.authorized,
            frames: crate::rights::Frames::new(frame),
            txn,
            sequence_currval,
            output,
            instr: Arc::new(crate::controls::PlanInstrumentation::new()),
        };
        let header = trigger.header.clone();
        let dialect_compiled = crate::trigger_compiler::dialect_compiled(trigger)
            .ok_or_else(|| DbError::Internal("trigger program is not an Oracle trigger".into()))?;
        let definition = format!("{}.{}", unit.schema, unit.name);
        let mutating = (header.for_each_row
            && header.timing != trixdb_compiler_port::TriggerTiming::InsteadOf)
            .then(|| {
                let (schema, table) = match header.table.as_slice() {
                    [table] => (unit.creation.schema.clone(), table.clone()),
                    [schema, table] => (schema.clone(), table.clone()),
                    _ => return None,
                };
                let (schema, table) = self.env.catalog.resolve_object_name(&schema, &table);
                Some((schema, table))
            })
            .flatten();
        if let Some(pair) = &mutating {
            self.env
                .nested
                .borrow_mut()
                .mutating_tables
                .push(pair.clone());
        }
        let result = trixdb_dialect_oracle::plsql::run_compiled_trigger(
            &mut host,
            dialect_compiled,
            crate::trigger_compiler::dialect_event(event),
            old,
            new,
            (&definition, &unit.source),
        );
        if mutating.is_some() {
            self.env.nested.borrow_mut().mutating_tables.pop();
        }
        {
            let mut nested = self.env.nested.borrow_mut();
            nested.output = host.output;
            nested.sequence_currval = host.sequence_currval;
        }
        self.env.trigger_depth.set(depth);
        // The outer caller learns which definition failed.
        result.map_err(|error| {
            trixdb_dialect_oracle::plsql::with_definition_cause(error, &unit.schema, &unit.name)
        })
    }
}

/// The SQL a trigger body issues runs as nested statements of the same transaction.
struct TriggerHost<'a, 'e> {
    env: &'a StatementEnv<'e>,
    authorized: &'a Authorized<'a>,
    /// The rights of the unit running now, innermost last: the trigger's
    /// owner, then the owner of each stored unit its body calls. They also
    /// decide the schema the body's names resolve in.
    frames: crate::rights::Frames,
    txn: &'a mut Transaction,
    sequence_currval: trixdb_executor::seqproj::SequenceCurrval,
    output: trixdb_dialect_oracle::plsql::DbmsOutputBuffer,
    instr: Arc<crate::controls::PlanInstrumentation>,
}

impl TriggerHost<'_, '_> {
    fn run(&mut self, sql: &str, binds: &[Value]) -> Result<StatementOutput, DbError> {
        // Trigger bodies parse and bind in the language they were created in
        // and resolve names in the frame's schema, whatever dialect the firing
        // session speaks (G13.B/C).
        let def_config = self.frames.config(self.env.config).into_owned();
        let parsed = crate::parser::parse_statement(sql, def_config.dialect)?;
        let mutating = self.env.nested.borrow().mutating_tables.clone();
        if !mutating.is_empty() {
            let mut offending = None;
            let _ = sqlparser::ast::visit_relations(&parsed.statement, |name| {
                let Ok(parts) = crate::parser::object_name_parts(name, &def_config) else {
                    return std::ops::ControlFlow::<()>::Continue(());
                };
                let (schema, table) = crate::dialect::resolve_schema_name(&parts, &def_config);
                let (schema, table) = self.env.catalog.resolve_object_name(&schema, &table);
                if mutating.iter().any(|(s, t)| *s == schema && *t == table) {
                    offending = Some(format!("{schema}.{table}"));
                    return std::ops::ControlFlow::Break(());
                }
                std::ops::ControlFlow::Continue(())
            });
            if let Some(table) = offending {
                return Err(DbError::Rule(trixdb_core::Rule::MutatingTable(table)));
            }
        }
        let nested = Authorized::authorize_nested(
            self.authorized,
            self.frames.current(),
            &def_config,
            &parsed,
        )?;
        let nested_slots = def_config.capture_runtime_frame();
        let def_env = StatementEnv {
            engine: self.env.engine,
            config: &def_config,
            catalog: self.env.catalog,
            catalog_pin: self.env.catalog_pin,
            cancel: self.env.cancel.clone(),
            pending_stat_churn: self.env.pending_stat_churn,
            read_committed: self.env.read_committed,
            snapshot_seq: self.env.snapshot_seq,
            rc_retry: std::sync::Arc::clone(&self.env.rc_retry),
            trigger_depth: std::cell::Cell::new(self.env.trigger_depth.get()),
            fault_row: std::cell::Cell::new(None),
            slots: &nested_slots,
            nested: self.env.nested,
        };
        let mut compiled = None;
        let mut churn = Vec::new();
        // Triggers this statement fires continue from this body's state.
        let before = {
            let mut nested = self.env.nested.borrow_mut();
            nested.output = std::mem::take(&mut self.output);
            nested.sequence_currval.clone_from(&self.sequence_currval);
            nested.sequence_currval.clone()
        };
        let nested_write_program = WriteProgramSlot::default();
        let executed = Session::execute_statement(
            &def_env,
            &nested,
            &mut *self.txn,
            &mut self.sequence_currval,
            &parsed,
            binds,
            &nested_write_program,
            PreparedQuery {
                column_usage: None,
                simple_plan: None,
                query_program: None,
                compile_program: false,
                compiled_program_out: &mut compiled,
                instr: &self.instr,
            },
            &mut churn,
        );
        {
            let mut nested = self.env.nested.borrow_mut();
            self.output = std::mem::take(&mut nested.output);
            for (sequence, value) in nested.sequence_currval.iter() {
                if before.get(sequence) != Some(value) {
                    self.sequence_currval.insert(*sequence, *value);
                }
            }
        }
        let (output, _) = executed?;
        Ok(output)
    }
}

impl trixdb_dialect_oracle::plsql::PlsqlHost for TriggerHost<'_, '_> {
    fn numbered_binds(&self) -> bool {
        self.frames
            .config(self.env.config)
            .semantics()
            .numbered_binds
    }

    fn query_rows(
        &mut self,
        sql: &str,
        binds: &[Value],
    ) -> Result<(Vec<ColumnMeta>, Vec<Row>), DbError> {
        match self.run(sql, binds)? {
            StatementOutput::Done(DoneOutput::Rows { schema, rows }) => Ok((schema, rows)),
            StatementOutput::Done(DoneOutput::Affected(_) | DoneOutput::Write { .. }) => {
                Ok((Vec::new(), Vec::new()))
            }
            StatementOutput::Stream {
                mut exec, schema, ..
            } => {
                let mut rows = Vec::new();
                while let Some(row) = exec.next_row()? {
                    rows.push(row);
                }
                Ok((schema, rows))
            }
        }
    }

    fn execute_sql(&mut self, sql: &str, binds: &[Value]) -> Result<u64, DbError> {
        match self.run(sql, binds)? {
            StatementOutput::Done(DoneOutput::Affected(n)) => Ok(n),
            StatementOutput::Done(DoneOutput::Write { affected, .. }) => Ok(affected),
            StatementOutput::Done(DoneOutput::Rows { rows, .. }) => Ok(rows.len() as u64),
            StatementOutput::Stream { mut exec, .. } => {
                let mut n = 0;
                while exec.next_row()?.is_some() {
                    n += 1;
                }
                Ok(n)
            }
        }
    }

    fn execute_returning(&mut self, sql: &str, binds: &[Value]) -> Result<Vec<Row>, DbError> {
        let outer = self.env.nested.borrow_mut().returning.replace(Vec::new());
        let executed = self.execute_sql(sql, binds);
        let rows = std::mem::replace(&mut self.env.nested.borrow_mut().returning, outer);
        executed?;
        Ok(rows.unwrap_or_default())
    }

    fn dbms_output(&mut self) -> &mut trixdb_dialect_oracle::plsql::DbmsOutputBuffer {
        &mut self.output
    }

    fn check_cancel(&mut self) -> Result<(), DbError> {
        self.env.cancel.check()
    }

    fn schema_name(&self) -> &str {
        self.frames.schema(&self.env.config.schema)
    }

    fn stored_subprogram(
        &mut self,
        name: &str,
    ) -> Result<Option<trixdb_dialect_oracle::plsql::StoredCode>, DbError> {
        Ok(trixdb_dialect_oracle::routine::resolve_callable(
            self.env.catalog,
            self.frames.schema(&self.env.config.schema),
            &name.to_uppercase(),
        ))
    }

    fn enter_routine(
        &mut self,
        unit: &trixdb_dialect_oracle::plsql::UnitIdentity,
    ) -> Result<(), DbError> {
        self.frames.enter(unit)
    }

    fn leave_routine(&mut self) {
        self.frames.leave();
    }

    fn note_origin(&mut self, frame: trixdb_core::DefinitionFrame) {
        self.authorized.context().output.note_origin(frame);
    }

    fn clear_origin(&mut self) {
        self.authorized.context().output.clear_origin();
    }
}

impl Session {
    pub fn execute(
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

    /// Drop the definition frames of an earlier request. A statement inside a
    /// block keeps them: its failure may still travel outward.
    fn forget_origin(&mut self) {
        if self.core.block_cancel.is_none() {
            self.function_output.clear_origin();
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
                        generated_id: self.sequence_currval.generated_id.take(),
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
                        generated_id: self.sequence_currval.generated_id.take(),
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
    pub(super) fn execute_synthetic(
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

    /// Execute one row-producing statement and return its cursor directly
    /// (E4): the convenience surface for the dominant embedded case. Kinds
    /// are validated against the parsed statement BEFORE any execution â€”
    /// a mutation or command passed here fails without touching data,
    /// consuming sequences or opening transaction state beyond the parse
    /// preamble. The cursor is lazy exactly as `execute` cursors are.
    pub fn query(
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
                .text_cache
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
                    .text_cache
                    .probe_norm(&norm_sql, super::prepared::parse_language(&self.core.language))
                {
                    hit
                } else {
                    let parsed = Arc::new(crate::parser::parse_statement(
                        &norm_sql,
                        self.core.language.dialect,
                    )?);
                    let (text, slot) = if parsed.account.is_none() {
                        self.text_cache.insert_norm(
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
                    self.text_cache.insert_normalized_exact(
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
                .text_cache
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
            self.function_output.clear_origin();
        }
        let (cancel, slot_guard) = match self.core.block_cancel.clone() {
            Some(cancel) => (cancel, CancelSlotGuard(None)),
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
        // than ordinary savepoint-wrapped work (D3.6). They dispatch before
        // ensure_txn: control flow must never open a storage snapshot just
        // to close or observe one, and an unsupported clause fails without
        // changing any active state.
        match &parsed.statement {
            Statement::Commit { .. } => {
                self.commit()?;
                return Ok(StatementOutput::Done(DoneOutput::Affected(0)));
            }
            Statement::Rollback { savepoint, .. } => {
                if let Some(name) = savepoint {
                    self.rollback_to_savepoint(&name.value)?;
                } else {
                    self.rollback()?;
                }
                return Ok(StatementOutput::Done(DoneOutput::Affected(0)));
            }
            Statement::Savepoint { name } => {
                self.savepoint(&name.value)?;
                return Ok(StatementOutput::Done(DoneOutput::Affected(0)));
            }
            Statement::ReleaseSavepoint { name } => {
                self.release_savepoint(&name.value)?;
                return Ok(StatementOutput::Done(DoneOutput::Affected(0)));
            }
            Statement::StartTransaction { modes, .. } => {
                self.start_transaction(modes)?;
                return Ok(StatementOutput::Done(DoneOutput::Affected(0)));
            }
            Statement::Set(sqlparser::ast::Set::SetTransaction { modes, .. }) => {
                if self.txn_manager.txn.is_some() {
                    return Err(crate::dialect::oracle::raise::set_transaction_not_first());
                }
                let mut requested_iso: Option<IsolationLevel> = None;
                let mut read_only = false;
                for mode in modes {
                    match mode {
                        sqlparser::ast::TransactionMode::AccessMode(
                            sqlparser::ast::TransactionAccessMode::ReadWrite,
                        ) => {}
                        sqlparser::ast::TransactionMode::AccessMode(
                            sqlparser::ast::TransactionAccessMode::ReadOnly,
                        ) if self.core.language.semantics().strict_transaction_modes => {
                            read_only = true;
                        }
                        sqlparser::ast::TransactionMode::IsolationLevel(level) => match level {
                            sqlparser::ast::TransactionIsolationLevel::ReadCommitted => {
                                requested_iso = Some(IsolationLevel::ReadCommitted);
                            }
                            sqlparser::ast::TransactionIsolationLevel::Serializable
                                if self.core.language.semantics().strict_transaction_modes =>
                            {
                                requested_iso = Some(IsolationLevel::Snapshot);
                            }
                            other => {
                                return Err(DbError::Unsupported(format!(
                                    "SET TRANSACTION ISOLATION LEVEL {other} is not supported"
                                )));
                            }
                        },
                        _ => {
                            return Err(DbError::Unsupported(
                                "SET TRANSACTION characteristic is not supported".into(),
                            ));
                        }
                    }
                }
                if let Some(iso) = requested_iso {
                    self.txn_manager.txn_isolation = Some(iso);
                }
                if read_only {
                    // Every read of a read-only transaction sees one snapshot.
                    self.txn_manager.txn_isolation = Some(IsolationLevel::Snapshot);
                    self.txn_manager.txn_read_only = true;
                }
                return Ok(StatementOutput::Done(DoneOutput::Affected(0)));
            }
            Statement::Set(sqlparser::ast::Set::SingleAssignment {
                variable, values, ..
            }) if variable
                .0
                .last()
                .and_then(|part| part.as_ident())
                .is_some_and(|ident| ident.value.eq_ignore_ascii_case("autocommit")) =>
            {
                self.apply_autocommit_values(values)?;
                return Ok(StatementOutput::Done(DoneOutput::Affected(0)));
            }
            _ => {}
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
            self.refresh_read_committed()?;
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
                        .text_cache
                        .query_program_get(sql, generation, &bind_key)
                    {
                        Some(cached) => (cached, false),
                        None => (None, true),
                    }
                }
            }
            _ => (None, false),
        };

        self.sequence_currval.generated_id = None;
        // A batch row adds to its batch's count; a statement starts its own.
        if inherited.is_none() {
            self.sequence_currval.warnings = 0;
            self.core.language.warning_count = 0;
        }
        let warnings_before = self.sequence_currval.warnings;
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
                NestedState::seeded(&self.sequence_currval)
            } else {
                NestedState::default()
            });
            // Outside stored code the client itself receives the rows.
            let client_returning = self.returning.is_none() && parsed.has_returning();
            nested.borrow_mut().returning =
                (self.returning.is_some() || client_returning).then(Vec::new);
            let result = {
                let txn = self.txn_manager.txn.as_mut().expect("transaction ensured");
                let snapshot_seq = txn.snapshot_seq();
                let sequence_currval = &mut self.sequence_currval;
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
            if self.returning.is_some() {
                self.returning = Some(nested.returning.take().unwrap_or_default());
            } else if client_returning {
                client_rows = Some((
                    std::mem::take(&mut nested.returning_schema),
                    nested.returning.take().unwrap_or_default(),
                ));
            }
            nested.merge_into(&mut self.dbms_output, &mut self.sequence_currval);
            self.function_output.drain_into(&mut self.dbms_output);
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
                self.text_cache.set_query_program(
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
                                self.mark_invalidated(&error);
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
                        if let Some(id) = self.sequence_currval.generated_id {
                            self.publish_last_insert_id(id);
                        }
                        self.core.language.warning_count = self.sequence_currval.warnings;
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
                    self.refresh_read_committed()?;
                    self.sequence_currval.warnings = warnings_before;
                    // Ids generated by the undone attempt are not reported.
                    self.sequence_currval.generated_id = None;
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

    /// Give the next statement of a READ COMMITTED transaction a new snapshot
    /// and catalog, keeping its writes and locks.
    fn refresh_read_committed(&mut self) -> Result<(), DbError> {
        let catalog = std::sync::Arc::clone(&self.engine.inner.catalog);
        let generation = std::sync::Arc::clone(&self.engine.inner.schema_generation);
        let (_, (new_pinned, new_gen)) = self
            .txn_manager.txn
            .as_mut()
            .expect("transaction ensured")
            .refresh_snapshot_with(&self.engine.inner.storage, move || {
                (
                    catalog.pin(),
                    generation.load(std::sync::atomic::Ordering::Acquire),
                )
            })?;
        self.txn_manager.pinned_catalog = Some(new_pinned);
        // Writes already buffered were shaped by the old definitions: keep
        // their generation so a schema change still rejects them at commit.
        let written = self.txn_manager.txn.as_ref().is_some_and(|txn| {
            !txn.context().write_buf.is_empty() || !txn.context().conflict_keys.is_empty()
        });
        if !written {
            self.txn_manager.txn_generation = new_gen;
        }
        Ok(())
    }

    /// Execute a prepared handle with argument values (P2). Engine identity,
    /// context fingerprint and schema generation are validated before any
    /// data access; a stale handle fails before any side effect and must be
    /// re-prepared and re-described.
    pub fn execute_prepared(
        &mut self,
        stmt: &crate::prepared::Prepared,
        args: &[Value],
    ) -> Result<crate::prepared::Execution, DbError> {
        self.begin_call();
        self.forget_origin();
        self.repair_pending_statement()?;
        self.execute_prepared_inner(stmt, args)
    }

    /// [`Self::execute_prepared`] with the binds read under `declared` types.
    /// The handle's compiled artifacts assume other types, so the statement is
    /// bound again from its parsed form.
    pub(super) fn execute_prepared_as(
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

    /// Execute a prepared handle with owned binds. A NULL keeps the domain
    /// the caller supplied and is checked against the handle's parameter
    /// metadata before any side effect. The value stored for the cell is
    /// still [`Value::Null`].
    pub fn execute_prepared_typed(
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

    /// Execute one compiler-port owned query program against this session's
    /// pinned state. The engine owns admission, transaction/statement frames,
    /// autocommit and cursor lifetime; the program supplies only the compiled
    /// plan and opens fresh operators per execution.
    fn execute_compiled_program(
        &mut self,
        program: &Arc<trixdb_compiler_port::Program>,
        args: &[Value],
    ) -> Result<crate::prepared::Execution, DbError> {
        self.repair_pending_statement()?;
        let query_program = match &program.command {
            trixdb_compiler_port::Command::Query(program) => Arc::clone(program),
        };
        let permit = self.admit(program.effects)?;
        if !self.restricted() {
            self.register_namespace(&permit)?;
        }
        self.refresh_user_id();
        self.require_live_identity()?;
        let (cancel, slot_guard) = self.open_statement_cancel()?;
        let scope_was_idle = self.txn_manager.txn.is_none();
        self.ensure_txn()?;
        if scope_was_idle && self.txn_manager.txn_scope.is_idle() {
            self.enter_implicit_scope();
        }
        self.txn_manager.txn_scope
            .apply_event(trixdb_core::TxnEvent::StatementStart)?;
        let is_read_committed =
            self.effective_isolation() == IsolationLevel::ReadCommitted;
        if !scope_was_idle && is_read_committed && self.txn_manager.batch_scope.is_none() {
            self.refresh_read_committed()?;
        }
        let pinned = self
            .txn_manager.pinned_catalog
            .clone()
            .unwrap_or_else(|| self.engine.inner.catalog.pin());
        if let Some(error) = self.stale_validity_error(&program.validity, &pinned) {
            self.core.instrumentation
                .stats
                .count(&self.core.instrumentation.stats.program_validation_failures, 1);
            self.discard_opened_transaction(scope_was_idle);
            return Err(error);
        }
        let authorized = match self.authorize_program(&permit, &pinned, program) {
            Ok(token) => token,
            Err(error) => {
                self.discard_opened_transaction(scope_was_idle);
                return Err(error);
            }
        };
        if self.restricted() {
            self.register_namespace(&permit)?;
        }
        let frame_token = self
            .txn_manager.txn
            .as_mut()
            .expect("transaction ensured")
            .push_statement_frame();
        self.txn_manager.pending_statement_frame = Some(frame_token);
        self.note(AdmissionEvent::FirstEffect);
        self.sequence_currval.generated_id = None;
        self.sequence_currval.warnings = 0;
        self.core.language.warning_count = 0;
        let statement_slots = self.capture_runtime_slots();
        let rights_ctx = authorized.context();
        let result = {
            let txn = self.txn_manager.txn.as_mut().expect("transaction ensured");
            let snapshot_seq = txn.snapshot_seq();
            let lock_handle = txn.lock_handle();
            let own_write_keys = if txn.is_empty() {
                Arc::new(std::collections::HashSet::new())
            } else {
                Arc::new(
                    txn.context()
                        .write_buf
                        .iter()
                        .flat_map(|(pid, m)| m.keys().map(move |k| (*pid, k.clone())))
                        .collect(),
                )
            };
            let retry_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let for_update = Some(trixdb_executor::ForUpdateRuntime {
                wait_secs: None,
                lock_handle: lock_handle.clone(),
                snapshot_seq,
                storage: self.engine.inner.storage.clone(),
                retry_flag: Arc::clone(&retry_flag),
                own_write_keys,
            });
            let frozen = Arc::new(trixdb_storage::FrozenReadView::capture(txn));
            let ctx = trixdb_compiler_port::QueryContext {
                txn,
                frozen: &frozen,
                catalog: &pinned,
                config: &self.core.language,
                binds: args,
                layout: &program.layout,
                instr: Some(Arc::clone(&self.core.instrumentation)),
                cancel: cancel.clone(),
                storage: Some(self.engine.inner.storage.clone()),
                catalog_pin: Some(Arc::clone(&pinned)),
                pending_stat_churn: Some(&self.txn_manager.pending_stat_churn),
                for_update,
                rights: crate::rights::as_plan_rights(Arc::clone(&rights_ctx)),
                slots: Some(&statement_slots),
            };
            let planned = query_program.open(&ctx);
            planned.map(|planned| {
                // Locking reads complete and adopt locks before publishing rows.
                if let Some(handle) = Some(lock_handle)
                    && let Some(_) = ctx.for_update
                {
                    let _ = handle;
                }
                planned
            })
        };
        let result = result.and_then(|planned| {
            let trixdb_executor::PlannedQuery { exec, deferred } = planned;
            if let Some(deferred) = deferred {
                let (_, input_rows) = collect(exec)?;
                let rows = trixdb_executor::seqproj::evaluate_deferred_projection(
                    &self.engine.inner.storage,
                    &pinned,
                    &deferred,
                    input_rows,
                    &mut self.sequence_currval,
                )?;
                Ok(StatementOutput::Done(DoneOutput::Rows {
                    schema: deferred.schema.clone(),
                    rows,
                }))
            } else {
                let schema = exec.schema().to_vec();
                Ok(StatementOutput::Stream {
                    exec,
                    schema,
                    cancel: None,
                })
            }
        });
        let txn = self.txn_manager.txn.as_mut().expect("transaction ensured");
        match result {
            Ok(result) => {
                txn.commit_statement_frame(frame_token)?;
                self.txn_manager.pending_statement_frame = None;
                if self.effective_autocommit() {
                    self.commit()?;
                }
                self.note(AdmissionEvent::Executed);
                self.merge_additive_partitions();
                self.core.language.row_count = -1;
                self.core.language.warning_count = self.sequence_currval.warnings;
                let status = crate::prepared::SessionStatus {
                    in_transaction: self.txn_manager.txn.is_some(),
                    autocommit: self.effective_autocommit(),
                    warning_count: self.core.language.warning_count,
                };
                let outcome = match result {
                    StatementOutput::Stream {
                        exec,
                        schema,
                        cancel: mut cursor_cancel,
                    } => {
                        if let Some(flag) = cancel.flag_arc() {
                            cursor_cancel = Some(crate::prepared::CursorCancelGuard::new(
                                self.core.cancel_handle.clone(),
                                flag,
                            ));
                            slot_guard.disarm();
                        }
                        crate::prepared::Outcome::Rows(
                            crate::prepared::QueryCursor::streaming(schema, exec, cursor_cancel)
                                .tracked(&self.core.cursor_registry)
                                .owned_by(self.engine.clone()),
                        )
                    }
                    StatementOutput::Done(DoneOutput::Rows { schema, rows }) => {
                        crate::prepared::Outcome::Rows(
                            crate::prepared::QueryCursor::from_parts(schema, rows),
                        )
                    }
                    _ => crate::prepared::Outcome::Command,
                };
                Ok(crate::prepared::Execution { outcome, status })
            }
            Err(error) => {
                let _ = self
                    .txn_manager.txn_scope
                    .apply_event(trixdb_core::TxnEvent::StatementFailed);
                self.txn_manager.pending_statement_frame = None;
                if self.effective_autocommit() {
                    self.rollback()?;
                } else if let Some(txn) = self.txn_manager.txn.as_mut()
                    && let Err(undo) = txn.rollback_statement_frame(frame_token)
                {
                    self.txn_manager.poisoned = true;
                    return Err(undo);
                }
                Err(error)
            }
        }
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
        let compiled = &stmt.inner;
        if !Arc::ptr_eq(&compiled.engine, &self.engine.inner)
            || compiled.validity.engine_id != self.engine.inner.engine_id
        {
            return Err(DbError::WrongEngine(
                "prepared statement belongs to a different engine; forked template children and other databases must prepare their own handles".into(),
            ));
        }
        let bind = crate::prepared::ContextFingerprint::from_config(&self.core.language).to_bind_key();
        if !compiled.validity.bind.same_context(&bind) {
            self.core.instrumentation
                .stats
                .count(&self.core.instrumentation.stats.program_validation_failures, 1);
            return Err(DbError::StaleStatement(
                trixdb_core::StaleReason::ContextChanged,
            ));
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
            |object| crate::session::prepared::object_version_matches(object, cut),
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
        let compiled = &stmt.inner;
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
        if let Some(error) = self.stale_validity_error(&compiled.validity, &cut) {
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
                        generated_id: self.sequence_currval.generated_id.take(),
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
                        generated_id: self.sequence_currval.generated_id.take(),
                        outputs: Vec::new(),
                    })
                }
                _ => crate::prepared::Outcome::Command,
            },
        };
        Ok(crate::prepared::Execution { outcome, status })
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
    pub fn execute_many(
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

    /// Test hook (see `batch_observer`); free in production builds.
    #[inline]
    fn notify_first_batch_write(&self, index: usize) {
        if index == 0 {
            self.note(AdmissionEvent::FirstEffect);
        }
        #[cfg(feature = "test-support")]
        if index == 0
            && let Some(observer) = &self.batch_observer
        {
            observer();
        }
        #[cfg(not(feature = "test-support"))]
        let _ = index;
    }

    /// Install the per-session batch observer (test control, no global state).
    #[cfg(feature = "test-support")]
    pub fn set_batch_observer(&mut self, observer: std::sync::Arc<dyn Fn() + Send + Sync>) {
        self.batch_observer = Some(observer);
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
        let generated = self.sequence_currval.generated_id.take();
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
        self.core.language.warning_count = self.sequence_currval.warnings;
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
    pub(crate) fn capture_runtime_slots(&self) -> trixdb_ir::RuntimeSlotFrame {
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
        self.sequence_currval.generated_id = None;
        self.sequence_currval.warnings = 0;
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
            self.refresh_read_committed().map_err(fail)?;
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
                self.function_output.as_ref(),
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
                self.function_output.as_ref(),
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
                        &mut self.sequence_currval,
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
                            *first_generated = self.sequence_currval.generated_id.take();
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
            self.function_output.as_ref(),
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
                        *first_generated = self.sequence_currval.generated_id.take();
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
            &mut self.sequence_currval,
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
            &mut self.sequence_currval,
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
}

/// A bare open placeholder projected as its own result column has no static
/// result type; at execution time the supplied value determines it. Without
/// this, `SELECT :1` would describe every value as text and an encoder could
/// not represent a temporal or binary bind in its actual type.
fn retype_projected_bind_columns(
    query: &sqlparser::ast::Query,
    layout: &trixdb_frontend_support::bind::BindLayout,
    binds: &[Value],
    output: &mut StatementOutput,
) {
    if !layout.declared.is_empty() {
        return;
    }
    let sqlparser::ast::SetExpr::Select(select) = query.body.as_ref() else {
        return;
    };
    let schema = match output {
        StatementOutput::Done(DoneOutput::Rows { schema, .. })
        | StatementOutput::Stream { schema, .. } => schema,
        _ => return,
    };
    if schema.len() != select.projection.len() {
        return;
    }
    for (column, item) in schema.iter_mut().zip(&select.projection) {
        let expr = match item {
            sqlparser::ast::SelectItem::UnnamedExpr(expr) => expr,
            sqlparser::ast::SelectItem::ExprWithAlias { expr, .. } => expr,
            _ => continue,
        };
        let mut expr = expr;
        while let sqlparser::ast::Expr::Nested(inner) = expr {
            expr = inner;
        }
        let sqlparser::ast::Expr::Value(value) = expr else {
            continue;
        };
        let sqlparser::ast::Value::Placeholder(text) = &value.value else {
            continue;
        };
        let Some(id) = trixdb_frontend_support::bind::BindLayout::decode_internal(text) else {
            continue;
        };
        let Some(occurrence) = layout.occurrence(id) else {
            continue;
        };
        let slot = occurrence.slot as usize;
        if layout.declared_type(slot).is_some() {
            continue;
        }
        let Some(bound) = binds.get(slot) else {
            continue;
        };
        if let Some(data_type) = literal_data_type(bound) {
            column.data_type = data_type;
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExplainOutputFormat {
    Text,
    Json,
}

fn json_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[allow(clippy::too_many_arguments)]
fn explain_json(
    statement: &sqlparser::ast::Statement,
    trace: Vec<crate::frontend_compiler::PartitionScanTrace>,
    analyze: bool,
    verbose: bool,
    actual_rows: Option<usize>,
    elapsed_us: u64,
    before: crate::controls::PlanStatsSnapshot,
    after: crate::controls::PlanStatsSnapshot,
) -> String {
    let delta = |a: u64, b: u64| b.saturating_sub(a);
    let scans: Vec<String> = trace
        .iter()
        .map(|scan| {
            let names: Vec<String> = scan
                .selected_partition_names
                .iter()
                .map(|name| json_escape(name))
                .collect();
            let optional = |value: Option<String>| value.unwrap_or_else(|| "null".to_string());
            format!(
                "{{\"schema\":{},\"table\":{},\"selected_partitions\":{},\"total_partitions\":{},\"partitions\":[{}],\"estimated_rows\":{},\"estimated_bytes\":{},\"stats_generation\":{},\"sample_seed\":{},\"confidence_bps\":{}}}",
                json_escape(&scan.schema),
                json_escape(&scan.table),
                scan.selected_partitions,
                scan.total_partitions,
                names.join(","),
                optional(scan.estimated_rows.map(|value| value.to_string())),
                optional(scan.estimated_bytes.map(|value| value.to_string())),
                optional(scan.statistics_generation.map(|value| value.to_string())),
                optional(scan.statistics_sample_seed.map(|value| value.to_string())),
                optional(scan.statistics_confidence_bps.map(|value| value.to_string()))
            )
        })
        .collect();
    let counters = format!(
        "{{\"point_scans\":{},\"index_scans\":{},\"covering_index_scans\":{},\"full_scans\":{},\"join_lookup_scans\":{},\"projected_row_decodes\":{},\"full_row_decodes\":{},\"scan_visit_calls\":{},\"partitions_pruned\":{},\"program_executions\":{},\"program_compiles\":{},\"program_opens\":{},\"program_fallbacks\":{},\"plan_lowerings\":{}}}",
        delta(before.point_scans, after.point_scans),
        delta(before.index_scans, after.index_scans),
        delta(before.covering_index_scans, after.covering_index_scans),
        delta(before.full_scans, after.full_scans),
        delta(before.join_lookup_scans, after.join_lookup_scans),
        delta(before.projected_row_decodes, after.projected_row_decodes),
        delta(before.full_row_decodes, after.full_row_decodes),
        delta(before.scan_visit_calls, after.scan_visit_calls),
        delta(before.partitions_pruned, after.partitions_pruned),
        delta(before.program_executions, after.program_executions),
        delta(before.program_compiles, after.program_compiles),
        delta(before.program_opens, after.program_opens),
        delta(before.program_fallbacks, after.program_fallbacks),
        delta(before.plan_lowerings, after.plan_lowerings),
    );
    format!(
        "{{\"version\":1,\"verbose\":{},\"statement\":{},\"analyze\":{},\"rows_actual\":{},\"elapsed_us\":{},\"partition_scans\":[{}],\"counters\":{}}}",
        verbose,
        json_escape(&statement.to_string()),
        analyze,
        actual_rows
            .map(|rows| rows.to_string())
            .unwrap_or_else(|| "null".to_string()),
        elapsed_us,
        scans.join(","),
        counters
    )
}

fn literal_data_type(value: &Value) -> Option<DataType> {
    Some(match value {
        Value::Null => return None,
        Value::Bool(_) => DataType::Bool,
        Value::Int64(_) => DataType::Int64,
        Value::Float64(_) => DataType::Float64,
        Value::Decimal(_) => DataType::Decimal {
            precision: None,
            scale: None,
        },
        Value::Varchar(_) => DataType::Varchar { max_len: None },
        Value::Timestamp(_) => DataType::timestamp(),
        Value::TimestampTz { .. } => DataType::TimestampTz { precision: 6 },
        Value::Time(_) => DataType::Time { precision: 6 },
        Value::IntervalYm(_) => DataType::IntervalYm { precision: 9 },
        Value::IntervalDs(_) => DataType::IntervalDs {
            day_precision: 9,
            fraction_precision: 6,
        },
        Value::Bytes(_) => DataType::Bytes,
    })
}

/// The one bind-boundary check every entry path runs before any effect (text on
/// first sight and from the cache, prepared handles, batch rows): the number of
/// values is exactly the number of placeholders, and no float is non-finite
/// (it can never enter a comparison domain, a key or an expression).
pub(crate) fn check_exact_bind_arity(arity: usize, binds: &[Value]) -> Result<(), DbError> {
    if binds.len() != arity {
        return Err(DbError::TypeMismatch(format!(
            "statement requires exactly {} bind values, but {} were supplied",
            arity,
            binds.len()
        )));
    }
    if binds
        .iter()
        .any(|value| matches!(value, Value::Float64(v) if !v.is_finite()))
    {
        return Err(DbError::TypeMismatch(
            "non-finite FLOAT bind values are not supported".to_string(),
        ));
    }
    Ok(())
}

/// Human-readable statement family for precise direct-only prepare errors.
pub(crate) fn statement_kind_name(statement: &Statement) -> &'static str {
    match statement {
        Statement::CreateTable(_) => "CREATE TABLE",
        Statement::CreateView(_) => "CREATE VIEW",
        Statement::CreateIndex(_) => "CREATE INDEX",
        Statement::CreateSequence { .. } => "CREATE SEQUENCE",
        Statement::Drop { .. } => "DROP",
        Statement::AlterTable(_) => "ALTER TABLE",
        Statement::RenameTable(_) => "RENAME TABLE",
        Statement::Truncate(_) => "TRUNCATE",
        Statement::Commit { .. } | Statement::Rollback { .. } => "transaction control",
        Statement::Savepoint { .. } | Statement::ReleaseSavepoint { .. } => "savepoint control",
        Statement::StartTransaction { .. } | Statement::Set(_) => "transaction control",
        Statement::Explain { .. } => "EXPLAIN",
        _ => "this",
    }
}

/// E9d eligibility: exactly one VALUES row, no ordering/limit/fetch â€” the
/// shape `execute_many` rows bind into. Everything else uses per-row
/// dispatch.
pub(crate) fn batch_insert_eligible(insert: &sqlparser::ast::Insert) -> bool {
    // Conflict rules need the whole statement path.
    if insert.on.is_some() || insert.replace_into || insert.ignore {
        return false;
    }
    let Some(source) = &insert.source else {
        return false;
    };
    if source.order_by.is_some() || source.limit_clause.is_some() || source.fetch.is_some() {
        return false;
    }
    matches!(
        source.body.as_ref(),
        sqlparser::ast::SetExpr::Values(values) if values.rows.len() == 1
    )
}

/// Conservative AST scan: does any VALUES expression mention a sequence
/// pseudocolumn? Batches without one skip per-row resolution entirely.
/// Anything that could hide a nested reference counts as sequence-bearing;
/// resolution on reference-free trees is a pass-through, so conservative
/// `true` is always correct.
pub(crate) fn insert_values_has_sequence(insert: &sqlparser::ast::Insert) -> bool {
    let Some(source) = &insert.source else {
        return false;
    };
    let sqlparser::ast::SetExpr::Values(values) = source.body.as_ref() else {
        return false;
    };
    fn might_be_sequence(expr: &sqlparser::ast::Expr) -> bool {
        match expr {
            sqlparser::ast::Expr::Value(_) => false,
            sqlparser::ast::Expr::Identifier(ident) => {
                ident.value.eq_ignore_ascii_case("NEXTVAL")
                    || ident.value.eq_ignore_ascii_case("CURRVAL")
            }
            _ => true,
        }
    }
    values
        .rows
        .iter()
        .any(|row| row.content.iter().any(might_be_sequence))
}

/// What one row of a batch outside the compiled insert driver did.
struct BatchRow {
    affected: u64,
    /// Matched and changed row counts, when the statement reports them.
    counts: Option<(u64, u64)>,
    generated: Option<u64>,
}

/// Statement restarts after a concurrent commit overtook it. Each one means
/// another transaction committed, so this only bounds a pathological hot row.
const MAX_READ_COMMITTED_RESTARTS: usize = 256;

/// READ COMMITTED writers hold an exclusive lock on every key they write:
/// rows, but also unique guards and index entries, so that a later statement's
/// newer snapshot cannot hide a competing commit. Returns whether one of the
/// keys written by the statement was already committed by someone else after
/// its snapshot, in which case the statement must run again.
enum BatchInsertCell {
    DefaultKeyword,
    BindSlot(usize),
    Static(Value),
}

fn compile_batch_insert_cells(
    insert: &sqlparser::ast::Insert,
    target_width: usize,
    config: &LanguageState,
    layout: &trixdb_frontend_support::bind::BindLayout,
) -> Option<Vec<BatchInsertCell>> {
    let source = insert.source.as_ref()?;
    let sqlparser::ast::SetExpr::Values(values) = source.body.as_ref() else {
        return None;
    };
    if values.rows.len() != 1 {
        return None;
    }
    let ast_row = &values.rows[0];
    if ast_row.content.len() != target_width {
        return None;
    }
    let mut compiled = Vec::with_capacity(ast_row.content.len());
    let empty_binds: [Value; 0] = [];
    let mut binder = trixdb_frontend_support::expr_bind::Binder::new(&empty_binds, config, crate::dialect::frontend_ops_static(config.dialect()), layout);
    let empty_scope = trixdb_ir::Scope::default();
    let empty_row = Row::new(Vec::new());
    for expr in &ast_row.content {
        if let sqlparser::ast::Expr::Identifier(ident) = expr
            && ident.quote_style.is_none()
            && ident.value.eq_ignore_ascii_case("DEFAULT")
        {
            compiled.push(BatchInsertCell::DefaultKeyword);
            continue;
        }
        if let sqlparser::ast::Expr::Value(v) = expr
            && let sqlparser::ast::Value::Placeholder(text) = &v.value
            && let Some(id) = trixdb_frontend_support::bind::BindLayout::decode_internal(text)
            && let Some(occ) = layout.occurrence(id)
        {
            compiled.push(BatchInsertCell::BindSlot(occ.slot as usize));
            continue;
        }
        if let sqlparser::ast::Expr::Value(_) = expr
            && let Ok(bound) = binder.bind(expr, &empty_scope)
            && let Ok(val) = bound.eval(&empty_row)
        {
            compiled.push(BatchInsertCell::Static(val));
            continue;
        }
        return None;
    }
    Some(compiled)
}

fn lock_new_writes(
    txn: &mut Transaction,
    engine: &crate::session::EngineInner,
    token: trixdb_storage::StatementFrameToken,
) -> Result<bool, DbError> {
    let keys = txn.statement_new_keys(token);
    if keys.is_empty() {
        return Ok(false);
    }
    // Temporary table rows are private: every key of theirs starts with the
    // table id in partition 0.
    let temporary: Vec<u32> = engine
        .catalog
        .pin()
        .temporary_tables()
        .map(|(table_id, _)| table_id)
        .collect();
    let mut stale = false;
    for key in keys {
        if key.0 == 0
            && temporary
                .iter()
                .any(|table_id| key.1.starts_with(&table_id.to_be_bytes()))
        {
            continue;
        }
        txn.lock_key(
            key.clone(),
            trixdb_storage::LockMode::Exclusive,
            trixdb_storage::LockWait::Wait(std::time::Duration::from_secs(5)),
        )?;
        if engine.storage.current_seq() > txn.snapshot_seq() {
            let (_, committed) = engine.storage.committed_get(key.0, &key.1)?;
            stale |= committed != txn.snapshot_raw_get(key.0, &key.1)?;
        }
    }
    Ok(stale)
}

/// Hand the collected `RETURNING` rows back to the caller that asked.
fn give_back(
    env: &StatementEnv<'_>,
    returned: Option<std::cell::RefCell<Vec<Row>>>,
    schema: &std::cell::RefCell<Vec<ColumnMeta>>,
) {
    if let Some(rows) = returned {
        let mut nested = env.nested.borrow_mut();
        nested.returning = Some(rows.into_inner());
        nested.returning_schema = schema.take();
    }
}

/// Whether the compiled batch driver must step aside because the insert target
/// has triggers. A target that cannot be resolved also steps aside, so the
/// ordinary path reports the error.
fn insert_target_triggered(
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
    insert: &sqlparser::ast::Insert,
) -> bool {
    let sqlparser::ast::TableObject::TableName(name) = &insert.table else {
        return true;
    };
    let Ok(parts) = crate::parser::object_name_parts(name, config) else {
        return true;
    };
    let (schema, object) = crate::dialect::resolve_schema_name(&parts, config);
    let (schema, object) = catalog.resolve_object_name(&schema, &object);
    crate::trigger::may_fire_on(catalog, crate::trigger_compiler::compiler(), &schema, &object)
}

/// The view an `INSERT` targets when an `INSTEAD OF INSERT` trigger handles it.
fn instead_of_targets(
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
    insert: &sqlparser::ast::Insert,
) -> Result<Option<(String, String)>, DbError> {
    let sqlparser::ast::TableObject::TableName(name) = &insert.table else {
        return Ok(None);
    };
    let parts = crate::parser::object_name_parts(name, config)?;
    let (schema, object) = crate::dialect::resolve_schema_name(&parts, config);
    let (schema, object) = catalog.resolve_object_name(&schema, &object);
    if catalog.view(&schema, &object).is_none() {
        return Ok(None);
    }
    let handled = crate::trigger::triggers_on(
        catalog,
        crate::trigger_compiler::compiler(),
        &schema,
        &object,
    )
    .iter()
    .filter_map(|unit| crate::trigger::header(unit, crate::trigger_compiler::compiler()).ok())
    .any(|trigger| {
        trigger.timing == trixdb_compiler_port::TriggerTiming::InsteadOf
            && trigger
                .events
                .iter()
                .any(|(event, _)| *event == trixdb_compiler_port::TriggerEvent::Insert)
    });
    Ok(handled.then_some((schema, object)))
}

fn instead_of_view_target(
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
    table: &sqlparser::ast::TableWithJoins,
    event: trixdb_compiler_port::TriggerEvent,
) -> Result<Option<(String, String)>, DbError> {
    if !table.joins.is_empty() {
        return Ok(None);
    }
    let sqlparser::ast::TableFactor::Table { name, .. } = &table.relation else {
        return Ok(None);
    };
    let parts = crate::parser::object_name_parts(name, config)?;
    let (schema, object) = crate::dialect::resolve_schema_name(&parts, config);
    let (schema, object) = catalog.resolve_object_name(&schema, &object);
    if catalog.view(&schema, &object).is_none() {
        return Ok(None);
    }
    let handled = crate::trigger::triggers_on(
        catalog,
        crate::trigger_compiler::compiler(),
        &schema,
        &object,
    )
    .iter()
    .filter_map(|unit| crate::trigger::header(unit, crate::trigger_compiler::compiler()).ok())
    .any(|trigger| {
        trigger.timing == trixdb_compiler_port::TriggerTiming::InsteadOf
            && trigger.events.iter().any(|(wanted, _)| *wanted == event)
    });
    Ok(handled.then_some((schema, object)))
}

fn instead_of_delete_view_target(
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
    delete: &sqlparser::ast::Delete,
) -> Result<Option<(String, String)>, DbError> {
    let tables = match &delete.from {
        sqlparser::ast::FromTable::WithFromKeyword(tables)
        | sqlparser::ast::FromTable::WithoutKeyword(tables) => tables,
    };
    let [table] = tables.as_slice() else {
        return Ok(None);
    };
    instead_of_view_target(
        catalog,
        config,
        table,
        trixdb_compiler_port::TriggerEvent::Delete,
    )
}

/// Rows of the view as a statement-start read, projected in view column order.
fn view_rows(
    env: &StatementEnv<'_>,
    triggers: &SessionTriggers<'_, '_>,
    txn: &mut Transaction,
    schema: &str,
    name: &str,
    layout: &trixdb_frontend_support::bind::BindLayout,
    binds: &[Value],
) -> Result<Vec<Vec<Value>>, DbError> {
    let quote = |text: &str| format!("\"{}\"", text.replace('"', "\"\""));
    let sql = format!("SELECT * FROM {}.{}", quote(schema), quote(name));
    let parsed = crate::parser::parse_statement(&sql, env.config.dialect)?;
    let Statement::Query(query) = &parsed.statement else {
        return Err(DbError::Internal(
            "view scan did not parse as a query".into(),
        ));
    };
    let frozen = std::sync::Arc::new(trixdb_storage::FrozenReadView::capture(txn));
    let ctx = ReadContext {
        txn,
        frozen: &frozen,
        catalog: env.catalog,
        config: env.config,
        binds,
        layout,
        partition_trace: None,
        explain_only: false,
        view_path: &[],
        instr: None,
        cancel: env.cancel.clone(),
        subquery_outer: None,
        outer_used_out: None,
        storage: Some(env.engine.inner.storage.clone()),
        catalog_pin: Some(env.catalog_pin.clone()),
        pending_stat_churn: None,
        for_update: None,
        cte_rows: &[],
        rights: triggers.authorized.context(),
        slots: Some(env.slots),
        virtual_relation: crate::sysrel::open_relation,
        subquery_runner: crate::subquery_runner::build_subquery_runner,
    };
    let (_, rows) = crate::frontend_compiler::collect_planned(query, &ctx)?;
    Ok(rows.into_iter().map(|row| row.values).collect())
}

fn instead_of_event_headers(
    env: &StatementEnv<'_>,
    schema: &str,
    name: &str,
    event: trixdb_compiler_port::TriggerEvent,
) -> Vec<(
    std::sync::Arc<trixdb_compiler_port::CompiledTrigger>,
    std::sync::Arc<crate::catalog::ProgramUnitDef>,
)> {
    crate::trigger::triggers_on(
        env.catalog,
        crate::trigger_compiler::compiler(),
        schema,
        name,
    )
    .iter()
    .filter_map(|unit| {
        crate::trigger::body(unit, crate::trigger_compiler::compiler())
            .ok()
            .map(|trigger| (trigger, std::sync::Arc::clone(unit)))
    })
    .filter(|(trigger, _)| {
        trigger.header.timing == trixdb_compiler_port::TriggerTiming::InsteadOf
            && trigger
                .header
                .events
                .iter()
                .any(|(wanted, _)| *wanted == event)
    })
    .collect()
}

/// `UPDATE` on a view with `INSTEAD OF UPDATE` triggers: each matching view row
/// is one trigger invocation with `:OLD` and the assigned `:NEW` image.
fn instead_of_update(
    env: &StatementEnv<'_>,
    triggers: &SessionTriggers<'_, '_>,
    txn: &mut Transaction,
    update: &sqlparser::ast::Update,
    (schema, name): (&str, &str),
    layout: &trixdb_frontend_support::bind::BindLayout,
    binds: &[Value],
) -> Result<u64, DbError> {
    use crate::trigger::TriggerDriver;
    if update.returning.is_some() {
        return Err(DbError::Unsupported(
            "RETURNING from an UPDATE of a view".into(),
        ));
    }
    let view = env
        .catalog
        .view(schema, name)
        .ok_or_else(|| DbError::TableNotFound(format!("{schema}.{name}")))?;
    let qualifier = match &update.table.relation {
        sqlparser::ast::TableFactor::Table { alias, .. } => alias
            .as_ref()
            .map(|alias| crate::parser::normalize_ident(&alias.name, env.config.dialect)),
        _ => None,
    };
    let scope = trixdb_frontend_support::CatalogScope::scope(&*view, qualifier);
    let inputs = trixdb_frontend_support::bind::BindInputs::new(binds, layout);
    let mut binder = trixdb_frontend_support::expr_bind::Binder::new(inputs.values, env.config, crate::dialect::frontend_ops_static(env.config.dialect()), inputs.layout);
    binder.allow_scalar_subqueries = true;
    let predicate = update
        .selection
        .as_ref()
        .map(|expr| binder.bind(expr, &scope))
        .transpose()?;
    let mut assignments = Vec::with_capacity(update.assignments.len());
    for assignment in &update.assignments {
        let sqlparser::ast::AssignmentTarget::ColumnName(object) = &assignment.target else {
            return Err(DbError::Unsupported(
                "tuple UPDATE assignments are not supported".into(),
            ));
        };
        let parts = crate::parser::object_name_parts(object, env.config)?;
        let col_name = parts.last().cloned().unwrap_or_default();
        let index = view
            .columns
            .iter()
            .position(|column| column.name == col_name)
            .ok_or_else(|| DbError::ColumnNotFound(col_name.clone()))?;
        let value = binder.bind(&assignment.value, &scope)?;
        assignments.push((index, value));
    }
    let headers = instead_of_event_headers(
        env,
        schema,
        name,
        trixdb_compiler_port::TriggerEvent::Update,
    );
    let rows = view_rows(env, triggers, txn, schema, name, layout, binds)?;
    let mut affected = 0u64;
    let empty = Row::new(Vec::new());
    for values in rows {
        if values.len() != view.columns.len() {
            return Err(DbError::Internal("view row width mismatch".into()));
        }
        let old_row = Row::new(values.clone());
        if let Some(predicate) = &predicate
            && predicate.eval(&old_row)?.truthy() != Some(true)
        {
            continue;
        }
        let old_image: Vec<(String, Value)> = view
            .columns
            .iter()
            .zip(&values)
            .map(|(column, value)| (column.name.to_uppercase(), value.clone()))
            .collect();
        let mut new_image = old_image.clone();
        for (index, value) in &assignments {
            let evaluated = value.eval(&old_row)?;
            let coerced = trixdb_rowstore::values::coerce_column(evaluated, &view.columns[*index])?;
            new_image[*index].1 = coerced;
        }
        let _ = &empty;
        for (header, unit) in &headers {
            triggers.run(
                txn,
                unit,
                header,
                trixdb_compiler_port::TriggerEvent::Update,
                Some(old_image.clone()),
                Some(new_image.clone()),
            )?;
        }
        affected += 1;
    }
    Ok(affected)
}

/// `DELETE` on a view with `INSTEAD OF DELETE` triggers: each matching view row
/// is one trigger invocation with `:OLD`.
fn instead_of_delete(
    env: &StatementEnv<'_>,
    triggers: &SessionTriggers<'_, '_>,
    txn: &mut Transaction,
    delete: &sqlparser::ast::Delete,
    (schema, name): (&str, &str),
    layout: &trixdb_frontend_support::bind::BindLayout,
    binds: &[Value],
) -> Result<u64, DbError> {
    use crate::trigger::TriggerDriver;
    if delete.returning.is_some() {
        return Err(DbError::Unsupported(
            "RETURNING from a DELETE of a view".into(),
        ));
    }
    let view = env
        .catalog
        .view(schema, name)
        .ok_or_else(|| DbError::TableNotFound(format!("{schema}.{name}")))?;
    let tables = match &delete.from {
        sqlparser::ast::FromTable::WithFromKeyword(tables)
        | sqlparser::ast::FromTable::WithoutKeyword(tables) => tables,
    };
    let qualifier = match tables.as_slice().first().map(|table| &table.relation) {
        Some(sqlparser::ast::TableFactor::Table {
            alias: Some(alias), ..
        }) => Some(crate::parser::normalize_ident(
            &alias.name,
            env.config.dialect,
        )),
        _ => None,
    };
    let scope = trixdb_frontend_support::CatalogScope::scope(&*view, qualifier);
    let mut binder = trixdb_frontend_support::expr_bind::Binder::new(binds, env.config, crate::dialect::frontend_ops_static(env.config.dialect()), layout);
    binder.allow_scalar_subqueries = true;
    let predicate = delete
        .selection
        .as_ref()
        .map(|expr| binder.bind(expr, &scope))
        .transpose()?;
    let headers = instead_of_event_headers(
        env,
        schema,
        name,
        trixdb_compiler_port::TriggerEvent::Delete,
    );
    let rows = view_rows(env, triggers, txn, schema, name, layout, binds)?;
    let mut affected = 0u64;
    for values in rows {
        if values.len() != view.columns.len() {
            return Err(DbError::Internal("view row width mismatch".into()));
        }
        let old_row = Row::new(values.clone());
        if let Some(predicate) = &predicate
            && predicate.eval(&old_row)?.truthy() != Some(true)
        {
            continue;
        }
        let old_image: Vec<(String, Value)> = view
            .columns
            .iter()
            .zip(&values)
            .map(|(column, value)| (column.name.to_uppercase(), value.clone()))
            .collect();
        for (header, unit) in &headers {
            triggers.run(
                txn,
                unit,
                header,
                trixdb_compiler_port::TriggerEvent::Delete,
                Some(old_image.clone()),
                None,
            )?;
        }
        affected += 1;
    }
    Ok(affected)
}

/// `INSERT` into a view with `INSTEAD OF INSERT` triggers: each source row
/// becomes the `:NEW` image of one trigger run, and nothing is written to the
/// view itself.
fn instead_of_insert(
    env: &StatementEnv<'_>,
    triggers: &SessionTriggers<'_, '_>,
    txn: &mut Transaction,
    insert: &sqlparser::ast::Insert,
    (schema, name): (&str, &str),
    layout: &trixdb_frontend_support::bind::BindLayout,
    binds: &[Value],
) -> Result<u64, DbError> {
    use crate::trigger::TriggerDriver;
    if insert.returning.is_some() {
        return Err(DbError::Unsupported(
            "RETURNING from an INSERT into a view".into(),
        ));
    }
    let view = env
        .catalog
        .view(schema, name)
        .ok_or_else(|| DbError::TableNotFound(format!("{schema}.{name}")))?;
    let targets: Vec<usize> = if insert.columns.is_empty() {
        (0..view.columns.len()).collect()
    } else {
        insert
            .columns
            .iter()
            .map(|ident| {
                let parts = crate::parser::object_name_parts(ident, env.config)?;
                let wanted = parts.last().cloned().unwrap_or_default();
                view.columns
                    .iter()
                    .position(|column| column.name == wanted)
                    .ok_or(DbError::ColumnNotFound(wanted))
            })
            .collect::<Result<_, _>>()?
    };
    let Some(source) = &insert.source else {
        return Err(DbError::Unsupported(
            "INSERT ... DEFAULT VALUES into a view".into(),
        ));
    };
    let source_rows: Vec<Vec<Value>> = match source.body.as_ref() {
        sqlparser::ast::SetExpr::Values(values) => {
            let mut binder = trixdb_frontend_support::expr_bind::Binder::new(binds, env.config, crate::dialect::frontend_ops_static(env.config.dialect()), layout);
            let scope = trixdb_ir::Scope::default();
            let empty = Row::new(Vec::new());
            values
                .rows
                .iter()
                .map(|row| {
                    row.iter()
                        .map(|expr| binder.bind(expr, &scope)?.eval(&empty))
                        .collect::<Result<Vec<_>, DbError>>()
                })
                .collect::<Result<_, _>>()?
        }
        _ => {
            let frozen = Arc::new(trixdb_storage::FrozenReadView::capture(txn));
            let ctx = ReadContext {
                txn,
                frozen: &frozen,
                catalog: env.catalog,
                config: env.config,
                binds,
                layout,
                partition_trace: None,
                explain_only: false,
                view_path: &[],
                instr: None,
                cancel: env.cancel.clone(),
                subquery_outer: None,
                outer_used_out: None,
                storage: None,
                catalog_pin: None,
                pending_stat_churn: None,
                for_update: None,
                cte_rows: &[],
                rights: triggers.authorized.context(),
                slots: Some(env.slots),
                virtual_relation: crate::sysrel::open_relation,
                subquery_runner: crate::subquery_runner::build_subquery_runner,
            };
            let (_, rows) = crate::frontend_compiler::collect_planned(source, &ctx)?;
            rows.into_iter().map(|row| row.values).collect()
        }
    };
    let headers: Vec<_> = crate::trigger::triggers_on(
        env.catalog,
        crate::trigger_compiler::compiler(),
        schema,
        name,
    )
    .iter()
    .filter_map(|unit| {
        crate::trigger::body(unit, crate::trigger_compiler::compiler())
            .ok()
            .map(|trigger| (trigger, std::sync::Arc::clone(unit)))
    })
    .filter(|(trigger, _)| {
        trigger.header.timing == trixdb_compiler_port::TriggerTiming::InsteadOf
            && trigger
                .header
                .events
                .iter()
                .any(|(event, _)| *event == trixdb_compiler_port::TriggerEvent::Insert)
    })
    .collect();
    let mut affected = 0u64;
    for values in source_rows {
        if values.len() != targets.len() {
            return Err(DbError::ColumnCountMismatch {
                found: values.len(),
                expected: targets.len(),
            });
        }
        let mut image: Vec<(String, Value)> = view
            .columns
            .iter()
            .map(|column| (column.name.to_uppercase(), Value::Null))
            .collect();
        for (index, value) in targets.iter().zip(values) {
            image[*index].1 = trixdb_rowstore::values::coerce_column(value, &view.columns[*index])?;
        }
        for (header, unit) in &headers {
            triggers.run(
                txn,
                unit,
                header,
                trixdb_compiler_port::TriggerEvent::Insert,
                None,
                Some(image.clone()),
            )?;
        }
        affected += 1;
    }
    Ok(affected)
}
