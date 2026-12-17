//! The grammar of MySQL transaction control.

use sqlparser::tokenizer::Token;
use trixdb_compiler_port::{SettingScope, TxnAction};
use trixdb_core::{DbError, IsolationLevel};

use crate::stored::lex::{Cursor, lex};

#[derive(Default)]
struct Characteristics {
    read_only: Option<bool>,
    isolation: Option<IsolationLevel>,
    consistent_snapshot: bool,
}

fn refused(what: &str) -> DbError {
    DbError::Unsupported(format!(
        "This version of MySQL doesn't yet support '{what}'"
    ))
}

fn level(cursor: &mut Cursor<'_>) -> Result<IsolationLevel, DbError> {
    if cursor.take_words(&["REPEATABLE", "READ"]) {
        Ok(IsolationLevel::RepeatableRead)
    } else if cursor.take_words(&["READ", "COMMITTED"]) {
        Ok(IsolationLevel::ReadCommitted)
    } else if cursor.take_words(&["READ", "UNCOMMITTED"]) {
        // Other sessions' uncommitted rows cannot be read here; saying so is
        // better than a level that silently never shows them.
        Err(refused("ISOLATION LEVEL READ UNCOMMITTED"))
    } else if cursor.take_word("SERIALIZABLE") {
        // It makes every plain read take shared row locks.
        Err(refused("ISOLATION LEVEL SERIALIZABLE"))
    } else {
        Err(cursor.error())
    }
}

fn characteristics(cursor: &mut Cursor<'_>, start: bool) -> Result<Characteristics, DbError> {
    let mut found = Characteristics::default();
    loop {
        if cursor.take_words(&["READ", "ONLY"]) && found.read_only.is_none() {
            found.read_only = Some(true);
        } else if cursor.take_words(&["READ", "WRITE"]) && found.read_only.is_none() {
            found.read_only = Some(false);
        } else if start && cursor.take_words(&["WITH", "CONSISTENT", "SNAPSHOT"]) {
            found.consistent_snapshot = true;
        } else if !start && found.isolation.is_none() && cursor.take_words(&["ISOLATION", "LEVEL"])
        {
            found.isolation = Some(level(cursor)?);
        } else {
            return Err(cursor.error());
        }
        if !cursor.take(&Token::Comma) {
            return Ok(found);
        }
    }
}

/// `[WORK] [AND [NO] CHAIN] [[NO] RELEASE]`.
fn completion(cursor: &mut Cursor<'_>, commit: bool) -> Result<TxnAction, DbError> {
    cursor.take_word("WORK");
    let chain = if cursor.take_word("AND") {
        let chain = !cursor.take_word("NO");
        cursor.expect_word("CHAIN")?;
        chain
    } else {
        false
    };
    let release = if cursor.take_word("NO") {
        cursor.expect_word("RELEASE")?;
        false
    } else {
        // A connection cannot go on with a new transaction and end.
        !chain && cursor.take_word("RELEASE")
    };
    Ok(match (chain, release) {
        (true, _) => TxnAction::Chain { commit },
        (_, true) => TxnAction::Release { commit },
        _ if commit => TxnAction::Commit,
        _ => TxnAction::Rollback,
    })
}

/// The transaction statement `sql` is, if it is one.
pub fn parse(sql: &str) -> Result<Option<TxnAction>, DbError> {
    let word: String = sql
        .chars()
        .take_while(char::is_ascii_alphabetic)
        .collect::<String>()
        .to_ascii_uppercase();
    if !matches!(
        word.as_str(),
        "BEGIN" | "START" | "COMMIT" | "ROLLBACK" | "SAVEPOINT" | "RELEASE" | "SET" | "XA"
    ) {
        return Ok(None);
    }
    let lexemes = lex(sql, trixdb_core::SqlModes::DEFAULT)?;
    let mut cursor = Cursor::new(sql, &lexemes);
    cursor.at += 1;
    let action = match word.as_str() {
        "XA" => return Err(refused("XA")),
        "BEGIN" | "START" => {
            let mut found = Characteristics::default();
            if word == "BEGIN" {
                cursor.take_word("WORK");
            } else {
                cursor.expect_word("TRANSACTION")?;
                if !cursor.done() && cursor.peek() != Some(&Token::SemiColon) {
                    found = characteristics(&mut cursor, true)?;
                }
            }
            TxnAction::Begin {
                read_only: found.read_only,
                isolation: None,
                consistent_snapshot: found.consistent_snapshot,
            }
        }
        "COMMIT" => completion(&mut cursor, true)?,
        "ROLLBACK" => {
            let work = cursor.take_word("WORK");
            if cursor.take_word("TO") {
                cursor.take_word("SAVEPOINT");
                TxnAction::RollbackToSavepoint(cursor.name()?)
            } else {
                cursor.at -= usize::from(work);
                completion(&mut cursor, false)?
            }
        }
        "SAVEPOINT" => TxnAction::Savepoint(cursor.name()?),
        "RELEASE" => {
            cursor.expect_word("SAVEPOINT")?;
            TxnAction::ReleaseSavepoint(cursor.name()?)
        }
        _ => {
            let scope = if cursor.take_word("GLOBAL") {
                SettingScope::Global
            } else if cursor.take_word("SESSION") || cursor.take_word("LOCAL") {
                SettingScope::Session
            } else {
                SettingScope::NextTransaction
            };
            if !cursor.take_word("TRANSACTION") {
                return Ok(None);
            }
            let found = characteristics(&mut cursor, false)?;
            TxnAction::SetTransaction {
                scope,
                read_only: found.read_only,
                isolation: found.isolation,
            }
        }
    };
    cursor.take(&Token::SemiColon);
    if !cursor.done() {
        return Err(cursor.error());
    }
    Ok(Some(action))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completion_forms() {
        let parsed = |sql| parse(sql).unwrap().unwrap();
        assert_eq!(
            parsed("COMMIT WORK AND NO CHAIN NO RELEASE"),
            TxnAction::Commit
        );
        assert_eq!(
            parsed("ROLLBACK AND CHAIN"),
            TxnAction::Chain { commit: false }
        );
        assert_eq!(
            parsed("COMMIT RELEASE;"),
            TxnAction::Release { commit: true }
        );
        assert_eq!(
            parsed("ROLLBACK WORK TO SAVEPOINT a"),
            TxnAction::RollbackToSavepoint("a".into())
        );
        for wrong in [
            "COMMIT AND CHAIN RELEASE",
            "START TRANSACTION READ ONLY, READ WRITE",
            "SET TRANSACTION ISOLATION LEVEL NOPE",
            "BEGIN TRANSACTION",
        ] {
            assert!(matches!(parse(wrong), Err(DbError::Syntax(_))), "{wrong}");
        }
        assert!(parse("SET autocommit = 0").unwrap().is_none());
    }
}
