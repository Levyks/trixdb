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

fn level(cursor: &mut Cursor<'_>) -> Result<IsolationLevel, DbError> {
    if cursor.take_words(&["REPEATABLE", "READ"]) {
        Ok(IsolationLevel::RepeatableRead)
    } else if cursor.take_words(&["READ", "COMMITTED"]) {
        Ok(IsolationLevel::ReadCommitted)
    } else if cursor.take_words(&["READ", "UNCOMMITTED"]) {
        Err(DbError::Unsupported(
            "READ UNCOMMITTED isolation is not supported".into(),
        ))
    } else if cursor.take_word("SERIALIZABLE") {
        Err(DbError::Unsupported(
            "SERIALIZABLE isolation is not supported".into(),
        ))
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

/// One valid XA statement's syntax is consumed before reporting the engine's
/// XA resource-manager condition, so malformed syntax still reports 1064.
fn xa_xid(cursor: &mut Cursor<'_>) -> Result<(), DbError> {
    match cursor.peek() {
        Some(Token::SingleQuotedString(_) | Token::DoubleQuotedString(_)) => {
            cursor.string()?;
        }
        Some(Token::HexStringLiteral(_)) => cursor.at += 1,
        _ => return Err(cursor.error()),
    }
    if cursor.take(&Token::Comma) {
        match cursor.peek() {
            Some(Token::SingleQuotedString(_) | Token::DoubleQuotedString(_)) => {
                cursor.string()?;
            }
            Some(Token::HexStringLiteral(_)) => cursor.at += 1,
            _ => return Err(cursor.error()),
        }
        if cursor.take(&Token::Comma) {
            match cursor.peek() {
                Some(Token::Number(_, _)) => cursor.at += 1,
                Some(Token::Minus) => {
                    cursor.at += 1;
                    match cursor.peek() {
                        Some(Token::Number(_, _)) => cursor.at += 1,
                        _ => return Err(cursor.error()),
                    }
                }
                _ => return Err(cursor.error()),
            }
        }
    }
    Ok(())
}

fn xa_finish(cursor: &mut Cursor<'_>) -> Result<(), DbError> {
    cursor.take(&Token::SemiColon);
    if cursor.done() {
        Ok(())
    } else {
        Err(cursor.error())
    }
}

fn xa_nota() -> DbError {
    DbError::Mysql {
        code: 1397,
        message: "XAER_NOTA: Unknown XID".into(),
    }
}

fn xa_rmfail() -> DbError {
    DbError::Mysql {
        code: 1399,
        message:
            "XAER_RMFAIL: The command cannot be executed when global transaction is in the  NON-EXISTING state"
                .into(),
    }
}

/// Parse a MySQL XA statement. The engine has no distributed resource manager,
/// so no XID exists: COMMIT/ROLLBACK of an unknown XID is XAER_NOTA (1397), and
/// the state-dependent END/PREPARE and unsupported RM operations are XAER_RMFAIL
/// (1399), as the reference reports for a non-existing global transaction.
fn parse_xa(cursor: &mut Cursor<'_>) -> Result<Option<TxnAction>, DbError> {
    let action = cursor.word_at(0).ok_or_else(|| cursor.error())?;
    cursor.at += 1;
    match action.as_str() {
        "START" | "BEGIN" => {
            xa_xid(cursor)?;
            if !cursor.take_word("JOIN") {
                cursor.take_word("RESUME");
            }
            xa_finish(cursor)?;
            Err(xa_rmfail())
        }
        "END" => {
            xa_xid(cursor)?;
            if cursor.take_word("SUSPEND") && cursor.take_word("FOR") {
                cursor.expect_word("MIGRATE")?;
            }
            xa_finish(cursor)?;
            Err(xa_rmfail())
        }
        "PREPARE" => {
            xa_xid(cursor)?;
            xa_finish(cursor)?;
            Err(xa_rmfail())
        }
        "COMMIT" => {
            xa_xid(cursor)?;
            cursor.take_words(&["ONE", "PHASE"]);
            xa_finish(cursor)?;
            Err(xa_nota())
        }
        "ROLLBACK" => {
            xa_xid(cursor)?;
            xa_finish(cursor)?;
            Err(xa_nota())
        }
        "RECOVER" => {
            if cursor.take_word("CONVERT") {
                cursor.expect_word("XID")?;
            }
            xa_finish(cursor)?;
            Err(xa_rmfail())
        }
        _ => Err(cursor.error()),
    }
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
    if word == "XA" {
        return parse_xa(&mut cursor);
    }
    let action = match word.as_str() {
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
