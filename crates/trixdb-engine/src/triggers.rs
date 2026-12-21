//! Running trigger bodies inside the statement that fired them.
//!
//! A body's SQL runs as nested statements of the same transaction, catalog cut
//! and security view. The engine owns their admission, rights frame, sequence
//! state and output; the procedural runtime only interprets the body.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use trixdb_catalog::{CatalogState, ProgramUnitDef};
use trixdb_compiler_port::diagnostics::Condition;
use trixdb_compiler_port::dml::ViewWrite;
use trixdb_compiler_port::procedure::{
    HostOutcome, MaterializedCursor, OutputBuffer, ProceduralHost, RowImage, StoredCode,
    TriggerRun, UnitIdentity, resolve_callable,
};
use trixdb_compiler_port::{
    BindInputs, CompiledTrigger, Effects, Program, QueryRoutineHost, Source, Statement,
    StatementAction, TriggerEvent, TriggerPhase, TriggerTiming,
};
use trixdb_core::{ColumnMeta, DbError, DefinitionFrame, Row, Rule, Value};
use trixdb_executor::seqproj::SequenceCurrval;
use trixdb_ir::RuntimeSlotFrame;
use trixdb_ir::controls::PlanInstrumentation;
use trixdb_rowstore::values::coerce_column;
use trixdb_storage::{FrozenReadView, Transaction};

use crate::config::LanguageState;
use crate::engine::Engine;
use crate::execution::{Effect, Output, StatementEnv, compile_input, is_valid};
use crate::result::ContextFingerprint;
use crate::rights::{Frames, RightsContext};
use crate::statement_cache::{ParseLanguage, StatementCache};
use crate::trigger::TriggerDriver;

/// Bodies that issued DML which fired further triggers, nested at most so deep.
const MAX_TRIGGER_DEPTH: usize = 32;

/// What trigger bodies share with the statement that fired them: the
/// `DBMS_OUTPUT` buffer and `CURRVAL` state, handed from each nested frame to
/// the next and merged into the session when the statement ends.
#[derive(Default)]
pub(crate) struct NestedState {
    output: OutputBuffer,
    sequences: SequenceCurrval,
    /// `CURRVAL` as the session had it when the statement started.
    seeded: HashMap<u32, i64>,
    /// Present when the caller of the running statement wants its `RETURNING`
    /// rows, which it then holds.
    pub returning: Option<Vec<Row>>,
    /// Descriptors of those rows.
    pub returning_schema: Vec<ColumnMeta>,
    /// Tables whose row-level trigger is currently running; a nested body may
    /// not read them (ORA-04091).
    mutating: Vec<MutatingTable>,
    /// Compound trigger declaration frames shared by the timing points of one
    /// firing statement.
    trigger_frames: HashMap<String, Vec<(String, Value)>>,
}

/// A table the statement that fired a running trigger is changing.
#[derive(Clone)]
struct MutatingTable {
    table: (String, String),
    /// The body may read it and only not write to it.
    readable: bool,
}

impl NestedState {
    pub(crate) fn seeded(session: &SequenceCurrval) -> Self {
        let mut state = Self::default();
        state.seeded.clone_from(session);
        state.sequences.clone_from(session);
        state
    }

    /// Apply what nested executions produced; sequences they did not move keep
    /// the value the statement itself left in the session.
    pub(crate) fn merge_into(self, output: &mut OutputBuffer, session: &mut SequenceCurrval) {
        output.absorb(self.output);
        for (sequence, value) in self.sequences.iter() {
            if self.seeded.get(sequence) != Some(value) {
                session.insert(*sequence, *value);
            }
        }
    }
}

/// The triggers of one running statement.
pub(crate) struct StatementTriggers<'a, 'e> {
    pub env: &'a StatementEnv<'e>,
}

