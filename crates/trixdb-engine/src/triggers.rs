//! Running trigger bodies inside the statement that fired them.
//!
//! A body's SQL runs as nested statements of the same transaction, catalog cut
//! and security view. The engine owns their admission, rights frame, sequence
//! state and output; the procedural runtime only interprets the body.

use std::collections::HashMap;
use std::sync::Arc;

use trixdb_catalog::ProgramUnitDef;
use trixdb_compiler_port::dml::ViewWrite;
use trixdb_compiler_port::procedure::{
    OutputBuffer, ProceduralHost, RowImage, StoredCode, TriggerRun, UnitIdentity, resolve_callable,
};
use trixdb_compiler_port::{
    BindInputs, CompiledTrigger, Effects, Program, Source, Statement, StatementAction,
    TriggerEvent, TriggerTiming,
};
use trixdb_core::{ColumnMeta, DbError, DefinitionFrame, Row, Rule, Value};
use trixdb_executor::seqproj::SequenceCurrval;
use trixdb_rowstore::values::coerce_column;
use trixdb_storage::{FrozenReadView, Transaction};

use crate::config::LanguageState;
use crate::execution::{Effect, Output, StatementEnv, compile_input, is_valid};
use crate::result::ContextFingerprint;
use crate::rights::{Frames, RightsContext};
use crate::statement_cache::ParseLanguage;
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
    mutating: Vec<(String, String)>,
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
                triggers.push((crate::trigger::body(&unit, compiler)?, unit));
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
                self.run(txn, unit, trigger, write.event, old.clone(), new.clone())?;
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
        let mutating = (header.for_each_row && header.timing != TriggerTiming::InsteadOf)
            .then(|| header.target(&unit.creation.schema))
            .flatten()
            .map(|(schema, table)| env.catalog.resolve_object_name(&schema, &table));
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
        };
        let result = env.engine.inner.compiler.procedures().run_trigger(
            &mut host,
            TriggerRun {
                trigger,
                event,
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
            TxnAction::Commit => "COMMIT",
            TxnAction::Rollback | TxnAction::RollbackToSavepoint(_) => "ROLLBACK",
            TxnAction::Savepoint(_) | TxnAction::ReleaseSavepoint(_) => "SET SAVEPOINT",
            TxnAction::Begin { .. }
            | TxnAction::SetTransaction { .. }
            | TxnAction::SetAutocommit(_) => "SET TRANSACTION",
        },
        StatementAction::Account(_) | StatementAction::Session(_) => "COMMIT",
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
                dialect: config.dialect,
                modes: config.variables.settings().modes,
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
                .find(|relation| mutating.contains(relation))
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
        let env = self.env;
        let config = self.frames.config(env.config).into_owned();
        let rights = Arc::clone(self.frames.current());
        let statement = self.statement(sql, &config)?;
        crate::prepared::validate_bind_arguments(statement.layout.arity, binds)?;
        let program = self.program(&statement, &config, &rights)?;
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
        };
        // Triggers this statement fires continue from this body's state.
        let before = {
            let mut nested = env.nested.borrow_mut();
            nested.output = std::mem::take(&mut self.output);
            nested.sequences.clone_from(&self.sequences);
            nested.sequences.clone()
        };
        let executed = nested_env.dispatch(
            self.txn,
            &program,
            &statement.layout,
            binds,
            &mut self.sequences,
            &mut Effect::default(),
        );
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
            Output::Rows { schema, rows } => (schema, rows),
            _ => (Vec::new(), Vec::new()),
        })
    }

    fn execute_sql(&mut self, sql: &str, binds: &[Value]) -> Result<u64, DbError> {
        Ok(match self.run(sql, binds)?.materialize()? {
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
}
