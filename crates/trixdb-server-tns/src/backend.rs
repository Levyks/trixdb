use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use tnswire::backend::{
    DescribeCaps, LoginContext, OracleBackend, OracleBackendFactory, OracleCursor,
};
use tnswire::error::{Error, Result};
use tnswire::wire::{BindStyle, BindValue, ColumnMeta};
use tokio::sync::Mutex;
use trixdb_sql::{Engine, ExecResult, Session, SessionConfig};

use crate::convert::{bind_to_value, column_meta, db_error, encode_value};

/// Factory bridging one authenticated wire connection to one embedded SQL session.
#[derive(Clone)]
pub struct TrixdbBackendFactory {
    engine: Engine,
}

impl TrixdbBackendFactory {
    pub fn new(engine: Engine) -> Self {
        Self { engine }
    }
}

impl TrixdbBackendFactory {
    /// Open one backend session as the concrete type, exposing both the
    /// legacy `OracleBackend` surface and the typed W2 `BackendSession`
    /// contract on the same object.
    pub async fn open_typed(&self, login: LoginContext) -> Result<Arc<TrixdbBackend>> {
        let mut config = SessionConfig::oracle();
        // Oracle's USER and default SCHEMA are the same namespace. Preserve
        // quoted/mixed-case usernames only insofar as the wire client sends
        // them; unquoted Oracle usernames normally arrive uppercase already.
        config.schema = login.username.to_ascii_uppercase();
        let session = self.engine.session(config);
        let cancellation = session.cancellation();
        Ok(Arc::new(TrixdbBackend {
            session: Mutex::new(session),
            cancellation,
        }))
    }
}

#[async_trait::async_trait]
impl OracleBackendFactory for TrixdbBackendFactory {
    async fn open_session(&self, login: LoginContext) -> Result<Arc<dyn OracleBackend>> {
        Ok(self.open_typed(login).await?)
    }

    /// W3.2: the native typed session — the loop drives this surface
    /// directly, with no transitional bridging, no rescanning and no
    /// textual re-normalization.
    async fn open_typed_session(
        &self,
        login: LoginContext,
    ) -> Result<Arc<dyn tnswire::contract::BackendSession>> {
        Ok(self.open_typed(login).await?)
    }
}

/// OracleBackend implementation over an embedded [`Session`].
pub struct TrixdbBackend {
    session: Mutex<Session>,
    /// Generation-scoped cancellation handle captured before the session
    /// enters its mutex — backend cancellation never needs the session lock
    /// that `execute` holds for the whole statement (W1.2).
    cancellation: trixdb_sql::cancel::CancelHandle,
}

impl TrixdbBackend {
    /// Shared session lock access for the typed contract implementation.
    pub(crate) async fn lock_session(&self) -> tokio::sync::MutexGuard<'_, Session> {
        self.session.lock().await
    }

    /// The generation-scoped cancellation handle (W1.2).
    pub(crate) fn cancel_handle(&self) -> trixdb_sql::cancel::CancelHandle {
        self.cancellation.clone()
    }

    async fn execute(&self, sql: &str, binds: &[BindValue]) -> Result<ExecResult> {
        // `tnswire` leaves PassThrough placeholder text untouched but supplies
        // values in order of first appearance. The embedded binder expects
        // dense one-based numeric placeholders, so normalize the two contracts
        // at this crate boundary.
        let sql = normalize_pass_through_placeholders(sql)?;
        let values = binds
            .iter()
            .map(bind_to_value)
            .collect::<Result<Vec<_>>>()?;
        let mut session = self.session.lock().await;
        session.execute(&sql, &values).await.map_err(db_error)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum PlaceholderKey {
    Numeric(usize),
    Named(String),
}

/// Renumber Oracle bind placeholders as dense `:1`, `:2`, ... parameters in
/// order of first appearance.
///
/// This is the exact ordering contract of [`BindStyle::PassThrough`]: repeated
/// named binds refer to one value, numeric labels are labels rather than
/// positions once the wire layer has compacted the supplied value vector, and
/// gaps such as `:4` / `:2` do not imply missing vector elements. Placeholders
/// inside strings, quoted identifiers and comments are not rewritten.
fn normalize_pass_through_placeholders(sql: &str) -> Result<String> {
    let mut keys = HashMap::<PlaceholderKey, usize>::new();
    let mut next_parameter = 1usize;
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'\'' || bytes[i] == b'"' {
            let quote = bytes[i];
            let mut end = i + 1;
            while end < bytes.len() {
                if bytes[end] == quote {
                    if bytes.get(end + 1) == Some(&quote) {
                        end += 2;
                    } else {
                        end += 1;
                        break;
                    }
                } else {
                    end += 1;
                }
            }
            out.push_str(&sql[i..end]);
            i = end;
            continue;
        }
        if bytes[i..].starts_with(b"--") {
            let end = bytes[i..]
                .iter()
                .position(|byte| *byte == b'\n')
                .map_or(bytes.len(), |offset| i + offset);
            out.push_str(&sql[i..end]);
            i = end;
            continue;
        }
        if bytes[i..].starts_with(b"/*") {
            let end = bytes[i + 2..]
                .windows(2)
                .position(|window| window == b"*/")
                .map_or(bytes.len(), |offset| i + 4 + offset);
            out.push_str(&sql[i..end]);
            i = end;
            continue;
        }
        if bytes[i] == b':' && bytes.get(i + 1) != Some(&b':') {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                end += 1;
            }
            if end > start {
                let name = &sql[start..end];
                let key = if name.bytes().all(|byte| byte.is_ascii_digit()) {
                    let number = name.parse::<usize>().map_err(|_| {
                        Error::DataConversionError(format!("invalid bind placeholder :{name}"))
                    })?;
                    PlaceholderKey::Numeric(number)
                } else {
                    PlaceholderKey::Named(name.to_ascii_uppercase())
                };
                let parameter = match keys.get(&key) {
                    Some(parameter) => *parameter,
                    None => {
                        let parameter = next_parameter;
                        next_parameter += 1;
                        keys.insert(key, parameter);
                        parameter
                    }
                };
                out.push(':');
                out.push_str(&parameter.to_string());
                i = end;
                continue;
            }
        }
        let Some(character) = sql.get(i..).and_then(|s| s.chars().next()) else {
            break;
        };
        out.push(character);
        i += character.len_utf8();
    }

    Ok(out)
}

