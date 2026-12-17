//! Statements about whole objects: comments, synonyms, `DROP`, `TRUNCATE`,
//! `LOCK TABLE` and stored program units.

use sqlparser::ast::{Ident, ObjectName};
use trixdb_catalog::catalog::ProgramUnitKind;
use trixdb_core::DbError;

use super::OracleDdlCommand;
use super::reader::Reader;
use crate::raise;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommentTarget {
    Table,
    Column,
    MaterializedView,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectKind {
    Table,
    View,
    MaterializedView,
    Index,
    Sequence,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropObject {
    pub kind: ObjectKind,
    pub name: ObjectName,
    pub if_exists: bool,
    pub cascade: bool,
    pub purge: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Truncate {
    pub table: ObjectName,
    pub cascade: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlterUnitOp {
    Compile,
    Enable(bool),
    Rename(Ident),
}

pub(super) fn comment(reader: &mut Reader<'_>) -> Result<OracleDdlCommand, DbError> {
    let on = if reader.eat("TABLE") {
        CommentTarget::Table
    } else if reader.eat("COLUMN") {
        CommentTarget::Column
    } else if reader.eat("MATERIALIZED VIEW") {
        CommentTarget::MaterializedView
    } else {
        return Err(DbError::Unsupported(
            "COMMENT ON only supports TABLE, COLUMN and MATERIALIZED VIEW".into(),
        ));
    };
    let target = reader.object_name()?;
    if !reader.eat("IS") {
        return Err(raise::missing_keyword("IS"));
    }
    Ok(OracleDdlCommand::Comment {
        on,
        target,
        comment: reader.string()?,
    })
}

pub(super) fn create_synonym(
    reader: &mut Reader<'_>,
) -> Result<Option<OracleDdlCommand>, DbError> {
    let or_replace = reader.eat("OR REPLACE");
    if !reader.eat("EDITIONABLE") {
        reader.eat("NONEDITIONABLE");
    }
    let public = reader.eat("PUBLIC");
    if !reader.eat("SYNONYM") {
        return Ok(None);
    }
    let if_not_exists = reader.eat("IF NOT EXISTS");
    let name = reader.object_name()?;
    if !reader.eat("FOR") {
        return Err(raise::missing_keyword("FOR"));
    }
    Ok(Some(OracleDdlCommand::CreateSynonym {
        or_replace,
        public,
        if_not_exists,
        name,
        target: reader.object_name()?,
    }))
}

/// A `DROP` after that word.
pub(super) fn drop(reader: &mut Reader<'_>) -> Result<Option<OracleDdlCommand>, DbError> {
    let public = reader.at("PUBLIC SYNONYM");
    if public {
        reader.expect("PUBLIC")?;
    }
    if reader.eat("SYNONYM") {
        let if_exists = reader.eat("IF EXISTS");
        let name = reader.object_name()?;
        // `FORCE` drops it although a type or table depends on it; nothing
        // here stores such a dependency.
        reader.eat("FORCE");
        return Ok(Some(OracleDdlCommand::DropSynonym {
            public,
            if_exists,
            name,
        }));
    }
    if let Some(kind) = program_unit_kind(reader) {
        let if_exists = reader.eat("IF EXISTS");
        return Ok(Some(OracleDdlCommand::DropProgramUnit {
            kind,
            if_exists,
            name: reader.object_name()?,
        }));
    }
    let kind = if reader.eat("TABLE") {
        ObjectKind::Table
    } else if reader.eat("VIEW") {
        ObjectKind::View
    } else if reader.eat("MATERIALIZED VIEW") || reader.eat("SNAPSHOT") {
        ObjectKind::MaterializedView
    } else if reader.eat("INDEX") {
        ObjectKind::Index
    } else if reader.eat("SEQUENCE") {
        ObjectKind::Sequence
    } else {
        return Ok(None);
    };
    let if_exists = reader.eat("IF EXISTS");
    let mut drop = DropObject {
        kind,
        name: reader.object_name()?,
        if_exists,
        cascade: false,
        purge: false,
    };
    match kind {
        ObjectKind::Table | ObjectKind::View => {
            if reader.eat("CASCADE") {
                if !reader.eat("CONSTRAINTS") && !reader.eat("CONSTRAINT") {
                    return Err(raise::missing_keyword("CONSTRAINTS"));
                }
                drop.cascade = true;
            }
            drop.purge = kind == ObjectKind::Table && reader.eat("PURGE");
        }
        ObjectKind::MaterializedView => {
            if reader.at("PRESERVE TABLE") {
                return Err(DbError::Unsupported(
                    "PRESERVE TABLE is not supported".into(),
                ));
            }
        }
        ObjectKind::Index => {
            while reader.eat("ONLINE")
                || reader.eat("FORCE")
                || reader.eat("DEFERRED INVALIDATION")
                || reader.eat("IMMEDIATE INVALIDATION")
            {}
        }
        ObjectKind::Sequence => {}
    }
    Ok(Some(OracleDdlCommand::Drop(drop)))
}

pub(super) fn truncate(reader: &mut Reader<'_>) -> Result<Truncate, DbError> {
    let table = reader
        .object_name()
        .map_err(|_| raise::invalid_table_name())?;
    let mut cascade = false;
    loop {
        if reader.eat("CASCADE") {
            cascade = true;
        } else if !(reader.eat("DROP ALL STORAGE")
            || reader.eat("DROP STORAGE")
            || reader.eat("REUSE STORAGE")
            || reader.eat("PRESERVE MATERIALIZED VIEW LOG")
            || reader.eat("PURGE MATERIALIZED VIEW LOG"))
        {
            return Ok(Truncate { table, cascade });
        }
    }
}

pub(super) fn lock_table(reader: &mut Reader<'_>) -> Result<OracleDdlCommand, DbError> {
    let tables = reader.list(Reader::object_name)?;
    reader.expect("IN")?;
    let exclusive = if reader.eat("ROW SHARE") || reader.eat("SHARE UPDATE") {
        false
    } else if reader.eat("SHARE ROW EXCLUSIVE")
        || reader.eat("ROW EXCLUSIVE")
        || reader.eat("EXCLUSIVE")
    {
        true
    } else if reader.eat("SHARE") {
        false
    } else {
        return Err(raise::invalid_lock_mode());
    };
    if !reader.eat("MODE") {
        return Err(raise::missing_keyword("MODE"));
    }
    let nowait = reader.eat("NOWAIT");
    let wait_seconds = if !nowait && reader.eat("WAIT") {
        Some(u64::try_from(reader.integer()?).map_err(|_| raise::missing_or_invalid_integer())?)
    } else {
        None
    };
    Ok(OracleDdlCommand::LockTable {
        tables,
        exclusive,
        wait_seconds,
        nowait,
    })
}

fn program_unit_kind(reader: &mut Reader<'_>) -> Option<ProgramUnitKind> {
    Some(if reader.eat("PROCEDURE") {
        ProgramUnitKind::Procedure
    } else if reader.eat("FUNCTION") {
        ProgramUnitKind::Function
    } else if reader.eat("TRIGGER") {
        ProgramUnitKind::Trigger
    } else if reader.eat("PACKAGE BODY") {
        ProgramUnitKind::PackageBody
    } else if reader.eat("PACKAGE") {
        ProgramUnitKind::PackageSpec
    } else {
        return None;
    })
}

/// `ALTER PROCEDURE | FUNCTION | PACKAGE | TRIGGER` after `ALTER`.
pub(super) fn alter_program_unit(
    reader: &mut Reader<'_>,
) -> Result<Option<OracleDdlCommand>, DbError> {
    let Some(mut kind) = program_unit_kind(reader) else {
        return Ok(None);
    };
    let name = reader.object_name()?;
    let trigger = kind == ProgramUnitKind::Trigger;
    let op = if trigger && reader.eat("ENABLE") {
        AlterUnitOp::Enable(true)
    } else if trigger && reader.eat("DISABLE") {
        AlterUnitOp::Enable(false)
    } else if trigger && reader.eat("RENAME TO") {
        AlterUnitOp::Rename(reader.name()?)
    } else if reader.eat("COMPILE") {
        loop {
            if kind == ProgramUnitKind::PackageSpec && reader.eat("BODY") {
                kind = ProgramUnitKind::PackageBody;
            } else if !(reader.eat("DEBUG")
                || reader.eat("REUSE SETTINGS")
                || reader.eat("PACKAGE")
                || reader.eat("SPECIFICATION"))
            {
                break;
            }
        }
        AlterUnitOp::Compile
    } else if reader.eat("EDITIONABLE") || reader.eat("NONEDITIONABLE") {
        AlterUnitOp::Compile
    } else {
        return Err(raise::invalid_option());
    };
    Ok(Some(OracleDdlCommand::AlterProgramUnit { kind, name, op }))
}

/// The words, names and dots a statement starts with. A program text is not
/// SQL, so nothing past its name may be handed to the SQL tokenizer.
struct Head<'a> {
    rest: &'a str,
}

impl<'a> Head<'a> {
    fn next(&mut self) -> Option<(Ident, &'a str)> {
        let text = trixdb_core::sqltext::skip_leading_comments(self.rest);
        let (ident, len) = if let Some(quoted) = text.strip_prefix('"') {
            let end = quoted.find('"')?;
            (Ident::with_quote('"', &quoted[..end]), end + 2)
        } else {
            let end = text
                .find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '$' | '#')))
                .unwrap_or(text.len());
            if end == 0 {
                return None;
            }
            (Ident::new(&text[..end]), end)
        };
        self.rest = &text[len..];
        Some((ident, &text[..len]))
    }

    fn eat(&mut self, word: &str) -> bool {
        let before = self.rest;
        let found = self
            .next()
            .is_some_and(|(_, text)| text.eq_ignore_ascii_case(word));
        if !found {
            self.rest = before;
        }
        found
    }

    fn eat_dot(&mut self) -> bool {
        let text = trixdb_core::sqltext::skip_leading_comments(self.rest);
        let rest = text.strip_prefix('.');
        self.rest = rest.unwrap_or(self.rest);
        rest.is_some()
    }
}

