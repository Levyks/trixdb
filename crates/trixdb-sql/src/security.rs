//! Persisted principals (users and roles), grants and authorization.
//!
//! A user is a namespace with a principal record; its id is the namespace id,
//! so creating one user never renumbers another. Roles take ids from the same
//! counter. A session opened with [`crate::Engine::session`] is the embedded
//! owner of the database and is not restricted; one opened with
//! [`crate::Engine::login`] as a created user is checked here before every
//! statement.

use std::collections::BTreeSet;
use std::ops::ControlFlow;

use sqlparser::ast::{Expr, ObjectName, ObjectType, Statement, visit_expressions, visit_relations};
use trixdb_core::DbError;
use trixdb_storage::Transaction;

use crate::catalog::CatalogState;
use crate::ident::normalize_ident;
use trixdb_core::Dialect;
use crate::config::CreationContext;

/// Catalog tags for principal and grant records in partition zero.
pub(crate) const META_PRINCIPAL: u8 = 0x1C;
pub(crate) const META_GRANT: u8 = 0x1D;

/// Every user holds what is granted to `PUBLIC`.
pub const PUBLIC_ID: u64 = 0;
/// The unrestricted embedded owner, recorded as the grantor of its grants.
pub const SYS_ID: u64 = u64::MAX;
/// Predefined roles. They have no catalog record and cannot be dropped.
const DBA_ID: u64 = u64::MAX - 1;
const CONNECT_ID: u64 = u64::MAX - 2;
const RESOURCE_ID: u64 = u64::MAX - 3;
const BUILTIN_ROLES: [(&str, u64); 3] = [
    ("DBA", DBA_ID),
    ("CONNECT", CONNECT_ID),
    ("RESOURCE", RESOURCE_ID),
];

