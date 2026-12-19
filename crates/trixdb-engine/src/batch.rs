//! Prepared batches: one mutation shape over many argument rows, atomically or
//! in committed chunks.

use std::sync::Arc;

use trixdb_catalog::{CatalogState, allocate_table_rowids};
use trixdb_compiler_port::dml::{BoundInsertInputs, InsertPlanSource, Mutation, ValuesCell};
use trixdb_compiler_port::frame::Frame;
use trixdb_compiler_port::{BindInputs, Command, Program};
use trixdb_core::{DbError, Row, Value};
use trixdb_executor::seqproj::KeyColumns;
use trixdb_ir::expr::ExprKind;

use crate::admission::{AdmissionEvent, BatchPath};
use crate::cursor::{BatchFailure, value_cost};
use crate::dml::InputCell;
use crate::execution::{
    Authorized, Call, MAX_READ_COMMITTED_RESTARTS, Output, Permit, lock_new_writes,
};
use crate::prepared::{Prepared, validate_bind_arguments};
use crate::result::{BatchMode, BoundParam, MutationResult, Receipts, StatementKind};
use crate::session::Session;
use crate::write_program::{CompiledInsert, Lowering, fill_cells};

/// Totals of the rows of one batch.
#[derive(Default)]
struct Totals {
    affected: u64,
    /// Matched and changed rows, for statements that report them.
    counts: Option<(u64, u64)>,
    first_generated: Option<u64>,
    last_supplied: Option<u64>,
}

impl Totals {
    fn add(
        &mut self,
        affected: u64,
        counts: Option<(u64, u64)>,
        generated: Option<u64>,
        supplied: Option<u64>,
    ) {
        self.affected = self.affected.saturating_add(affected);
        if let Some((matched, changed)) = counts {
            let total = self.counts.get_or_insert((0, 0));
            total.0 = total.0.saturating_add(matched);
            total.1 = total.1.saturating_add(changed);
        }
        self.first_generated = self.first_generated.or(generated);
        self.last_supplied = supplied.or(self.last_supplied);
    }

    fn finish(self) -> MutationResult {
        let (matched, changed) = self.counts.unwrap_or((self.affected, self.affected));
        MutationResult {
            affected: self.affected,
            matched: Some(matched),
            changed: Some(changed),
            generated_id: self.first_generated,
            supplied_id: self.last_supplied,
        }
    }
}

/// How one cell of a batch row gets its value without evaluating anything.
enum BatchCell {
    Default,
    Bind(usize),
    Constant(Value),
}

/// The cells of a VALUES row when each is a bind, a constant or a default.
fn direct_cells(row: &[ValuesCell]) -> Option<Vec<BatchCell>> {
    row.iter()
        .map(|cell| match cell {
            ValuesCell::Default => Some(BatchCell::Default),
            ValuesCell::Expr(expr) => match expr.node() {
                ExprKind::Literal(value) => Some(BatchCell::Constant(value.clone())),
                // A slot with a declared type may need a cast.
                ExprKind::BindSlot { index, data_type }
                    if *data_type == (trixdb_core::DataType::Varchar { max_len: None }) =>
                {
                    Some(BatchCell::Bind(*index))
                }
                _ => None,
            },
        })
        .collect()
}

