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

    /// [`Engine::login`] for someone who authenticated as a database user:
    /// refused unless that user still exists, so dropping it between the
    /// password check and here never yields an unrestricted session.
    pub fn login_user(&self, config: SessionConfig) -> Result<Session, DbError> {
        let session = self.login(config)?;
        if session.restricted {
            Ok(session)
        } else {
            Err(DbError::UnknownPrincipal(session.config.user.clone()))
        }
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
        self.namespace_ensured = false;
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

    /// Refuse a statement a restricted user may not run. Objects are those of
    /// `pinned`; grants are the committed ones, so a revoke applies at once.
    pub(super) fn authorize(
        &self,
        pinned: &crate::catalog::CatalogState,
        parsed: &crate::parser::ParsedStatement,
    ) -> Result<(), DbError> {
        if !self.restricted {
            return Ok(());
        }
        let live = self.engine.inner.catalog.pin();
        let catalog = pinned.with_security_of(&live);
        let context = crate::config::CreationContext::capture(&self.config);
        match &parsed.extension {
            Some(extension) => crate::security::authorize_extension(
                &catalog,
                &self.config.user,
                extension,
                &parsed.original_sql,
                &context,
            ),
            None => crate::security::authorize(
                &catalog,
                &self.config.user,
                &parsed.statement,
                &context,
            ),
        }
    }

    pub(super) fn execute_account(
        &mut self,
        statement: &AccountStatement,
    ) -> Result<(), DbError> {
        match statement {
            AccountStatement::AlterSession(setting) => self.alter_session(setting),
            _ => self.execute_account_ddl(statement),
        }
    }

    fn alter_session(&mut self, setting: &SessionSetting) -> Result<(), DbError> {
        match setting {
            SessionSetting::CurrentSchema(schema) => {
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
                self.namespace_ensured = true;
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

    fn execute_account_ddl(&mut self, statement: &AccountStatement) -> Result<(), DbError> {
        self.commit()?;
        let admission = self.engine.inner.schema_admission.clone().write_owned();
        self.ensure_txn()?;
        self.ddl_private_txn = true;
        let pinned = self
            .pinned_catalog
            .clone()
            .unwrap_or_else(|| self.engine.inner.catalog.pin());
        let txn = self.txn.as_mut().expect("transaction ensured");
        let partitions = match crate::account::apply(
            txn,
            &pinned,
            &self.config,
            self.restricted,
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
