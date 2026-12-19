//! Parser-free privilege views, grant helpers and subject identity.

use std::collections::BTreeSet;

use trixdb_catalog::{
    Action, BUILTIN_ROLES, CONNECT_ID, DBA_ID, GrantKey, META_GRANT, ObjectClass, ObjectRef,
    PUBLIC_ID, Principal, PrincipalKind, Privilege, RESOURCE_ID, decode_grant_key,
};
use trixdb_core::DbError;
use trixdb_storage::Transaction;

use crate::catalog::CatalogState;

/// Remove every grant on a dropped object.
pub fn purge_object_grants(
    txn: &mut Transaction,
    class: ObjectClass,
    object: u32,
) -> Result<(), DbError> {
    for (key, _) in txn.scan(0, &[META_GRANT], &[META_GRANT + 1])? {
        if matches!(
            decode_grant_key(&key)?.privilege,
            Privilege::Object { class: c, object: o, .. } if c == class && o == object
        ) {
            txn.delete(0, key);
        }
    }
    Ok(())
}

/// Remove every `EXECUTE` grant on a dropped program unit, so a unit created
/// later under the same name starts with none.
pub fn purge_execute_grants(txn: &mut Transaction, owner: &str, name: &str) -> Result<(), DbError> {
    for (key, _) in txn.scan(0, &[META_GRANT], &[META_GRANT + 1])? {
        if matches!(
            decode_grant_key(&key)?.privilege,
            Privilege::Execute { owner: o, name: n } if o == owner && n == name
        ) {
            txn.delete(0, key);
        }
    }
    Ok(())
}

/// Privilege views of the catalog snapshot, which `trixdb-catalog` owns.
pub trait CatalogPrivileges {
    /// The id behind a user or role name, predefined roles included.
    fn grantee_id(&self, name: &str) -> Option<u64>;

    /// The role id behind `name`, if it names a role.
    fn role_id(&self, name: &str) -> Option<u64>;

    /// The table or view called `name` in `owner`'s schema.
    fn relation_ref(&self, owner: &str, name: &str) -> Option<ObjectRef>;

    fn sequence_ref(&self, owner: &str, name: &str) -> Option<ObjectRef>;
}

impl CatalogPrivileges for CatalogState {
    /// The id behind a user or role name, predefined roles included.
    fn grantee_id(&self, name: &str) -> Option<u64> {
        if name == "PUBLIC" {
            return Some(PUBLIC_ID);
        }
        BUILTIN_ROLES
            .iter()
            .find(|(role, _)| *role == name)
            .map(|(_, id)| *id)
            .or_else(|| self.principal(name).map(|principal| principal.id))
    }

    /// The role id behind `name`, if it names a role.
    fn role_id(&self, name: &str) -> Option<u64> {
        BUILTIN_ROLES
            .iter()
            .find(|(role, _)| *role == name)
            .map(|(_, id)| *id)
            .or_else(|| {
                self.principal(name)
                    .filter(|principal| principal.kind == PrincipalKind::Role)
                    .map(|principal| principal.id)
            })
    }

    /// The table or view called `name` in `owner`'s schema.
    fn relation_ref(&self, owner: &str, name: &str) -> Option<ObjectRef> {
        let (class, id) = if let Some(table) = self.table(owner, name) {
            (ObjectClass::Table, table.id)
        } else {
            (ObjectClass::View, self.view(owner, name)?.id)
        };
        Some(ObjectRef {
            class,
            id,
            owner: owner.to_string(),
            name: name.to_string(),
        })
    }

    fn sequence_ref(&self, owner: &str, name: &str) -> Option<ObjectRef> {
        Some(ObjectRef {
            class: ObjectClass::Sequence,
            id: self.sequence(owner, name)?.id,
            owner: owner.to_string(),
            name: name.to_string(),
        })
    }
}

/// Who a privilege check is made for: a user name and, for a session, the
/// stable principal id it was opened for. A name alone can be dropped and
/// created again by someone else, so a session's checks compare the id too.
#[derive(Debug, Clone, Copy)]
pub struct Subject<'a> {
    pub name: &'a str,
    pub id: Option<u64>,
}

impl<'a> Subject<'a> {
    /// A user known only by name, such as the owner a view runs as.
    pub fn named(name: &'a str) -> Self {
        Self { name, id: None }
    }

    /// The created user this subject is on `catalog`: the name must be a
    /// user and, when the subject carries an id, have that id.
    pub fn principal(&self, catalog: &CatalogState) -> Option<Principal> {
        catalog
            .principal(self.name)
            .filter(|principal| principal.kind == PrincipalKind::User)
            .filter(|principal| self.id.is_none_or(|id| id == principal.id))
    }
}

/// What one user may do under one catalog cut.
pub struct Access<'a> {
    catalog: &'a CatalogState,
    user: &'a str,
    id: u64,
    /// The user, `PUBLIC` and every role held directly or through roles.
    holders: BTreeSet<u64>,
}

impl<'a> Access<'a> {
    /// `None` when `user` is not (or is no longer) a created user.
    pub fn of(catalog: &'a CatalogState, user: &'a str) -> Option<Self> {
        Self::of_subject(catalog, Subject::named(user))
    }

