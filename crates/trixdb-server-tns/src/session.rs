//! The typed W2 backend contract implementation over the embedded engine.
//!
//! Execution kinds come from the engine's typed `Outcome` — no statement
//! text is ever sniffed here. Bind values arrive indexed by logical slot;
//! the layout renders occurrences as dense numeric placeholders exactly once
//! per input shape, replacing the legacy textual re-normalization.
//!
//! Each connection owns its session, bounded statement cache and cancellation
//! claims (G20.A/B). Every synchronous engine call runs on the runtime's
//! blocking pool with a settlement guard; the session mutex is never held
//! across a socket await.

#[allow(unused_imports)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use trixdb_core::cancel::CancelFlag;
use trixdb_engine::cursor::{FetchLimits, QueryCursor};

use tnswire::backend::{DescribeCaps, OracleCursor, RowBatch};
use tnswire::contract::{BackendSession, Input, Reply, Request, Statement};
use tnswire::error::Error;
use tnswire::runtime::{AsyncJoinHandle, AsyncRuntime};
use tnswire::wire::ColumnMeta;
use trixdb_engine::result::Outcome;

use crate::Result;
use crate::backend::{
    CancelClaims, RoutedStatement, TrixdbBackend, TrixdbLimits, execute_batch_cached,
};
use crate::convert::{
    ColumnEncoder, bind_to_param, bind_to_value, column_meta, db_error, encode_value, in_phase,
};
use crate::workers::Workers;

fn read_only_error() -> Error {
    db_error(trixdb_core::DbError::InsufficientPrivileges(
        "connection is read-only".into(),
    ))
}

