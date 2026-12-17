//! Execution of `CREATE USER`, `CREATE ROLE`, `GRANT`, `REVOKE` and the other
//! account statements against the catalog. Their grammar is the frontend's.

use crate::access::{Access, CatalogPrivileges as _, Subject};
use crate::program::AdmissionObserver;
use crate::session::Session;
use trixdb_core::{DbError, Password};
use trixdb_storage::Transaction;

use crate::catalog::CatalogState;
use crate::config::LanguageState;
use crate::password::{PasswordVerifiers, encode_verifiers, password_key};
use trixdb_catalog::{
    Action, GrantKey, META_GRANT, ObjectClass, ObjectRef, Principal, PrincipalKind, Privilege,
    SYS_ID, decode_grant_key, decode_grant_value, encode_grant_value, encode_principal, grant_key,
    principal_key,
};
use trixdb_compiler_port::account::{AccountStatement, Item, SessionSetting};

/// Who issues an account statement: the unrestricted owner or a created user.
struct Issuer<'a> {
    access: Option<Access<'a>>,
}

impl Issuer<'_> {
    fn id(&self) -> u64 {
        self.access.as_ref().map_or(SYS_ID, Access::id)
    }

    fn require(&self, allowed: impl FnOnce(&Access<'_>) -> bool) -> Result<(), DbError> {
        match &self.access {
            Some(access) if !allowed(access) => {
                Err(DbError::InsufficientPrivileges("account statement".into()))
            }
            _ => Ok(()),
        }
    }
}

fn grants_in(txn: &Transaction) -> Result<Vec<(Vec<u8>, GrantKey, bool)>, DbError> {
    txn.scan(0, &[META_GRANT], &[META_GRANT + 1])?
        .into_iter()
        .map(|(key, value)| {
            let grant = decode_grant_key(&key)?;
            Ok((key, grant, value.first() == Some(&1)))
        })
        .collect()
}

fn put_grant(txn: &mut Transaction, grant: &GrantKey, option: bool) -> Result<(), DbError> {
    let key = grant_key(grant);
    // Granting again never takes an option away.
    let (held, version) = match txn.get(0, &key)? {
        Some(value) => decode_grant_value(&value)?,
        None => (false, 0),
    };
    txn.put(
        0,
        key,
        encode_grant_value(option || held, version.saturating_add(1)),
    );
    Ok(())
}

/// Delete the grants `matches` selects, then every object grant that rested
/// on a grant option which is now gone.
fn revoke_where(
    txn: &mut Transaction,
    catalog: &CatalogState,
    matches: impl Fn(&GrantKey) -> bool,
) -> Result<usize, DbError> {
    let mut removed = Vec::new();
    for (key, grant, _) in grants_in(txn)? {
        if matches(&grant) {
            txn.delete(0, key);
            removed.push(grant);
        }
    }
    let count = removed.len();
    while let Some(gone) = removed.pop() {
        let owner = match &gone.privilege {
            Privilege::Object { class, object, .. } => object_owner(catalog, *class, *object),
            Privilege::Execute { owner, .. } => catalog.namespace_user_id(owner),
            _ => continue,
        };
        let remaining = grants_in(txn)?;
        let still_grantable = owner.is_some_and(|owner| owner == gone.grantee)
            || remaining.iter().any(|(_, grant, option)| {
                *option && grant.grantee == gone.grantee && grant.privilege == gone.privilege
            });
        if still_grantable {
            continue;
        }
        for (key, grant, _) in remaining {
            if grant.grantor == gone.grantee && grant.privilege == gone.privilege {
                txn.delete(0, key);
                removed.push(grant);
            }
        }
    }
    Ok(count)
}

/// The namespace, principal record and (when given) verifiers of a new user,
/// staged in `txn`. Returns the new principal's id.
fn stage_user(
    txn: &mut Transaction,
    name: &str,
    password: Option<&Password>,
) -> Result<u64, DbError> {
    crate::catalog::ensure_namespace_in_txn(txn, name)?;
    let id = crate::catalog::namespace_id_in_txn(txn, name)?;
    txn.put(
        0,
        principal_key(name),
        encode_principal(Principal {
            id,
            kind: PrincipalKind::User,
            definition_version: 1,
        }),
    );
    if let Some(password) = password {
        put_password(txn, id, password)?;
    }
    Ok(id)
}

fn put_password(txn: &mut Transaction, user: u64, password: &Password) -> Result<(), DbError> {
    let verifiers = PasswordVerifiers::derive(password);
    txn.put(0, password_key(user), encode_verifiers(&verifiers)?);
    Ok(())
}