impl StatementTriggers<'_, '_> {
    /// Let the `INSTEAD OF` triggers of a view carry out a write to it. Each
    /// row is one run; nothing is written to the view itself.
    pub(crate) fn replace_view_write(
        &self,
        txn: &mut Transaction,
        write: &ViewWrite,
        inputs: BindInputs<'_>,
    ) -> Result<u64, DbError> {
        let env = self.env;
        let view = env
            .catalog
            .view(&write.schema, &write.name)
            .ok_or_else(|| DbError::TableNotFound(format!("{}.{}", write.schema, write.name)))?;
        let compiler = env.engine.inner.compiler.triggers();
        let mut triggers = Vec::new();
        for unit in crate::trigger::triggers_on(env.catalog, compiler, &write.schema, &write.name) {
            if crate::trigger::header(&unit, compiler)?.replaces(write.event) {
                triggers.push((
                    crate::trigger::body(&unit, compiler, Some(&view.columns))?,
                    unit,
                ));
            }
        }
        // The rows are those of the statement's start: what the triggers write
        // to the base tables must not add to them.
        let frozen = Arc::new(FrozenReadView::capture(txn));
        let rows = write.source.rows(&env.query_context(
            txn,
            &frozen,
            inputs.layout,
            inputs.values,
            None,
            None,
        ))?;
        drop(frozen);
        let image = |values: Vec<Value>| -> Result<RowImage, DbError> {
            if values.len() != view.columns.len() {
                return Err(DbError::Internal("view row width mismatch".into()));
            }
            view.columns
                .iter()
                .zip(values)
                .map(|(column, value)| {
                    Ok((
                        column.name.to_uppercase(),
                        coerce_column(value, column, env.slots.env.as_deref())?,
                    ))
                })
                .collect()
        };
        let mut affected = 0;
        for (index, row) in rows.into_iter().enumerate() {
            if index % 256 == 0 {
                env.cancel.check()?;
            }
            let old = row.old.map(image).transpose()?;
            let new = row.new.map(image).transpose()?;
            for (trigger, unit) in &triggers {
                self.run(
                    txn,
                    unit,
                    trigger,
                    write.event,
                    TriggerPhase::BeforeRow,
                    old.clone(),
                    new.clone(),
                )?;
            }
            affected += 1;
        }
        Ok(affected)
    }
}

impl TriggerDriver for StatementTriggers<'_, '_> {
    fn mysql(&self) -> Option<&trixdb_ir::mysql::Env> {
        self.env.slots.env.as_deref()
    }

    fn observe_sequences(&self, allocated: HashMap<u32, i64>) {
        let mut nested = self.env.nested.borrow_mut();
        for (sequence, value) in allocated {
            nested.sequences.insert(sequence, value);
        }
    }

    fn run(
        &self,
        txn: &mut Transaction,
        unit: &ProgramUnitDef,
        trigger: &CompiledTrigger,
        event: TriggerEvent,
        phase: TriggerPhase,
        old: Option<RowImage>,
        new: Option<RowImage>,
    ) -> Result<Option<RowImage>, DbError> {
        let env = self.env;
        let depth = env.trigger_depth.get();
        if depth >= MAX_TRIGGER_DEPTH {
            return Err(DbError::Rule(Rule::RecursionDepth(
                MAX_TRIGGER_DEPTH as u32,
            )));
        }
        env.trigger_depth.set(depth + 1);
        // A trigger body always runs with the rights of the schema that owns
        // the trigger, in the language it was created in, on the security view
        // of the firing statement. Session restrictions carry over.
        let frame = env
            .rights
            .trigger_frame(&unit.schema, unit.owner_id, &unit.creation);
        let header = &trigger.header;
        let mutating = (phase.for_each_row() && header.timing != TriggerTiming::InsteadOf)
            .then(|| header.target(&unit.creation.schema))
            .flatten()
            .map(|(schema, table)| MutatingTable {
                table: env.catalog.resolve_object_name(&schema, &table),
                readable: header.rules.reads_own_table,
            });
        let (output, sequences) = {
            let mut nested = env.nested.borrow_mut();
            nested.mutating.extend(mutating.clone());
            (
                std::mem::take(&mut nested.output),
                std::mem::take(&mut nested.sequences),
            )
        };
        let mut host = TriggerHost {
            env,
            frames: Frames::new(frame),
            txn,
            sequences,
            output,
            conditions: Vec::new(),
            row_count: -1,
        };
        let result = env.engine.inner.compiler.procedures().run_trigger(
            &mut host,
            TriggerRun {
                trigger,
                event,
                phase,
                old,
                new,
                owner: &unit.schema,
                name: &unit.name,
                source: &unit.source,
            },
        );
        let TriggerHost {
            output, sequences, ..
        } = host;
        let mut nested = env.nested.borrow_mut();
        nested.output = output;
        nested.sequences = sequences;
        if mutating.is_some() {
            nested.mutating.pop();
        }
        env.trigger_depth.set(depth);
        result
    }
}