impl Session {
    /// Execute one mutation shape for many argument rows atomically: one
    /// statement undo scope across the batch, one commit on complete success
    /// in autocommit mode, no partial application. On the first failure the
    /// original error is returned with the zero-based row index and every
    /// batch effect is undone; independent sequence allocations persist,
    /// matching ordinary statement atomicity.
    ///
    /// The batch is admitted once against the session restrictions (read-only
    /// session, `READ ONLY` transaction) and authorized once per catalog cut,
    /// before a transaction is opened or any sequence value, row id or lock is
    /// taken; its rows reuse that authorization on every path.
    ///
    /// An empty batch validates the handle and returns zero affected rows. It
    /// is not admitted and has no effect: no transaction, namespace write or
    /// sequence value, and no privilege check.
    pub fn execute_many(
        &mut self,
        stmt: &Prepared,
        rows: &[Vec<Value>],
    ) -> Result<MutationResult, BatchFailure> {
        self.begin_request();
        stmt.validate_batch_rows(rows)?;
        let whole = |error| BatchFailure::new(0, error);
        if rows.is_empty() {
            self.validate_handle(stmt).map_err(whole)?;
            return Ok(Totals::default().finish());
        }
        self.txn_manager.repair_pending_statement().map_err(whole)?;
        let permit = self
            .admit(stmt.inner.statement.class.effects)
            .map_err(whole)?;
        // A chunked batch runs several of these into one set of receipts.
        let counted = self.batch_counts.as_ref().map_or(0, Vec::len);
        let keys = self.sequences.key_mark();
        let mut restarts = 0;
        loop {
            let attempt = self.attempt_batch(permit, stmt, rows, restarts);
            if !matches!(attempt, Ok(Some(_))) {
                self.sequences.rewind_keys(keys);
            }
            match attempt? {
                Some(result) => return Ok(result),
                None => restarts += 1,
            }
            if let Some(counts) = &mut self.batch_counts {
                counts.truncate(counted);
            }
        }
    }

    /// Run the batch in one statement frame. `None`: a concurrent commit
    /// overtook it, everything is undone and it has to run again.
    fn attempt_batch(
        &mut self,
        permit: Permit,
        stmt: &Prepared,
        rows: &[Vec<Value>],
        restarts: usize,
    ) -> Result<Option<MutationResult>, BatchFailure> {
        let whole = |error| BatchFailure::new(0, error);
        let autocommit = self.core.effective_autocommit(&self.txn_manager);
        self.sequences.generated_id = None;
        self.sequences.series = self.core.language.key_series();
        self.sequences.supplied_id = None;
        // The namespace registers exactly as the statement driver does it:
        // before the cut for the embedded owner, after authorization for a
        // restricted user.
        if !self.core.restricted() {
            self.register_namespace().map_err(whole)?;
        }
        self.core.refresh_user_id(&self.engine);
        self.require_live_identity().map_err(whole)?;
        let read_committed = self
            .core
            .effective_isolation(&self.txn_manager)
            .writes_current_rows();
        let idle = self.txn_manager.txn.is_none();
        self.core
            .ensure_txn(&self.engine, &mut self.txn_manager)
            .map_err(whole)?;
        if !idle && read_committed {
            self.core
                .refresh_read_committed(&self.engine, &mut self.txn_manager)
                .map_err(whole)?;
        }
        if self.txn_manager.txn_scope.is_idle() {
            self.core.enter_implicit_scope(&mut self.txn_manager);
        }
        // A batch that is the whole of its transaction is undone by dropping
        // the transaction, so its rows need no undo of their own.
        let disposable = idle && autocommit && !read_committed && self.core.temp_rows.is_empty();
        let txn = self.txn_manager.txn.as_mut().expect("transaction ensured");
        txn.set_suppress_statement_undo(disposable);
        let frame = txn.push_statement_frame();
        self.txn_manager.pending_statement_frame = None;
        self.txn_manager.batch_scope = Some(frame);
        let churn = self.txn_manager.pending_stat_churn.clone();
        self.txn_manager.saved_stat_churn = Some(churn.clone());

        let mut result = self.run_batch_rows(permit, stmt, rows);

        self.txn_manager.batch_scope = None;
        let temporary: Vec<u32> = if read_committed {
            self.current_cut()
                .temporary_tables()
                .map(|(table_id, _)| table_id)
                .collect()
        } else {
            Vec::new()
        };
        let txn = self.txn_manager.txn.as_mut().expect("transaction ensured");
        txn.set_suppress_statement_undo(false);
        let mut overtaken = false;
        if txn.take_overtaken() && read_committed && restarts < MAX_READ_COMMITTED_RESTARTS {
            overtaken = true;
        } else if read_committed && result.is_ok() {
            match lock_new_writes(txn, &self.engine.inner, &temporary, frame) {
                Ok(false) => {}
                Ok(true) if restarts < MAX_READ_COMMITTED_RESTARTS => overtaken = true,
                Ok(true) => result = Err(whole(DbError::SerializationConflict)),
                Err(error) => result = Err(whole(error)),
            }
        }
        match result {
            Ok(totals) if !overtaken => {
                if let Err(error) = txn.commit_statement_frame(frame) {
                    self.txn_manager.poisoned = true;
                    return Err(whole(error));
                }
                self.txn_manager.saved_stat_churn = None;
                self.observe(AdmissionEvent::Executed);
                let result = totals.finish();
                let language = &mut self.core.language;
                language.row_count = i64::try_from(result.affected).unwrap_or(i64::MAX);
                if let Some(id) = result.generated_id {
                    language.last_insert_id = id;
                }
                if autocommit {
                    self.commit().map_err(whole)?;
                }
                Ok(Some(result))
            }
            outcome => {
                if !disposable && let Err(error) = txn.rollback_statement_frame(frame) {
                    self.txn_manager.poisoned = true;
                    return Err(BatchFailure::new(
                        outcome.err().map_or(0, |failure| failure.row),
                        error,
                    ));
                }
                self.txn_manager.pending_stat_churn = churn;
                self.txn_manager.saved_stat_churn = None;
                // Undoing the batch leaves a transaction it opened empty, with
                // no reason to exist whether or not autocommit is on. One that
                // was open before the batch keeps its work.
                self.core
                    .discard_opened_transaction(&mut self.txn_manager, idle);
                match outcome {
                    _ if overtaken => Ok(None),
                    Ok(_) => Ok(None),
                    Err(failure) => Err(failure),
                }
            }
        }
    }