fn object_owner(catalog: &CatalogState, class: ObjectClass, id: u32) -> Option<u64> {
    let schema = match class {
        ObjectClass::Table => catalog.tables().find(|t| t.id == id).map(|t| &t.schema),
        ObjectClass::View => catalog.views().find(|v| v.id == id).map(|v| &v.schema),
        ObjectClass::Sequence => catalog
            .sequences_list()
            .find(|s| s.id == id)
            .map(|s| &s.schema),
    }?;
    catalog.namespace_user_id(schema)
}

fn grantee_id(catalog: &CatalogState, name: &str) -> Result<u64, DbError> {
    catalog
        .grantee_id(name)
        .ok_or_else(|| DbError::UnknownPrincipal(name.to_string()))
}

fn item_privilege(catalog: &CatalogState, item: &Item) -> Result<Privilege, DbError> {
    Ok(match item {
        Item::System(name) => Privilege::System(name.clone()),
        Item::Role(name) => Privilege::Role(
            catalog
                .role_id(name)
                .ok_or_else(|| DbError::UnknownPrincipal(name.clone()))?,
        ),
    })
}

fn may_administer(access: &Access<'_>, privilege: &Privilege) -> bool {
    let any = match privilege {
        Privilege::Role(_) => "GRANT ANY ROLE",
        _ => "GRANT ANY PRIVILEGE",
    };
    access.administers(privilege) || access.has_system(any)
}

/// The program unit `[schema.]name` as `(owner, name)`: a procedure, function
/// or package of that schema.
fn execute_target(
    catalog: &CatalogState,
    config: &LanguageState,
    schema: &Option<String>,
    object: &str,
) -> Result<(String, String), DbError> {
    use crate::catalog::ProgramUnitKind;
    let schema = schema.as_deref().unwrap_or(&config.schema);
    [
        ProgramUnitKind::Procedure,
        ProgramUnitKind::Function,
        ProgramUnitKind::PackageSpec,
    ]
    .into_iter()
    .find_map(|kind| catalog.program_unit(schema, kind, object))
    .map(|unit| (unit.schema.clone(), unit.name.clone()))
    .ok_or_else(|| DbError::ProgramUnitNotFound(format!("{schema}.{object}")))
}

fn grant_target(
    catalog: &CatalogState,
    config: &LanguageState,
    schema: &Option<String>,
    object: &str,
) -> Result<ObjectRef, DbError> {
    let schema = schema.as_deref().unwrap_or(&config.schema);
    catalog
        .relation_ref(schema, object)
        .or_else(|| catalog.sequence_ref(schema, object))
        .ok_or_else(|| DbError::TableNotFound(format!("{schema}.{object}")))
}

