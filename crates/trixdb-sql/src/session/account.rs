//! Session side of accounts: login, `ALTER SESSION`, account DDL, the
//! per-statement privilege check and pool reset.

use trixdb_core::DbError;

use super::*;
use crate::account::{AccountStatement, IsolationSetting, SessionSetting};
use crate::password::{PasswordVerifiers, decode_verifiers, password_key};
use crate::security::{Access, PrincipalKind};

impl Engine {
    /// The password verifiers of a user made with `CREATE USER ... IDENTIFIED
    /// BY`; `None` for any other name.
    pub fn verifiers(&self, user: &str) -> Result<Option<PasswordVerifiers>, DbError> {
        let principal = self.catalog().pin().principal(user);
        let Some(principal) = principal.filter(|p| p.kind == PrincipalKind::User) else {
            return Ok(None);
        };
        let txn = self.inner.storage.begin()?;
        txn.get(0, &password_key(principal.id))?
            .map(|bytes| decode_verifiers(&bytes))
            .transpose()
    }

    /// Whether `password` is that of the database user `user`.
    pub fn verify_password(&self, user: &str, password: &str) -> Result<bool, DbError> {
        Ok(self
            .verifiers(user)?
            .is_some_and(|verifiers| verifiers.matches(password)))
    }

    /// Stable process-unique identifier for this engine instance.
    #[inline]
    pub fn engine_id(&self) -> u64 {
        self.inner.engine_id
    }

    /// Authenticate a catalog user with a plaintext password, returning an
    /// opaque [`crate::auth::PrincipalLease`] bound to this engine instance,
    /// stable principal ID, and credential epoch.
    pub fn authenticate(
        &self,
        user: &str,
        password: &str,
    ) -> Result<crate::auth::PrincipalLease, DbError> {
        let catalog = self.catalog().pin();
        let Some(principal) = catalog
            .principal(user)
            .filter(|p| p.kind == PrincipalKind::User)
        else {
            return Err(DbError::UnknownPrincipal(user.to_string()));
        };
        let txn = self.inner.storage.begin()?;
        let Some(bytes) = txn.get(0, &password_key(principal.id))? else {
            return Err(DbError::InsufficientPrivileges(format!(
                "user {user} has no stored password verifier",
            )));
        };
        let verifiers = decode_verifiers(&bytes)?;
        if !verifiers.matches(password) {
            return Err(DbError::InsufficientPrivileges(format!(
                "invalid credentials for user {user}",
            )));
        }
        Ok(crate::auth::PrincipalLease {
            engine_id: self.inner.engine_id,
            id: principal.id,
            name: user.to_string(),
            credential_epoch: catalog.generation(),
        })
    }

    /// Issue a [`crate::auth::PrincipalLease`] for a catalog user whose
    /// protocol challenge-response has already been verified against stored
    /// verifiers.
    pub fn issue_verified_lease(
        &self,
        user: &str,
    ) -> Result<crate::auth::PrincipalLease, DbError> {
        let catalog = self.catalog().pin();
        let Some(principal) = catalog
            .principal(user)
            .filter(|p| p.kind == PrincipalKind::User)
        else {
            return Err(DbError::UnknownPrincipal(user.to_string()));
        };
        Ok(crate::auth::PrincipalLease {
            engine_id: self.inner.engine_id,
            id: principal.id,
            name: user.to_string(),
            credential_epoch: catalog.generation(),
        })
    }

    /// Open a session from an authenticated [`crate::auth::PrincipalLease`].
    /// Re-checks the engine instance, stable principal existence by ID,
    /// `PrincipalKind::User`, and live `CREATE SESSION` grant without looking
    /// up by raw username again.
    pub fn open_authenticated(
        &self,
        lease: crate::auth::PrincipalLease,
        mut config: SessionConfig,
    ) -> Result<Session, DbError> {
        if lease.engine_id != self.inner.engine_id {
            return Err(DbError::InsufficientPrivileges(
                "principal lease belongs to a different engine instance".into(),
            ));
        }
        let catalog = self.catalog().pin();
        let Some(principal) = catalog.principal(&lease.name) else {
            return Err(DbError::UnknownPrincipal(lease.name));
        };
        if principal.id != lease.id || principal.kind != PrincipalKind::User {
            return Err(DbError::UnknownPrincipal(lease.name));
        }
        let Some(access) = Access::of(&catalog, &lease.name) else {
            return Err(DbError::UnknownPrincipal(lease.name));
        };
        if !access.has_system("CREATE SESSION") {
            return Err(DbError::CreateSessionDenied(lease.name));
        }
        config.user = lease.name.clone();
        if config.schema.is_empty() {
            config.schema = lease.name;
        }
        let mut session = self.session(config);
        session.restricted = true;
        Ok(session)
    }