/// The SQL a trigger body issues runs as nested statements of the same
/// transaction.
struct TriggerHost<'a, 'e> {
    env: &'a StatementEnv<'e>,
    /// The rights of the unit running now, innermost last: the trigger's
    /// owner, then the owner of each stored unit its body calls. They also
    /// decide the schema the body's names resolve in.
    frames: Frames,
    txn: &'a mut Transaction,
    sequences: SequenceCurrval,
    output: OutputBuffer,
    /// The diagnostics area and row count of the body's last statement.
    conditions: Vec<Condition>,
    row_count: i64,
}

/// Refuse a statement that cannot run inside a trigger: transaction control
/// and everything that commits. Nothing has run when this answers.
///
/// Vendor evidence: Oracle reports ORA-04092 for `COMMIT` and `ROLLBACK` in a
/// trigger and for the implicit commit of DDL. No live reference run has
/// confirmed the wording for `SAVEPOINT`, `SET TRANSACTION` or DDL here; the
/// refusal itself (before any effect) is the part this engine guarantees.
fn refuse_in_trigger(statement: &Statement) -> Result<(), DbError> {
    use trixdb_compiler_port::TxnAction;
    let what = match &statement.action {
        StatementAction::Transaction(action) => match action {
            TxnAction::Commit
            | TxnAction::Chain { commit: true }
            | TxnAction::Release { commit: true } => "COMMIT",
            TxnAction::Rollback
            | TxnAction::RollbackToSavepoint(_)
            | TxnAction::Chain { .. }
            | TxnAction::Release { .. } => "ROLLBACK",
            TxnAction::Savepoint(_) | TxnAction::ReleaseSavepoint(_) => "SET SAVEPOINT",
            TxnAction::Begin { .. }
            | TxnAction::SetTransaction { .. }
            | TxnAction::SetAutocommit(_) => "SET TRANSACTION",
        },
        StatementAction::Account(_) | StatementAction::Session(_) | StatementAction::Program(_) => {
            "COMMIT"
        }
        StatementAction::Compiled(_) if statement.class.ddl => "COMMIT",
        StatementAction::Compiled(_) => return Ok(()),
    };
    Err(DbError::Rule(Rule::TransactionControlInTrigger(
        what.to_string(),
    )))
}

impl TriggerHost<'_, '_> {
    /// The statement `sql` is in the body's language, parsed once per text.
    fn statement(&self, sql: &str, config: &LanguageState) -> Result<Arc<Statement>, DbError> {
        let language = ParseLanguage::of(config);
        if let Some(known) = self.env.statements.borrow_mut().resolve(sql, language)
            && known.literals.is_none()
        {
            return Ok(known.statement);
        }
        let statement = self
            .env
            .engine
            .inner
            .compiler
            .parse(&Source {
                text: sql,
                language: config.source_language(),
            })
            .map_err(|fault| fault.condition)?;
        if statement.source.as_ref() == sql
            && !matches!(statement.action, StatementAction::Account(_))
        {
            self.env
                .statements
                .borrow_mut()
                .store(sql, language, &statement);
        }
        Ok(statement)
    }

