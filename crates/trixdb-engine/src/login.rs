//! Login: password verification and the sessions an identity may open.

use trixdb_catalog::PrincipalKind;
use trixdb_compiler_port::account::AccountStatement;
use trixdb_core::DbError;

use crate::access::{Access, CatalogPrivileges as _, Subject};
use crate::config::SessionConfig;
use crate::engine::Engine;
use crate::password::{PasswordVerifiers, decode_verifiers, password_key};
use crate::session::{Session, SessionIdentity};

impl Engine {
    /// A session of the unrestricted embedded owner. Check
    /// [`Engine::is_shutdown`] first, or use [`Engine::try_session`]: a session
    /// of a closed database refuses every statement.
    pub fn session(&self, config: SessionConfig) -> Session {
        self.session_as(config, SessionIdentity::Owner)
    }

    pub fn try_session(&self, config: SessionConfig) -> Result<Session, DbError> {
        self.ensure_open()?;
        Ok(self.session(config))
    }

    fn session_as(&self, mut config: SessionConfig, identity: SessionIdentity) -> Session {
        if config.user.is_empty() {
            config.user.clone_from(&config.schema);
        }
        Session::open(self, config, identity, self.is_shutdown())
    }
}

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
        Ok(self.session_as(config, SessionIdentity::Principal(lease.id)))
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
        let name = crate::fold_unquoted(user.trim(), trixdb_core::Dialect::Oracle);
        let _admission = self.inner.schema_admission.clone().read_owned();
        if self.catalog().pin().grantee_id(&name).is_some() {
            return Err(DbError::Identity(
                trixdb_core::IdentityFault::DevelopmentRefused(
                    trixdb_core::DevelopmentRefusal::CatalogPrincipal { user: name },
                ),
            ));
        }
        config.user = name;
        Ok(self.session_as(config, SessionIdentity::Development))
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
        let name = crate::fold_unquoted(trimmed, trixdb_core::Dialect::Oracle);
        let mut owner = self.session(SessionConfig::oracle());
        owner.admit(trixdb_compiler_port::Effects::schema())?;
        owner.execute_account(&AccountStatement::BootstrapAdmin {
            name,
            password: trixdb_core::Password::new(password.to_string()),
        })
    }

    /// Open a session for the user named by `config.schema`, for trusted
    /// embedded code: no credential is checked. A name that was never created
    /// with `CREATE USER` is the unrestricted owner of its schema, as with
    /// [`Engine::session`]; a created user needs `CREATE SESSION` and is
    /// checked before every statement as the principal found here. Network
    /// listeners never use this: they open the identity they verified with
    /// [`Engine::open_session`].
    pub fn login(&self, config: SessionConfig) -> Result<Session, DbError> {
        self.ensure_open()?;
        let catalog = self.catalog().pin();
        let user = if config.user.is_empty() {
            config.schema.clone()
        } else {
            config.user.clone()
        };
        let identity = match Access::of(&catalog, &user) {
            Some(access) if !access.has_system("CREATE SESSION") => {
                return Err(DbError::CreateSessionDenied(user));
            }
            Some(access) => SessionIdentity::Principal(access.id()),
            None => SessionIdentity::Owner,
        };
        Ok(self.session_as(config, identity))
    }
}
