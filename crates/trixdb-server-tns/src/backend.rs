use std::sync::{Arc, Mutex as StdMutex};

use tnswire::backend::{LoginContext, OracleBackendFactory};
use tnswire::error::Result;
use tnswire::runtime::AsyncRuntime;
use trixdb_engine::{Engine, Session, SessionConfig};

/// Factory bridging one authenticated wire connection to one embedded SQL session.
#[derive(Clone)]
pub struct TrixdbBackendFactory<R: AsyncRuntime> {
    engine: Engine,
    runtime: R,
    read_only: bool,
    auth: trixdb_engine::ListenerAuth,
    active_workers: Arc<std::sync::atomic::AtomicUsize>,
}

impl<R: AsyncRuntime> TrixdbBackendFactory<R> {
    pub fn with_runtime(engine: Engine, runtime: R) -> Self {
        Self {
            engine,
            runtime,
            read_only: false,
            auth: trixdb_engine::ListenerAuth::CatalogOnly,
            active_workers: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }

    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    pub fn auth(mut self, auth: trixdb_engine::ListenerAuth) -> Self {
        self.auth = auth;
        self
    }

    pub fn active_workers(&self) -> Arc<std::sync::atomic::AtomicUsize> {
        Arc::clone(&self.active_workers)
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
        // Oracle's USER and default SCHEMA are the same namespace. Fold
        // unquoted names to uppercase.
        let username = trixdb_sql::ident::fold_unquoted(
            login.username.trim(),
            trixdb_core::Dialect::Oracle,
        );
        config.schema = username.clone();
        config.user = username.clone();
        // The session is opened for the identity the handshake verified, never
        // for whatever the name means in the catalog by now.
        let identity = match login
            .proof
            .as_ref()
            .and_then(|proof| proof.downcast_ref::<crate::TnsLoginProof>())
        {
            Some(crate::TnsLoginProof::Catalog(lease)) if lease.user() == username => {
                trixdb_sql::auth::AuthenticatedIdentity::Catalog(lease.clone())
            }
            Some(crate::TnsLoginProof::Development { user })
                if *user == username
                    && matches!(
                        self.auth,
                        trixdb_sql::auth::ListenerAuth::DevelopmentLoopback(_)
                    ) =>
            {
                trixdb_sql::auth::AuthenticatedIdentity::DevelopmentLoopback {
                    user: user.clone(),
                }
            }
            _ => {
                return Err(crate::convert::db_error(
                    trixdb_core::DbError::Identity(trixdb_core::IdentityFault::Unauthenticated),
                ));
            }
        };
        let mut session = self
            .engine
            .open_session(identity, config)
            .map_err(crate::convert::db_error)?;
        session.set_read_only(self.read_only);
        let cancellation = session.cancellation();
        Ok(Arc::new(TrixdbBackend {
            session: Arc::new(StdMutex::new(session)),
            cancellation,
            runtime: self.runtime.clone(),
            read_only: self.read_only,
            active_workers: Arc::clone(&self.active_workers),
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
    cancellation: trixdb_core::cancel::CancelHandle,
    pub(crate) runtime: R,
    pub(crate) read_only: bool,
    pub(crate) active_workers: Arc<std::sync::atomic::AtomicUsize>,
}

impl<R: AsyncRuntime> TrixdbBackend<R> {
    /// The generation-scoped cancellation handle (W1.2).
    pub(crate) fn cancel_handle(&self) -> trixdb_core::cancel::CancelHandle {
        self.cancellation.clone()
    }
}

pub(crate) fn alter_session_setting(oracle_sql: &str) -> Option<String> {
    let normalized = trixdb_core::sqltext::skip_leading_comments(oracle_sql.trim_end().trim_end_matches(';'));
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