    /// The rows of a batch under one authorization for its catalog cut, so a
    /// concurrent revoke gives the same result on every path.
    fn run_batch_rows(
        &mut self,
        permit: Permit,
        stmt: &Prepared,
        rows: &[Vec<Value>],
    ) -> Result<Totals, BatchFailure> {
        let whole = |error| BatchFailure::new(0, error);
        let inner = &stmt.inner;
        self.validate_handle_identity(stmt).map_err(whole)?;
        let authorized = self
            .authorize_batch(&inner.statement, &inner.program)
            .map_err(whole)?;
        self.validate_handle_generation(stmt).map_err(whole)?;
        if self.core.restricted() {
            self.register_namespace().map_err(whole)?;
        }
        if let Command::Mutation(Mutation::Insert(source)) = &inner.program.command
            && !inner.statement.class.returning
        {
            let cut = self.current_cut();
            if let Some(totals) = self.run_compiled_insert(
                &cut,
                &inner.program,
                source.as_ref(),
                stmt,
                rows,
                &authorized,
            )? {
                return Ok(totals);
            }
        }
        let mut totals = Totals::default();
        for (index, args) in rows.iter().enumerate() {
            // Each row is one statement generation, so a break is observed
            // inside the row in flight, but the loop itself must yield or the
            // transport never gets to read the break.
            if index % 256 == 0 && index != 0 {
                std::thread::yield_now();
            }
            let output = self
                .run_admitted(
                    permit,
                    &Call {
                        statement: &inner.statement,
                        prepared: Some(&inner.program),
                        binds: args,
                        batch: Some(&authorized),
                    },
                )
                .map_err(|error| BatchFailure::new(index, error))?;
            let generated = self.sequences.generated_id.take();
            let supplied = self.sequences.supplied_id.take();
            let (affected, counts) = match output {
                Output::Write {
                    affected,
                    matched,
                    changed,
                } => (affected, matched.zip(changed)),
                _ => (0, None),
            };
            totals.add(affected, counts, generated, supplied);
            self.record_batch_count(affected);
            self.observe_batch_row(BatchPath::PerStatement, index);
        }
        Ok(totals)
    }