/// Give a column heading the bind names the client wrote: the engine runs the
/// statement with positional `:N` placeholders, but Oracle headings an
/// expression with the original text (`:P+:P`, not `:1+:1`).
fn restore_bind_names(name: &str, labels: &[(usize, String)]) -> String {
    if labels.is_empty() || !name.contains(':') {
        return name.to_string();
    }
    let bytes = name.as_bytes();
    let mut out = String::with_capacity(name.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b':' {
            let digits = bytes[i + 1..]
                .iter()
                .take_while(|b| b.is_ascii_digit())
                .count();
            if digits > 0
                && let Ok(slot) = name[i + 1..i + 1 + digits].parse::<usize>()
                && let Some((_, label)) = labels.iter().find(|(s, _)| s + 1 == slot)
            {
                out.push(':');
                out.push_str(label);
                i += 1 + digits;
                continue;
            }
        }
        let ch = name[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// The OUT binds of a `RETURNING ... INTO` statement: for each bind, the value
/// of every written row.
fn returning_reply(cursor: QueryCursor, caps: DescribeCaps) -> Result<Reply> {
    // OUT binds carry values inline, never LOB locators.
    let caps = DescribeCaps {
        lob_locators: false,
        ..caps
    };
    let encoders = cursor
        .schema()
        .iter()
        .map(|column| ColumnEncoder::new(column, caps))
        .collect::<Result<Vec<_>>>()?;
    let rows = cursor.into_rows().map_err(db_error)?;
    let mut by_bind: Vec<Vec<Option<Vec<u8>>>> = encoders.iter().map(|_| Vec::new()).collect();
    for row in &rows {
        for ((values, value), encoder) in by_bind.iter_mut().zip(&row.values).zip(&encoders) {
            values.push(encoder.encode(value)?);
        }
    }
    Ok(Reply::Returning {
        affected: rows.len() as u64,
        by_row: by_bind,
    })
}

/// The wire description of a result's columns and the encoders of their
/// values, made for one schema and describe capability set.
pub(crate) struct Described {
    schema: Vec<trixdb_core::ColumnMeta>,
    caps: DescribeCaps,
    columns: Vec<ColumnMeta>,
    encoders: Vec<ColumnEncoder>,
}

impl Described {
    fn new(
        schema: &[trixdb_core::ColumnMeta],
        labels: &[(usize, String)],
        caps: DescribeCaps,
    ) -> Result<Self> {
        let mut columns = Vec::with_capacity(schema.len());
        let mut encoders = Vec::with_capacity(schema.len());
        for (i, column) in schema.iter().enumerate() {
            let mut meta = column.clone();
            meta.name = restore_bind_names(&meta.name, labels);
            encoders.push(ColumnEncoder::new(&meta, caps)?);
            columns.push(column_meta(&meta, i + 1, caps));
        }
        Ok(Self {
            schema: schema.to_vec(),
            caps,
            columns,
            encoders,
        })
    }

    /// The description `routed` returned last time when it still fits.
    fn reuse(
        routed: &RoutedStatement,
        schema: &[trixdb_core::ColumnMeta],
        caps: DescribeCaps,
    ) -> Result<Arc<Self>> {
        let mut slot = routed.described.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(described) = slot.as_ref()
            && described.caps == caps
            && described.schema == schema
        {
            return Ok(Arc::clone(described));
        }
        let described = Arc::new(Self::new(schema, &routed.bind_labels, caps)?);
        *slot = Some(Arc::clone(&described));
        Ok(described)
    }
}

#[allow(clippy::too_many_arguments)]
fn build_typed_reply<R: AsyncRuntime>(
    outcome: Outcome,
    caps: DescribeCaps,
    bind_count: usize,
    routed: &RoutedStatement,
    runtime: &R,
    workers: &Workers,
    limits: TrixdbLimits,
    claims: &Arc<CancelClaims>,
) -> Result<Reply> {
    match outcome {
        Outcome::Mutation(mutation) => Ok(Reply::Affected(mutation.affected)),
        Outcome::Command => Ok(Reply::Affected(0)),
        Outcome::Call(_) => Err(db_error(trixdb_core::DbError::Internal(
            "an Oracle session ran a MySQL statement".into(),
        ))),
        Outcome::Rows(cursor) => {
            let described = Described::reuse(routed, cursor.schema(), caps)?;
            let cursor_cancel = cursor.cancel_generation();
            Ok(Reply::Rows(Box::new(TypedCursor::new(
                described,
                cursor,
                cursor_cancel,
                limits,
                Arc::clone(claims),
                workers.clone(),
                runtime.clone(),
            ))))
        }
        // A block with no placeholders completes like any other statement.
        Outcome::Plsql(out_binds) if out_binds.is_empty() && bind_count == 0 => {
            Ok(Reply::Affected(0))
        }
        Outcome::Plsql(out_binds) => {
            let mut outputs = Vec::with_capacity(out_binds.len());
            for bind in out_binds {
                let slot = bind
                    .label
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                    .ok_or_else(|| {
                        Error::ora(
                            6550,
                            format!(
                                "PL/SQL out bind label `{}` is not a numeric positional placeholder",
                                bind.label
                            ),
                        )
                    })?;
                let value = match bind.value {
                    trixdb_sql::VarValue::Null => tnswire::contract::PlsqlOutValue::Scalar(None),
                    trixdb_sql::VarValue::Scalar(value) => {
                        let oracle_type = match &value {
                            trixdb_core::Value::Varchar(_) | trixdb_core::Value::Uuid(_) => 1,
                            trixdb_core::Value::Timestamp(_) => 180,
                            trixdb_core::Value::TimestampTz { .. } => 181,
                            trixdb_core::Value::IntervalYm(_) => 182,
                            trixdb_core::Value::IntervalDs(_) => 183,
                            _ => 2,
                        };
                        let encoded = encode_value(&value, oracle_type, caps.oci)?;
                        tnswire::contract::PlsqlOutValue::Scalar(encoded)
                    }
                    trixdb_sql::VarValue::Cursor(cursor) => {
                        // A REF CURSOR is fetched without LOB locators.
                        let inline = DescribeCaps {
                            lob_locators: false,
                            ..caps
                        };
                        let described = Arc::new(Described::new(cursor.schema(), &[], inline)?);
                        let cursor_cancel = cursor.cancel_generation();
                        tnswire::contract::PlsqlOutValue::Cursor(Box::new(TypedCursor::new(
                            described,
                            cursor,
                            cursor_cancel,
                            limits,
                            Arc::clone(claims),
                            workers.clone(),
                            runtime.clone(),
                        )))
                    }
                };
                outputs.push((slot, value));
            }
            Ok(Reply::Plsql {
                bind_count,
                outputs,
            })
        }
    }
}

/// Aborts a cancellation-watcher task when the execute future finishes or is
/// dropped, so no detached watcher outlives its statement.
struct AbortOnDrop<J: AsyncJoinHandle<()>>(Option<J>);
impl<J: AsyncJoinHandle<()>> Drop for AbortOnDrop<J> {
    fn drop(&mut self) {
        if let Some(mut handle) = self.0.take() {
            handle.abort();
        }
    }
}

/// Bounded cursor over the engine's streaming query cursor (G20.B/C).
///
/// The cursor lives in a shared slot so dropping an in-flight fetch future
/// never loses it. Each fetch claims a fresh generation capped by row/byte
/// budgets; an abandoned fetch cancels that exact cursor generation. The
/// backend returns one owned batch per request and keeps no hidden queue:
/// the wire layer's capped cursor bounds pending output bytes, while the
/// backend enforces row count, soft batch bytes and the hard oversized-row
/// cap.
struct TypedCursor<R: AsyncRuntime> {
    described: Arc<Described>,
    cursor: Arc<StdMutex<Option<QueryCursor>>>,
    cursor_cancel: Option<Arc<CancelFlag>>,
    closed: Arc<AtomicBool>,
    limits: TrixdbLimits,
    claims: Arc<CancelClaims>,
    workers: Workers,
    exhausted: bool,
    runtime: R,
}

impl<R: AsyncRuntime> TypedCursor<R> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        described: Arc<Described>,
        cursor: QueryCursor,
        cursor_cancel: Option<Arc<CancelFlag>>,
        limits: TrixdbLimits,
        claims: Arc<CancelClaims>,
        workers: Workers,
        runtime: R,
    ) -> Self {
        Self {
            described,
            cursor: Arc::new(StdMutex::new(Some(cursor))),
            cursor_cancel,
            closed: Arc::new(AtomicBool::new(false)),
            limits,
            claims,
            workers,
            exhausted: false,
            runtime,
        }
    }
}

impl<R: AsyncRuntime> Drop for TypedCursor<R> {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        if let Some(flag) = &self.cursor_cancel {
            flag.cancel();
        }
        if let Ok(mut guard) = self.cursor.try_lock()
            && let Some(cursor) = guard.take()
        {
            let _ = cursor.close();
        }
    }
}