    /// The single place a session's identity is checked against live
    /// principals: `None` unless `who.name` is a created user and, when the
    /// subject carries the id it was opened with, that user still is that
    /// principal.
    pub fn of_subject(catalog: &'a CatalogState, who: Subject<'a>) -> Option<Self> {
        let user = who.name;
        let principal = who.principal(catalog)?;
        let mut holders = BTreeSet::from([principal.id, PUBLIC_ID]);
        loop {
            let found: Vec<u64> = catalog
                .grants()
                .filter(|(grant, _)| holders.contains(&grant.grantee))
                .filter_map(|(grant, _)| match grant.privilege {
                    Privilege::Role(role) if !holders.contains(&role) => Some(role),
                    _ => None,
                })
                .collect();
            if found.is_empty() {
                break;
            }
            holders.extend(found);
        }
        Some(Self {
            catalog,
            user,
            id: principal.id,
            holders,
        })
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn is_dba(&self) -> bool {
        self.holders.contains(&DBA_ID)
    }

    pub fn holders(&self) -> &BTreeSet<u64> {
        &self.holders
    }

    fn grants_held(&self) -> impl Iterator<Item = (&GrantKey, bool)> {
        self.catalog
            .grants()
            .filter(|(grant, _)| self.holders.contains(&grant.grantee))
    }

    pub fn has_system(&self, privilege: &str) -> bool {
        if self.is_dba() {
            return true;
        }
        if self.holders.contains(&CONNECT_ID) && privilege == "CREATE SESSION" {
            return true;
        }
        if self.holders.contains(&RESOURCE_ID)
            && matches!(privilege, "CREATE TABLE" | "CREATE SEQUENCE")
        {
            return true;
        }
        self.grants_held()
            .any(|(grant, _)| matches!(&grant.privilege, Privilege::System(p) if p == privilege))
    }

    /// Whether a system privilege or role is held with `ADMIN OPTION`.
    pub fn administers(&self, privilege: &Privilege) -> bool {
        self.is_dba()
            || self
                .grants_held()
                .any(|(grant, admin)| admin && grant.privilege == *privilege)
    }

    fn object_grant(&self, object: &ObjectRef, action: Action, grantable: bool) -> bool {
        self.grants_held().any(|(grant, option)| {
            (option || !grantable)
                && grant.privilege
                    == Privilege::Object {
                        class: object.class,
                        object: object.id,
                        action,
                    }
        })
    }

    pub fn may(&self, object: &ObjectRef, action: Action) -> bool {
        let any = match (object.class, action) {
            (ObjectClass::Sequence, _) => "SELECT ANY SEQUENCE",
            (_, Action::Select) => "SELECT ANY TABLE",
            (_, Action::Insert) => "INSERT ANY TABLE",
            (_, Action::Update) => "UPDATE ANY TABLE",
            (_, Action::Delete) => "DELETE ANY TABLE",
        };
        object.owner == self.user
            || self.object_grant(object, action, false)
            || self.has_system(any)
    }

    pub fn may_grant(&self, object: &ObjectRef, action: Action) -> bool {
        object.owner == self.user
            || self.object_grant(object, action, true)
            || self.has_system("GRANT ANY OBJECT PRIVILEGE")
    }

    fn execute_grant(&self, owner: &str, name: &str, grantable: bool) -> bool {
        self.grants_held().any(|(grant, option)| {
            (option || !grantable)
                && matches!(
                    &grant.privilege,
                    Privilege::Execute { owner: o, name: n } if o == owner && n == name
                )
        })
    }

    /// Whether the user may run the program unit `owner.name`: it is the
    /// user's own, `EXECUTE` is held on it (also through `PUBLIC` or a role),
    /// or the user holds `EXECUTE ANY PROCEDURE` (the `DBA` role does).
    pub fn may_execute(&self, owner: &str, name: &str) -> bool {
        owner == self.user
            || self.execute_grant(owner, name, false)
            || self.has_system("EXECUTE ANY PROCEDURE")
    }

    /// Whether the user may pass `EXECUTE` on `owner.name` on.
    pub fn may_grant_execute(&self, owner: &str, name: &str) -> bool {
        owner == self.user
            || self.execute_grant(owner, name, true)
            || self.has_system("GRANT ANY OBJECT PRIVILEGE")
    }

    /// Whether the object is visible to this user at all.
    pub fn sees(&self, object: &ObjectRef) -> bool {
        Action::ALL.iter().any(|action| self.may(object, *action))
    }

    pub fn require_without_view_owner(
        &self,
        object: &ObjectRef,
        action: Action,
    ) -> Result<(), DbError> {
        if !self.may(object, action) {
            // An object the user cannot see at all does not exist to them.
            return Err(if self.sees(object) {
                DbError::InsufficientPrivileges(format!("{}.{}", object.owner, object.name))
            } else {
                DbError::TableNotFound(format!("{}.{}", object.owner, object.name))
            });
        }
        Ok(())
    }

    pub fn user(&self) -> &str {
        self.user
    }

    pub fn catalog(&self) -> &CatalogState {
        self.catalog
    }
}