    /// A single-row VALUES insert drives the whole batch through one compiled
    /// program: the target, its constraints and defaults are resolved once and
    /// rows share one statement scope instead of a dispatch each. `None` when
    /// the statement needs the ordinary path.
    fn run_compiled_insert(
        &mut self,
        cut: &Arc<CatalogState>,
        program: &Program,
        source: &dyn InsertPlanSource,
        stmt: &Prepared,
        rows: &[Vec<Value>],
        authorized: &Authorized,
    ) -> Result<Option<Totals>, BatchFailure> {
        let whole = |error| BatchFailure::new(0, error);
        let engine = self.engine.clone();
        let inner = &engine.inner;
        let language = self.core.language.clone();
        let lowering = Lowering {
            catalog: cut,
            config: &language,
            inputs: BindInputs::new(&rows[0], &stmt.inner.statement.layout),
            notes: authorized.rights.output.as_ref(),
            compiler: inner.compiler.as_ref(),
        };
        let compiled =
            CompiledInsert::resolve(&program.compiled, &lowering, source).map_err(whole)?;
        let BoundInsertInputs::Values {
            rows: templates,
            captures: None,
        } = &compiled.inputs
        else {
            return Ok(None);
        };
        let [template] = templates.as_slice() else {
            return Ok(None);
        };
        if compiled.has_upsert()
            || crate::trigger::may_fire_on(
                cut,
                inner.compiler.triggers(),
                &compiled.target.table.schema,
                &compiled.target.table.name,
            )
        {
            return Ok(None);
        }
        // Lowered from the first row's values: no later row may use it.
        if !compiled.inputs_are_template() && rows.len() > 1 {
            return Ok(None);
        }
        let direct = direct_cells(template);
        let path = if direct.is_some() {
            BatchPath::CompiledCells
        } else {
            BatchPath::CompiledProgram
        };
        let insert = compiled.program.for_statement(&lowering).map_err(whole)?;
        let table = Arc::clone(&insert.table);
        let count = u64::try_from(rows.len())
            .map_err(|_| whole(DbError::Internal("insert row count overflow".into())))?;
        // Hidden row ids allocate in one block for the batch, exactly as a
        // multi-row VALUES statement allocates once per statement.
        let first_rowid = if insert.needs_rowid {
            Some(allocate_table_rowids(&inner.storage, table.id, count).map_err(whole)?)
        } else {
            None
        };
        let (cancel, _slot_guard) = match self.core.block_cancel.clone() {
            Some(cancel) => (cancel, crate::session::CancelSlotGuard::none()),
            None => self.core.open_statement_cancel().map_err(whole)?,
        };
        let slots = language.capture_runtime_frame();
        let mysql = slots.env.clone();
        if let Some(mysql) = &mysql {
            mysql.set_strict_write(mysql.modes.strict() && !compiled.ignore);
        }
        let mut constraints = compiled.target.statement(cut);
        let empty = Row::new(Vec::new());
        let mut input: Vec<InputCell> = Vec::with_capacity(template.len());
        let mut assignments = Vec::new();
        let mut row = Vec::new();
        let mut scratch = crate::rowstore::WriteScratch::default();
        let mut totals = Totals::default();
        for (index, args) in rows.iter().enumerate() {
            if index % 256 == 0 {
                cancel
                    .check()
                    .map_err(|error| BatchFailure::new(index, error))?;
                if index != 0 {
                    std::thread::yield_now();
                }
            }
            let written = (|| {
                let txn = self.txn_manager.txn.as_mut().expect("transaction ensured");
                match &direct {
                    Some(cells) => {
                        input.clear();
                        input.extend(cells.iter().map(|cell| match cell {
                            BatchCell::Default => InputCell::DefaultKeyword,
                            BatchCell::Constant(value) => InputCell::Supplied(value.clone()),
                            BatchCell::Bind(slot) => InputCell::Supplied(match &args[*slot] {
                                Value::Varchar(text)
                                    if text.is_empty() && language.empty_string_as_null =>
                                {
                                    Value::Null
                                }
                                other => other.clone(),
                            }),
                        }));
                    }
                    None => {
                        let frame = Frame::new(args, &language, Some(&slots));
                        input = crate::dml::evaluate_cells(
                            txn,
                            &inner.storage,
                            cut,
                            &fill_cells(&frame, template)?,
                            &empty,
                            &mut self.sequences,
                            &mut None,
                        )?;
                    }
                }
                let rowid = first_rowid
                    .map(|first| {
                        first
                            .checked_add(index as i64)
                            .ok_or_else(|| DbError::Internal("rowid counter overflow".into()))
                    })
                    .transpose()?;
                insert.prepare_row_into(
                    &inner.storage,
                    cut,
                    &mut input,
                    rowid,
                    &mut self.sequences,
                    &mut assignments,
                    &mut row,
                    mysql.as_deref(),
                    false,
                )?;
                if let Some(mysql) = &mysql {
                    crate::dml::relax_mysql_nulls(&table, &mut row, mysql)?;
                }
                crate::dml::validate_not_null(&table, &row)?;
                crate::dml::insert_row_effects_parts(
                    txn,
                    &inner.storage,
                    cut,
                    inner.catalog.as_ref(),
                    &table,
                    &row,
                    false,
                    0,
                    None,
                    &mut constraints,
                    Some(&mut scratch),
                )?;
                // Each row of an array insert is its own statement.
                constraints.verify_written(txn)?;
                insert.report_stored(&row, &mut self.sequences)
            })();
            written.map_err(|error| BatchFailure::new(index, error))?;
            let generated = self.sequences.generated_id.take();
            let supplied = self.sequences.supplied_id.take();
            // A plain insert matches and changes every row it writes.
            totals.add(1, Some((1, 1)), generated, supplied);
            self.record_batch_count(1);
            self.observe_batch_row(path, index);
            // Interval partitions this row created fold into the transaction's
            // cut before the next row resolves its target.
            if table.partition.is_some() {
                self.core
                    .merge_additive_partitions(&self.engine, &mut self.txn_manager);
            }
        }
        *self
            .txn_manager
            .pending_stat_churn
            .entry(table.id)
            .or_default() += count;
        Ok(Some(totals))
    }

