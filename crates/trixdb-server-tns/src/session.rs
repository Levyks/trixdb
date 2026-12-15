//! The typed W2 backend contract implementation over the embedded engine.
//!
//! Execution kinds come from the engine's typed `Outcome` — no statement
//! text is ever sniffed here. Bind values arrive indexed by logical slot;
//! the layout renders occurrences as dense numeric placeholders exactly once
//! per input shape, replacing the legacy textual re-normalization.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use trixdb_engine::{FetchLimits, QueryCursor};

use tnswire::backend::{DescribeCaps, OracleCursor};
use tnswire::contract::{BackendSession, Input, Reply, Request};
use tnswire::error::Error;
use tnswire::runtime::AsyncRuntime;
use tnswire::wire::ColumnMeta;
use trixdb_sql::prepared::Outcome;

use crate::Result;
use crate::backend::TrixdbBackend;
use crate::convert::{bind_to_value, column_meta, db_error, encode_value, in_phase};

fn read_only_error() -> Error {
    db_error(trixdb_core::DbError::InsufficientPrivileges(
        "connection is read-only".into(),
    ))
}

fn leading_words(sql: &str) -> (Option<String>, Option<String>) {
    let bytes = sql.as_bytes();
    let mut i = 0usize;
    let mut words = Vec::with_capacity(2);
    while i < bytes.len() && words.len() < 2 {
        match bytes[i] {
            b' ' | b'\t' | b'\r' | b'\n' => i += 1,
            b'-' if i + 1 < bytes.len() && bytes[i + 1] == b'-' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
            }
            b if b.is_ascii_alphabetic() => {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                words.push(sql[start..i].to_ascii_uppercase());
            }
            _ => break,
        }
    }
    (words.first().cloned(), words.get(1).cloned())
}

fn looks_mutating_keyword(sql: &str) -> bool {
    let (first, second) = leading_words(sql);
    let Some(first) = first else {
        return false;
    };
    if first == "ALTER" {
        return second.as_deref() != Some("SESSION");
    }
    matches!(
        first.as_str(),
        "INSERT"
            | "UPDATE"
            | "DELETE"
            | "MERGE"
            | "CREATE"
            | "DROP"
            | "TRUNCATE"
            | "GRANT"
            | "REVOKE"
            | "RENAME"
            | "REPLACE"
            | "CALL"
            | "LOCK"
            | "COMMENT"
            | "FLASHBACK"
            | "PURGE"
            | "ANALYZE"
    )
}