#[async_trait::async_trait]
impl<R: AsyncRuntime> OracleCursor for TypedCursor<R> {
    fn columns(&self) -> &[ColumnMeta] {
        &self.described.columns
    }

    fn is_exhausted(&self) -> bool {
        self.exhausted || self.closed.load(Ordering::Acquire)
    }

    async fn next_batch(&mut self, n: usize, max_bytes: usize) -> Result<RowBatch> {
        if self.exhausted || self.closed.load(Ordering::Acquire) {
            return Ok(RowBatch::new());
        }
        let Some(nz) = std::num::NonZeroUsize::new(n) else {
            return Ok(RowBatch::new());
        };
        let max_rows = nz.get().min(self.limits.max_fetch_rows.max(1)).max(1);
        let nz = std::num::NonZeroUsize::new(max_rows).expect("nonzero rows");
        // The cursor's byte measure approximates the wire's; tnswire keeps
        // whatever it cannot send yet.
        let mut limits = FetchLimits::new(nz, self.limits.max_batch_bytes.min(max_bytes).max(1));
        limits.hard_value_cap_bytes = self.limits.max_single_row_bytes.max(1);
        let cursor_arc = Arc::clone(&self.cursor);
        let closed = Arc::clone(&self.closed);
        let described = Arc::clone(&self.described);
        // Only this cursor's generation: a fetch must never cancel whatever
        // else the session has in its latest-statement slot.
        let mut claim = self.claims.begin(self.cursor_cancel.clone());
        let worker_token = claim.token();
        let active = self.workers.admit().await;
        let joined = self
            .runtime
            .spawn_blocking(move || -> Result<(RowBatch, bool)> {
                let _active = active;
                if worker_token.is_cancelled() {
                    return Err(db_error(trixdb_core::DbError::Cancelled));
                }
                let mut guard = cursor_arc
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let Some(cursor) = guard.as_mut() else {
                    return Ok((RowBatch::new(), true));
                };
                // Rows are encoded as the cursor yields them, read in place
                // from its row buffer (which keeps its text for the next row)
                // into one batch.
                // Sized for the rows asked for: a full batch never regrows.
                let width = described.encoders.len();
                let mut out =
                    RowBatch::with_capacity(max_rows, max_rows * width, max_rows * width * 8);
                let mut conversion = None;
                let result = cursor.fetch_bounded_with(limits, |values| {
                    let encoders = &described.encoders;
                    let _encoding =
                        trixdb_core::stage::enter(trixdb_core::stage::Stage::ClientEncoding);
                    let mut failed = |error: Error| {
                        conversion = Some(error);
                        trixdb_core::DbError::Internal("row encoding failed".into())
                    };
                    if values.len() != encoders.len() {
                        return Err(failed(Error::DataConversionError(format!(
                            "result row has {} values for {} described columns",
                            values.len(),
                            encoders.len()
                        ))));
                    }
                    for (value, encoder) in values.iter().zip(encoders.iter()) {
                        if let Err(error) = encoder.encode_into(value, &mut out) {
                            out.discard_row();
                            return Err(failed(error));
                        }
                    }
                    out.end_row();
                    Ok(())
                });
                if let Some(error) = conversion {
                    return Err(error);
                }
                let summary = result.map_err(db_error)?;
                if closed.load(Ordering::Acquire) {
                    if let Some(cursor) = guard.take() {
                        let _ = cursor.close();
                    }
                    return Ok((RowBatch::new(), true));
                }
                Ok((out, summary.eof))
            })
            .await;
        claim.finish();
        let (out, eof) = joined.map_err(|join| {
            db_error(trixdb_core::DbError::Internal(format!(
                "fetch worker join: {join}"
            )))
        })??;
        // Explicit EOF from FetchedBatch — a short byte-capped batch is NOT EOF (G19.D, G20.B).
        if eof {
            self.exhausted = true;
        }
        Ok(out)
    }