    /// Check the restrictions and privileges of the current frame, then find
    /// or compile the statement's program on the firing statement's cut.
    fn program(
        &self,
        statement: &Arc<Statement>,
        config: &LanguageState,
        rights: &Arc<RightsContext>,
    ) -> Result<Arc<Program>, DbError> {
        let env = self.env;
        let effects: Effects = statement.class.effects;
        rights.rights.check_restrictions(effects)?;
        refuse_in_trigger(statement)?;
        let StatementAction::Compiled(source) = &statement.action else {
            return Err(DbError::Internal(
                "a trigger statement without a program was not refused".into(),
            ));
        };
        let input = compile_input(
            env.engine,
            env.catalog,
            config,
            statement,
            rights,
            env.instr,
        );
        let mutating = env.nested.borrow().mutating.clone();
        if !mutating.is_empty()
            && let Some((schema, table)) = source
                .relations(&input)
                .into_iter()
                .enumerate()
                .find(|(at, relation)| {
                    // The first relation a write names is its target.
                    mutating.iter().any(|mutating| {
                        mutating.table == *relation
                            && (!mutating.readable || (statement.class.dml && *at == 0))
                    })
                })
                .map(|(_, relation)| relation)
        {
            return Err(DbError::Rule(Rule::MutatingTable(format!(
                "{schema}.{table}"
            ))));
        }
        let bind = ContextFingerprint::from_config(config).to_bind_key();
        let known = env.statements.borrow_mut().program(statement, |validity| {
            is_valid(env.engine, validity, &bind, env.catalog)
        });
        let compiler = env.engine.inner.compiler.as_ref();
        match known {
            Some(program) => {
                rights
                    .rights
                    .check_plan(&rights.security, compiler, &program.access)?;
                Ok(program)
            }
            None => {
                if rights.rights.is_restricted() {
                    rights.rights.check_plan(
                        &rights.security,
                        compiler,
                        &source.access(&input)?,
                    )?;
                }
                let program = Arc::new(source.compile(&input)?);
                env.statements
                    .borrow_mut()
                    .store_program(statement, &program);
                Ok(program)
            }
        }
    }

    fn run(&mut self, sql: &str, binds: &[Value]) -> Result<Output, DbError> {
        let config = self.frames.config(self.env.config).into_owned();
        let statement = self.statement(sql, &config)?;
        self.run_statement(&statement, config, binds)
    }

    fn run_statement(
        &mut self,
        statement: &Arc<Statement>,
        config: LanguageState,
        binds: &[Value],
    ) -> Result<Output, DbError> {
        let env = self.env;
        let rights = Arc::clone(self.frames.current());
        crate::prepared::validate_bind_arguments(statement.layout.arity, binds)?;
        let program = self.program(statement, &config, &rights)?;
        let slots = config.capture_runtime_frame();
        let nested_env = StatementEnv {
            engine: env.engine,
            config: &config,
            catalog: env.catalog,
            rights,
            cancel: env.cancel.clone(),
            pending_stat_churn: env.pending_stat_churn,
            read_committed: env.read_committed,
            snapshot_seq: env.snapshot_seq,
            retry: Arc::clone(&env.retry),
            trigger_depth: std::cell::Cell::new(env.trigger_depth.get()),
            fault_row: std::cell::Cell::new(None),
            slots: &slots,
            nested: env.nested,
            statements: env.statements,
            instr: env.instr,
            view: None,
            session_temporaries: env.session_temporaries,
            range_locks: env.range_locks,
            serializable_reads: env.serializable_reads,
        };
        // Triggers this statement fires continue from this body's state.
        let before = {
            let mut nested = env.nested.borrow_mut();
            nested.output = std::mem::take(&mut self.output);
            nested.sequences.clone_from(&self.sequences);
            nested.sequences.clone()
        };
        // One statement of a stored body is atomic of its own: a handler may
        // catch its failure without keeping half its rows.
        let frame = self.txn.push_statement_frame();
        let mut executed = nested_env.dispatch(
            self.txn,
            &program,
            &statement.layout,
            binds,
            &mut self.sequences,
            &mut Effect::default(),
        );
        let settled = if executed.is_ok() {
            self.txn.commit_statement_frame(frame)
        } else {
            self.txn.rollback_statement_frame(frame)
        };
        if let Err(error) = settled
            && executed.is_ok()
        {
            executed = Err(error);
        }
        let mut nested = env.nested.borrow_mut();
        self.output = std::mem::take(&mut nested.output);
        for (sequence, value) in nested.sequences.iter() {
            if before.get(sequence) != Some(value) {
                self.sequences.insert(*sequence, *value);
            }
        }
        executed
    }
}