fn alter_session_setting(oracle_sql: &str) -> Option<String> {
    let normalized = oracle_sql.trim().trim_end_matches(';').trim_start();
    let upper = normalized.to_ascii_uppercase();
    let mut words = upper.split_whitespace();
    if words.next() != Some("ALTER")
        || words.next() != Some("SESSION")
        || words.next() != Some("SET")
    {
        return None;
    }
    words
        .next()
        .map(|word| word.split('=').next().unwrap_or(word).to_string())
}

#[async_trait::async_trait]
impl OracleBackend for TrixdbBackend {
    async fn open_cursor(
        &self,
        sql: &str,
        binds: &[BindValue],
        caps: DescribeCaps,
    ) -> Result<Box<dyn OracleCursor>> {
        match self.execute(sql, binds).await? {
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
                Ok(Box::new(TrixdbCursor {
                    columns,
                    rows,
                    exhausted: false,
                }))
            }
            ExecResult::Affected(_) => {
                Err(Error::ora(900, "statement does not produce a result set"))
            }
        }
    }

    async fn execute_simple(&self, sql: &str, binds: &[BindValue]) -> Result<u64> {
        match self.execute(sql, binds).await? {
            ExecResult::Affected(n) => Ok(n),
            ExecResult::Rows(mut query) => {
                // A well-formed wire session sends SELECT through open_cursor.
                // If one arrives here, drain it so transactional state and any
                // execution errors are still consumed deterministically, but do
                // not misreport the drained row count as rows affected.
                while query.next_row().map_err(db_error)?.is_some() {}
                Err(Error::ora(
                    900,
                    "statement produced a result set and has no affected row count",
                ))
            }
        }
    }

    async fn execute_ddl(&self, sql: &str, binds: &[BindValue]) -> Result<u64> {
        self.execute_simple(sql, binds).await
    }

    /// W1.3 array contract: the TrixDB batch is ATOMIC — a failing row undoes
    /// the whole batch — and the error carries the zero-based failing row
    /// index, backed by the engine's atomic `execute_many` (P2) rather than
    /// the wire default's row-at-a-time partial application.
    async fn execute_batch(&self, sql: &str, rows: &[Vec<BindValue>]) -> Result<u64> {
        let sql = normalize_pass_through_placeholders(sql)?;
        let mut values = Vec::with_capacity(rows.len());
        for row in rows {
            values.push(row.iter().map(bind_to_value).collect::<Result<Vec<_>>>()?);
        }
        let mut session = self.session.lock().await;
        let prepared = session.prepare(&sql).await.map_err(db_error)?;
        match session.execute_many(&prepared, &values).await {
            Ok(result) => Ok(result.affected),
            Err(failure) => {
                let mut error = db_error(failure.error);
                // Oracle reports the failing array element; carry it in the
                // message so the client can identify the row.
                match &mut error {
                    Error::Ora { message, .. } => {
                        *message = format!("{message} (batch row {})", failure.row);
                    }
                    Error::Backend { detail, .. } => {
                        *detail = format!("{detail} (batch row {})", failure.row);
                    }
                    other => {
                        return Err(Error::Backend {
                            detail: format!("{other} (batch row {})", failure.row),
                            position: None,
                        });
                    }
                }
                Err(error)
            }
        }
    }

    async fn execute_returning(
        &self,
        _sql: &str,
        _binds: &[BindValue],
    ) -> Result<(u64, Vec<Vec<Option<Vec<u8>>>>)> {
        Err(Error::ora(
            900,
            "RETURNING INTO is unsupported: trixdb-sql DML does not implement RETURNING",
        ))
    }

    async fn cancel(&self) {
        // Signal the in-flight statement generation cooperatively: scan and
        // blocking operators poll the token at least every 256 examined rows
        // and the statement fails with DbError::Cancelled, rolled back at the
        // ordinary statement boundary. Crucially this never touches the
        // session mutex, which execute holds for the statement's duration.
        self.cancellation.cancel();
    }

    async fn commit(&self) -> Result<()> {
        let mut session = self.session.lock().await;
        session.commit().await.map_err(db_error)
    }

    async fn rollback(&self) -> Result<()> {
        let mut session = self.session.lock().await;
        session.rollback().await.map_err(db_error)
    }

    fn cursors_survive_commit(&self) -> bool {
        true
    }

    async fn session_statement(&self, oracle_sql: &str) -> Option<Result<u64>> {
        let normalized = oracle_sql.trim().trim_end_matches(';').trim_start();
        if let Some(setting) = alter_session_setting(normalized) {
            if setting == "CURRENT_SCHEMA" {
                // `Session` exposes no schema-switching API and reconstructing
                // it would discard transaction/sequence state. Reject this
                // semantic change rather than silently pretending it happened.
                return Some(Err(Error::ora(
                    2097,
                    "ALTER SESSION SET CURRENT_SCHEMA is not supported by this backend",
                )));
            }
            // Client drivers issue several Oracle-specific NLS settings that do
            // not change the embedded engine's canonical UTC/type semantics.
            // Accept those as session-local no-ops instead of rejecting login.
            return Some(Ok(0));
        }
        // SET TRANSACTION deliberately receives no blanket success here
        // (D3.6): the statement reaches the engine, which accepts only the
        // characteristics of its one transaction model and fails everything
        // else explicitly without changing active state.
        None
    }

    fn bind_style(&self) -> BindStyle {
        BindStyle::PassThrough
    }
}