    async fn finish(&mut self) {
        self.exhausted = true;
        self.closed.store(true, Ordering::Release);
        if let Some(flag) = &self.cursor_cancel {
            flag.cancel();
        }
        match self.cursor.try_lock() {
            Ok(mut guard) => {
                if let Some(cursor) = guard.take() {
                    let _ = cursor.close();
                }
            }
            Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                let mut guard = poisoned.into_inner();
                if let Some(cursor) = guard.take() {
                    let _ = cursor.close();
                }
            }
            // A fetch worker still owns the cursor; it closes it when it
            // observes `closed` before releasing the lock.
            Err(std::sync::TryLockError::WouldBlock) => {}
        }
    }
}

/// Whether `TRIXDB_LOG_SQL` asks for statement logging. Read once: looking
/// the variable up allocates on some platforms, and this runs per statement.
fn log_sql() -> bool {
    static LOG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *LOG.get_or_init(|| std::env::var_os("TRIXDB_LOG_SQL").is_some())
}

/// Literal shapes whose analysis a connection keeps.
const SHAPES: usize = 64;

impl<R: AsyncRuntime> TrixdbBackend<R> {
    /// The analysis of a bind-free statement's literal shape, shared by every
    /// spelling of its literals; `None` when it has binds or no shape.
    fn shape_analysis(
        &self,
        statement: &tnswire::contract::Statement,
        value_count: usize,
    ) -> Result<Option<trixdb_engine::compiler_port::ScriptAnalysis>> {
        if value_count != 0 {
            return Ok(None);
        }
        let Some(shape) = self
            .engine
            .literal_shape(&statement.sql, trixdb_core::Dialect::Oracle)
        else {
            return Ok(None);
        };
        let mut shapes = self.shapes.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(found) = shapes.iter().position(|(text, _)| *text == shape) {
            let entry = shapes.remove(found);
            let analysis = entry.1;
            shapes.insert(0, entry);
            return Ok(Some(analysis));
        }
        drop(shapes);
        let analysis = self
            .engine
            .analyze_source(&shape, trixdb_core::Dialect::Oracle)
            .map_err(db_error)?;
        let mut shapes = self.shapes.lock().unwrap_or_else(|e| e.into_inner());
        shapes.insert(0, (shape, analysis));
        shapes.truncate(SHAPES);
        Ok(Some(analysis))
    }