    fn record_batch_count(&mut self, affected: u64) {
        if let Some(counts) = &mut self.batch_counts {
            counts.push(affected);
        }
    }

    /// Run `work`, collecting how many rows each input row of its batches
    /// affected and the requested key columns of the rows it inserts. Only
    /// callers that ask pay for the storage.
    pub fn with_receipts<T>(
        &mut self,
        keys: Option<KeyColumns>,
        work: impl FnOnce(&mut Self) -> T,
    ) -> (T, Receipts) {
        let outer_counts = self.batch_counts.replace(Vec::new());
        let outer_keys = self.sequences.begin_keys(keys);
        let result = work(self);
        let receipts = Receipts {
            counts: std::mem::replace(&mut self.batch_counts, outer_counts).unwrap_or_default(),
            keys: self.sequences.finish_keys(outer_keys),
        };
        (result, receipts)
    }

    /// Execute one mutation shape over a streaming input iterator, buffering it
    /// into one atomic batch or committing after each chunk.
    pub fn execute_many_stream<I>(
        &mut self,
        stmt: &Prepared,
        rows: I,
        mode: BatchMode,
    ) -> Result<MutationResult, BatchFailure>
    where
        I: IntoIterator<Item = Result<Vec<Value>, DbError>>,
    {
        match mode {
            BatchMode::Atomic { max_bytes } => {
                let mut all = Vec::new();
                let mut buffered = 0usize;
                for (index, item) in rows.into_iter().enumerate() {
                    let row = item.map_err(|error| BatchFailure::new(index, error))?;
                    let cost = row
                        .iter()
                        .map(value_cost)
                        .fold(std::mem::size_of::<Vec<Value>>(), usize::saturating_add);
                    buffered = buffered.saturating_add(cost);
                    if buffered > max_bytes {
                        return Err(BatchFailure::new(
                            index,
                            DbError::ResourceExceeded(format!(
                                "atomic batch input exceeds its {max_bytes} byte ceiling"
                            )),
                        ));
                    }
                    all.push(row);
                }
                self.execute_many(stmt, &all)
            }
            BatchMode::ChunkCommit { max_rows } => {
                self.execute_chunks(stmt, rows.into_iter(), max_rows.get())
            }
        }
    }