/// Apply an account statement other than `ALTER SESSION` inside its DDL
/// transaction. Returns partitions to unlink once it has committed.
pub fn apply(
    txn: &mut Transaction,
    catalog: &CatalogState,
    config: &LanguageState,
    subject: Option<Subject<'_>>,
    statement: &AccountStatement,
    host: &dyn AccountDropHost,
) -> Result<Vec<u64>, DbError> {
    let issuer = Issuer {
        access: match subject {
            Some(who) => Some(Access::of_subject(catalog, who).ok_or_else(|| {
                DbError::Identity(trixdb_core::IdentityFault::PrincipalGone {
                    user: who.name.to_string(),
                })
            })?),
            None => None,
        },
    };
    match statement {
        AccountStatement::CreateUser { name, password } => {
            issuer.require(|access| access.has_system("CREATE USER"))?;
            if catalog.grantee_id(name).is_some() {
                return Err(DbError::NameConflict(name.clone()));
            }
            let id = stage_user(txn, name, password.as_ref())?;
            // Definitions already stored in this schema become the user's.
            crate::catalog::assign_definition_owner(txn, catalog, name, id)?;
        }
        AccountStatement::BootstrapAdmin { name, password } => {
            // Whoever holds the exclusive schema admission this runs under
            // sees every earlier initializer's result, so exactly one creates.
            // An existing user is left as it is: no new password, no new
            // rights. A role (or reserved name) is a conflict, never elevated.
            match catalog.principal(name) {
                Some(principal) if principal.kind == PrincipalKind::User => return Ok(Vec::new()),
                _ if catalog.grantee_id(name).is_some() => {
                    return Err(DbError::NameConflict(name.clone()));
                }
                _ => {}
            }
            let dba = catalog
                .role_id("DBA")
                .ok_or_else(|| DbError::Internal("DBA role is predefined".into()))?;
            let id = stage_user(txn, name, Some(password))?;
            crate::catalog::assign_definition_owner(txn, catalog, name, id)?;
            put_grant(
                txn,
                &GrantKey {
                    grantee: id,
                    grantor: SYS_ID,
                    privilege: Privilege::Role(dba),
                },
                false,
            )?;
        }
        AccountStatement::AlterUser { name, password } => {
            let principal = catalog
                .principal(name)
                .filter(|principal| principal.kind == PrincipalKind::User)
                .ok_or_else(|| DbError::UnknownPrincipal(name.clone()))?;
            issuer
                .require(|access| access.id() == principal.id || access.has_system("ALTER USER"))?;
            put_password(txn, principal.id, password)?;
            txn.put(
                0,
                principal_key(name),
                encode_principal(Principal {
                    definition_version: principal.definition_version.saturating_add(1),
                    ..principal
                }),
            );
        }
        AccountStatement::CreateRole(name) => {
            issuer.require(|access| access.has_system("CREATE ROLE"))?;
            if catalog.grantee_id(name).is_some() || catalog.namespace_user_id(name).is_some() {
                return Err(DbError::NameConflict(name.clone()));
            }
            let id = crate::catalog::allocate_principal_id(txn)?;
            txn.put(
                0,
                principal_key(name),
                encode_principal(Principal {
                    id,
                    kind: PrincipalKind::Role,
                    definition_version: 1,
                }),
            );
            // The creator of a role administers it.
            if issuer.access.is_some() {
                put_grant(
                    txn,
                    &GrantKey {
                        grantee: issuer.id(),
                        grantor: SYS_ID,
                        privilege: Privilege::Role(id),
                    },
                    true,
                )?;
            }
        }
        AccountStatement::DropUser { name, cascade } => {
            issuer.require(|access| access.has_system("DROP USER"))?;
            let principal = catalog
                .principal(name)
                .filter(|principal| principal.kind == PrincipalKind::User)
                .ok_or_else(|| DbError::UnknownPrincipal(name.clone()))?;
            let partitions = host.drop_owned_objects(txn, catalog, config, name, *cascade)?;
            revoke_where(txn, catalog, |grant| {
                grant.grantee == principal.id || grant.grantor == principal.id
            })?;
            txn.delete(0, principal_key(name));
            txn.delete(0, password_key(principal.id));
            crate::catalog::delete_namespace_in_txn(txn, name);
            return Ok(partitions);
        }
        AccountStatement::DropRole(name) => {
            let principal = catalog
                .principal(name)
                .filter(|principal| principal.kind == PrincipalKind::Role)
                .ok_or_else(|| DbError::UnknownPrincipal(name.clone()))?;
            let privilege = Privilege::Role(principal.id);
            issuer.require(|access| {
                access.administers(&privilege) || access.has_system("DROP ANY ROLE")
            })?;
            revoke_where(txn, catalog, |grant| {
                grant.grantee == principal.id || grant.privilege == privilege
            })?;
            txn.delete(0, principal_key(name));
        }
        AccountStatement::Grant {
            items,
            grantees,
            option,
        } => {
            for item in items {
                let privilege = item_privilege(catalog, item)?;
                issuer.require(|access| may_administer(access, &privilege))?;
                for grantee in grantees {
                    let grantee = grantee_id(catalog, grantee)?;
                    put_grant(
                        txn,
                        &GrantKey {
                            grantee,
                            grantor: issuer.id(),
                            privilege: privilege.clone(),
                        },
                        *option,
                    )?;
                }
            }
        }
        AccountStatement::Revoke { items, grantees } => {
            for item in items {
                let privilege = item_privilege(catalog, item)?;
                issuer.require(|access| may_administer(access, &privilege))?;
                for name in grantees {
                    let grantee = grantee_id(catalog, name)?;
                    let count = revoke_where(txn, catalog, |grant| {
                        grant.grantee == grantee && grant.privilege == privilege
                    })?;
                    if count == 0 {
                        return Err(DbError::NotGranted(name.clone()));
                    }
                }
            }
        }
        AccountStatement::GrantObject {
            actions,
            schema,
            object,
            grantees,
            option,
        } => {
            let target = grant_target(catalog, config, schema, object)?;
            for &action in actions {
                // A sequence only has SELECT.
                if target.class == ObjectClass::Sequence && action != Action::Select {
                    continue;
                }
                issuer.require(|access| access.may_grant(&target, action))?;
                for grantee in grantees {
                    let grantee = grantee_id(catalog, grantee)?;
                    put_grant(
                        txn,
                        &GrantKey {
                            grantee,
                            grantor: issuer.id(),
                            privilege: Privilege::Object {
                                class: target.class,
                                object: target.id,
                                action,
                            },
                        },
                        *option,
                    )?;
                }
            }
        }
        AccountStatement::RevokeObject {
            actions,
            schema,
            object,
            grantees,
        } => {
            let target = grant_target(catalog, config, schema, object)?;
            let any = issuer
                .access
                .as_ref()
                .is_none_or(|access| access.has_system("GRANT ANY OBJECT PRIVILEGE"));
            for name in grantees {
                let grantee = grantee_id(catalog, name)?;
                let count = revoke_where(txn, catalog, |grant| {
                    grant.grantee == grantee
                        && (any || grant.grantor == issuer.id())
                        && matches!(
                            grant.privilege,
                            Privilege::Object { class, object, action }
                                if class == target.class
                                    && object == target.id
                                    && actions.contains(&action)
                        )
                })?;
                if count == 0 {
                    return Err(DbError::NotGranted(name.clone()));
                }
            }
        }
        AccountStatement::GrantExecute {
            schema,
            object,
            grantees,
            option,
        } => {
            let (owner, name) = execute_target(catalog, config, schema, object)?;
            issuer.require(|access| access.may_grant_execute(&owner, &name))?;
            for grantee in grantees {
                let grantee = grantee_id(catalog, grantee)?;
                put_grant(
                    txn,
                    &GrantKey {
                        grantee,
                        grantor: issuer.id(),
                        privilege: Privilege::Execute {
                            owner: owner.clone(),
                            name: name.clone(),
                        },
                    },
                    *option,
                )?;
            }
        }
        AccountStatement::RevokeExecute {
            schema,
            object,
            grantees,
        } => {
            let (owner, name) = execute_target(catalog, config, schema, object)?;
            let any = issuer
                .access
                .as_ref()
                .is_none_or(|access| access.has_system("GRANT ANY OBJECT PRIVILEGE"));
            let privilege = Privilege::Execute { owner, name };
            for name in grantees {
                let grantee = grantee_id(catalog, name)?;
                let count = revoke_where(txn, catalog, |grant| {
                    grant.grantee == grantee
                        && (any || grant.grantor == issuer.id())
                        && grant.privilege == privilege
                })?;
                if count == 0 {
                    return Err(DbError::NotGranted(name.clone()));
                }
            }
        }
        AccountStatement::AlterSession(_) => {
            return Err(DbError::Internal("ALTER SESSION is not DDL".into()));
        }
    }
    Ok(Vec::new())
}

