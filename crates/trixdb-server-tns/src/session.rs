//! The typed W2 backend contract implementation over the embedded engine.
//!
//! Execution kinds come from the engine's typed `Outcome` — no statement
//! text is ever sniffed here. Bind values arrive indexed by logical slot;
//! the layout renders occurrences as dense numeric placeholders exactly once
//! per input shape, replacing the legacy textual re-normalization.

use std::sync::Arc;

use tnswire::backend::{DescribeCaps, OracleCursor};
use tnswire::contract::{BackendSession, Input, Reply, Request};
use tnswire::error::Error;
use tnswire::runtime::AsyncRuntime;
use tnswire::wire::ColumnMeta;
use trixdb_sql::prepared::Outcome;

use crate::Result;
use crate::backend::TrixdbBackend;
use crate::convert::{bind_to_value, column_meta, db_error, encode_value};

fn read_only_error() -> Error {
    db_error(trixdb_core::DbError::InsufficientPrivileges(
        "connection is read-only".into(),
    ))
}

fn is_read_only_statement(statement: &sqlparser::ast::Statement) -> bool {
    use sqlparser::ast::{Set, Statement};
    match statement {
        Statement::Query(_)
        | Statement::Explain { .. }
        | Statement::Commit { .. }
        | Statement::Rollback { .. }
        | Statement::Savepoint { .. }
        | Statement::ReleaseSavepoint { .. }
        | Statement::StartTransaction { .. }
        | Statement::ShowTables { .. } => true,
        Statement::Set(Set::SetTransaction { .. }) => true,
        Statement::Set(Set::SingleAssignment { variable, .. })
            if variable
                .0
                .last()
                .and_then(|part| part.as_ident())
                .is_some_and(|ident| ident.value.eq_ignore_ascii_case("autocommit")) =>
        {
            true
        }
        _ => false,
    }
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

fn check_read_only(sql: &str) -> Result<()> {
    if crate::backend::alter_session_setting(sql.trim()).is_some() {
        return Ok(());
    }
    if trixdb_sql::plsql::is_plsql_block(sql) {
        let block = trixdb_sql::plsql::parse_block(sql).map_err(|_| read_only_error())?;
        for stmt in &block.statements {
            match stmt {
                trixdb_sql::plsql::PlsqlStatement::Null
                | trixdb_sql::plsql::PlsqlStatement::Assign { .. } => {}
                trixdb_sql::plsql::PlsqlStatement::OpenFor { select_sql, .. } => {
                    let parsed = trixdb_sql::plsql::parse_open_query(select_sql)
                        .map_err(|_| read_only_error())?;
                    if !is_read_only_statement(&parsed) {
                        return Err(read_only_error());
                    }
                }
                trixdb_sql::plsql::PlsqlStatement::ProcedureCall { name }
                    if name.eq_ignore_ascii_case("DBMS_STATS.GATHER_TABLE_STATS") => {}
                trixdb_sql::plsql::PlsqlStatement::ProcedureCall { .. } => {
                    return Err(read_only_error());
                }
            }
        }
        return Ok(());
    }
    let Ok(statements) = trixdb_sql::parser::split_statements(sql) else {
        if looks_mutating_keyword(sql) {
            return Err(read_only_error());
        }
        return Ok(());
    };
    for stmt in statements {
        match trixdb_sql::parser::parse_statement(&stmt, trixdb_sql::Dialect::Oracle) {
            Ok(parsed) => {
                if let Some(account) = &parsed.account {
                    if !matches!(
                        account.as_ref(),
                        trixdb_sql::account::AccountStatement::AlterSession(_)
                    ) {
                        return Err(read_only_error());
                    }
                } else if !is_read_only_statement(&parsed.statement) {
                    return Err(read_only_error());
                }
            }
            Err(_) => {
                if looks_mutating_keyword(&stmt) {
                    return Err(read_only_error());
                }
            }
        }
    }
    Ok(())
}

fn build_typed_reply<R: AsyncRuntime>(
    outcome: Outcome,
    caps: DescribeCaps,
    bind_count: usize,
    runtime: &R,
) -> Result<Reply> {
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
                            cursor: Some(cursor),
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

/// Lazy wire cursor over the engine's streaming query cursor (P3.1.3).
struct TypedCursor<R: AsyncRuntime> {
    columns: Vec<ColumnMeta>,
    cursor: Option<trixdb_sql::prepared::QueryCursor>,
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
        if self.exhausted || n == 0 {
            return Ok(Vec::new());
        }
        let mut cursor = self.cursor.take().expect("cursor present outside fetch");
        let fetched = self
            .runtime
            .spawn_blocking(move || {
                let result = cursor.fetch(n, usize::MAX);
                (cursor, result)
            })
            .await
            .map_err(|join| {
                db_error(trixdb_core::DbError::Internal(format!(
                    "fetch worker join: {join}"
                )))
            })?;
        let (cursor_back, result) = fetched;
        self.cursor = Some(cursor_back);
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
impl<R: AsyncRuntime> BackendSession for TrixdbBackend<R> {
    async fn execute(&self, request: Request<'_>) -> Result<Reply> {
        if std::env::var_os("TRIXDB_LOG_SQL").is_some() {
            eprintln!("TRIXDB_SQL: {}", request.statement.sql.replace('\n', "\\n"));
        }
        if let Some(setting) = crate::backend::alter_session_setting(request.statement.sql.trim()) {
            // The engine implements these; other settings drivers send at
            // logon are acknowledged without effect.
            if !matches!(
                setting.as_str(),
                "CURRENT_SCHEMA"
                    | "NLS_DATE_FORMAT"
                    | "NLS_TIMESTAMP_FORMAT"
                    | "TIME_ZONE"
                    | "ISOLATION_LEVEL"
            ) {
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
        let sql = layout
            .render_with(&request.statement.sql, |slot, _| format!(":{}", slot + 1))
            .map_err(|e| Error::DataConversionError(e.to_string()))?;

        if self.read_only {
            if matches!(request.input, Input::Batch(_)) {
                return Err(read_only_error());
            }
            check_read_only(&sql)?;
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
                runtime
                    .spawn_blocking(move || {
                        let mut session = session.lock().unwrap_or_else(|e| e.into_inner());
                        let reply = match session.execute(&sql, &values).map_err(db_error) {
                            Ok(execution) => build_typed_reply(
                                execution.outcome,
                                describe,
                                client_bind_count,
                                &runtime_for_reply,
                            ),
                            Err(e) => Err(e),
                        };
                        if reply.is_ok() && auto_commit {
                            session.commit().map_err(db_error)?;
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
                        let prepared = session.prepare(&sql).map_err(db_error)?;
                        match session.execute_many(&prepared, &values) {
                            Ok(mutation) => {
                                if auto_commit {
                                    session.commit().map_err(db_error)?;
                                }
                                Ok(Reply::Affected(mutation.affected))
                            }
                            Err(failure) => Err(Error::Backend {
                                detail: format!("{} (batch row {})", failure.error, failure.row),
                                position: None,
                            }),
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
                session.commit().map_err(db_error)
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
                session.rollback().map_err(db_error)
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
