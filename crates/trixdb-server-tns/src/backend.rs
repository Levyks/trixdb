use std::sync::{Arc, Mutex as StdMutex};

use tnswire::backend::{LoginContext, OracleBackendFactory};
use tnswire::error::Result;
use tnswire::runtime::AsyncRuntime;
use trixdb_sql::{Engine, Session, SessionConfig};

/// Factory bridging one authenticated wire connection to one embedded SQL session.
#[derive(Clone)]
pub struct TrixdbBackendFactory<R: AsyncRuntime> {
    engine: Engine,
    runtime: R,
}

impl<R: AsyncRuntime> TrixdbBackendFactory<R> {
    pub fn with_runtime(engine: Engine, runtime: R) -> Self {
        Self { engine, runtime }
    }
}

#[cfg(feature = "runtime-tokio")]
impl TrixdbBackendFactory<tnswire::runtime::TokioRuntime> {
    pub fn new(engine: Engine) -> Self {
        Self::with_runtime(engine, tnswire::runtime::TokioRuntime)
    }
}

impl<R: AsyncRuntime> TrixdbBackendFactory<R> {
    /// Open one backend session as the concrete typed `BackendSession`.
    pub async fn open_typed(&self, login: LoginContext) -> Result<Arc<TrixdbBackend<R>>> {
        let mut config = SessionConfig::oracle();
        // Oracle's USER and default SCHEMA are the same namespace. Preserve
        // quoted/mixed-case usernames only insofar as the wire client sends
        // them; unquoted Oracle usernames normally arrive uppercase already.
        config.schema = login.username.to_ascii_uppercase();
        let session = self
            .engine
            .login(config)
            .map_err(crate::convert::db_error)?;
        let cancellation = session.cancellation();
        Ok(Arc::new(TrixdbBackend {
            session: Arc::new(StdMutex::new(session)),
            cancellation,
            runtime: self.runtime.clone(),
        }))
    }
}

#[async_trait::async_trait]
impl<R: AsyncRuntime> OracleBackendFactory for TrixdbBackendFactory<R> {
    /// The native typed session — the loop drives this surface directly,
    /// with no transitional bridging, no rescanning and no textual
    /// re-normalization.
    async fn open_typed_session(
        &self,
        login: LoginContext,
    ) -> Result<Arc<dyn tnswire::contract::BackendSession>> {
        Ok(self.open_typed(login).await?)
    }
}

/// Typed backend session over an embedded [`Session`].
pub struct TrixdbBackend<R: AsyncRuntime> {
    pub(crate) session: Arc<StdMutex<Session>>,
    /// Generation-scoped cancellation handle captured before the session
    /// enters its mutex — backend cancellation never needs the session lock
    /// that `execute` holds for the whole statement (W1.2).
    cancellation: trixdb_sql::cancel::CancelHandle,
    pub(crate) runtime: R,
}

impl<R: AsyncRuntime> TrixdbBackend<R> {
    /// The generation-scoped cancellation handle (W1.2).
    pub(crate) fn cancel_handle(&self) -> trixdb_sql::cancel::CancelHandle {
        self.cancellation.clone()
    }
}

pub(crate) fn alter_session_setting(oracle_sql: &str) -> Option<String> {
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

#[cfg(test)]
mod tests {
    use super::alter_session_setting;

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
