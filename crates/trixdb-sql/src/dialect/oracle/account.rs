//! Oracle account and `ALTER SESSION` grammar, which is no part of
//! the shared one. The engine executes the statements.

use trixdb_catalog::{Action, SYSTEM_PRIVILEGES};
use trixdb_core::{DbError, Password};
use trixdb_syntax::{Kw, Parser, Tk, lexer};

pub use trixdb_compiler_port::account::{AccountStatement, IsolationSetting, Item, SessionSetting};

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

/// `None` when `parser` holds none of the statements handled here.
pub fn parse(parser: &Parser<'_>) -> Option<Result<AccountStatement, DbError>> {
    let tokens = parser.tokens();
    let sql = parser.sql();
    let second = |words: &[&str]| words.iter().any(|word| tokens[1].is_word(sql, word));
    let first = tokens[0];
    let handled = match first.kw {
        Kw::Create | Kw::Drop => second(&["USER", "ROLE"]),
        Kw::Alter => second(&["USER", "SESSION"]),
        _ => first.is_word(sql, "GRANT") || first.is_word(sql, "REVOKE"),
    };
    if !handled {
        return None;
    }
    let mut words = Vec::with_capacity(tokens.len());
    let mut written = Vec::with_capacity(tokens.len());
    for token in tokens {
        if matches!(token.kind, Tk::Semicolon | Tk::End) {
            continue;
        }
        let text = match lexer::decode(sql, *token, parser.dialect()) {
            Ok(text) => text.to_string(),
            Err(error) => return Some(Err(error)),
        };
        let (word, name) = match token.kind {
            Tk::QuotedName => (Word::Quoted(text.clone()), text),
            Tk::Word => (Word::Plain(text.to_uppercase()), text),
            Tk::String | Tk::Quoting | Tk::Number => (Word::Text(text), String::new()),
            Tk::Comma => (Word::Comma, String::new()),
            Tk::Period => (Word::Dot, String::new()),
            Tk::Eq => (Word::Equals, String::new()),
            _ => (Word::Text(String::new()), String::new()),
        };
        words.push(word);
        written.push(name);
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

/// Session parameters that carry no behavior here: NLS names this engine
/// does not interpret, and tracing/tuning switches with no effect on results.
fn is_recorded_only_parameter(name: &str) -> bool {
    crate::dialect::oracle::parameters::is_display_parameter(name)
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
            } else if let Some(minutes) = trixdb_ir::zone::zone_offset(&value) {
                SessionSetting::TimeZone(minutes, None)
            } else {
                let minutes = trixdb_ir::zone::current_region_offset_minutes(&value)
                    .ok_or_else(|| DbError::UnknownTimeZone(value.to_string()))?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_grammar_keeps_the_password_as_written() {
        let parse = |sql| super::parse(&Parser::new(sql, trixdb_syntax::Dialect::Oracle).unwrap());
        let parsed = parse("CREATE USER Bob IDENTIFIED BY MixedCase")
            .unwrap()
            .unwrap();
        assert_eq!(
            parsed,
            AccountStatement::CreateUser {
                name: "BOB".into(),
                password: Some(Password::new("MixedCase".into())),
            }
        );
        assert!(parse("CREATE TABLE t (a NUMBER)").is_none());
        assert!(parse("DROP USER bob CASCADE junk").unwrap().is_err());
    }
}
