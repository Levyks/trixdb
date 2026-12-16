//! Session side of accounts: login, `ALTER SESSION`, account DDL, the
//! per-statement privilege check and pool reset.

use crate::security::CatalogPrivileges as _;
use trixdb_core::DbError;

use super::*;
use crate::password::{PasswordVerifiers, decode_verifiers, password_key};
use crate::security::{Access, PrincipalKind, Subject};
use trixdb_dialect_oracle::account::{AccountStatement, IsolationSetting, SessionSetting};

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

    /// One consistent read of `user`'s identity and stored verifiers, from a
    /// single storage snapshot and catalog pin. `Ok(None)` when no principal
    /// of that name exists (so a development listener may take over the
    /// name). A role, or a user without a stored verifier, cannot log in and
    /// is an error. The ticket is the only thing from which a
    /// [`crate::auth::PrincipalLease`] can be made, and only by verifying a
    /// password or protocol response against it.
    pub fn login_ticket(&self, user: &str) -> Result<Option<crate::auth::LoginTicket>, DbError> {
        let catalog = self.inner.catalog.clone();
        let (txn, catalog) = self.inner.storage.begin_with(move || catalog.pin())?;
        let Some(principal) = catalog.principal(user) else {
            return Ok(None);
        };
        if principal.kind != PrincipalKind::User {
            return Err(DbError::UnknownPrincipal(user.to_string()));
        }
        let Some(record) = txn.get(0, &password_key(principal.id))? else {
            return Err(DbError::Identity(trixdb_core::IdentityFault::NoVerifier {
                user: user.to_string(),
            }));
        };
        Ok(Some(crate::auth::LoginTicket {
            engine_id: self.inner.engine_id,
            id: principal.id,
            name: user.to_string(),
            credential_version: crate::password::credential_version(&record),
            verifiers: decode_verifiers(&record)?,
        }))
    }

    /// Authenticate a catalog user with a plaintext password, returning an
    /// opaque [`crate::auth::PrincipalLease`] bound to this engine instance,
    /// the stable principal id and the credential version.
    pub fn authenticate(
        &self,
        user: &str,
        password: &str,
    ) -> Result<crate::auth::PrincipalLease, DbError> {
        self.login_ticket(user)?
            .ok_or_else(|| DbError::UnknownPrincipal(user.to_string()))?
            .verify_password(password)
    }

    /// Open the session an authentication proved the right to.
    ///
    /// A catalog identity is opened by [`Engine::open_authenticated`]; a
    /// development identity by [`Engine::open_development`]. Neither ever
    /// becomes the other.
    pub fn open_session(
        &self,
        identity: crate::auth::AuthenticatedIdentity,
        config: SessionConfig,
    ) -> Result<Session, DbError> {
        match identity {
            crate::auth::AuthenticatedIdentity::Catalog(lease) => {
                self.open_authenticated(lease, config)
            }
            crate::auth::AuthenticatedIdentity::DevelopmentLoopback { user } => {
                self.open_development(&user, config)
            }
        }
    }

    /// Open a session from an authenticated [`crate::auth::PrincipalLease`].
    ///
    /// Everything is checked against one consistent cut of the catalog and
    /// the stored verifier: the lease belongs to this engine instance, its
    /// principal id is still a user of the leased name (a user dropped and
    /// created again under that name is another principal), the verifier
    /// record is still the one authenticated against, and the user still
    /// holds `CREATE SESSION`. Unrelated catalog changes do not matter.
    ///
    /// The session keeps the principal id. Every later statement is checked
    /// against that principal's current grants, so a revoke applies at the
    /// next statement and dropping the user refuses every later statement
    /// (also after another user took the name). Rotating the password affects
    /// only sessions opened afterwards; open ones continue. History visible
    /// through a pinned snapshot is read with the live grants.
    pub fn open_authenticated(
        &self,
        lease: crate::auth::PrincipalLease,
        mut config: SessionConfig,
    ) -> Result<Session, DbError> {
        self.check_lease(&lease)?;
        config.user = lease.name.clone();
        if config.schema.is_empty() {
            config.schema = lease.name;
        }
        let mut session = self.session(config);
        session.identity = SessionIdentity::Principal(lease.id);
        session.refresh_user_id();
        Ok(session)
    }

    /// Whether `lease` may open a session now: the checks of
    /// [`Engine::open_authenticated`], for a listener that must refuse the
    /// login itself and opens the session later.
    pub fn check_lease(&self, lease: &crate::auth::PrincipalLease) -> Result<(), DbError> {
        self.ensure_open()?;
        if lease.engine_id != self.inner.engine_id {
            return Err(DbError::WrongEngine(
                "principal lease belongs to a different engine instance".into(),
            ));
        }
        let catalog = self.inner.catalog.clone();
        let (txn, catalog) = self.inner.storage.begin_with(move || catalog.pin())?;
        let who = Subject {
            name: &lease.name,
            id: Some(lease.id),
        };
        let Some(access) = Access::of_subject(&catalog, who) else {
            return Err(DbError::UnknownPrincipal(lease.name.clone()));
        };
        let current = txn
            .get(0, &password_key(lease.id))?
            .map(|record| crate::password::credential_version(&record));
        if current != Some(lease.credential_version) {
            return Err(DbError::Identity(
                trixdb_core::IdentityFault::CredentialsChanged {
                    user: lease.name.clone(),
                },
            ));
        }
        if !access.has_system("CREATE SESSION") {
            return Err(DbError::CreateSessionDenied(lease.name.clone()));
        }
        Ok(())
    }

    /// Open the unrestricted session of a development-listener user, one
    /// that was authenticated only against the development credential. The
    /// name must not be a catalog principal: a user created since the
    /// authentication is refused instead of being given that user's rights
    /// (or, for a role, an owner session). The check and the session are one
    /// step under shared schema admission, which account creation excludes.
    pub fn open_development(
        &self,
        user: &str,
        mut config: SessionConfig,
    ) -> Result<Session, DbError> {
        self.ensure_open()?;
        let name = crate::dialect::fold_unquoted(user.trim(), trixdb_core::Dialect::Oracle);
        let _admission = self.inner.schema_admission.clone().read_owned();
        if self.catalog().pin().grantee_id(&name).is_some() {
            return Err(DbError::Identity(
                trixdb_core::IdentityFault::DevelopmentRefused(
                    trixdb_core::DevelopmentRefusal::CatalogPrincipal { user: name },
                ),
            ));
        }
        config.user = name;
        let mut session = self.session(config);
        session.identity = SessionIdentity::Development;
        session.refresh_user_id();
        Ok(session)
    }

    /// Atomically and idempotently create the user `user` with `DBA` if no
    /// principal of that name exists: one catalog transaction, one commit, so
    /// a crash leaves either the complete administrator or nothing. An
    /// existing user (a non-administrator, a rotated password) is left
    /// exactly as it is; a role of that name is a `NameConflict`. Concurrent
    /// initializers are serialized by the exclusive schema admission and
    /// exactly one creates.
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
        let name = crate::dialect::fold_unquoted(trimmed, trixdb_core::Dialect::Oracle);
        let mut owner = self.session(SessionConfig::oracle());
        let permit = owner.admit(trixdb_frontend_support::classify::Effects::schema())?;
        owner.execute_account(
            &permit,
            &AccountStatement::BootstrapAdmin {
                name,
                password: trixdb_core::Password::new(password.to_string()),
            },
        )
    }

    /// Open a session for the user named by `config.schema`, for trusted
    /// embedded code: no credential is checked. A name that was never created
    /// with `CREATE USER` is the unrestricted owner of its schema, as with
    /// [`Engine::session`]; a created user needs `CREATE SESSION` and is
    /// checked before every statement as the principal found here. Network
    /// listeners never use this: they open the identity they verified with
    /// [`Engine::open_session`].
    pub fn login(&self, config: SessionConfig) -> Result<Session, DbError> {
        let mut session = self.try_session(config)?;
        let catalog = self.catalog().pin();
        let user = session.language.user.clone();
        if let Some(access) = Access::of(&catalog, &user) {
            if !access.has_system("CREATE SESSION") {
                return Err(DbError::CreateSessionDenied(user));
            }
            session.identity = SessionIdentity::Principal(access.id());
            session.refresh_user_id();
        }
        Ok(session)
    }
}