/// Engine-owned account DDL orchestration hooks. The frontend supplies only
/// its parser-aware authorization decision, admission observer and the
/// parser-aware drop adapter; transaction, schema admission and publication
/// remain engine-owned.
pub struct AccountExecutionSnapshot {
    pub issuer_config: LanguageState,
    pub subject_name: Option<String>,
    pub subject_id: Option<u64>,
}

pub trait AccountExecutionFrontend: Sized {
    type Observer: AdmissionObserver;

    fn account_observer(&self) -> Self::Observer;

    fn authorize_account(
        &self,
        session: &Session<Self>,
        cut: &CatalogState,
    ) -> Result<(), DbError>;

    fn account_snapshot(&self, session: &Session<Self>) -> AccountExecutionSnapshot;

    fn account_drop_host(&self) -> &'static dyn AccountDropHost;

    fn definer_frames_empty(&self) -> bool;

    fn clear_plan_caches(&mut self);
}

/// Host service for the SQL-representation DDL needed when dropping a user
/// cascades to the objects owned by that user's schema. The engine account
/// pipeline owns authorization and catalog mutations; the frontend supplies
/// only this parser-aware drop adapter.
pub trait AccountDropHost {
    fn drop_owned_objects(
        &self,
        txn: &mut Transaction,
        catalog: &CatalogState,
        config: &LanguageState,
        owner: &str,
        cascade: bool,
    ) -> Result<Vec<u64>, DbError>;
}

impl<F: AccountExecutionFrontend> Session<F> {
    /// Dispatch one typed account command. ALTER SESSION maps to the shared
    /// parser-free session-change pipeline; all other forms run engine-owned
    /// account DDL orchestration.
    pub fn execute_account(&mut self, statement: &AccountStatement) -> Result<(), DbError> {
        match statement {
            AccountStatement::AlterSession(setting) => self.alter_session(setting),
            _ => self.execute_account_ddl(statement),
        }
    }