    /// Derive what executing `statement` with `value_count` values needs.
    fn route(
        &self,
        statement: &tnswire::contract::Statement,
        value_count: usize,
    ) -> Result<RoutedStatement> {
        let layout = statement
            .layout(value_count)
            .map_err(|e| Error::DataConversionError(e.to_string()))?;
        let shaped = self.shape_analysis(statement, value_count)?;
        let raw_analysis = match shaped {
            Some(analysis) => analysis,
            None => self
                .engine
                .analyze_source(&statement.sql, trixdb_core::Dialect::Oracle)
                .map_err(db_error)?,
        };
        let sql = if raw_analysis.needs_raw_binds {
            statement.sql.to_string()
        } else {
            layout
                .render_with(&statement.sql, |slot, _| format!(":{}", slot + 1))
                .map_err(|e| Error::DataConversionError(e.to_string()))?
        };
        let analysis = if raw_analysis.needs_raw_binds || sql.as_str() == statement.sql.as_ref() {
            raw_analysis
        } else {
            self.engine
                .analyze_source(&sql, trixdb_core::Dialect::Oracle)
                .map_err(db_error)?
        };
        // Named binds only: a numeric label is already what the engine shows.
        let mut bind_labels: Vec<(usize, String)> = Vec::new();
        for occurrence in &layout.occurrences {
            if !occurrence.label.chars().all(|c| c.is_ascii_digit())
                && !bind_labels.iter().any(|(slot, _)| *slot == occurrence.slot)
            {
                bind_labels.push((occurrence.slot, occurrence.label.to_ascii_uppercase()));
            }
        }
        let out_binds = tnswire::wire::split_returning_into(&sql).map(|split| split.out_bind_count);
        let returning_without_into = out_binds.is_none()
            && analysis.has_returning
            && sql.to_ascii_uppercase().contains("RETURNING");
        Ok(RoutedStatement {
            sql,
            analysis,
            slots: layout.slots,
            bind_labels,
            out_binds,
            returning_without_into,
            shaped: shaped.is_some(),
            described: StdMutex::new(None),
        })
    }
}

#[async_trait::async_trait]
impl<R: AsyncRuntime> BackendSession for TrixdbBackend<R> {
    async fn execute(&self, request: Request<'_>) -> Result<Reply> {
        if log_sql() {
            eprintln!("TRIXDB_SQL: {}", request.statement.sql.replace('\n', "\\n"));
        }
        if let Some(setting) = crate::backend::alter_session_setting(request.statement.sql.trim()) {
            // The engine implements these; other settings drivers send at
            // logon are acknowledged without effect.
            // A single `NAME = value` NLS or tracing setting is recorded by
            // the engine; a driver's multi-setting logon form is not parsed
            // and is acknowledged as before.
            let single_setting = request.statement.sql.matches('=').count() == 1;
            let recorded = single_setting
                && (setting.starts_with("NLS_")
                    || matches!(
                        setting.as_str(),
                        "SQL_TRACE"
                            | "STATISTICS_LEVEL"
                            | "OPTIMIZER_MODE"
                            | "CURSOR_SHARING"
                            | "TRACEFILE_IDENTIFIER"
                            | "TIMED_STATISTICS"
                            | "RECYCLEBIN"
                            | "PLSQL_WARNINGS"
                            | "PLSQL_OPTIMIZE_LEVEL"
                            | "SKIP_UNUSABLE_INDEXES"
                    ));
            if !recorded
                && !matches!(
                    setting.as_str(),
                    "CURRENT_SCHEMA"
                        | "NLS_DATE_FORMAT"
                        | "NLS_TIMESTAMP_FORMAT"
                        | "TIME_ZONE"
                        | "ISOLATION_LEVEL"
                )
            {
                return Ok(Reply::Affected(0));
            }
        }
        let value_count = match &request.input {
            Input::Single(values) => values.len(),
            Input::Batch(rows) => rows.first().map_or(0, |row| row.len()),
        };
        // The `:NEW`/`:OLD` references of a stored program unit's body are not
        // binds; its text is kept as written. Routing decisions come from the
        // engine's compiler port, never from parsing SQL in the adapter.
        let cached = self
            .analyses
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&request.statement.sql, value_count);
        let routed = match cached {
            Some(routed) => routed,
            None => {
                let routed = Arc::new(self.route(request.statement, value_count)?);
                // A text with literals is usually sent once; its shape's
                // analysis is what is kept.
                if !routed.shaped {
                    self.analyses
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .keep(&request.statement.sql, value_count, Arc::clone(&routed));
                }
                routed
            }
        };
        let analysis = routed.analysis;

