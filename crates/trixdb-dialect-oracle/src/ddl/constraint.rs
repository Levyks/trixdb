//! Constraint clauses: what a constraint says, the words that set its state
//! and the index an enforced key uses.

use sqlparser::ast::{Ident, ObjectName};
use sqlparser::tokenizer::Token;
use trixdb_core::{ConstraintState, DbError};

use super::index::{CreateIndex, IndexOptions};
use super::reader::{Reader, StoredExpr};
use crate::raise;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteAction {
    Cascade,
    SetNull,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ConstraintKind {
    NotNull,
    /// `NULL`, which only says that there is no `NOT NULL`.
    Null,
    /// Columns are empty when written on a column.
    PrimaryKey(Vec<Ident>),
    Unique(Vec<Ident>),
    Check(StoredExpr),
    ForeignKey {
        columns: Vec<Ident>,
        parent: ObjectName,
        parent_columns: Vec<Ident>,
        on_delete: Option<DeleteAction>,
    },
}

/// The index clause of a key.
#[derive(Debug, Clone, PartialEq)]
pub enum KeyIndex {
    Named(ObjectName),
    Create(Box<CreateIndex>),
    Options(IndexOptions),
}

/// The state words as written. What is left out follows from the rest.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StateWords {
    pub deferrable: Option<bool>,
    pub deferred: Option<bool>,
    pub rely: Option<bool>,
    pub enabled: Option<bool>,
    pub validated: Option<bool>,
    pub index: Option<KeyIndex>,
}