    /// Apply one parser-free ALTER SESSION setting through the engine
    /// session-change dispatcher and invalidate frontend plan caches.
    pub fn alter_session(&mut self, setting: &SessionSetting) -> Result<(), DbError> {
        use trixdb_compiler_port::account::{IsolationSetting, SessionSetting};
        use trixdb_compiler_port::SessionChange;
        let change = match setting {
            SessionSetting::CurrentSchema(schema) => {
                if !self.frontend.definer_frames_empty() {
                    return Err(DbError::Unsupported(
                        "ALTER SESSION SET CURRENT_SCHEMA is not allowed inside a stored unit"
                            .into(),
                    ));
                }
                SessionChange::SetCurrentSchema(schema.clone())
            }
            SessionSetting::DateFormat(format) => {
                SessionChange::SetDateFormat(Some(format.clone()))
            }
            SessionSetting::TimestampFormat(format) => {
                SessionChange::SetTimestampFormat(Some(format.clone()))
            }
            SessionSetting::Param(name, value) => SessionChange::SetDisplayParameter {
                name: name.clone(),
                value: value.clone(),
            },
            SessionSetting::TimeZone(minutes, region) => SessionChange::SetTimeZone {
                minutes: *minutes,
                region: region.clone(),
            },
            SessionSetting::Isolation(IsolationSetting::Serializable) => {
                SessionChange::SetIsolation(trixdb_core::IsolationLevel::Snapshot)
            }
            SessionSetting::Isolation(IsolationSetting::ReadCommitted) => {
                SessionChange::SetIsolation(trixdb_core::IsolationLevel::ReadCommitted)
            }
        };
        self.core.apply_session_change(
            &self.engine,
            &mut self.txn_manager,
            change,
            &(),
            &(),
        )?;
        self.frontend.clear_plan_caches();
        Ok(())
    }

    /// Apply an account DDL statement under engine-owned exclusive schema
    /// admission, private DDL transaction and publication commit. The
    /// frontend supplies authorization, observation and parser-aware cascade
    /// drop hooks only.
    pub fn execute_account_ddl(&mut self, statement: &AccountStatement) -> Result<(), DbError> {
        self.core.refuse_if_guarded(&self.txn_manager)?;
        let observer = self.frontend.account_observer();
        observer.pre_commit();
        self.commit()?;
        self.txn_manager
            .txn_scope
            .apply_event(trixdb_core::TxnEvent::DdlPrecommit)?;
        let admission = self.engine.inner.schema_admission.clone().write_owned();
        self.core
            .ensure_txn(&self.engine, &mut self.txn_manager)?;
        self.txn_manager.ddl_private_txn = true;
        let pinned = self
            .txn_manager
            .pinned_catalog
            .clone()
            .unwrap_or_else(|| self.engine.inner.catalog.pin());
        if let Err(error) = self.frontend.authorize_account(self, &pinned) {
            self.txn_manager.discard_ddl_private_txn();
            return Err(error);
        }
        observer.authorized();
        observer.first_effect();
        let snapshot = self.frontend.account_snapshot(self);
        let subject = snapshot.subject_name.as_deref().map(|name| Subject {
            name,
            id: snapshot.subject_id,
        });
        let txn = self
            .txn_manager
            .txn
            .as_mut()
            .expect("transaction ensured");
        let partitions = match apply(
            txn,
            &pinned,
            &snapshot.issuer_config,
            subject,
            statement,
            self.frontend.account_drop_host(),
        ) {
            Ok(partitions) => partitions,
            Err(error) => {
                self.txn_manager.discard_ddl_private_txn();
                return Err(error);
            }
        };
        let txn = self
            .txn_manager
            .txn
            .take()
            .expect("transaction ensured");
        self.txn_manager.ddl_private_txn = false;
        self.txn_manager.pinned_catalog = None;
        self.core.end_txn_scope(&mut self.txn_manager);
        let destructive = matches!(statement, AccountStatement::DropUser { .. });
        if let Err(error) = self.core.commit_ddl_private(
            &self.engine,
            &mut self.txn_manager,
            txn,
            admission,
            destructive,
        ) {
            if matches!(
                error,
                DbError::CommitOutcomeUnknown { .. } | DbError::RecoveryRequired(_)
            ) {
                self.core.mark_invalidated(&mut self.txn_manager, &error);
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