impl ProceduralHost for TriggerHost<'_, '_> {
    fn run(&mut self, statement: &Arc<Statement>, binds: &[Value]) -> Result<HostOutcome, DbError> {
        let config = self.frames.config(self.env.config).into_owned();
        let output = self
            .run_statement(statement, config, binds)?
            .materialize()?;
        self.row_count = output
            .affected()
            .map_or(-1, |rows| i64::try_from(rows).unwrap_or(i64::MAX));
        self.conditions.clear();
        Ok(match output {
            Output::Point { schema, row } => HostOutcome::Rows(Box::new(MaterializedCursor::new(
                schema.to_vec(),
                row.into_iter().collect(),
            ))),
            Output::Rows { schema, rows } => {
                HostOutcome::Rows(Box::new(MaterializedCursor::new(schema.to_vec(), rows)))
            }
            _ => HostOutcome::Done,
        })
    }

    fn evaluate(&mut self, query: &Arc<Statement>, binds: &[Value]) -> Result<Value, DbError> {
        let config = self.frames.config(self.env.config).into_owned();
        match self.run_statement(query, config, binds)?.materialize()? {
            Output::Point { row, .. } => Ok(row
                .and_then(|row| row.values.into_iter().next())
                .unwrap_or(Value::Null)),
            Output::Rows { rows, .. } => Ok(rows
                .into_iter()
                .next()
                .and_then(|row| row.values.into_iter().next())
                .unwrap_or(Value::Null)),
            _ => Err(DbError::Internal("an expression without a value".into())),
        }
    }

    fn store_value(
        &mut self,
        value: Value,
        column: &trixdb_catalog::ColumnDef,
    ) -> Result<Value, DbError> {
        // A stored value is an assignment: strict modes make a value that
        // does not fit an error, as in every other routine host.
        let env = self.env.slots.env.as_deref();
        if let Some(env) = env {
            env.set_strict_write(env.modes.strict());
        }
        coerce_column(value, column, env)
    }

    fn user_variable(&mut self, name: &str) -> Value {
        self.env.config.user_variables.get(name).0
    }

    fn set_user_variable(&mut self, name: &str, value: Value) -> Result<(), DbError> {
        let ty = trixdb_ir::mysql::Ty::of_value(&value);
        self.env.config.user_variables.set(name, value, ty);
        Ok(())
    }

    fn set_user_variable_typed(
        &mut self,
        name: &str,
        value: Value,
        ty: trixdb_ir::mysql::Ty,
    ) -> Result<(), DbError> {
        self.env.config.user_variables.set(name, value, ty);
        Ok(())
    }

    fn system_variable(&mut self, name: &str) -> Result<Value, DbError> {
        self.env.config.system_variable(name)
    }

    fn conditions(&self) -> Vec<Condition> {
        self.conditions.clone()
    }

    fn set_conditions(&mut self, conditions: Vec<Condition>) {
        self.conditions = conditions;
    }

    fn row_count(&self) -> i64 {
        self.row_count
    }

    fn set_row_count(&mut self, rows: i64) {
        self.row_count = rows;
    }