/// System privileges that can be granted.
pub(crate) const SYSTEM_PRIVILEGES: &[&str] = &[
    "ALTER ANY SEQUENCE",
    "ALTER ANY TABLE",
    "ALTER USER",
    "ANALYZE ANY",
    "COMMENT ANY TABLE",
    "CREATE ANY INDEX",
    "CREATE ANY PROCEDURE",
    "CREATE ANY SEQUENCE",
    "CREATE ANY SYNONYM",
    "CREATE ANY TABLE",
    "CREATE ANY TRIGGER",
    "CREATE ANY VIEW",
    "CREATE PROCEDURE",
    "CREATE PUBLIC SYNONYM",
    "CREATE ROLE",
    "CREATE SEQUENCE",
    "CREATE SESSION",
    "CREATE SYNONYM",
    "CREATE TABLE",
    "CREATE TRIGGER",
    "CREATE USER",
    "CREATE VIEW",
    "DELETE ANY TABLE",
    "DROP ANY INDEX",
    "DROP ANY PROCEDURE",
    "DROP ANY ROLE",
    "DROP ANY SEQUENCE",
    "DROP ANY SYNONYM",
    "DROP ANY TABLE",
    "DROP ANY TRIGGER",
    "DROP ANY VIEW",
    "DROP PUBLIC SYNONYM",
    "DROP USER",
    "EXECUTE ANY PROCEDURE",
    "GRANT ANY OBJECT PRIVILEGE",
    "GRANT ANY PRIVILEGE",
    "GRANT ANY ROLE",
    "INSERT ANY TABLE",
    "SELECT ANY SEQUENCE",
    "SELECT ANY TABLE",
    "UPDATE ANY TABLE",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrincipalKind {
    User,
    Role,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Principal {
    pub id: u64,
    pub kind: PrincipalKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ObjectClass {
    Table,
    View,
    Sequence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Action {
    Select,
    Insert,
    Update,
    Delete,
}

impl Action {
    pub const ALL: [Action; 4] = [Action::Select, Action::Insert, Action::Update, Action::Delete];

    pub fn name(self) -> &'static str {
        match self {
            Action::Select => "SELECT",
            Action::Insert => "INSERT",
            Action::Update => "UPDATE",
            Action::Delete => "DELETE",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Privilege {
    System(String),
    Role(u64),
    Object {
        class: ObjectClass,
        object: u32,
        action: Action,
    },
    /// `EXECUTE` on a stored program unit (procedure, function or package),
    /// named by its schema and name because program units carry no numeric
    /// id. Key tag 4 (additive: tags 1-3 are unchanged).
    Execute {
        owner: String,
        name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct GrantKey {
    pub grantee: u64,
    pub grantor: u64,
    pub privilege: Privilege,
}

pub(crate) fn principal_key(name: &str) -> Vec<u8> {
    let mut key = vec![META_PRINCIPAL];
    key.extend_from_slice(name.as_bytes());
    key
}

pub(crate) fn encode_principal(principal: Principal) -> Vec<u8> {
    let mut value = vec![match principal.kind {
        PrincipalKind::User => 1,
        PrincipalKind::Role => 2,
    }];
    value.extend_from_slice(&principal.id.to_be_bytes());
    value
}

pub(crate) fn decode_principal(value: &[u8]) -> Result<Principal, DbError> {
    let corrupt = || DbError::Storage("corrupt principal catalog entry".into());
    let (&tag, id) = value.split_first().ok_or_else(corrupt)?;
    let kind = match tag {
        1 => PrincipalKind::User,
        2 => PrincipalKind::Role,
        _ => return Err(corrupt()),
    };
    Ok(Principal {
        id: u64::from_be_bytes(id.try_into().map_err(|_| corrupt())?),
        kind,
    })
}

pub(crate) fn grant_key(grant: &GrantKey) -> Vec<u8> {
    let mut key = vec![META_GRANT];
    key.extend_from_slice(&grant.grantee.to_be_bytes());
    key.extend_from_slice(&grant.grantor.to_be_bytes());
    match &grant.privilege {
        Privilege::System(name) => {
            key.push(1);
            key.extend_from_slice(name.as_bytes());
        }
        Privilege::Role(role) => {
            key.push(2);
            key.extend_from_slice(&role.to_be_bytes());
        }
        Privilege::Object {
            class,
            object,
            action,
        } => {
            key.push(3);
            key.push(*class as u8);
            key.extend_from_slice(&object.to_be_bytes());
            key.push(*action as u8);
        }
        Privilege::Execute { owner, name } => {
            key.push(4);
            key.extend_from_slice(owner.as_bytes());
            key.push(0);
            key.extend_from_slice(name.as_bytes());
        }
    }
    key
}

pub(crate) fn decode_grant_key(key: &[u8]) -> Result<GrantKey, DbError> {
    let corrupt = || DbError::Storage("corrupt grant catalog key".into());
    if key.len() < 18 || key[0] != META_GRANT {
        return Err(corrupt());
    }
    let word = |range: std::ops::Range<usize>| {
        key.get(range)
            .and_then(|bytes| bytes.try_into().ok())
            .map(u64::from_be_bytes)
            .ok_or_else(corrupt)
    };
    let rest = &key[18..];
    let privilege = match key[17] {
        1 => Privilege::System(String::from_utf8(rest.to_vec()).map_err(|_| corrupt())?),
        2 => Privilege::Role(word(18..26)?),
        3 if rest.len() == 6 => Privilege::Object {
            class: match rest[0] {
                0 => ObjectClass::Table,
                1 => ObjectClass::View,
                2 => ObjectClass::Sequence,
                _ => return Err(corrupt()),
            },
            object: u32::from_be_bytes([rest[1], rest[2], rest[3], rest[4]]),
            action: *Action::ALL.get(usize::from(rest[5])).ok_or_else(corrupt)?,
        },
        4 => {
            let split = rest.iter().position(|byte| *byte == 0).ok_or_else(corrupt)?;
            Privilege::Execute {
                owner: String::from_utf8(rest[..split].to_vec()).map_err(|_| corrupt())?,
                name: String::from_utf8(rest[split + 1..].to_vec()).map_err(|_| corrupt())?,
            }
        }
        tag => {
            // A privilege kind this version does not know is not damage: a
            // newer version wrote it, and nothing here may guess its meaning.
            return Err(DbError::Storage(format!(
                "unknown privilege tag {tag}, written by a newer version"
            )));
        }
    };
    Ok(GrantKey {
        grantee: word(1..9)?,
        grantor: word(9..17)?,
        privilege,
    })
}

/// Remove every grant on a dropped object.
pub(crate) fn purge_object_grants(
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
pub(crate) fn purge_execute_grants(
    txn: &mut Transaction,
    owner: &str,
    name: &str,
) -> Result<(), DbError> {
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

/// A relation or sequence as privileges see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectRef {
    pub class: ObjectClass,
    pub id: u32,
    pub owner: String,
    pub name: String,
}

impl CatalogState {
    /// The id behind a user or role name, predefined roles included.
    pub fn grantee_id(&self, name: &str) -> Option<u64> {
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
    pub fn role_id(&self, name: &str) -> Option<u64> {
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
    pub fn relation_ref(&self, owner: &str, name: &str) -> Option<ObjectRef> {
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

    pub fn sequence_ref(&self, owner: &str, name: &str) -> Option<ObjectRef> {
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
pub(crate) struct Subject<'a> {
    pub(crate) name: &'a str,
    pub(crate) id: Option<u64>,
}

impl<'a> Subject<'a> {
    /// A user known only by name, such as the owner a view runs as.
    pub(crate) fn named(name: &'a str) -> Self {
        Self { name, id: None }
    }

    /// The created user this subject is on `catalog`: the name must be a
    /// user and, when the subject carries an id, have that id.
    pub(crate) fn principal(&self, catalog: &CatalogState) -> Option<Principal> {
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
    pub(crate) fn of_subject(catalog: &'a CatalogState, who: Subject<'a>) -> Option<Self> {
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
        let any = match object.class {
            ObjectClass::Sequence => "SELECT ANY SEQUENCE".to_string(),
            _ => format!("{} ANY TABLE", action.name()),
        };
        object.owner == self.user
            || self.object_grant(object, action, false)
            || self.has_system(&any)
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

    fn require(&self, object: &ObjectRef, action: Action) -> Result<(), DbError> {
        if !self.may(object, action) {
            // An object the user cannot see at all does not exist to them.
            return Err(if self.sees(object) {
                DbError::InsufficientPrivileges(format!("{}.{}", object.owner, object.name))
            } else {
                DbError::TableNotFound(format!("{}.{}", object.owner, object.name))
            });
        }
        if object.class == ObjectClass::View && object.owner != self.user {
            self.require_view_owner(object, 0)?;
        }
        Ok(())
    }

    /// A view runs with its owner's rights. An owner that is a created user
    /// must still be able to pass those rights on: `SELECT` on every base
    /// object, plus `EXECUTE` on every stored function the view calls. A write
    /// through a view needs nothing more of the owner: the view is written
    /// only through `INSTEAD OF` triggers, and the trigger's owner (checked
    /// when the trigger runs) performs the base writes. The caller needs the
    /// write privilege on the view itself.
    fn require_view_owner(&self, view: &ObjectRef, depth: usize) -> Result<(), DbError> {
        let denied =
            || DbError::InsufficientPrivileges(format!("view {}.{}", view.owner, view.name));
        let Some(owner) = Access::of(self.catalog, &view.owner) else {
            return Ok(());
        };
        let Some(definition) = self.catalog.view(&view.owner, &view.name) else {
            return Err(denied());
        };
        if depth > 32 {
            return Err(denied());
        }
        let parsed = crate::parser::parse_statement(&definition.query_sql, definition.creation.dialect)?;
        for (schema, name) in relations(&parsed.statement, &definition.creation) {
            let Some(base) = self.catalog.relation_ref(&schema, &name) else {
                continue;
            };
            if !owner.may_grant(&base, Action::Select) {
                return Err(denied());
            }
            if base.class == ObjectClass::View && base.owner != view.owner {
                owner.require_view_owner(&base, depth + 1)?;
            }
        }
        for (unit_owner, unit) in crate::routine::called_units(
            &parsed.statement,
            self.catalog,
            definition.creation.dialect,
            &definition.creation.schema,
            None,
        ) {
            if !owner.may_execute(&unit_owner, &unit) {
                return Err(denied());
            }
        }
        Ok(())
    }
}

fn qualified(name: &ObjectName, context: &CreationContext) -> (String, String) {
    let mut parts = name
        .0
        .iter()
        .filter_map(|part| part.as_ident())
        .map(|ident| normalize_ident(ident, context.dialect));
    let first = parts.next().unwrap_or_default();
    match parts.next() {
        Some(second) => (first, second),
        None => (context.schema.clone(), first),
    }
}

/// Every relation a statement names, excluding its own `WITH` names.
fn relations(statement: &Statement, context: &CreationContext) -> Vec<(String, String)> {
    let mut local = BTreeSet::new();
    let _ = sqlparser::ast::visit_statements(statement, |inner| {
        if let Statement::Query(query) = inner
            && let Some(with) = &query.with
        {
            for cte in &with.cte_tables {
                local.insert(normalize_ident(&cte.alias.name, context.dialect));
            }
        }
        ControlFlow::<()>::Continue(())
    });
    let mut found = Vec::new();
    let _ = visit_relations(statement, |name| {
        let (schema, object) = qualified(name, context);
        if !(name.0.len() == 1 && local.contains(&object)) {
            found.push((schema, object));
        }
        ControlFlow::<()>::Continue(())
    });
    found
}

fn sequences(statement: &Statement, context: &CreationContext) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let _ = visit_expressions(statement, |expr| {
        if let Expr::CompoundIdentifier(parts) = expr
            && let [prefix @ .., last] = parts.as_slice()
            && (last.value.eq_ignore_ascii_case("nextval")
                || last.value.eq_ignore_ascii_case("currval"))
        {
            let names: Vec<String> = prefix
                .iter()
                .map(|ident| normalize_ident(ident, context.dialect))
                .collect();
            match names.as_slice() {
                [name] => found.push((context.schema.clone(), name.clone())),
                [schema, name] => found.push((schema.clone(), name.clone())),
                _ => {}
            }
        }
        ControlFlow::<()>::Continue(())
    });
    found
}

/// Refuse `statement` unless `user` may run it with `context.schema` as the
/// current schema. Statement kinds not listed here are refused.
pub(crate) fn authorize(
    catalog: &CatalogState,
    who: Subject<'_>,
    statement: &Statement,
    context: &CreationContext,
) -> Result<(), DbError> {
    let user = who.name;
    let access = Access::of_subject(catalog, who)
        .ok_or_else(|| DbError::InsufficientPrivileges(format!("user {user} no longer exists")))?;
    // Sources need SELECT; `target`, named once among them, needs `action`.
    let data = |target: Option<(&ObjectName, Action)>| -> Result<(), DbError> {
        let resolve =
            |(schema, name): (String, String)| catalog.resolve_object_name(&schema, &name);
        let mut named: Vec<(String, String)> = relations(statement, context)
            .into_iter()
            .map(resolve)
            .collect();
        if let Some((name, action)) = target {
            let target = resolve(qualified(name, context));
            if let Some(at) = named.iter().position(|found| *found == target) {
                named.remove(at);
            }
            if let Some(object) = catalog.relation_ref(&target.0, &target.1) {
                access.require(&object, action)?;
            }
        }
        for (schema, name) in named {
            if let Some(object) = catalog.relation_ref(&schema, &name) {
                access.require(&object, Action::Select)?;
            }
        }
        for (schema, name) in sequences(statement, context).into_iter().map(resolve) {
            if let Some(object) = catalog.sequence_ref(&schema, &name) {
                access.require(&object, Action::Select)?;
            }
        }
        Ok(())
    };
    let system = |privilege: &str| {
        if access.has_system(privilege) {
            Ok(())
        } else {
            Err(DbError::InsufficientPrivileges(privilege.to_string()))
        }
    };
    let create = |name: &ObjectName, own: &str, any: &str| {
        if qualified(name, context).0 == user && access.has_system(own) {
            Ok(())
        } else {
            system(any)
        }
    };
    let own_or = |name: &ObjectName, any: &str| {
        if qualified(name, context).0 == user {
            Ok(())
        } else {
            system(any)
        }
    };
    // Reading the rows a write returns is reading: `RETURNING` needs `SELECT`
    // on the target besides the write privilege. Oracle's DML documentation
    // states that READ or SELECT is needed for the returning clause; a live
    // reference run has not yet confirmed the error it raises.
    let returning_needs_select = |returning: bool, name: &ObjectName| -> Result<(), DbError> {
        if !returning {
            return Ok(());
        }
        let (schema, table) = {
            let (schema, table) = qualified(name, context);
            catalog.resolve_object_name(&schema, &table)
        };
        match catalog.relation_ref(&schema, &table) {
            Some(object) => access.require(&object, Action::Select),
            None => Ok(()),
        }
    };
    let relation_target = |factor: &sqlparser::ast::TableFactor| match factor {
        sqlparser::ast::TableFactor::Table { name, .. } => Ok(name.clone()),
        _ => Err(DbError::InsufficientPrivileges("this DML target".into())),
    };
    match statement {
        Statement::Query(_) => data(None),
        Statement::Insert(insert) => match &insert.table {
            sqlparser::ast::TableObject::TableName(name) => {
                if insert.replace_into {
                    data(Some((name, Action::Delete)))?;
                }
                if insert.on.is_some() {
                    data(Some((name, Action::Update)))?;
                }
                data(Some((name, Action::Insert)))?;
                returning_needs_select(insert.returning.is_some(), name)
            }
            _ => Err(DbError::InsufficientPrivileges("this DML target".into())),
        },
        Statement::Update(update) => {
            let name = relation_target(&update.table.relation)?;
            data(Some((&name, Action::Update)))?;
            returning_needs_select(update.returning.is_some(), &name)
        }
        Statement::Delete(delete) => {
            let tables = match &delete.from {
                sqlparser::ast::FromTable::WithFromKeyword(tables)
                | sqlparser::ast::FromTable::WithoutKeyword(tables) => tables,
            };
            let name = relation_target(
                &tables
                    .first()
                    .ok_or_else(|| DbError::InsufficientPrivileges("this DML target".into()))?
                    .relation,
            )?;
            data(Some((&name, Action::Delete)))?;
            returning_needs_select(delete.returning.is_some(), &name)
        }
        Statement::Explain { statement, .. } => authorize(catalog, who, statement, context),
        Statement::Merge(merge) => {
            let (schema, name) = qualified(&relation_target(&merge.table)?, context);
            let (schema, name) = catalog.resolve_object_name(&schema, &name);
            if let Some(object) = catalog.relation_ref(&schema, &name) {
                for clause in &merge.clauses {
                    access.require(
                        &object,
                        match clause.action {
                            sqlparser::ast::MergeAction::Insert(_) => Action::Insert,
                            sqlparser::ast::MergeAction::Update(_) => Action::Update,
                            sqlparser::ast::MergeAction::Delete { .. } => Action::Delete,
                        },
                    )?;
                }
            }
            data(None)
        }
        Statement::CreateTable(table) => {
            create(&table.name, "CREATE TABLE", "CREATE ANY TABLE")?;
            data(Some((&table.name, Action::Insert))).or_else(|error| match error {
                // The table being created is not in the catalog yet.
                DbError::TableNotFound(_) if table.query.is_none() => Ok(()),
                other => Err(other),
            })
        }
        Statement::CreateView(view) => {
            create(&view.name, "CREATE VIEW", "CREATE ANY VIEW")?;
            for (schema, name) in relations(&Statement::Query(view.query.clone()), context) {
                let (schema, name) = catalog.resolve_object_name(&schema, &name);
                if let Some(object) = catalog.relation_ref(&schema, &name) {
                    access.require(&object, Action::Select)?;
                }
            }
            Ok(())
        }
        Statement::CreateIndex(index) => own_or(&index.table_name, "CREATE ANY INDEX"),
        Statement::CreateSequence { name, .. } => {
            create(name, "CREATE SEQUENCE", "CREATE ANY SEQUENCE")
        }
        Statement::Drop {
            object_type, names, ..
        } => {
            let any = match object_type {
                ObjectType::Table => "DROP ANY TABLE",
                ObjectType::View => "DROP ANY VIEW",
                ObjectType::Index => "DROP ANY INDEX",
                ObjectType::Sequence => "DROP ANY SEQUENCE",
                other => return Err(DbError::InsufficientPrivileges(format!("DROP {other}"))),
            };
            names.iter().try_for_each(|name| own_or(name, any))
        }
        Statement::AlterTable(alter) => own_or(&alter.name, "ALTER ANY TABLE"),
        Statement::Truncate(truncate) => truncate
            .table_names
            .iter()
            .try_for_each(|table| own_or(&table.name, "DROP ANY TABLE")),
        Statement::Analyze(analyze) => match &analyze.table_name {
            // Same rule and same refusal as DBMS_STATS.GATHER_TABLE_STATS.
            Some(name) => {
                let (schema, table) = qualified(name, context);
                if schema == user || access.has_system("ANALYZE ANY") {
                    Ok(())
                } else {
                    Err(crate::rights::statistics_denied(&schema, &table))
                }
            }
            None => system("ANALYZE ANY"),
        },
        Statement::ShowTables { .. } => Ok(()),
        // `DESCRIBE` and `SHOW COLUMNS` reveal an object's columns, `SHOW
        // CREATE` its definition: any privilege on it for the first, `SELECT`
        // for the second. An object the user cannot see does not exist for them.
        Statement::ShowColumns { show_options, .. } => {
            match show_options.show_in.as_ref().and_then(|show| show.parent_name.as_ref()) {
                Some(name) => {
                    let (schema, table) = qualified(name, context);
                    let (schema, table) = catalog.resolve_object_name(&schema, &table);
                    match catalog.relation_ref(&schema, &table) {
                        Some(object) if access.sees(&object) => Ok(()),
                        _ => Err(DbError::TableNotFound(format!("{schema}.{table}"))),
                    }
                }
                None => Ok(()),
            }
        }
        Statement::ShowCreate { obj_name, .. } => {
            let (schema, table) = qualified(obj_name, context);
            let (schema, table) = catalog.resolve_object_name(&schema, &table);
            match catalog.relation_ref(&schema, &table) {
                Some(object) => access.require(&object, Action::Select),
                None => Err(DbError::TableNotFound(format!("{schema}.{table}"))),
            }
        }
        other => Err(DbError::InsufficientPrivileges(
            crate::session::statement_kind_name(other).to_string(),
        )),
    }
}

/// [`authorize`] for the statements sqlparser cannot represent.
pub(crate) fn authorize_extension(
    catalog: &CatalogState,
    who: Subject<'_>,
    extension: &crate::parser::StatementExtension,
    sql: &str,
    context: &CreationContext,
) -> Result<(), DbError> {
    use crate::ddl::OracleDdlCommand;
    use crate::parser::StatementExtension;
    let user = who.name;
    let access = Access::of_subject(catalog, who)
        .ok_or_else(|| DbError::InsufficientPrivileges(format!("user {user} no longer exists")))?;
    let system = |privilege: &str| {
        if access.has_system(privilege) {
            Ok(())
        } else {
            Err(DbError::InsufficientPrivileges(privilege.to_string()))
        }
    };
    let own_or = |name: &ObjectName, any: &str| {
        if qualified(name, context).0 == user {
            Ok(())
        } else {
            system(any)
        }
    };
    match extension {
        StatementExtension::Ddl(command) => match command {
            OracleDdlCommand::CommentOnTable { target, .. } => {
                own_or(target, "COMMENT ANY TABLE")
            }
            OracleDdlCommand::CommentOnColumn { target, .. } => {
                // The last part names the column.
                let mut table = target.clone();
                table.0.pop();
                own_or(&table, "COMMENT ANY TABLE")
            }
            OracleDdlCommand::CreateSynonym { public: true, .. } => {
                system("CREATE PUBLIC SYNONYM")
            }
            OracleDdlCommand::CreateSynonym { name, .. } => {
                if qualified(name, context).0 == user {
                    system("CREATE SYNONYM")
                } else {
                    system("CREATE ANY SYNONYM")
                }
            }
            OracleDdlCommand::DropSynonym { public: true, .. } => system("DROP PUBLIC SYNONYM"),
            OracleDdlCommand::DropSynonym { name, .. } => own_or(name, "DROP ANY SYNONYM"),
            OracleDdlCommand::AlterSequence { name, .. } => own_or(name, "ALTER ANY SEQUENCE"),
            OracleDdlCommand::CreateProgramUnit {
                kind,
                name,
                source,
                ..
            } => {
                let (own, any, _) = program_unit_privileges(*kind);
                let schema = qualified(name, context).0;
                // The own-schema privilege covers a unit in the user's own
                // schema, and a trigger only when its table is there too.
                let own_schema = schema == user
                    && (*kind != crate::catalog::ProgramUnitKind::Trigger
                        || trigger_table_schema(catalog, source, context)? == user);
                if own_schema {
                    system(own)
                } else {
                    system(any)?;
                    // A unit runs with the rights of its owner's principal. A
                    // schema without one is the unrestricted embedded owner:
                    // a restricted creator may not hand it code to run.
                    match catalog.principal(&schema) {
                        Some(principal) if principal.kind == PrincipalKind::User => Ok(()),
                        _ => Err(DbError::Oracle {
                            code: 1918,
                            message: format!("user '{schema}' does not exist"),
                        }),
                    }
                }
            }
            OracleDdlCommand::DropProgramUnit { kind, name } => {
                own_or(name, program_unit_privileges(*kind).2)
            }
            OracleDdlCommand::AlterTable(alter) => own_or(&alter.table_name, "ALTER ANY TABLE"),
        },
        StatementExtension::InsertAll => {
            let (targets, sources) = crate::dml::insert_all_objects(sql, context.dialect)?;
            let uses = targets
                .iter()
                .map(|name| (name, Action::Insert))
                .chain(sources.iter().map(|name| (name, Action::Select)));
            for (name, action) in uses {
                let (schema, name) = qualified(name, context);
                let (schema, name) = catalog.resolve_object_name(&schema, &name);
                if let Some(object) = catalog.relation_ref(&schema, &name) {
                    access.require(&object, action)?;
                }
            }
            Ok(())
        }
    }
}

/// The schema that owns the table or view a `CREATE TRIGGER` is on, after
/// synonyms.
fn trigger_table_schema(
    catalog: &CatalogState,
    source: &str,
    context: &CreationContext,
) -> Result<String, DbError> {
    let header = crate::plsql::parse_trigger(source)?;
    let (schema, table) = match header.table.as_slice() {
        [table] => (context.schema.clone(), table.clone()),
        [schema, table] => (schema.clone(), table.clone()),
        _ => return Err(DbError::Syntax("invalid trigger table name".into())),
    };
    Ok(catalog.resolve_object_name(&schema, &table).0)
}

/// Whether statements in this dialect can carry account syntax.
pub(crate) fn account_dialect(dialect: Dialect) -> bool {
    dialect == Dialect::Oracle
}

/// The system privileges that create a program unit in the user's own schema,
/// create one anywhere, and drop one anywhere.
fn program_unit_privileges(
    kind: crate::catalog::ProgramUnitKind,
) -> (&'static str, &'static str, &'static str) {
    use crate::catalog::ProgramUnitKind as Kind;
    match kind {
        Kind::Procedure => ("CREATE PROCEDURE", "CREATE ANY PROCEDURE", "DROP ANY PROCEDURE"),
        Kind::Function => ("CREATE PROCEDURE", "CREATE ANY PROCEDURE", "DROP ANY PROCEDURE"),
        Kind::PackageSpec | Kind::PackageBody => {
            ("CREATE PROCEDURE", "CREATE ANY PROCEDURE", "DROP ANY PROCEDURE")
        }
        Kind::Trigger => ("CREATE TRIGGER", "CREATE ANY TRIGGER", "DROP ANY TRIGGER"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_privilege_tag_is_a_newer_version_not_corruption() {
        let key = grant_key(&GrantKey {
            grantee: 5,
            grantor: SYS_ID,
            privilege: Privilege::System("CREATE TABLE".into()),
        });
        assert!(decode_grant_key(&key).is_ok());
        let mut future = key.clone();
        future[17] = 99;
        let error = decode_grant_key(&future).unwrap_err();
        assert!(
            error.to_string().contains("unknown privilege tag 99, written by a newer version"),
            "{error}"
        );
        // A damaged key (too short) is still corruption.
        let error = decode_grant_key(&key[..10]).unwrap_err();
        assert!(error.to_string().contains("corrupt"), "{error}");
    }
}