impl Session {
    /// The authenticated user (`USER`).
    pub fn user(&self) -> &str {
        &self.language.user
    }

    /// The session's current schema used for unqualified names.
    pub fn current_schema(&self) -> &str {
        &self.language.schema
    }

    /// Return a pooled session to its opening state.
    ///
    /// `InDoubt`, `Invalidated`, and `Committing` are refused by
    /// [`trixdb_core::TxnState::check_usable`]. An active scope is rolled
    /// back, which drops its savepoint names. Caller-owned cursors are not
    /// stored on the session and are not handed to the next borrower; a
    /// streaming cursor keeps the snapshot it already opened.
    pub fn reset(&mut self) -> Result<(), DbError> {
        self.repair_pending_statement()?;
        self.txn_manager.txn_scope.check_usable()?;
        // Outstanding streaming cursors own a pinned read view and a
        // cancellation generation. Refuse reset while one is alive rather
        // than silently transferring or invalidating it for the next
        // borrower; the caller drops it and retries deterministically.
        if self.open_streaming_cursors() > 0 {
            return Err(DbError::Unsupported(
                "cannot reset a session while a streaming cursor is open; close it first".into(),
            ));
        }
        if std::sync::Arc::strong_count(&self.instrumentation) != 1 {
            return Err(DbError::Unsupported(
                "cannot reset a session while a cursor shares its instrumentation".into(),
            ));
        }
        // A guard that was leaked rather than dropped is recovered here.
        self.txn_manager.guard_scope = None;
        self.rollback()?;
        self.txn_manager.txn_scope.apply_event(trixdb_core::TxnEvent::Reset)?;
        // Rebuild every mutable language/identity/display/last-result value
        // from the immutable opening options: schema, zone, NLS formats,
        // package, display params, MySQL user/system variables, autocommit,
        // warning count, LAST_INSERT_ID and ROW_COUNT all return to open.
        self.language = LanguageState::from_config(&self.config);
        self.refresh_user_id();
        self.definer_frames.clear();
        self.block_cancel = None;
        // `read_only` stays: it is a restriction the host put on this
        // connection, not state a borrower may shed by resetting.
        self.last_fault_row = None;
        self.cancel_handle.reset_generation();
        self.clear_plan_caches();
        let instrumentation = std::sync::Arc::get_mut(&mut self.instrumentation)
            .expect("strong count checked before state mutation");
        instrumentation.controls = crate::controls::PlanControls::default();
        instrumentation.stats.reset();
        self.sequence_currval = trixdb_executor::seqproj::SequenceCurrval::new();
        self.namespace_ensured = None;
        self.txn_manager.pending_stat_churn.clear();
        self.txn_manager.saved_stat_churn = None;
        self.txn_manager.stat_savepoints.clear();
        self.txn_manager.session_isolation = self.language.semantics().default_isolation;
        self.txn_manager.txn_isolation = None;
        self.txn_manager.txn_read_only = false;
        self.temp_rows.clear();
        self.dbms_output = trixdb_dialect_oracle::plsql::DbmsOutputBuffer::new();
        self.function_output = Default::default();
        self.txn_manager.txn_generation = 0;
        self.txn_manager.scope_seq = 0;
        self.txn_manager.ddl_private_txn = false;
        self.txn_manager.batch_scope = None;
        self.txn_manager.pending_statement_frame = None;
        self.txn_manager.poisoned = false;
        Ok(())
    }

