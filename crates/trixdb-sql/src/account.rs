//! `CREATE USER`, `CREATE ROLE`, `GRANT`, `REVOKE` and `ALTER SESSION`.
//!
//! sqlparser reads only fragments of these in the Oracle dialect, so they are
//! parsed here from its token stream into their own syntax tree and executed
//! against the catalog.

use sqlparser::ast::{Ident, ObjectName, ObjectNamePart, ObjectType};
use sqlparser::dialect::OracleDialect;
use sqlparser::tokenizer::{Token, Tokenizer};
use trixdb_core::DbError;
use trixdb_storage::Transaction;

use crate::catalog::CatalogState;
use crate::password::{Password, PasswordVerifiers, encode_verifiers, password_key};
use crate::security::{
    Access, Action, GrantKey, META_GRANT, ObjectClass, ObjectRef, Principal, PrincipalKind,
    Privilege, SYS_ID, Subject, SYSTEM_PRIVILEGES, decode_grant_key, encode_principal, grant_key,
    principal_key,
};
use trixdb_core::Dialect;
use crate::SessionConfig;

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
    DropUser { name: String, cascade: bool },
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
    /// parser, so it cannot be written in SQL text: only
    /// [`crate::Engine::ensure_bootstrap_admin`] builds it, for the owner.
    BootstrapAdmin { name: String, password: Password },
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
    /// A recorded-only parameter: see `SessionConfig::session_params`.
    Param(String, String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IsolationSetting {
    ReadCommitted,
    Serializable,
}

#[derive(Debug, Clone, PartialEq)]
enum Word {
    Plain(String),
    Quoted(String),
    Text(String),
    Comma,
    Dot,
    Equals,
}

struct Cursor {
    words: Vec<Word>,
    /// Each name as written, which a password must keep.
    written: Vec<String>,
    at: usize,
}

impl Cursor {
    fn peek(&self) -> Option<&Word> {
        self.words.get(self.at)
    }

    fn next(&mut self) -> Option<Word> {
        let word = self.words.get(self.at).cloned();
        self.at += 1;
        word
    }

    /// Consume the keyword `expected` if it is next.
    fn eat(&mut self, expected: &str) -> bool {
        let found = matches!(self.peek(), Some(Word::Plain(word)) if word == expected);
        self.at += usize::from(found);
        found
    }

    fn eat_all(&mut self, expected: &[&str]) -> bool {
        let start = self.at;
        if expected.iter().all(|word| self.eat(word)) {
            return true;
        }
        self.at = start;
        false
    }

    fn eat_word(&mut self, expected: &Word) -> bool {
        let found = self.peek() == Some(expected);
        self.at += usize::from(found);
        found
    }

    fn expect(&mut self, expected: &str) -> Result<(), DbError> {
        if self.eat(expected) {
            Ok(())
        } else {
            Err(syntax(format!("expected {expected}")))
        }
    }

    fn password(&mut self) -> Result<Password, DbError> {
        let written = self.written.get(self.at).cloned();
        match (self.next(), written) {
            (Some(Word::Plain(_) | Word::Quoted(_)), Some(text)) if !text.is_empty() => {
                Ok(Password::new(text))
            }
            _ => Err(syntax("expected a password")),
        }
    }

    fn name(&mut self) -> Result<String, DbError> {
        match self.next() {
            Some(Word::Plain(name) | Word::Quoted(name)) => Ok(name),
            _ => Err(syntax("expected a name")),
        }
    }

    fn names(&mut self) -> Result<Vec<String>, DbError> {
        let mut names = vec![self.name()?];
        while self.eat_word(&Word::Comma) {
            names.push(self.name()?);
        }
        Ok(names)
    }

    fn end(&self) -> Result<(), DbError> {
        if self.at >= self.words.len() {
            Ok(())
        } else {
            Err(syntax("unexpected text after the statement"))
        }
    }
}

fn syntax(message: impl std::fmt::Display) -> DbError {
    DbError::Syntax(message.to_string())
}

/// `None` when `sql` is not one of the statements handled here.
pub(crate) fn parse(sql: &str) -> Option<Result<AccountStatement, DbError>> {
    // Cheap rejection before tokenizing every ordinary statement.
    let head = sql.trim_start();
    let first = head
        .split(|c: char| !c.is_ascii_alphabetic())
        .next()
        .unwrap_or_default();
    if !["CREATE", "DROP", "GRANT", "REVOKE", "ALTER"]
        .iter()
        .any(|keyword| first.eq_ignore_ascii_case(keyword))
        && !head.starts_with("--")
        && !head.starts_with("/*")
    {
        return None;
    }
    let tokens = Tokenizer::new(&OracleDialect {}, sql).tokenize().ok()?;
    let mut words = Vec::new();
    let mut written = Vec::new();
    for token in tokens {
        if matches!(
            token,
            Token::Whitespace(_) | Token::SemiColon | Token::EOF
        ) {
            continue;
        }
        written.push(match &token {
            Token::Word(word) => word.value.clone(),
            _ => String::new(),
        });
        words.push(match token {
            Token::Word(word) if word.quote_style.is_some() => Word::Quoted(word.value),
            Token::Word(word) => Word::Plain(word.value.to_uppercase()),
            Token::SingleQuotedString(text) => Word::Text(text),
            Token::Number(number, _) => Word::Text(number),
            Token::Comma => Word::Comma,
            Token::Period => Word::Dot,
            Token::Eq => Word::Equals,
            _ => Word::Text(String::new()),
        });
    }
    let mut cursor = Cursor {
        words,
        written,
        at: 0,
    };
    let statement = if cursor.eat_all(&["CREATE", "USER"]) {
        create_user(&mut cursor)
    } else if cursor.eat_all(&["ALTER", "USER"]) {
        alter_user(&mut cursor)
    } else if cursor.eat_all(&["CREATE", "ROLE"]) {
        cursor.name().map(AccountStatement::CreateRole)
    } else if cursor.eat_all(&["DROP", "USER"]) {
        cursor.name().map(|name| AccountStatement::DropUser {
            name,
            cascade: cursor.eat("CASCADE"),
        })
    } else if cursor.eat_all(&["DROP", "ROLE"]) {
        cursor.name().map(AccountStatement::DropRole)
    } else if cursor.eat("GRANT") {
        grant(&mut cursor, false)
    } else if cursor.eat("REVOKE") {
        grant(&mut cursor, true)
    } else if cursor.eat_all(&["ALTER", "SESSION"]) {
        alter_session(&mut cursor)
    } else {
        return None;
    };
    Some(statement.and_then(|statement| cursor.end().map(|()| statement)))
}

fn create_user(cursor: &mut Cursor) -> Result<AccountStatement, DbError> {
    let name = cursor.name()?;
    let password = if cursor.eat_all(&["IDENTIFIED", "BY"]) {
        Some(cursor.password()?)
    } else {
        cursor.eat_all(&["NO", "AUTHENTICATION"]);
        None
    };
    Ok(AccountStatement::CreateUser { name, password })
}

fn alter_user(cursor: &mut Cursor) -> Result<AccountStatement, DbError> {
    let name = cursor.name()?;
    cursor.expect("IDENTIFIED")?;
    cursor.expect("BY")?;
    let password = cursor.password()?;
    Ok(AccountStatement::AlterUser { name, password })
}

fn grant(cursor: &mut Cursor, revoke: bool) -> Result<AccountStatement, DbError> {
    let end = if revoke { "FROM" } else { "TO" };
    // Each item is one or more words; `ON`, `TO` or `FROM` ends the list.
    let mut items: Vec<Vec<Word>> = vec![Vec::new()];
    loop {
        match cursor.peek() {
            Some(Word::Plain(word)) if word == "ON" || word == end => break,
            Some(Word::Comma) => items.push(Vec::new()),
            Some(Word::Plain(_) | Word::Quoted(_)) => {
                items
                    .last_mut()
                    .expect("never empty")
                    .push(cursor.peek().expect("peeked").clone());
            }
            _ => return Err(syntax(format!("expected {end}"))),
        }
        cursor.at += 1;
    }
    let text = |item: &[Word]| {
        item.iter()
            .map(|word| match word {
                Word::Plain(word) | Word::Quoted(word) => word.as_str(),
                _ => "",
            })
            .collect::<Vec<_>>()
            .join(" ")
    };
    if cursor.eat("ON") {
        // EXECUTE is the one object privilege of a program unit.
        if items.len() == 1 && text(&items[0]) == "EXECUTE" {
            let mut schema = None;
            let mut object = cursor.name()?;
            if cursor.eat_word(&Word::Dot) {
                schema = Some(std::mem::replace(&mut object, cursor.name()?));
            }
            cursor.expect(end)?;
            let grantees = cursor.names()?;
            return Ok(if revoke {
                AccountStatement::RevokeExecute {
                    schema,
                    object,
                    grantees,
                }
            } else {
                AccountStatement::GrantExecute {
                    schema,
                    object,
                    grantees,
                    option: cursor.eat_all(&["WITH", "GRANT", "OPTION"]),
                }
            });
        }
        let mut actions = Vec::new();
        for item in &items {
            match text(item).as_str() {
                "ALL" | "ALL PRIVILEGES" => actions.extend(Action::ALL),
                name => actions.push(
                    *Action::ALL
                        .iter()
                        .find(|action| action.name() == name)
                        .ok_or_else(|| {
                            DbError::Unsupported(format!("object privilege `{name}`"))
                        })?,
                ),
            }
        }
        let mut schema = None;
        let mut object = cursor.name()?;
        if cursor.eat_word(&Word::Dot) {
            schema = Some(std::mem::replace(&mut object, cursor.name()?));
        }
        cursor.expect(end)?;
        let grantees = cursor.names()?;
        return Ok(if revoke {
            AccountStatement::RevokeObject {
                actions,
                schema,
                object,
                grantees,
            }
        } else {
            AccountStatement::GrantObject {
                actions,
                schema,
                object,
                grantees,
                option: cursor.eat_all(&["WITH", "GRANT", "OPTION"]),
            }
        });
    }
    cursor.expect(end)?;
    let items = items
        .iter()
        .map(|item| {
            let name = text(item);
            if SYSTEM_PRIVILEGES.contains(&name.as_str()) {
                Ok(Item::System(name))
            } else if item.len() == 1 {
                Ok(Item::Role(name))
            } else {
                Err(DbError::Unsupported(format!("system privilege `{name}`")))
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    let grantees = cursor.names()?;
    Ok(if revoke {
        AccountStatement::Revoke { items, grantees }
    } else {
        AccountStatement::Grant {
            items,
            grantees,
            option: cursor.eat_all(&["WITH", "ADMIN", "OPTION"]),
        }
    })
}

/// `+HH:MM` or `-HH:MM` as minutes east of UTC.
pub(crate) fn zone_offset(text: &str) -> Option<i16> {
    let (sign, rest) = match text.as_bytes().first()? {
        b'+' => (1, &text[1..]),
        b'-' => (-1, &text[1..]),
        _ => return None,
    };
    let (hours, minutes) = rest.split_once(':')?;
    let hours: i16 = hours.parse().ok()?;
    let minutes: i16 = minutes.parse().ok()?;
    ((0..=14).contains(&hours) && (0..60).contains(&minutes))
        .then(|| sign * (hours * 60 + minutes))
}

/// Session parameters that carry no behavior here: NLS names this engine
/// does not interpret, and tracing/tuning switches with no effect on results.
fn is_recorded_only_parameter(name: &str) -> bool {
    name.starts_with("NLS_")
        || matches!(
            name,
            "SQL_TRACE"
                | "STATISTICS_LEVEL"
                | "OPTIMIZER_MODE"
                | "CURSOR_SHARING"
                | "TRACEFILE_IDENTIFIER"
                | "TIMED_STATISTICS"
                | "RECYCLEBIN"
                | "PLSQL_WARNINGS"
                | "PLSQL_OPTIMIZE_LEVEL"
                | "SKIP_UNUSABLE_INDEXES"
        )
}

fn alter_session(cursor: &mut Cursor) -> Result<AccountStatement, DbError> {
    cursor.expect("SET")?;
    let parameter = cursor.name()?;
    if !cursor.eat_word(&Word::Equals) {
        return Err(syntax("expected `=`"));
    }
    let mut values = Vec::new();
    while let Some(word) = cursor.next() {
        match word {
            Word::Plain(value) | Word::Quoted(value) | Word::Text(value) => values.push(value),
            _ => return Err(syntax("invalid session parameter value")),
        }
    }
    let value = values.join(" ");
    let single = || {
        if values.len() == 1 {
            Ok(values[0].clone())
        } else {
            Err(syntax(format!("{parameter} takes one value")))
        }
    };
    let setting = match parameter.as_str() {
        "CURRENT_SCHEMA" => SessionSetting::CurrentSchema(single()?),
        "NLS_DATE_FORMAT" => SessionSetting::DateFormat(single()?),
        "NLS_TIMESTAMP_FORMAT" => SessionSetting::TimestampFormat(single()?),
        "TIME_ZONE" => {
            if value == "UTC" {
                SessionSetting::TimeZone(0, None)
            } else if let Some(minutes) = zone_offset(&value) {
                SessionSetting::TimeZone(minutes, None)
            } else {
                let now = chrono::Utc::now().timestamp_micros();
                let minutes =
                    crate::config::region_offset_minutes(&value, now).ok_or_else(|| {
                        DbError::Oracle {
                            code: 1882,
                            message: "timezone region not found".into(),
                        }
                    })?;
                SessionSetting::TimeZone(minutes, Some(value.clone()))
            }
        }
        "ISOLATION_LEVEL" => SessionSetting::Isolation(match value.to_uppercase().as_str() {
            "READ COMMITTED" => IsolationSetting::ReadCommitted,
            "SERIALIZABLE" => IsolationSetting::Serializable,
            _ => return Err(syntax(format!("invalid isolation level `{value}`"))),
        }),
        other if is_recorded_only_parameter(other) => {
            SessionSetting::Param(other.to_string(), value.clone())
        }
        other => {
            return Err(DbError::Unsupported(format!(
                "ALTER SESSION SET {other} is not supported"
            )));
        }
    };
    Ok(AccountStatement::AlterSession(setting))
}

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
            Some(access) if !allowed(access) => Err(DbError::InsufficientPrivileges(
                "account statement".into(),
            )),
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
    let option = option || txn.get(0, &key)?.is_some_and(|v| v.first() == Some(&1));
    txn.put(0, key, vec![u8::from(option)]);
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
    config: &SessionConfig,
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
    .ok_or_else(|| DbError::Oracle {
        code: 4042,
        message: format!("procedure, function, package, or package body {schema}.{object} does not exist"),
    })
}

fn grant_target(
    catalog: &CatalogState,
    config: &SessionConfig,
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
pub(crate) fn apply(
    txn: &mut Transaction,
    catalog: &CatalogState,
    config: &SessionConfig,
    subject: Option<Subject<'_>>,
    statement: &AccountStatement,
) -> Result<Vec<u64>, DbError> {
    let issuer = Issuer {
        access: match subject {
            Some(who) => Some(Access::of_subject(catalog, who).ok_or_else(|| {
                DbError::InsufficientPrivileges(format!("user {} no longer exists", who.name))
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
            stage_user(txn, name, password.as_ref())?;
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
            issuer.require(|access| {
                access.id() == principal.id || access.has_system("ALTER USER")
            })?;
            put_password(txn, principal.id, password)?;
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
            let partitions = drop_owned_objects(txn, catalog, config, name, *cascade)?;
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

fn drop_owned_objects(
    txn: &mut Transaction,
    catalog: &CatalogState,
    config: &SessionConfig,
    owner: &str,
    cascade: bool,
) -> Result<Vec<u64>, DbError> {
    let name = |schema: &str, object: &str| {
        ObjectName(vec![
            ObjectNamePart::Identifier(Ident::with_quote('"', schema)),
            ObjectNamePart::Identifier(Ident::with_quote('"', object)),
        ])
    };
    let owned = [
        (
            ObjectType::View,
            catalog
                .views()
                .filter(|view| view.schema == owner)
                .map(|view| name(owner, &view.name))
                .collect::<Vec<_>>(),
        ),
        (
            ObjectType::Table,
            catalog
                .tables()
                .filter(|table| table.schema == owner)
                .map(|table| name(owner, &table.name))
                .collect(),
        ),
        (
            ObjectType::Sequence,
            catalog
                .sequences_list()
                .filter(|sequence| sequence.schema == owner)
                .map(|sequence| name(owner, &sequence.name))
                .collect(),
        ),
    ];
    let units: Vec<_> = catalog
        .program_units()
        .filter(|unit| unit.schema == owner)
        .cloned()
        .collect();
    if !cascade && (owned.iter().any(|(_, names)| !names.is_empty()) || !units.is_empty()) {
        return Err(DbError::Constraint(format!(
            "CASCADE must be specified to drop user {owner}"
        )));
    }
    // Stored units go with their owner: left behind, they would run
    // unrestricted once the owner has no principal record any more.
    for unit in &units {
        crate::catalog::delete_program_unit(txn, &unit.schema, unit.kind, &unit.name);
        crate::security::purge_execute_grants(txn, &unit.schema, &unit.name)?;
    }
    let mut partitions = Vec::new();
    for (object_type, names) in owned {
        let dropped = crate::ddl::drop_object(
            txn,
            catalog,
            &SessionConfig {
                dialect: Dialect::Oracle,
                ..config.clone()
            },
            &object_type,
            false,
            &names,
            true,
        )?;
        partitions.extend(
            dropped
                .iter()
                .flat_map(|object| object.physical_partitions.iter().copied()),
        );
    }
    Ok(partitions)
}