    fn execute_chunks(
        &mut self,
        stmt: &Prepared,
        rows: impl Iterator<Item = Result<Vec<Value>, DbError>>,
        max_rows: usize,
    ) -> Result<MutationResult, BatchFailure> {
        let mut rows = rows.peekable();
        if rows.peek().is_none() || !matches!(stmt.describe().kind, StatementKind::Mutation) {
            return self.execute_many(stmt, &[]);
        }
        if self.in_transaction() || !self.txn_manager.txn_scope.is_idle() {
            return Err(BatchFailure::new(
                0,
                DbError::Unsupported(
                    "chunk-commit batch requires no active transaction; commit or roll back first"
                        .into(),
                ),
            ));
        }
        let counted = self.batch_counts.as_ref().map_or(0, Vec::len);
        let mut committed = 0usize;
        let mut totals = Totals::default();
        let result = loop {
            let failed = |row, error| BatchFailure {
                row,
                error,
                committed_rows: committed,
            };
            let mut chunk: Vec<Vec<Value>> = Vec::new();
            let mut broken = None;
            while chunk.len() < max_rows {
                match rows.next() {
                    Some(Ok(row)) => chunk.push(row),
                    Some(Err(error)) => {
                        broken = Some(failed(committed + chunk.len(), error));
                        break;
                    }
                    None => break,
                }
            }
            if let Some(failure) = broken {
                break Err(failure);
            }
            if chunk.is_empty() {
                break Ok(());
            }
            let keys = self.sequences.key_mark();
            let executed = self.execute_many(stmt, &chunk).and_then(|result| {
                if self.in_transaction() || !self.txn_manager.txn_scope.is_idle() {
                    self.commit()
                        .map_err(|error| BatchFailure::new(chunk.len() - 1, error))?;
                }
                Ok(result)
            });
            match executed {
                Ok(result) => {
                    totals.add(
                        result.affected,
                        result.matched.zip(result.changed),
                        result.generated_id,
                        result.supplied_id,
                    );
                    committed += chunk.len();
                }
                Err(failure) => {
                    self.sequences.rewind_keys(keys);
                    // A commit whose outcome is unknown keeps the session
                    // fenced; anything else leaves no transaction behind.
                    if self.in_transaction() {
                        self.rollback()
                            .map_err(|error| failed(committed + failure.row, error))?;
                    }
                    break Err(failed(committed + failure.row, failure.error));
                }
            }
        };
        if let Some(counts) = &mut self.batch_counts {
            // The receipt names the rows that stayed: those of earlier chunks.
            counts.truncate(counted + committed);
        }
        result.map(|()| totals.finish())
    }

    /// [`Self::execute_many_stream`] over rows that carry explicit bind
    /// metadata, each checked against the prepared description.
    pub fn execute_many_bound_stream<I>(
        &mut self,
        stmt: &Prepared,
        rows: I,
        mode: BatchMode,
    ) -> Result<MutationResult, BatchFailure>
    where
        I: IntoIterator<Item = Result<Vec<BoundParam>, DbError>>,
    {
        let rows = rows.into_iter().map(|row| stmt.describe().admit(&row?));
        self.execute_many_stream(stmt, rows, mode)
    }
}

impl Prepared {
    /// The shape of a batch, checked before any row executes: one mutation
    /// without `RETURNING`, and rows of the exact arity and bind domain.
    pub fn validate_batch_rows(&self, rows: &[Vec<Value>]) -> Result<(), BatchFailure> {
        if !matches!(self.describe().kind, StatementKind::Mutation) {
            return Err(BatchFailure::new(
                0,
                DbError::Unsupported("execute_many supports one mutation without RETURNING".into()),
            ));
        }
        let arity = self.bind_layout().arity;
        for (index, args) in rows.iter().enumerate() {
            validate_bind_arguments(arity, args)
                .map_err(|error| BatchFailure::new(index, error))?;
        }
        Ok(())
    }
}