    /// Atomically and idempotently create a bootstrap `DBA` user if it does
    /// not yet exist. Existing users (including non-admins and rotated
    /// passwords) are untouched; a same-name role returns `NameConflict`.
    pub fn ensure_bootstrap_admin(&self, user: &str, password: &str) -> Result<(), DbError> {
        let trimmed = user.trim();
        if trimmed.is_empty() {
            return Err(DbError::Syntax(
                "bootstrap admin username cannot be empty".into(),
            ));
        }
        if password.is_empty() {
            return Err(DbError::Syntax(
                "bootstrap admin password cannot be empty".into(),
            ));
        }
        let normalized = crate::ident::fold_unquoted(trimmed, crate::Dialect::Oracle);
        let _gate = self.inner.schema_admission.write_owned();
        if let Some(existing) = self.catalog().pin().principal(&normalized) {
            return match existing.kind {
                PrincipalKind::User => Ok(()),
                PrincipalKind::Role => Err(DbError::NameConflict(normalized)),
            };
        }
        // Release the write gate before running the session DDL statements
        // (which acquire the gate internally), while serializing concurrent
        // bootstrap calls via retention_lock.
        drop(_gate);
        let _boot_lock = self
            .inner
            .retention_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = self.catalog().pin().principal(&normalized) {
            return match existing.kind {
                PrincipalKind::User => Ok(()),
                PrincipalKind::Role => Err(DbError::NameConflict(normalized)),
            };
        }
        let mut session = self.session(SessionConfig::oracle());
        let quoted_user = format!("\"{}\"", normalized.replace('"', "\"\""));
        let quoted_password = format!("\"{}\"", password.replace('"', "\"\""));
        session.execute(
            &format!("CREATE USER {quoted_user} IDENTIFIED BY {quoted_password}"),
            &[],
        )?;
        session.execute(&format!("GRANT DBA TO {quoted_user}"), &[])?;
        Ok(())
    }

    /// [`Engine::login`] for someone who authenticated as a database user:
    /// refused unless that user still exists, so dropping it between the
    /// password check and here never yields an unrestricted session.
    pub fn login_user(&self, config: SessionConfig) -> Result<Session, DbError> {
        let lease = self.issue_verified_lease(&config.user)?;
        self.open_authenticated(lease, config)
    }

    /// Open a session for the user named by `config.schema`. A name that was
    /// never created with `CREATE USER` is the unrestricted owner of its
    /// schema, as with [`Engine::session`]; a created user needs
    /// `CREATE SESSION` and is checked before every statement.
    pub fn login(&self, config: SessionConfig) -> Result<Session, DbError> {
        let mut session = self.session(config);
        let catalog = self.catalog().pin();
        let user = session.config.user.clone();
        if let Some(access) = Access::of(&catalog, &user) {
            if !access.has_system("CREATE SESSION") {
                return Err(DbError::CreateSessionDenied(user));
            }
            session.restricted = true;
        }
        Ok(session)
    }
}

impl Session {
    /// The authenticated user (`USER`).
    pub fn user(&self) -> &str {
        &self.config.user
    }

    /// Return a pooled session to its opening state: roll back, restore the
    /// schema and `ALTER SESSION` settings and forget sequence values.
    pub fn reset(&mut self) -> Result<(), DbError> {
        self.rollback()?;
        self.config = self.opened_with.clone();
        self.txn_scope = TxnScope::Idle;
        self.text_cache = TextCache::new();
        self.sequence_currval = crate::seqproj::SequenceCurrval::new();
        self.namespace_ensured = None;
        self.pending_stat_churn.clear();
        self.saved_stat_churn = None;
        self.stat_savepoints.clear();
        self.session_isolation = IsolationLevel::default_for(self.config.dialect);
        self.txn_isolation = None;
        self.txn_read_only = false;
        self.temp_rows.clear();
        self.dbms_output = crate::plsql::DbmsOutputBuffer::new();
        Ok(())
    }

