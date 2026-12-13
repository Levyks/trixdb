//! The typed W2 backend contract implementation over the embedded engine.
//!
//! Execution kinds come from the engine's typed `ExecResult` — no statement
//! text is ever sniffed here. Bind values arrive indexed by logical slot;
//! the layout renders occurrences as dense numeric placeholders exactly once
//! per input shape, replacing the legacy textual re-normalization.

use std::collections::VecDeque;

use tnswire::backend::{DescribeCaps, OracleCursor};
use tnswire::contract::{BackendSession, Input, Reply, Request};
use tnswire::error::Error;
use tnswire::wire::ColumnMeta;
use trixdb_sql::ExecResult;

use crate::Result;
use crate::backend::TrixdbBackend;
use crate::convert::{bind_to_value, column_meta, db_error, encode_value};

impl TrixdbBackend {
    /// Convert one engine outcome into the typed reply, materializing row
    /// results into the cursor shape the wire streams from. Execution kinds
    /// are the engine's own typed outcome — nothing is re-sniffed here.
    async fn typed_reply(&self, outcome: ExecResult, caps: DescribeCaps) -> Result<Reply> {
        match outcome {
            ExecResult::Affected(n) => Ok(Reply::Affected(n)),
            ExecResult::Rows(mut query) => {
                let source_columns = query.columns().to_vec();
                let columns: Vec<ColumnMeta> = source_columns
                    .iter()
                    .enumerate()
                    .map(|(i, c)| column_meta(c, i + 1, caps))
                    .collect();
                let mut rows = VecDeque::new();
                while let Some(row) = query.next_row().map_err(db_error)? {
                    let mut encoded = Vec::with_capacity(columns.len());
                    for (i, value) in row.values.iter().enumerate() {
                        let oracle_type = columns.get(i).map(|c| c.oracle_type).unwrap_or(1);
                        encoded.push(encode_value(value, oracle_type, caps.oci)?);
                    }
                    rows.push_back(encoded);
                }
                Ok(Reply::Rows(Box::new(TypedCursor { columns, rows })))
            }
        }
    }
}

/// Buffered cursor over an eagerly materialized embedded result. P2's
/// contract sanctions the buffered shape until P3's cursor-owned snapshots
/// remove the eagerness; close is idempotent at the resource level.
struct TypedCursor {
    columns: Vec<ColumnMeta>,
    rows: VecDeque<Vec<Option<Vec<u8>>>>,
}

#[async_trait::async_trait]
impl OracleCursor for TypedCursor {
    fn columns(&self) -> &[ColumnMeta] {
        &self.columns
    }

    fn is_exhausted(&self) -> bool {
        self.rows.is_empty()
    }

    async fn next_batch(&mut self, n: usize) -> Result<Vec<Vec<Option<Vec<u8>>>>> {
        let mut out = Vec::with_capacity(n.min(self.rows.len()));
        while out.len() < n
            && let Some(row) = self.rows.pop_front()
        {
            out.push(row);
        }
        Ok(out)
    }

    async fn finish(&mut self) {
        self.rows.clear();
    }
}

#[async_trait::async_trait]
impl BackendSession for TrixdbBackend {
    async fn execute(&self, request: Request<'_>) -> Result<Reply> {
        // Session-settings interception on the original text, before any
        // rendering — the exact legacy hook semantics: Oracle-specific NLS
        // settings are session-local no-ops (drivers issue them at login);
        // CURRENT_SCHEMA is a semantic change the embedded engine cannot
        // honor and is rejected explicitly. SET TRANSACTION deliberately
        // receives no blanket success (D3.6): it reaches the engine.
        if let Some(setting) = crate::backend::alter_session_setting(request.statement.sql.trim()) {
            if setting == "CURRENT_SCHEMA" {
                return Err(Error::ora(
                    2097,
                    "ALTER SESSION SET CURRENT_SCHEMA is not supported by this backend",
                ));
            }
            return Ok(Reply::Affected(0));
        }
        let value_count = match &request.input {
            Input::Single(values) => values.len(),
            Input::Batch(rows) => rows.first().map_or(0, |row| row.len()),
        };
        let layout = request
            .statement
            .layout(value_count)
            .map_err(|e| Error::DataConversionError(e.to_string()))?;
        // Dense Oracle rendering: occurrences become consecutive 1-based
        // numeric placeholders in logical-slot order — exactly the embedded
        // binder's parameter contract (D2). Values arrive indexed by slot,
        // so they pass through in order.
        let sql = layout
            .render_with(&request.statement.sql, |slot, _| format!(":{}", slot + 1))
            .map_err(|e| Error::DataConversionError(e.to_string()))?;

        match request.input {
            Input::Single(values) => {
                let values = values
                    .iter()
                    .map(bind_to_value)
                    .collect::<Result<Vec<_>>>()?;
                let mut session = self.lock_session().await;
                let reply = match session.execute(&sql, &values).await.map_err(db_error) {
                    Ok(outcome) => self.typed_reply(outcome, request.describe).await,
                    Err(e) => Err(e),
                };
                // Exactly-once autocommit inside the session-critical path:
                // the engine never commits implicitly for wire sessions, so
                // this is the single commit decision for the statement.
                // TrixDB cursors survive commit, so row results commit here
                // too — the materialized rows are already cursor-owned.
                if reply.is_ok() && request.auto_commit {
                    session.commit().await.map_err(db_error)?;
                }
                reply
            }
            Input::Batch(rows) => {
                // Atomic batch under the engine contract (W1.3): one prepare,
                // one atomic execute_many, zero-based failing row index.
                let mut values = Vec::with_capacity(rows.len());
                for row in rows {
                    values.push(row.iter().map(bind_to_value).collect::<Result<Vec<_>>>()?);
                }
                let mut session = self.lock_session().await;
                let prepared = session.prepare(&sql).await.map_err(db_error)?;
                match session.execute_many(&prepared, &values).await {
                    Ok(mutation) => {
                        if request.auto_commit {
                            session.commit().await.map_err(db_error)?;
                        }
                        Ok(Reply::Affected(mutation.affected))
                    }
                    Err(failure) => Err(Error::Backend {
                        detail: format!("{} (batch row {})", failure.error, failure.row),
                        position: None,
                    }),
                }
            }
        }
    }

    async fn commit(&self) -> Result<()> {
        let mut session = self.lock_session().await;
        session.commit().await.map_err(db_error)
    }

    async fn rollback(&self) -> Result<()> {
        let mut session = self.lock_session().await;
        session.rollback().await.map_err(db_error)
    }

    async fn cancel(&self) {
        self.cancel_handle().cancel();
    }

    fn cursors_survive_commit(&self) -> bool {
        true
    }
}