/// `CREATE` of a program unit, recognized by its first words.
pub(super) fn create_program_unit(sql: &str) -> Result<Option<OracleDdlCommand>, DbError> {
    let mut head = Head { rest: sql };
    if !head.eat("CREATE") {
        return Ok(None);
    }
    let or_replace = head.eat("OR") && head.eat("REPLACE");
    if !head.eat("EDITIONABLE") {
        head.eat("NONEDITIONABLE");
    }
    let kind = if head.eat("PROCEDURE") {
        ProgramUnitKind::Procedure
    } else if head.eat("FUNCTION") {
        ProgramUnitKind::Function
    } else if head.eat("TRIGGER") {
        ProgramUnitKind::Trigger
    } else if head.eat("PACKAGE") {
        if head.eat("BODY") {
            ProgramUnitKind::PackageBody
        } else {
            ProgramUnitKind::PackageSpec
        }
    } else {
        return Ok(None);
    };
    let before_condition = head.rest;
    let if_not_exists = head.eat("IF") && head.eat("NOT") && head.eat("EXISTS");
    if !if_not_exists {
        head.rest = before_condition;
    }
    let after_condition = head.rest;
    let mut parts = vec![
        head.next()
            .ok_or_else(raise::missing_identifier)?
            .0,
    ];
    while head.eat_dot() {
        parts.push(
            head.next()
                .ok_or_else(raise::missing_identifier)?
                .0,
        );
    }
    // The condition is the statement's, not part of the definition.
    let head = &sql[..sql.len() - before_condition.len()];
    let source = format!("{head}{after_condition}");
    Ok(Some(OracleDdlCommand::CreateProgramUnit {
        or_replace,
        if_not_exists,
        kind,
        name: ObjectName::from(parts),
        source: source.trim().trim_end_matches('/').trim().to_string(),
    }))
}
