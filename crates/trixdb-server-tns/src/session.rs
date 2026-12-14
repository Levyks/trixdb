//! The typed W2 backend contract implementation over the embedded engine.
//!
//! Execution kinds come from the engine's typed `Outcome` — no statement
//! text is ever sniffed here. Bind values arrive indexed by logical slot;
//! the layout renders occurrences as dense numeric placeholders exactly once
//! per input shape, replacing the legacy textual re-normalization.

use tnswire::backend::{DescribeCaps, OracleCursor};
use tnswire::contract::{BackendSession, Input, Reply, Request};
use tnswire::error::Error;
use tnswire::wire::ColumnMeta;
use trixdb_sql::prepared::Outcome;

use crate::Result;
use crate::backend::TrixdbBackend;
use crate::convert::{bind_to_value, column_meta, db_error, encode_value};

impl TrixdbBackend {
    /// Convert one engine outcome into the typed reply. Row results stay
    /// lazy (P3.1.3): the wire cursor pulls batches out of the engine's
    /// streaming cursor as client fetches arrive, so an unbounded result
    /// never materializes in the server. Execution kinds are the engine's
    /// own typed outcome — nothing is re-sniffed here.
    fn typed_reply(&self, outcome: Outcome, caps: DescribeCaps, bind_count: usize) -> Result<Reply> {
        match outcome {
            Outcome::Mutation(mutation) => Ok(Reply::Affected(mutation.affected)),
            Outcome::Command => Ok(Reply::Affected(0)),
            Outcome::Rows(cursor) => {
                let columns: Vec<ColumnMeta> = cursor
                    .schema()
                    .iter()
                    .enumerate()
                    .map(|(i, c)| column_meta(c, i + 1, caps))
                    .collect();
                Ok(Reply::Rows(Box::new(TypedCursor {
                    columns,
                    cursor: Some(cursor),
                    caps,
                    exhausted: false,
                })))
            }
            // PL/SQL anonymous block with OUT binds (P7b). Bind labels are
            // the dense numeric placeholders the wire rendered (`:N` → slot
            // N-1); cursor values become lazy wire cursors exactly like
            // ordinary row results, registered server-side by id.
            Outcome::Plsql(out_binds) => {
                let mut outputs = Vec::with_capacity(out_binds.len());
                for bind in out_binds {
                    let slot = bind.label.parse::<usize>().ok().and_then(|n| n.checked_sub(1)).ok_or_else(|| {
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
                                cursor: Some(cursor),
                                caps,
                                exhausted: false,
                            }))
                        }
                    };
                    outputs.push((slot, value));
                }
                Ok(Reply::Plsql { bind_count, outputs })
            }
        }
    }
}

/// Lazy wire cursor over the engine's streaming query cursor (P3.1.3). The
/// engine cursor owns its frozen read position and is 'static, so it
/// escapes the session lock for the whole fetch lifetime; rows are encoded
/// per batch as the client fetches, never ahead of demand.
struct TypedCursor {
    columns: Vec<ColumnMeta>,
    /// Option only so the cursor can move onto the blocking worker pool for
    /// the duration of a fetch and come back — it is always `Some` outside
    /// that handoff.
    cursor: Option<trixdb_sql::prepared::QueryCursor>,
    caps: DescribeCaps,
    exhausted: bool,
}

#[async_trait::async_trait]
impl OracleCursor for TypedCursor {
    fn columns(&self) -> &[ColumnMeta] {
        &self.columns
    }

    fn is_exhausted(&self) -> bool {
        self.exhausted
    }

    async fn next_batch(&mut self, n: usize) -> Result<Vec<Vec<Option<Vec<u8>>>>> {
        if self.exhausted || n == 0 {
            return Ok(Vec::new());
        }
        // Fetch runs on the blocking worker pool, not the connection task
        // (G wire ownership): engine row production is synchronous CPU work,
        // and polling it inline starved the socket reader in `race_break` —
        // a client break could not even be observed until the query finished.
        // On the pool the wire task stays responsive, `cancel()` lands within
        // one cooperative poll interval (256 rows), and the engine aborts the
        // scan instead of running to completion.
        let mut cursor = self.cursor.take().expect("cursor present outside fetch");
        let fetched = tokio::task::spawn_blocking(move || {
            let result = cursor.fetch(n, usize::MAX);
            (cursor, result)
        })
        .await
        .map_err(|join| db_error(trixdb_core::DbError::Internal(format!("fetch worker join: {join}"))))?;
        let (cursor_back, result) = fetched;
        self.cursor = Some(cursor_back);
        // No byte budget: the batch row count alone bounds memory, which
        // makes a short batch unambiguous EOF evidence (a byte budget could
        // cut a batch short mid-stream and look identical).
        let rows = result.map_err(db_error)?;
        if rows.len() < n {
            self.exhausted = true;
        }
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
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
    }
}

#[async_trait::async_trait]
impl BackendSession for TrixdbBackend {
    async fn execute(&self, request: Request<'_>) -> Result<Reply> {
        if std::env::var_os("TRIXDB_LOG_SQL").is_some() {
            eprintln!("TRIXDB_SQL: {}", request.statement.sql.replace('\n', "\\n"));
        }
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
                // Exact-arity normalization (E4): the embedded boundary
                // tolerates no extras, but Oracle drivers legitimately bind
                // more values than the statement's logical slots. The wire
                // layout resolves occurrences against the client value count,
                // so `slots` is the exact engine arity and trailing extras
                // drop here — the only place protocol generosity may exist.
                let client_bind_count = values.len();
                let values = values[..values.len().min(layout.slots)]
                    .iter()
                    .map(bind_to_value)
                    .collect::<Result<Vec<_>>>()?;
                let mut session = self.lock_session().await;
                let reply = match session.execute(&sql, &values).await.map_err(db_error) {
                    Ok(execution) => {
                        self.typed_reply(execution.outcome, request.describe, client_bind_count)
                    }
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
                    // Same exact-arity normalization as the single-row path.
                    values.push(
                        row[..row.len().min(layout.slots)]
                            .iter()
                            .map(bind_to_value)
                            .collect::<Result<Vec<_>>>()?,
                    );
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
