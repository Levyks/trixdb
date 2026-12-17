//! Parser-free account, grant and session-setting command types.

use trixdb_catalog::Action;
use trixdb_core::Password;

#[derive(Debug, Clone, PartialEq)]
pub enum AccountStatement {
    CreateUser {
        name: String,
        /// Without one the user cannot log in over the wire.
        password: Option<Password>,
    },
    AlterUser {
        name: String,
        password: Password,
    },
    DropUser {
        name: String,
        cascade: bool,
    },
    CreateRole(String),
    DropRole(String),
    /// System privileges and roles.
    Grant {
        items: Vec<Item>,
        grantees: Vec<String>,
        option: bool,
    },
    Revoke {
        items: Vec<Item>,
        grantees: Vec<String>,
    },
    GrantObject {
        actions: Vec<Action>,
        schema: Option<String>,
        object: String,
        grantees: Vec<String>,
        option: bool,
    },
    RevokeObject {
        actions: Vec<Action>,
        schema: Option<String>,
        object: String,
        grantees: Vec<String>,
    },
    /// `GRANT EXECUTE ON [schema.]unit TO ...` for a procedure, function or
    /// package.
    GrantExecute {
        schema: Option<String>,
        object: String,
        grantees: Vec<String>,
        option: bool,
    },
    RevokeExecute {
        schema: Option<String>,
        object: String,
        grantees: Vec<String>,
    },
    AlterSession(SessionSetting),
    /// Create the user `name` with `password` and the `DBA` role in one
    /// catalog transaction, unless it already exists. Never produced by the
    /// parser, so it cannot be written in SQL text: only the engine's
    /// bootstrap builds it, for the owner.
    BootstrapAdmin {
        name: String,
        password: Password,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    System(String),
    Role(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum SessionSetting {
    CurrentSchema(String),
    DateFormat(String),
    TimestampFormat(String),
    /// Minutes east of UTC.
    TimeZone(i16, Option<String>),
    Isolation(IsolationSetting),
    /// A recorded-only parameter validated by the display registry.
    Param(String, String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IsolationSetting {
    ReadCommitted,
    Serializable,
}