    fn routine_depth(&self, unit: &UnitIdentity) -> usize {
        self.frames.depth(unit)
    }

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
        Ok(match self.run(sql, binds)?.materialize()? {
            Output::Point { schema, row } => (schema.to_vec(), row.into_iter().collect()),
            Output::Rows { schema, rows } => (schema.to_vec(), rows),
            _ => (Vec::new(), Vec::new()),
        })
    }

    fn execute_sql(&mut self, sql: &str, binds: &[Value]) -> Result<u64, DbError> {
        Ok(match self.run(sql, binds)?.materialize()? {
            Output::Point { row, .. } => u64::from(row.is_some()),
            Output::Rows { rows, .. } => rows.len() as u64,
            output => output.affected().unwrap_or(0),
        })
    }

    fn execute_returning(&mut self, sql: &str, binds: &[Value]) -> Result<Vec<Row>, DbError> {
        let outer = self.env.nested.borrow_mut().returning.replace(Vec::new());
        let executed = self.execute_sql(sql, binds);
        let rows = std::mem::replace(&mut self.env.nested.borrow_mut().returning, outer);
        executed?;
        Ok(rows.unwrap_or_default())
    }

    fn output(&mut self) -> &mut OutputBuffer {
        &mut self.output
    }

    fn check_cancel(&mut self) -> Result<(), DbError> {
        self.env.cancel.check()
    }

    fn schema_name(&self) -> &str {
        self.frames.schema(&self.env.config.schema)
    }

    fn stored_subprogram(&mut self, name: &str) -> Result<Option<StoredCode>, DbError> {
        Ok(resolve_callable(
            self.env.catalog,
            self.frames.schema(&self.env.config.schema),
            &name.to_uppercase(),
        ))
    }

    fn enter_routine(&mut self, unit: &UnitIdentity) -> Result<(), DbError> {
        self.frames.enter(unit)
    }

    fn leave_routine(&mut self) {
        self.frames.leave();
    }

    fn note_origin(&mut self, frame: DefinitionFrame) {
        self.env.rights.output.note_origin(frame);
    }

    fn clear_origin(&mut self) {
        self.env.rights.output.clear_origin();
    }

    fn package_state(&self) -> Option<Arc<trixdb_compiler_port::procedure::PackageState>> {
        Some(Arc::clone(&self.env.config.package_state))
    }

    fn trigger_frame(&mut self, key: &str) -> Option<Vec<(String, Value)>> {
        self.env.nested.borrow().trigger_frames.get(key).cloned()
    }

    fn store_trigger_frame(&mut self, key: &str, values: Vec<(String, Value)>) {
        self.env
            .nested
            .borrow_mut()
            .trigger_frames
            .insert(key.to_string(), values);
    }
}

/// The statement-owned context of a stored function called from a query.
/// Queries evaluate their rows over a frozen read view, so a function that
/// changes data writes into a branch of the statement transaction. The branch
/// is committed into the statement only when the whole statement succeeds.
pub(crate) struct StatementFunctionService {
    branch: Mutex<Option<Transaction>>,
    engine: Engine,
    catalog: Arc<CatalogState>,
    config: LanguageState,
    rights: Arc<RightsContext>,
    cancel: trixdb_core::cancel::Cancel,
    read_committed: bool,
    snapshot_seq: u64,
    retry: Arc<AtomicBool>,
    slots: RuntimeSlotFrame,
    instr: Arc<PlanInstrumentation>,
    sequence_series: Option<(i64, i64)>,
    session_temporaries: Arc<std::sync::Mutex<crate::session::SessionTempTables>>,
    range_locks: bool,
    serializable_reads: bool,
    /// Tables the invoking statement uses; a function may read them, but a
    /// write to one is MySQL error 1442.
    protected: Vec<(String, String)>,
}