        if self.read_only && (matches!(request.input, Input::Batch(_)) || !analysis.read_only) {
            return Err(read_only_error());
        }

        let describe = DescribeCaps {
            datetime_as_date: self.caps.datetime_as_date,
            ..request.describe
        };
        let auto_commit = request.auto_commit;
        let cancel_token = request.cancel.clone();
        // The wire armed this request's token; only a break since then counts.
        if cancel_token.is_cancelled() {
            return Err(db_error(trixdb_core::DbError::Cancelled));
        }
        let session = Arc::clone(&self.session);
        let runtime = self.runtime.clone();
        let limits = self.limits;
        let workers = self.workers.clone();
        let statements = Arc::clone(&self.statements);
        let claims = Arc::clone(&self.claims);

        // `RETURNING ... INTO :out`: the OUT binds take no input value, and the
        // engine answers with one column per OUT bind.
        let out_binds = routed.out_binds;
        let input_slots = routed.slots.saturating_sub(out_binds.unwrap_or(0));
        if routed.returning_without_into {
            return Err(db_error(trixdb_core::DbError::Unsupported(
                "RETURNING without INTO".into(),
            )));
        }

        match request.input {
            Input::Single(values) => {
                let client_bind_count = values.len();
                let params = values[..values.len().min(input_slots)]
                    .iter()
                    .map(bind_to_param)
                    .collect::<Result<Vec<_>>>()?;
                let runtime_for_reply = runtime.clone();
                let claims_for_reply = Arc::clone(&claims);
                let mut claim = claims.begin(None);
                let claim_token = claim.token();
                let worker_token = claim_token.clone();
                let watcher = runtime.spawn(async move {
                    cancel_token.cancelled().await;
                    claim_token.cancel();
                });
                let watcher_guard = AbortOnDrop(Some(watcher));
                // COMMIT and ROLLBACK release the row locks other workers may
                // be waiting on, so they never queue for a permit.
                let active = if analysis.settles_transaction {
                    workers.admit_settlement()
                } else {
                    workers.admit().await
                };
                let joined = runtime
                    .spawn_blocking(move || -> Result<Reply> {
                        let _active = active;
                        let mut session = session.lock().unwrap_or_else(|e| e.into_inner());
                        // Checked with the lock held: waiting for it can
                        // outlast a break.
                        if worker_token.is_cancelled() {
                            return Err(db_error(trixdb_core::DbError::Cancelled));
                        }
                        // The text path: it runs every statement kind,
                        // including DDL, PL/SQL and transaction control that
                        // cannot be prepared.
                        let executed = session.run_cancellable(worker_token.request(), |session| {
                            session.execute_statement_ref(
                                trixdb_engine::StatementRef::Sql(&routed.sql),
                                &params,
                            )
                        });
                        let executed = executed.map_err(|error| {
                            crate::convert::db_fault(error, session.last_fault_context())
                        });
                        let reply = match executed {
                            Ok(execution) => match execution.outcome {
                                Outcome::Rows(cursor) if out_binds.is_some() => {
                                    returning_reply(cursor, describe)
                                }
                                outcome => build_typed_reply(
                                    outcome,
                                    describe,
                                    client_bind_count,
                                    &routed,
                                    &runtime_for_reply,
                                    &workers,
                                    limits,
                                    &claims_for_reply,
                                ),
                            },
                            Err(e) => Err(e),
                        };
                        if reply.is_ok() && auto_commit {
                            session
                                .commit()
                                .map_err(in_phase(trixdb_core::Phase::Commit))?;
                        }
                        reply
                    })
                    .await;
                claim.finish();
                drop(watcher_guard);
                joined.map_err(|join| {
                    db_error(trixdb_core::DbError::Internal(format!(
                        "execute worker join: {join}"
                    )))
                })?
            }
            Input::Batch(rows) => {
                let mut values = Vec::with_capacity(rows.len());
                for row in rows {
                    values.push(
                        row[..row.len().min(routed.slots)]
                            .iter()
                            .map(bind_to_value)
                            .collect::<Result<Vec<_>>>()?,
                    );
                }
                let mut claim = claims.begin(None);
                let claim_token = claim.token();
                let worker_token = claim_token.clone();
                let watcher = runtime.spawn(async move {
                    cancel_token.cancelled().await;
                    claim_token.cancel();
                });
                let watcher_guard = AbortOnDrop(Some(watcher));
                let active = workers.admit().await;
                let joined = runtime
                    .spawn_blocking(move || -> Result<Reply> {
                        let _active = active;
                        let mut session = session.lock().unwrap_or_else(|e| e.into_inner());
                        if worker_token.is_cancelled() {
                            return Err(db_error(trixdb_core::DbError::Cancelled));
                        }
                        let outcome = session
                            .run_cancellable(worker_token.request(), |session| {
                                execute_batch_cached(session, &statements, &routed.sql, &values)
                            })
                            .map_err(in_phase(trixdb_core::Phase::Prepare))?;
                        match outcome {
                            Ok(mutation) => {
                                if auto_commit {
                                    session
                                        .commit()
                                        .map_err(in_phase(trixdb_core::Phase::Commit))?;
                                }
                                Ok(Reply::Affected(mutation.affected))
                            }
                            Err(failure) => Err(crate::convert::batch_failure_error(&failure)),
                        }
                    })
                    .await;
                claim.finish();
                drop(watcher_guard);
                joined.map_err(|join| {
                    db_error(trixdb_core::DbError::Internal(format!(
                        "batch worker join: {join}"
                    )))
                })?
            }
        }
    }

    async fn describe_only(&self, statement: &Statement) -> Result<Vec<ColumnMeta>> {
        let sql = statement.sql.to_string();
        if self.read_only {
            let analysis = self
                .engine
                .analyze_source(&sql, trixdb_core::Dialect::Oracle)
                .map_err(db_error)?;
            if !analysis.read_only {
                return Err(read_only_error());
            }
        }
        let session = Arc::clone(&self.session);
        let caps = self.caps;
        let active = self.workers.admit().await;
        self.runtime
            .spawn_blocking(move || -> Result<Vec<ColumnMeta>> {
                let _active = active;
                let mut session = session.lock().unwrap_or_else(|e| e.into_inner());
                // Prepared afresh: a cached handle could describe columns a
                // later DDL changed.
                let prepared = session
                    .prepare(&sql)
                    .map_err(in_phase(trixdb_core::Phase::Prepare))?;
                prepared
                    .describe()
                    .columns
                    .iter()
                    .enumerate()
                    .map(|(i, c)| -> Result<ColumnMeta> {
                        ColumnEncoder::new(&c.meta, caps)?;
                        Ok(column_meta(&c.meta, i + 1, caps))
                    })
                    .collect()
            })
            .await
            .map_err(|join| {
                db_error(trixdb_core::DbError::Internal(format!(
                    "describe worker join: {join}"
                )))
            })?
    }

    async fn commit(&self) -> Result<()> {
        let session = Arc::clone(&self.session);
        let active = self.workers.admit_settlement();
        self.runtime
            .spawn_blocking(move || {
                let _active = active;
                let mut session = session.lock().unwrap_or_else(|e| e.into_inner());
                session
                    .commit()
                    .map_err(in_phase(trixdb_core::Phase::Commit))
            })
            .await
            .map_err(|join| {
                db_error(trixdb_core::DbError::Internal(format!(
                    "commit worker join: {join}"
                )))
            })?
    }

    async fn rollback(&self) -> Result<()> {
        let session = Arc::clone(&self.session);
        let active = self.workers.admit_settlement();
        self.runtime
            .spawn_blocking(move || {
                let _active = active;
                let mut session = session.lock().unwrap_or_else(|e| e.into_inner());
                session
                    .rollback()
                    .map_err(in_phase(trixdb_core::Phase::Rollback))
            })
            .await
            .map_err(|join| {
                db_error(trixdb_core::DbError::Internal(format!(
                    "rollback worker join: {join}"
                )))
            })?
    }

    async fn cancel(&self) {
        // Every running statement and fetch holds a claim; an idle break has
        // nothing to reach, and must not cancel a cursor opened earlier.
        self.claims.cancel_active();
    }

    fn cursors_survive_commit(&self) -> bool {
        true
    }
}