/// Refuses statements a read-only listener can reject before running them.
/// The session enforces the same rule, which covers what PL/SQL blocks do.
fn check_read_only(sql: &str) -> Result<()> {
    if crate::backend::alter_session_setting(sql.trim()).is_some()
        || trixdb_sql::plsql::is_plsql_block(sql)
    {
        return Ok(());
    }
    let Ok(statements) = trixdb_sql::parser::split_statements(sql) else {
        if looks_mutating_keyword(sql) {
            return Err(read_only_error());
        }
        return Ok(());
    };
    for stmt in statements {
        match trixdb_sql::parser::parse_statement(&stmt, trixdb_core::Dialect::Oracle) {
            Ok(parsed) if parsed.is_read_only() => {}
            Ok(_) => return Err(read_only_error()),
            Err(_) if looks_mutating_keyword(&stmt) => return Err(read_only_error()),
            Err(_) => {}
        }
    }
    Ok(())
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
            let digits = bytes[i + 1..].iter().take_while(|b| b.is_ascii_digit()).count();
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

fn build_typed_reply<R: AsyncRuntime>(
    outcome: Outcome,
    caps: DescribeCaps,
    bind_count: usize,
    labels: &[(usize, String)],
    runtime: &R,
    active_workers: &Arc<AtomicUsize>,
) -> Result<Reply> {
    match outcome {
        Outcome::Mutation(mutation) => Ok(Reply::Affected(mutation.affected)),
        Outcome::Command => Ok(Reply::Affected(0)),
        Outcome::Rows(cursor) => {
            let columns: Vec<ColumnMeta> = cursor
                .schema()
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    let mut c = c.clone();
                    c.name = restore_bind_names(&c.name, labels);
                    column_meta(&c, i + 1, caps)
                })
                .collect();
            Ok(Reply::Rows(Box::new(TypedCursor {
                columns,
                cursor: Arc::new(StdMutex::new(Some(cursor))),
                active_workers: Arc::clone(active_workers),
                caps,
                exhausted: false,
                runtime: runtime.clone(),
            })))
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
                    trixdb_sql::plsql::VarValue::Null => {
                        tnswire::contract::PlsqlOutValue::Scalar(None)
                    }
                    trixdb_sql::plsql::VarValue::Scalar(value) => {
                        let oracle_type = match &value {
                            trixdb_core::Value::Varchar(_) => 1,
                            trixdb_core::Value::Timestamp(_) => 180,
                            trixdb_core::Value::TimestampTz { .. } => 181,
                            trixdb_core::Value::IntervalYm(_) => 182,
                            trixdb_core::Value::IntervalDs(_) => 183,
                            _ => 2,
                        };
                        let encoded = encode_value(&value, oracle_type, caps.oci)?;
                        tnswire::contract::PlsqlOutValue::Scalar(encoded)
                    }
                    trixdb_sql::plsql::VarValue::Cursor(cursor) => {
                        let columns: Vec<ColumnMeta> = cursor
                            .schema()
                            .iter()
                            .enumerate()
                            .map(|(i, c)| column_meta(c, i + 1, caps))
                            .collect();
                        tnswire::contract::PlsqlOutValue::Cursor(Box::new(TypedCursor {
                            columns,
                            cursor: Arc::new(StdMutex::new(Some(cursor))),
                            active_workers: Arc::clone(active_workers),
                            caps,
                            exhausted: false,
                            runtime: runtime.clone(),
                        }))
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

/// Soft byte budget per TNS wire fetch batch (2 MiB, bounded — G20.B).
const TNS_BATCH_BYTES: usize = 2 * 1024 * 1024;

/// RAII guard tracking active blocking TNS workers so shutdown accounting never
/// claims completion while a blocking fetch is still running (G20.C).
struct WorkerActiveGuard(Arc<AtomicUsize>);
impl WorkerActiveGuard {
    fn enter(counter: &Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        Self(Arc::clone(counter))
    }
}
impl Drop for WorkerActiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Lazy wire cursor over the engine's streaming query cursor (P3.1.3, G20.B/C).
///
/// The cursor lives behind an `Arc<StdMutex<Option<QueryCursor>>>` rather than
/// being moved out and restored across an await boundary, so dropping/cancelling
/// an in-flight fetch future never loses the cursor or panics on subsequent calls.
struct TypedCursor<R: AsyncRuntime> {
    columns: Vec<ColumnMeta>,
    cursor: Arc<StdMutex<Option<QueryCursor>>>,
    active_workers: Arc<AtomicUsize>,
    caps: DescribeCaps,
    exhausted: bool,
    runtime: R,
}

#[async_trait::async_trait]
impl<R: AsyncRuntime> OracleCursor for TypedCursor<R> {
    fn columns(&self) -> &[ColumnMeta] {
        &self.columns
    }

    fn is_exhausted(&self) -> bool {
        self.exhausted
    }

    async fn next_batch(&mut self, n: usize) -> Result<Vec<Vec<Option<Vec<u8>>>>> {
        let Some(nz) = std::num::NonZeroUsize::new(n) else {
            return Ok(Vec::new());
        };
        if self.exhausted {
            return Ok(Vec::new());
        }
        let cursor_arc = Arc::clone(&self.cursor);
        let workers = Arc::clone(&self.active_workers);
        let batch = self
            .runtime
            .spawn_blocking(move || {
                let _active = WorkerActiveGuard::enter(&workers);
                let mut guard = cursor_arc
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let Some(cursor) = guard.as_mut() else {
                    return Ok(trixdb_engine::FetchedBatch {
                        rows: Vec::new(),
                        bytes: 0,
                        eof: true,
                    });
                };
                cursor.fetch_bounded(FetchLimits::new(nz, TNS_BATCH_BYTES))
            })
            .await
            .map_err(|join| {
                db_error(trixdb_core::DbError::Internal(format!(
                    "fetch worker join: {join}"
                )))
            })?
            .map_err(db_error)?;
        // Explicit EOF from FetchedBatch — a short byte-capped batch is NOT EOF (G19.D, G20.B).
        if batch.eof {
            self.exhausted = true;
        }
        let mut out = Vec::with_capacity(batch.rows.len());
        for row in batch.rows {
            let mut encoded = Vec::with_capacity(self.columns.len());
            for (i, value) in row.values.iter().enumerate() {
                let oracle_type = self.columns.get(i).map(|c| c.oracle_type).unwrap_or(1);
                encoded.push(encode_value(value, oracle_type, self.caps.oci)?);
            }
            out.push(encoded);
        }
        Ok(out)
    }

    async fn finish(&mut self) {
        self.exhausted = true;
        if let Some(cursor) = self
            .cursor
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            let _ = cursor.close();
        }
    }
}

#[async_trait::async_trait]
impl<R: AsyncRuntime> BackendSession for TrixdbBackend<R> {
    async fn execute(&self, request: Request<'_>) -> Result<Reply> {
        if std::env::var_os("TRIXDB_LOG_SQL").is_some() {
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
        let layout = request
            .statement
            .layout(value_count)
            .map_err(|e| Error::DataConversionError(e.to_string()))?;
        // The `:NEW`/`:OLD` references of a stored program unit's body are not
        // binds; its text is kept as written.
        let sql = if trixdb_sql::parser::is_program_unit_ddl(&request.statement.sql) {
            request.statement.sql.to_string()
        } else {
            layout
                .render_with(&request.statement.sql, |slot, _| format!(":{}", slot + 1))
                .map_err(|e| Error::DataConversionError(e.to_string()))?
        };

        if self.read_only {
            if matches!(request.input, Input::Batch(_)) {
                return Err(read_only_error());
            }
            check_read_only(&sql)?;
        }

        // Named binds only: a numeric label is already what the engine shows.
        let mut bind_labels: Vec<(usize, String)> = Vec::new();
        for occurrence in &layout.occurrences {
            if !occurrence.label.chars().all(|c| c.is_ascii_digit())
                && !bind_labels.iter().any(|(slot, _)| *slot == occurrence.slot)
            {
                bind_labels.push((occurrence.slot, occurrence.label.to_ascii_uppercase()));
            }
        }
        let describe = request.describe;
        let auto_commit = request.auto_commit;
        let session = Arc::clone(&self.session);
        let runtime = self.runtime.clone();

        match request.input {
            Input::Single(values) => {
                let client_bind_count = values.len();
                let values = values[..values.len().min(layout.slots)]
                    .iter()
                    .map(bind_to_value)
                    .collect::<Result<Vec<_>>>()?;
                let runtime_for_reply = runtime.clone();
                let active_workers = Arc::clone(&self.active_workers);
                runtime
                    .spawn_blocking(move || {
                        let _active = WorkerActiveGuard::enter(&active_workers);
                        let mut session = session.lock().unwrap_or_else(|e| e.into_inner());
                        let reply = match session.execute(&sql, &values).map_err(db_error) {
                            Ok(execution) => build_typed_reply(
                                execution.outcome,
                                describe,
                                client_bind_count,
                                &bind_labels,
                                &runtime_for_reply,
                                &active_workers,
                            ),
                            Err(e) => Err(e),
                        };
                        if reply.is_ok() && auto_commit {
                            session.commit().map_err(in_phase(trixdb_core::Phase::Commit))?;
                        }
                        reply
                    })
                    .await
                    .map_err(|join| {
                        db_error(trixdb_core::DbError::Internal(format!(
                            "execute worker join: {join}"
                        )))
                    })?
            }
            Input::Batch(rows) => {
                let mut values = Vec::with_capacity(rows.len());
                for row in rows {
                    values.push(
                        row[..row.len().min(layout.slots)]
                            .iter()
                            .map(bind_to_value)
                            .collect::<Result<Vec<_>>>()?,
                    );
                }
                runtime
                    .spawn_blocking(move || {
                        let mut session = session.lock().unwrap_or_else(|e| e.into_inner());
                        let prepared = session.prepare(&sql).map_err(in_phase(trixdb_core::Phase::Prepare))?;
                        match session.execute_many(&prepared, &values) {
                            Ok(mutation) => {
                                if auto_commit {
                                    session.commit().map_err(in_phase(trixdb_core::Phase::Commit))?;
                                }
                                Ok(Reply::Affected(mutation.affected))
                            }
                            Err(failure) => Err(crate::convert::batch_failure_error(&failure)),
                        }
                    })
                    .await
                    .map_err(|join| {
                        db_error(trixdb_core::DbError::Internal(format!(
                            "batch worker join: {join}"
                        )))
                    })?
            }
        }
    }

    async fn commit(&self) -> Result<()> {
        let session = Arc::clone(&self.session);
        self.runtime
            .spawn_blocking(move || {
                let mut session = session.lock().unwrap_or_else(|e| e.into_inner());
                session.commit().map_err(in_phase(trixdb_core::Phase::Commit))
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
        self.runtime
            .spawn_blocking(move || {
                let mut session = session.lock().unwrap_or_else(|e| e.into_inner());
                session.rollback().map_err(in_phase(trixdb_core::Phase::Rollback))
            })
            .await
            .map_err(|join| {
                db_error(trixdb_core::DbError::Internal(format!(
                    "rollback worker join: {join}"
                )))
            })?
    }

    async fn cancel(&self) {
        self.cancel_handle().cancel();
    }

    fn cursors_survive_commit(&self) -> bool {
        true
    }
}
