//! The MySQL statements the shared tree has no node for, read from their
//! tokens.

use trixdb_catalog::ProgramUnitKind;
use trixdb_compiler_port::account::AccountStatement;
use trixdb_syntax::Tk;
use trixdb_core::{DbError, SqlModes};

use crate::dialect::mysql::dictionary::ShowCommand;
use crate::dialect::mysql::stored::lex::{Cursor, lex};
use crate::dialect::mysql::stored::{self, Characteristics, Definition};

#[derive(Debug, Clone)]
pub enum MysqlCommand {
    /// `CREATE PROCEDURE | FUNCTION | TRIGGER | EVENT`.
    CreateUnit(std::sync::Arc<Definition>),
    AlterEvent(std::sync::Arc<Definition>),
    AlterRoutine {
        kind: ProgramUnitKind,
        name: Vec<String>,
        change: Characteristics,
    },
    DropUnit {
        kind: ProgramUnitKind,
        if_exists: bool,
        name: Vec<String>,
    },
    /// `SHOW CREATE PROCEDURE | FUNCTION | TRIGGER | EVENT`.
    ShowCreateUnit {
        kind: ProgramUnitKind,
        name: Vec<String>,
    },
    /// Other MySQL SHOW forms outside the shared tree.
    Show(ShowCommand),
    /// `CREATE ROLE` and `DROP ROLE`.
    Role(AccountStatement),
}

impl MysqlCommand {
    /// Whether it returns rows and changes nothing.
    pub fn is_query(&self) -> bool {
        matches!(self, Self::ShowCreateUnit { .. } | Self::Show(_))
    }

    /// The statement family, for refusals that name it.
    pub fn family(&self) -> &'static str {
        match self {
            Self::CreateUnit(_) => "CREATE",
            Self::AlterEvent(_) | Self::AlterRoutine { .. } => "ALTER",
            Self::DropUnit { .. } => "DROP",
            Self::Role(_) => "account",
            Self::ShowCreateUnit { .. } | Self::Show(_) => "SHOW",
        }
    }
}

pub(crate) fn unit_kind(word: Option<&str>) -> Option<ProgramUnitKind> {
    Some(match word? {
        "PROCEDURE" => ProgramUnitKind::Procedure,
        "FUNCTION" => ProgramUnitKind::Function,
        "TRIGGER" => ProgramUnitKind::Trigger,
        "EVENT" => ProgramUnitKind::Event,
        _ => return None,
    })
}

/// The command `sql` is, if it is one of these.
pub fn parse(sql: &str, modes: SqlModes) -> Result<Option<MysqlCommand>, DbError> {
    let word: String = sql
        .chars()
        .take_while(char::is_ascii_alphabetic)
        .collect::<String>()
        .to_ascii_uppercase();
    if !matches!(word.as_str(), "CREATE" | "ALTER" | "DROP") {
        return Ok(None);
    }
    let lexemes = lex(sql, modes)?;
    let mut cursor = Cursor::new(sql, &lexemes, modes);
    cursor.at += 1;
    let finished = |cursor: &mut Cursor<'_>| {
        cursor.take(Tk::Semicolon);
        if cursor.done() {
            Ok(())
        } else {
            Err(cursor.error())
        }
    };
    if word != "ALTER" && cursor.take_words(&["ROLE"]) {
        let role = cursor.name()?.to_lowercase();
        finished(&mut cursor)?;
        return Ok(Some(MysqlCommand::Role(if word == "DROP" {
            AccountStatement::DropRole(role)
        } else {
            AccountStatement::CreateRole(role)
        })));
    }
    match word.as_str() {
        "DROP" => {
            let Some(kind) = unit_kind(cursor.word_at(0).as_deref()) else {
                return Ok(None);
            };
            cursor.at += 1;
            let if_exists = cursor.take_words(&["IF", "EXISTS"]);
            let name = cursor.qualified_name()?;
            finished(&mut cursor)?;
            Ok(Some(MysqlCommand::DropUnit {
                kind,
                if_exists,
                name,
            }))
        }
        "ALTER" => {
            if let Some(kind @ (ProgramUnitKind::Procedure | ProgramUnitKind::Function)) =
                unit_kind(cursor.word_at(0).as_deref())
            {
                cursor.at += 1;
                let name = cursor.qualified_name()?;
                let change = stored::characteristics(&mut cursor)?;
                finished(&mut cursor)?;
                return Ok(Some(MysqlCommand::AlterRoutine { kind, name, change }));
            }
            Ok(stored::definition(sql, modes)?
                .map(|definition| MysqlCommand::AlterEvent(std::sync::Arc::new(definition))))
        }
        _ => Ok(stored::definition(sql, modes)?
            .map(|definition| MysqlCommand::CreateUnit(std::sync::Arc::new(definition)))),
    }
}