    /// Number of live streaming cursors registered on this session.
    pub(crate) fn open_streaming_cursors(&self) -> usize {
        self.cursor_registry.active()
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
                        "ALTER SESSION SET CURRENT_SCHEMA is not allowed inside a stored unit"
                            .into(),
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
                self.language.schema = schema.clone();
                self.namespace_ensured = Some(schema.clone());
            }
            SessionSetting::DateFormat(format) => self.language.date_format = Some(format.clone()),
            SessionSetting::TimestampFormat(format) => {
                self.language.timestamp_format = Some(format.clone());
            }
            SessionSetting::Param(name, value) => {
                self.language.set_display_parameter(name, value)?;
            }
            SessionSetting::TimeZone(minutes, region) => {
                self.language.time_zone_minutes = *minutes;
                self.language.time_zone_region = region.clone();
            }
            SessionSetting::Isolation(IsolationSetting::Serializable) => {
                self.txn_manager.session_isolation = IsolationLevel::Snapshot;
            }
            SessionSetting::Isolation(IsolationSetting::ReadCommitted) => {
                self.txn_manager.session_isolation = IsolationLevel::ReadCommitted;
            }
        }
        self.clear_plan_caches();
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
        self.txn_manager.ddl_private_txn = true;
        let pinned = self
            .txn_manager.pinned_catalog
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
        let subject = rights.principal.as_ref().map(|who| who.as_subject());
        let mut issuer_config = self.language.clone();
        if let Some(who) = &rights.principal {
            issuer_config.user = who.name.clone();
        }
        let txn = self.txn_manager.txn.as_mut().expect("transaction ensured");
        let partitions = match crate::account::apply(
            txn,
            authorized.cut(),
            &issuer_config,
            subject,
            statement,
        ) {
            Ok(partitions) => partitions,
            Err(error) => {
                self.discard_ddl_private_txn();
                return Err(error);
            }
        };
        let txn = self.txn_manager.txn.take().expect("transaction ensured");
        self.txn_manager.ddl_private_txn = false;
        self.txn_manager.pinned_catalog = None;
        self.end_txn_scope();
        // Only dropping objects can invalidate another transaction's writes.
        let destructive = matches!(statement, AccountStatement::DropUser { .. });
        if let Err(error) = self.commit_ddl_private(txn, admission, destructive) {
            if matches!(
                error,
                DbError::CommitOutcomeUnknown { .. } | DbError::RecoveryRequired(_)
            ) {
                self.mark_invalidated(&error);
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
