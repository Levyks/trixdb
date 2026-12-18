//! Persisted principal and grant records and their binary codecs (T3, T5).
//!
//! Authorization logic (`Access`, `authorize`) remains in the engine layer;
//! `trixdb-catalog` owns only the immutable data model and storage codecs.

use trixdb_core::DbError;

/// Catalog tags for principal and grant records in partition zero.
pub const META_PRINCIPAL: u8 = 0x1C;
pub const META_GRANT: u8 = 0x1D;

/// Every user holds what is granted to `PUBLIC`.
pub const PUBLIC_ID: u64 = 0;
/// The unrestricted embedded owner, recorded as the grantor of its grants.
pub const SYS_ID: u64 = u64::MAX;
/// Predefined roles. They have no catalog record and cannot be dropped.
pub const DBA_ID: u64 = u64::MAX - 1;
pub const CONNECT_ID: u64 = u64::MAX - 2;
pub const RESOURCE_ID: u64 = u64::MAX - 3;
pub const BUILTIN_ROLES: [(&str, u64); 3] = [
    ("DBA", DBA_ID),
    ("CONNECT", CONNECT_ID),
    ("RESOURCE", RESOURCE_ID),
];

/// Look up a built-in role id by canonical uppercase name.
pub fn builtin_role_id(name: &str) -> Option<u64> {
    BUILTIN_ROLES
        .iter()
        .find(|(role, _)| *role == name)
        .map(|(_, id)| *id)
}

/// System privileges that can be granted.
pub const SYSTEM_PRIVILEGES: &[&str] = &[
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
    "CREATE ANY TYPE",
    "CREATE ANY VIEW",
    "CREATE PROCEDURE",
    "CREATE PUBLIC SYNONYM",
    "CREATE ROLE",
    "CREATE SEQUENCE",
    "CREATE SESSION",
    "CREATE SYNONYM",
    "CREATE TABLE",
    "CREATE TRIGGER",
    "CREATE TYPE",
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
    "DROP ANY TYPE",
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
    /// Advances each time the user or role is altered (0 = written before
    /// versions).
    pub definition_version: u64,
}

/// A relation or sequence as privileges see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectRef {
    pub class: ObjectClass,
    pub id: u32,
    pub owner: String,
    pub name: String,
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
    pub const ALL: [Action; 4] = [
        Action::Select,
        Action::Insert,
        Action::Update,
        Action::Delete,
    ];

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
    /// `EXECUTE` on a stored program unit (procedure, function or package).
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

pub fn principal_key(name: &str) -> Vec<u8> {
    let mut key = vec![META_PRINCIPAL];
    key.extend_from_slice(name.as_bytes());
    key
}

pub fn encode_principal(principal: Principal) -> Vec<u8> {
    let mut value = vec![match principal.kind {
        PrincipalKind::User => 1,
        PrincipalKind::Role => 2,
    }];
    value.extend_from_slice(&principal.id.to_be_bytes());
    value.extend_from_slice(&principal.definition_version.to_be_bytes());
    value
}

pub fn decode_principal(value: &[u8]) -> Result<Principal, DbError> {
    let corrupt = || DbError::Storage("corrupt principal catalog entry".into());
    let (&tag, id) = value.split_first().ok_or_else(corrupt)?;
    let kind = match tag {
        1 => PrincipalKind::User,
        2 => PrincipalKind::Role,
        _ => return Err(corrupt()),
    };
    let (id, rest) = id.split_first_chunk::<8>().ok_or_else(corrupt)?;
    let definition_version = match rest.len() {
        0 => 0,
        _ => u64::from_be_bytes(rest.try_into().map_err(|_| corrupt())?),
    };
    Ok(Principal {
        id: u64::from_be_bytes(*id),
        kind,
        definition_version,
    })
}

pub fn grant_key(grant: &GrantKey) -> Vec<u8> {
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

/// Grant values are `[option u8][version u64 BE]`; a value written before
/// versions is the option byte alone.
pub fn encode_grant_value(option: bool, version: u64) -> Vec<u8> {
    let mut value = vec![u8::from(option)];
    value.extend_from_slice(&version.to_be_bytes());
    value
}

pub fn decode_grant_value(value: &[u8]) -> Result<(bool, u64), DbError> {
    let corrupt = || DbError::Storage("corrupt grant catalog entry".into());
    let (&option, rest) = value.split_first().ok_or_else(corrupt)?;
    let version = match rest.len() {
        0 => 0,
        _ => u64::from_be_bytes(rest.try_into().map_err(|_| corrupt())?),
    };
    Ok((option == 1, version))
}

pub fn decode_grant_key(key: &[u8]) -> Result<GrantKey, DbError> {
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
            let split = rest
                .iter()
                .position(|byte| *byte == 0)
                .ok_or_else(corrupt)?;
            Privilege::Execute {
                owner: String::from_utf8(rest[..split].to_vec()).map_err(|_| corrupt())?,
                name: String::from_utf8(rest[split + 1..].to_vec()).map_err(|_| corrupt())?,
            }
        }
        tag => {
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