struct TrixdbCursor {
    columns: Vec<ColumnMeta>,
    rows: VecDeque<Vec<Option<Vec<u8>>>>,
    exhausted: bool,
}

#[async_trait::async_trait]
impl OracleCursor for TrixdbCursor {
    fn columns(&self) -> &[ColumnMeta] {
        &self.columns
    }

    fn is_exhausted(&self) -> bool {
        self.exhausted || self.rows.is_empty()
    }

    async fn next_batch(&mut self, n: usize) -> Result<Vec<Vec<Option<Vec<u8>>>>> {
        let mut out = Vec::with_capacity(n.min(self.rows.len()));
        for _ in 0..n {
            let Some(row) = self.rows.pop_front() else {
                break;
            };
            out.push(row);
        }
        if self.rows.is_empty() {
            self.exhausted = true;
        }
        Ok(out)
    }

    async fn finish(&mut self) {
        self.rows.clear();
        self.exhausted = true;
    }
}

#[cfg(test)]
mod tests {
    use super::{alter_session_setting, normalize_pass_through_placeholders};

    #[test]
    fn pass_through_numeric_binds_are_renumbered_by_first_appearance() {
        assert_eq!(
            normalize_pass_through_placeholders("UPDATE t SET a = :2 WHERE b = :1").unwrap(),
            "UPDATE t SET a = :1 WHERE b = :2"
        );
        assert_eq!(
            normalize_pass_through_placeholders("SELECT :4, :2, :4 FROM dual").unwrap(),
            "SELECT :1, :2, :1 FROM dual"
        );
    }

    #[test]
    fn pass_through_repeated_named_binds_share_one_parameter() {
        assert_eq!(
            normalize_pass_through_placeholders(
                "UPDATE t SET a = :name WHERE b = :NAME OR c = :other"
            )
            .unwrap(),
            "UPDATE t SET a = :1 WHERE b = :1 OR c = :2"
        );
    }

    #[test]
    fn pass_through_placeholders_in_quoted_text_are_not_rewritten() {
        assert_eq!(
            normalize_pass_through_placeholders(
                "SELECT ':9', \":8\" FROM dual -- :7\n/* :6 */ WHERE a = :3"
            )
            .unwrap(),
            "SELECT ':9', \":8\" FROM dual -- :7\n/* :6 */ WHERE a = :1"
        );
    }

    #[test]
    fn alter_session_current_schema_is_detected_with_or_without_spacing() {
        assert_eq!(
            alter_session_setting("ALTER SESSION SET CURRENT_SCHEMA = other"),
            Some("CURRENT_SCHEMA".to_string())
        );
        assert_eq!(
            alter_session_setting("alter session set current_schema=other;"),
            Some("CURRENT_SCHEMA".to_string())
        );
        assert_eq!(
            alter_session_setting("ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY-MM-DD'"),
            Some("NLS_DATE_FORMAT".to_string())
        );
    }
}