    pub(super) fn execute_account(
        &mut self,
        permit: &Permit,
        statement: &AccountStatement,
    ) -> Result<(), DbError> {
        match statement {
            AccountStatement::AlterSession(setting) => self.alter_session(setting),
            _ => self.execute_account_ddl(permit, statement),
        }
    }

    fn alter_session(&mut self, setting: &SessionSetting) -> Result<(), DbError> {
        match setting {
            SessionSetting::CurrentSchema(schema) => {
                // Inside a stored unit the schema is the unit's frame, not the
                // session's to change: names would resolve against another
                // schema than the one the statement was authorized on.
                if !self.definer_frames.is_empty() {
                    return Err(DbError::Unsupported(
                        "ALTER SESSION SET CURRENT_SCHEMA is not allowed inside a stored unit".into(),
                    ));
                }
                // SYS owns the data dictionary, which this engine serves as
                // virtual views, so the schema always exists (and is empty).
                if schema != "SYS"
                    && self
                        .engine
                        .catalog()
                        .pin()
                        .namespace_user_id(schema)
                        .is_none()
                {
                    return Err(DbError::UnknownSchema(schema.clone()));
                }
                self.config.schema = schema.clone();
                self.namespace_ensured = Some(schema.clone());
            }
            SessionSetting::DateFormat(format) => self.config.date_format = Some(format.clone()),
            SessionSetting::TimestampFormat(format) => {
                self.config.timestamp_format = Some(format.clone());
            }
            SessionSetting::Param(name, value) => {
                self.config.session_params.insert(name.clone(), value.clone());
            }
            SessionSetting::TimeZone(minutes, region) => {
                self.config.time_zone_minutes = *minutes;
                self.config.time_zone_region = region.clone();
            }
            SessionSetting::Isolation(IsolationSetting::Serializable) => {
                self.session_isolation = IsolationLevel::Snapshot;
            }
            SessionSetting::Isolation(IsolationSetting::ReadCommitted) => {
                self.session_isolation = IsolationLevel::ReadCommitted;
            }
        }
        // Cached plans bake session values and resolved names.
        self.text_cache = TextCache::new();
        Ok(())
    }

    fn execute_account_ddl(
        &mut self,
        permit: &Permit,
        statement: &AccountStatement,
    ) -> Result<(), DbError> {
        self.precommit_before_ddl(true)?;
        let admission = self.engine.inner.schema_admission.clone().write_owned();
        self.ensure_txn()?;
        self.ddl_private_txn = true;
        let pinned = self
            .pinned_catalog
            .clone()
            .unwrap_or_else(|| self.engine.inner.catalog.pin());
        // The cut is fresh under exclusive admission. Which account change the
        // user may make is decided against it inside `apply`.
        let authorized = match self.authorize_system(permit, &pinned, None) {
            Ok(token) => token,
            Err(error) => {
                self.discard_ddl_private_txn();
                return Err(error);
            }
        };
        self.note(AdmissionEvent::FirstEffect);
        // The statement is checked against the rights it runs with: the
        // session's user, or the owner of the stored unit issuing it. `USER`
        // is not touched; only the copy handed to `apply` names the principal.
        let rights = self.effective_rights();
        let mut issuer_config = self.config.clone();
        if let Some(principal) = &rights.principal {
            issuer_config.user = principal.clone();
        }
        let txn = self.txn.as_mut().expect("transaction ensured");
        let partitions = match crate::account::apply(
            txn,
            authorized.cut(),
            &issuer_config,
            rights.is_restricted(),
            statement,
        ) {
            Ok(partitions) => partitions,
            Err(error) => {
                self.discard_ddl_private_txn();
                return Err(error);
            }
        };
        let txn = self.txn.take().expect("transaction ensured");
        self.ddl_private_txn = false;
        self.pinned_catalog = None;
        self.txn_scope = TxnScope::Idle;
        // Only dropping objects can invalidate another transaction's writes.
        let destructive = matches!(statement, AccountStatement::DropUser { .. });
        if let Err(error) = self.commit_ddl_private(txn, admission, destructive) {
            if matches!(
                error,
                DbError::CommitOutcomeUnknown { .. } | DbError::RecoveryRequired(_)
            ) {
                self.invalidated = true;
            }
            return Err(error);
        }
        for partition in partitions {
            if let Err(error) = self.engine.inner.storage.mark_partition_dropped(partition) {
                tracing::warn!(partition, %error, "committed DROP USER left a partition");
            }
        }
        Ok(())
    }
}