impl StatementFunctionService {
    pub(crate) fn new(
        env: &StatementEnv<'_>,
        txn: &Transaction,
        validity: &trixdb_ir::Validity,
        sequence_series: Option<(i64, i64)>,
    ) -> Self {
        let protected = validity
            .objects
            .iter()
            .filter(|object| object.kind == trixdb_ir::ObjectKind::Table)
            .map(|object| (object.schema.clone(), object.name.clone()))
            .collect();
        Self {
            branch: Mutex::new(Some(txn.branch())),
            engine: env.engine.clone(),
            catalog: Arc::clone(env.catalog),
            config: env.config.clone(),
            rights: Arc::clone(&env.rights),
            cancel: env.cancel.clone(),
            read_committed: env.read_committed,
            snapshot_seq: env.snapshot_seq,
            retry: Arc::clone(&env.retry),
            slots: env.slots.clone(),
            instr: Arc::clone(env.instr),
            sequence_series,
            session_temporaries: Arc::clone(env.session_temporaries),
            range_locks: env.range_locks,
            serializable_reads: env.serializable_reads,
            protected,
        }
    }

    /// Settle the branch when the invoking statement ends.
    pub(crate) fn finish(&self, txn: &mut Transaction, commit: bool) -> Result<(), DbError> {
        let Some(branch) = self.branch.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return Ok(());
        };
        if commit {
            txn.merge_branch(branch)
        } else {
            branch.discard();
            Ok(())
        }
    }

    fn call_on(
        &self,
        branch: &mut Transaction,
        code: &StoredCode,
        qualified: &str,
        arguments: Vec<Value>,
    ) -> Result<Value, DbError> {
        let base = self.rights.sql_call()?;
        let frames = Frames::new(base);
        let rights = Arc::clone(frames.current());
        let statements = std::cell::RefCell::new(StatementCache::default());
        let mut nested_state = NestedState::default();
        for (schema, table) in &self.protected {
            let (schema, table) = self.catalog.resolve_object_name(schema, table);
            nested_state.mutating.push(MutatingTable {
                table: (schema, table),
                readable: true,
            });
        }
        let nested = std::cell::RefCell::new(nested_state);
        let pending_stat_churn = BTreeMap::new();
        let slots = self.slots.clone();
        let env = StatementEnv {
            engine: &self.engine,
            config: &self.config,
            catalog: &self.catalog,
            rights,
            cancel: self.cancel.clone(),
            pending_stat_churn: &pending_stat_churn,
            read_committed: self.read_committed,
            snapshot_seq: self.snapshot_seq,
            retry: Arc::clone(&self.retry),
            trigger_depth: std::cell::Cell::new(0),
            fault_row: std::cell::Cell::new(None),
            slots: &slots,
            nested: &nested,
            statements: &statements,
            instr: &self.instr,
            view: None,
            session_temporaries: &self.session_temporaries,
            range_locks: self.range_locks,
            serializable_reads: self.serializable_reads,
        };
        let mut sequences = SequenceCurrval::new();
        sequences.series = self.sequence_series;
        let mut host = TriggerHost {
            env: &env,
            frames,
            txn: branch,
            sequences,
            output: OutputBuffer::new(),
            conditions: Vec::new(),
            row_count: -1,
        };
        let unit = code.unit().clone();
        let result = self.rights.output.once(&unit, || {
            self.engine
                .inner
                .compiler
                .procedures()
                .run_function(&mut host, code, qualified, arguments)
        });
        let output = std::mem::take(&mut host.output);
        self.rights.output.deliver(output);
        result
    }
}

impl QueryRoutineHost for StatementFunctionService {
    fn call_function(
        &self,
        code: StoredCode,
        qualified: &str,
        arguments: Vec<Value>,
    ) -> Result<Value, DbError> {
        let mut branch = {
            let mut slot = self.branch.lock().unwrap_or_else(|e| e.into_inner());
            slot.take().ok_or_else(|| {
                DbError::Internal("a stored function re-entered its own write branch".into())
            })?
        };
        let result = self.call_on(&mut branch, &code, qualified, arguments);
        *self.branch.lock().unwrap_or_else(|e| e.into_inner()) = Some(branch);
        result
    }
}

impl Drop for StatementFunctionService {
    fn drop(&mut self) {
        if let Some(branch) = self
            .branch
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            branch.discard();
        }
    }
}