impl StateWords {
    /// The state of a new constraint declared with these words.
    pub fn declared(&self) -> ConstraintState {
        let enabled = self.enabled.unwrap_or(true);
        let deferred = self.deferred.unwrap_or(false);
        ConstraintState {
            enabled,
            validated: self.validated.unwrap_or(enabled),
            deferrable: self.deferrable.unwrap_or(deferred),
            deferred,
            rely: self.rely.unwrap_or(false),
        }
    }

    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Constraint {
    pub name: Option<Ident>,
    pub kind: ConstraintKind,
    pub state: StateWords,
}

/// How a statement names an existing constraint.
#[derive(Debug, Clone, PartialEq)]
pub enum ConstraintTarget {
    Named(Ident),
    PrimaryKey,
    Unique(Vec<Ident>),
}

pub(super) fn state(reader: &mut Reader<'_>) -> Result<StateWords, DbError> {
    let mut words = StateWords::default();
    let once = |slot: &mut Option<bool>, value: bool| {
        if slot.replace(value).is_some() {
            Err(raise::invalid_option())
        } else {
            Ok(())
        }
    };
    loop {
        if reader.eat("NOT DEFERRABLE") {
            once(&mut words.deferrable, false)?;
        } else if reader.eat("DEFERRABLE") {
            once(&mut words.deferrable, true)?;
        } else if reader.eat("INITIALLY DEFERRED") {
            once(&mut words.deferred, true)?;
        } else if reader.eat("INITIALLY IMMEDIATE") {
            once(&mut words.deferred, false)?;
        } else if reader.eat("RELY") {
            once(&mut words.rely, true)?;
        } else if reader.eat("NORELY") {
            once(&mut words.rely, false)?;
        } else if reader.eat("ENABLE") {
            once(&mut words.enabled, true)?;
        } else if reader.eat("DISABLE") {
            once(&mut words.enabled, false)?;
        } else if reader.eat("VALIDATE") {
            once(&mut words.validated, true)?;
        } else if reader.eat("NOVALIDATE") {
            once(&mut words.validated, false)?;
        } else if reader.eat("USING INDEX") {
            words.index = Some(key_index(reader)?);
        } else if reader.eat("EXCEPTIONS INTO") {
            return Err(DbError::Unsupported(
                "EXCEPTIONS INTO is not supported".into(),
            ));
        } else {
            break;
        }
    }
    if words.deferrable == Some(false) && words.deferred == Some(true) {
        return Err(raise::constraint_not_deferrable());
    }
    Ok(words)
}

fn key_index(reader: &mut Reader<'_>) -> Result<KeyIndex, DbError> {
    if reader.at_token(&Token::LParen) {
        reader.open()?;
        reader.expect("CREATE")?;
        let index = super::index::create(reader)?;
        reader.close()?;
        return Ok(KeyIndex::Create(Box::new(index)));
    }
    let options = super::index::options(reader)?;
    if options == IndexOptions::default()
        && matches!(reader.peek(), Some(Token::Word(_)))
        && !at_state(reader)
    {
        return reader.object_name().map(KeyIndex::Named);
    }
    Ok(KeyIndex::Options(options))
}

fn at_state(reader: &Reader<'_>) -> bool {
    [
        "NOT DEFERRABLE",
        "DEFERRABLE",
        "INITIALLY",
        "RELY",
        "NORELY",
        "ENABLE",
        "DISABLE",
        "VALIDATE",
        "NOVALIDATE",
        "EXCEPTIONS INTO",
        "CONSTRAINT",
        "PRIMARY KEY",
        "UNIQUE",
        "CHECK",
        "REFERENCES",
        "NOT NULL",
        "NULL",
        "ADD",
        "MODIFY",
        "DROP",
        "CASCADE",
        "KEEP",
    ]
    .iter()
    .any(|words| reader.at(words))
}

fn name(reader: &mut Reader<'_>) -> Result<Option<Ident>, DbError> {
    if !reader.eat("CONSTRAINT") {
        return Ok(None);
    }
    reader
        .name()
        .map(Some)
        .map_err(|_| raise::invalid_constraint_name())
}

fn references(
    reader: &mut Reader<'_>,
    columns: Vec<Ident>,
) -> Result<ConstraintKind, DbError> {
    if !reader.eat("REFERENCES") {
        return Err(raise::missing_keyword("REFERENCES"));
    }
    let parent = reader
        .object_name()
        .map_err(|_| raise::invalid_table_name())?;
    let parent_columns = if reader.at_token(&Token::LParen) {
        reader.names()?
    } else {
        Vec::new()
    };
    let on_delete = if reader.eat("ON DELETE CASCADE") {
        Some(DeleteAction::Cascade)
    } else if reader.eat("ON DELETE SET NULL") {
        Some(DeleteAction::SetNull)
    } else if reader.at("ON") {
        return Err(raise::missing_keyword("CASCADE or SET NULL"));
    } else {
        None
    };
    Ok(ConstraintKind::ForeignKey {
        columns,
        parent,
        parent_columns,
        on_delete,
    })
}

fn check(reader: &mut Reader<'_>) -> Result<ConstraintKind, DbError> {
    reader.enclosed().map(ConstraintKind::Check)
}

fn primary(reader: &mut Reader<'_>) -> Result<(), DbError> {
    if reader.eat("KEY") {
        Ok(())
    } else {
        Err(raise::missing_keyword("KEY"))
    }
}

/// A constraint written after a column, if one comes next.
pub(super) fn on_column(reader: &mut Reader<'_>) -> Result<Option<Constraint>, DbError> {
    let name = name(reader)?;
    let kind = if reader.eat("NOT") {
        if !reader.eat("NULL") {
            return Err(raise::missing_keyword("NULL"));
        }
        ConstraintKind::NotNull
    } else if reader.eat("NULL") {
        ConstraintKind::Null
    } else if reader.eat("PRIMARY") {
        primary(reader)?;
        ConstraintKind::PrimaryKey(Vec::new())
    } else if reader.eat("UNIQUE") {
        ConstraintKind::Unique(Vec::new())
    } else if reader.eat("CHECK") {
        check(reader)?
    } else if reader.at("REFERENCES") {
        references(reader, Vec::new())?
    } else if name.is_some() {
        return Err(raise::missing_constraint_specification());
    } else {
        return Ok(None);
    };
    let state = state(reader)?;
    if kind == ConstraintKind::Null && !state.is_empty() {
        return Err(raise::invalid_option());
    }
    Ok(Some(Constraint { name, kind, state }))
}

/// Whether the item at the cursor is a table constraint, not a column.
pub(super) fn starts(reader: &Reader<'_>) -> bool {
    ["CONSTRAINT", "PRIMARY KEY", "UNIQUE", "CHECK", "FOREIGN KEY"]
        .iter()
        .any(|words| reader.at(words))
}

/// A constraint of a table, whose columns it lists itself.
pub(super) fn on_table(reader: &mut Reader<'_>) -> Result<Constraint, DbError> {
    let name = name(reader)?;
    let kind = if reader.eat("PRIMARY") {
        primary(reader)?;
        ConstraintKind::PrimaryKey(reader.names()?)
    } else if reader.eat("UNIQUE") {
        ConstraintKind::Unique(reader.names()?)
    } else if reader.eat("CHECK") {
        check(reader)?
    } else if reader.eat("FOREIGN") {
        primary(reader)?;
        let columns = reader.names()?;
        references(reader, columns)?
    } else {
        return Err(raise::missing_constraint_specification());
    };
    Ok(Constraint {
        name,
        kind,
        state: state(reader)?,
    })
}

/// `CONSTRAINT name`, `PRIMARY KEY` or `UNIQUE (columns)`.
pub(super) fn target(reader: &mut Reader<'_>) -> Result<Option<ConstraintTarget>, DbError> {
    Ok(Some(if reader.eat("CONSTRAINT") {
        ConstraintTarget::Named(reader.name().map_err(|_| raise::invalid_constraint_name())?)
    } else if reader.eat("PRIMARY") {
        primary(reader)?;
        ConstraintTarget::PrimaryKey
    } else if reader.eat("UNIQUE") {
        ConstraintTarget::Unique(reader.names()?)
    } else {
        return Ok(None);
    }))
}
