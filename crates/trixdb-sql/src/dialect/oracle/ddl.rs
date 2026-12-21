//! Oracle statements outside the shared grammar: comments, synonyms, program
//! units, triggers, `ALTER SEQUENCE` and `LOCK TABLE`. Execution stays with
//! the engine.

use trixdb_catalog::catalog::ProgramUnitKind;
use trixdb_core::{DbError, SequenceFault};
use trixdb_syntax::ast::ObjectName;
use trixdb_syntax::{Dialect, Kw, Parser, Tk, Token};

/// `ALTER SEQUENCE` clause options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlterSequenceOption {
    IncrementBy(i64),
    /// `Some(n)` for `MINVALUE n`; `None` for `NOMINVALUE`.
    MinValue(Option<i64>),
    /// `Some(n)` for `MAXVALUE n`; `None` for `NOMAXVALUE`.
    MaxValue(Option<i64>),
    Cycle(bool),
    /// `Some(n)` for `CACHE n`; `None` for `NOCACHE`.
    Cache(Option<i64>),
    Order(bool),
}

/// A statement only Oracle has.
#[derive(Debug, Clone, PartialEq)]
pub enum OracleDdlCommand {
    CommentOnTable {
        target: ObjectName,
        comment: Option<String>,
    },
    CommentOnColumn {
        target: ObjectName,
        comment: Option<String>,
    },
    CreateSynonym {
        or_replace: bool,
        public: bool,
        name: ObjectName,
        target: ObjectName,
    },
    DropSynonym {
        public: bool,
        if_exists: bool,
        name: ObjectName,
        force: bool,
    },
    AlterSequence {
        name: ObjectName,
        options: Vec<AlterSequenceOption>,
    },
    /// `LOCK TABLE t [, ...] IN <mode> MODE [NOWAIT | WAIT n]`.
    LockTable {
        tables: Vec<ObjectName>,
        exclusive: bool,
        wait_seconds: Option<u64>,
        nowait: bool,
    },
    /// `CREATE [OR REPLACE] PROCEDURE | FUNCTION | PACKAGE [BODY] | TRIGGER`.
    /// The full statement text is the stored definition; it is parsed when the
    /// unit runs.
    CreateProgramUnit {
        or_replace: bool,
        kind: ProgramUnitKind,
        name: ObjectName,
        source: String,
    },
    DropProgramUnit {
        kind: ProgramUnitKind,
        name: ObjectName,
    },
    /// `ALTER TRIGGER name ENABLE | DISABLE`.
    AlterTrigger {
        name: ObjectName,
        disabled: bool,
    },
}

/// Read the statement when it is one of [`OracleDdlCommand`]; the cursor stays
/// where it was for any other.
pub fn parse(parser: &mut Parser<'_>) -> Result<Option<OracleDdlCommand>, DbError> {
    let start = parser.position();
    let command = match parser.advance().kw {
        Kw::Comment if parser.eat_kw(Kw::On) => Some(comment_on(parser)?),
        Kw::Create => create(parser)?,
        Kw::Drop => drop(parser)?,
        Kw::Lock if parser.eat_kw(Kw::Table) => Some(lock_table(parser)?),
        Kw::Alter if parser.eat_kw(Kw::Sequence) => Some(alter_sequence(parser)?),
        Kw::Alter if parser.eat_word("TRIGGER") => Some(alter_trigger(parser)?),
        _ => None,
    };
    if command.is_none() {
        parser.rewind(start);
    }
    Ok(command)
}

fn end(parser: &Parser<'_>) -> Result<(), DbError> {
    match parser.kind() {
        Tk::End | Tk::Semicolon => Ok(()),
        _ => Err(DbError::Syntax(format!(
            "unexpected token `{}`",
            parser.text(parser.peek())
        ))),
    }
}

fn create(parser: &mut Parser<'_>) -> Result<Option<OracleDdlCommand>, DbError> {
    let or_replace = parser.eat_kws(&[Kw::Or, Kw::Replace]);
    let public = parser.eat_word("PUBLIC");
    if parser.eat_word("SYNONYM") {
        let name = parser.parse_object_name()?;
        parser.expect_kw(Kw::For)?;
        let target = parser.parse_object_name()?;
        end(parser)?;
        return Ok(Some(OracleDdlCommand::CreateSynonym {
            or_replace,
            public,
            name,
            target,
        }));
    }
    let _ = parser.eat_word("EDITIONABLE") || parser.eat_word("NONEDITIONABLE");
    let Some(kind) = program_unit_kind(parser) else {
        return Ok(None);
    };
    Ok(Some(OracleDdlCommand::CreateProgramUnit {
        or_replace,
        kind,
        name: parser.parse_object_name()?,
        source: parser.sql().trim().trim_end_matches('/').trim().to_string(),
    }))
}

fn drop(parser: &mut Parser<'_>) -> Result<Option<OracleDdlCommand>, DbError> {
    let public = parser.eat_word("PUBLIC");
    if parser.eat_word("SYNONYM") {
        let if_exists = parser.eat_kws(&[Kw::If, Kw::Exists]);
        let name = parser.parse_object_name()?;
        let force = parser.eat_kw(Kw::Force);
        end(parser)?;
        return Ok(Some(OracleDdlCommand::DropSynonym {
            public,
            if_exists,
            name,
            force,
        }));
    }
    let Some(kind) = program_unit_kind(parser) else {
        return Ok(None);
    };
    let name = parser.parse_object_name()?;
    if kind == ProgramUnitKind::Type {
        let _ = parser.eat_kw(Kw::Force);
    }
    end(parser)?;
    Ok(Some(OracleDdlCommand::DropProgramUnit { kind, name }))
}

/// Take the words that name a kind of program unit.
fn program_unit_kind(parser: &mut Parser<'_>) -> Option<ProgramUnitKind> {
    let body = parser.nth(1).is_word(parser.sql(), "BODY");
    let (kind, words) = if parser.is_word("PROCEDURE") {
        (ProgramUnitKind::Procedure, 1)
    } else if parser.is_word("FUNCTION") {
        (ProgramUnitKind::Function, 1)
    } else if parser.is_word("TRIGGER") {
        (ProgramUnitKind::Trigger, 1)
    } else if parser.is_word("PACKAGE") && body {
        (ProgramUnitKind::PackageBody, 2)
    } else if parser.is_word("PACKAGE") {
        (ProgramUnitKind::PackageSpec, 1)
    } else if parser.is_word("TYPE") && !body {
        (ProgramUnitKind::Type, 1)
    } else {
        return None;
    };
    for _ in 0..words {
        parser.advance();
    }
    Some(kind)
}

fn alter_trigger(parser: &mut Parser<'_>) -> Result<OracleDdlCommand, DbError> {
    let name = parser.parse_object_name()?;
    let disabled = if parser.eat_word("DISABLE") {
        true
    } else if parser.eat_word("ENABLE") {
        false
    } else {
        return Err(DbError::Syntax(format!(
            "expected ENABLE or DISABLE after trigger name, found `{}`",
            parser.text(parser.peek())
        )));
    };
    end(parser)?;
    Ok(OracleDdlCommand::AlterTrigger { name, disabled })
}

fn comment_on(parser: &mut Parser<'_>) -> Result<OracleDdlCommand, DbError> {
    let table = parser.eat_kw(Kw::Table);
    if !table && !parser.eat_kw(Kw::Column) {
        return Err(DbError::Unsupported(
            "COMMENT ON only supports TABLE and COLUMN".into(),
        ));
    }
    let target = parser.parse_object_name()?;
    parser.expect_kw(Kw::Is)?;
    if !matches!(parser.kind(), Tk::String | Tk::Quoting) {
        return Err(DbError::Syntax(format!(
            "expected string literal after IS in COMMENT ON, found `{}`",
            parser.text(parser.peek())
        )));
    }
    let comment = Some(parser.parse_string()?.into());
    end(parser)?;
    Ok(if table {
        OracleDdlCommand::CommentOnTable { target, comment }
    } else {
        OracleDdlCommand::CommentOnColumn { target, comment }
    })
}

fn sequence_number(parser: &mut Parser<'_>) -> Result<i64, DbError> {
    let negative = parser.eat(Tk::Minus);
    let _ = !negative && parser.eat(Tk::Plus);
    let token = parser.advance();
    let digits = parser.text(token);
    if token.kind != Tk::Number {
        return Err(DbError::Syntax(format!(
            "expected integer in ALTER SEQUENCE, found `{digits}`"
        )));
    }
    let number: i128 = digits
        .parse()
        .map_err(|_| DbError::Syntax(format!("invalid integer `{digits}`")))?;
    i64::try_from(if negative { -number } else { number }).map_err(|_| DbError::Sequence {
        name: String::new(),
        fault: SequenceFault::ValueOutOfRange,
    })
}

fn alter_sequence(parser: &mut Parser<'_>) -> Result<OracleDdlCommand, DbError> {
    let name = parser.parse_object_name()?;
    let mut options = Vec::new();
    while !matches!(parser.kind(), Tk::End | Tk::Semicolon) {
        let no = parser.eat_kw(Kw::No);
        let token = parser.advance();
        options.push(match token.kw {
            Kw::Start if !no => {
                return Err(DbError::Sequence {
                    name: name.to_string(),
                    fault: SequenceFault::StartNotAlterable,
                });
            }
            Kw::Increment if !no => {
                let _ = parser.eat_kw(Kw::By);
                AlterSequenceOption::IncrementBy(sequence_number(parser)?)
            }
            Kw::Minvalue if !no => AlterSequenceOption::MinValue(Some(sequence_number(parser)?)),
            Kw::Maxvalue if !no => AlterSequenceOption::MaxValue(Some(sequence_number(parser)?)),
            Kw::Cache if !no => AlterSequenceOption::Cache(Some(sequence_number(parser)?)),
            Kw::Cycle => AlterSequenceOption::Cycle(!no),
            Kw::Order => AlterSequenceOption::Order(!no),
            Kw::Minvalue => AlterSequenceOption::MinValue(None),
            Kw::Maxvalue => AlterSequenceOption::MaxValue(None),
            Kw::Cache => AlterSequenceOption::Cache(None),
            _ if no => {
                return Err(DbError::Syntax(
                    "unexpected keyword after NO in ALTER SEQUENCE".into(),
                ));
            }
            Kw::Nominvalue => AlterSequenceOption::MinValue(None),
            Kw::Nomaxvalue => AlterSequenceOption::MaxValue(None),
            Kw::Nocache => AlterSequenceOption::Cache(None),
            Kw::Nocycle => AlterSequenceOption::Cycle(false),
            Kw::Noorder => AlterSequenceOption::Order(false),
            _ => {
                return Err(DbError::Syntax(format!(
                    "unexpected option `{}` in ALTER SEQUENCE",
                    parser.text(token)
                )));
            }
        });
    }
    if options.is_empty() {
        return Err(DbError::Syntax(
            "ALTER SEQUENCE requires at least one option".into(),
        ));
    }
    Ok(OracleDdlCommand::AlterSequence { name, options })
}

fn lock_table(parser: &mut Parser<'_>) -> Result<OracleDdlCommand, DbError> {
    let tables = parser.comma_separated(Parser::parse_object_name)?;
    parser.expect_kw(Kw::In)?;
    let exclusive = if parser.eat_word("EXCLUSIVE") {
        true
    } else if parser.eat_kw(Kw::Share) {
        let row = parser.eat_kw(Kw::Row);
        if row {
            parser.expect_word("EXCLUSIVE")?;
        } else {
            let _ = parser.eat_kw(Kw::Update);
        }
        row
    } else if parser.eat_kw(Kw::Row) {
        let share = parser.eat_kw(Kw::Share);
        if !share {
            parser.expect_word("EXCLUSIVE")?;
        }
        !share
    } else {
        return Err(DbError::Syntax("expected lock mode in LOCK TABLE".into()));
    };
    parser.expect_kw(Kw::Mode)?;
    let nowait = parser.eat_kw(Kw::Nowait);
    let wait_seconds = if !nowait && parser.eat_word("WAIT") {
        Some(parser.wait_seconds()?)
    } else {
        None
    };
    end(parser)?;
    Ok(OracleDdlCommand::LockTable {
        tables,
        exclusive,
        wait_seconds,
        nowait,
    })
}

/// What a `CREATE TYPE` declaration defines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OracleTypeKind {
    Object,
    Collection,
}

/// The catalog-visible shape of a user-defined type declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OracleTypeHeader {
    pub kind: OracleTypeKind,
    /// Declaring attributes (members that are not method specifications).
    pub attributes: usize,
}

/// Read the kind of user-defined type in a stored `CREATE TYPE` statement.
/// Only the basic object type and collection forms are implemented.
pub fn parse_oracle_type_header(sql: &str) -> Result<OracleTypeHeader, DbError> {
    let mut parser = Parser::new(sql, Dialect::Oracle)?;
    let bad = || DbError::Syntax("expected CREATE [OR REPLACE] TYPE name AS ...".into());
    if !parser.eat_kw(Kw::Create) {
        return Err(bad());
    }
    let _ = parser.eat_kws(&[Kw::Or, Kw::Replace]);
    let _ = parser.eat_word("EDITIONABLE") || parser.eat_word("NONEDITIONABLE");
    if !parser.eat_word("TYPE") {
        return Err(bad());
    }
    parser.parse_object_name().map_err(|_| bad())?;
    while !parser.at_end() {
        let word = parser.advance();
        if word.is(Kw::As) || word.is(Kw::Is) {
            break;
        }
    }
    if parser.kind() != Tk::Word {
        return Err(bad());
    }
    let form = parser.advance();
    let form = parser.text(form).to_ascii_uppercase();
    match form.as_str() {
        "OBJECT" => Ok(OracleTypeHeader {
            kind: OracleTypeKind::Object,
            attributes: attributes(sql, parser.rest()),
        }),
        "TABLE" | "VARRAY" | "VARYING" => Ok(OracleTypeHeader {
            kind: OracleTypeKind::Collection,
            attributes: 0,
        }),
        other => Err(DbError::Unsupported(format!(
            "CREATE TYPE AS {other} is not supported"
        ))),
    }
}

/// How many of the parenthesized members of an object type hold data.
fn attributes(sql: &str, tokens: &[Token]) -> usize {
    if tokens[0].kind != Tk::LParen {
        return 0;
    }
    let mut count = 0;
    let mut depth = 0usize;
    let mut starts = false;
    for token in tokens {
        match token.kind {
            Tk::LParen => {
                depth += 1;
                starts |= depth == 1;
            }
            Tk::RParen => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            Tk::Comma if depth == 1 => starts = true,
            _ if starts => {
                starts = false;
                let method = ["MEMBER", "STATIC", "CONSTRUCTOR", "ORDER", "MAP"]
                    .iter()
                    .any(|word| token.is_word(sql, word));
                count += usize::from(!method);
            }
            _ => {}
        }
    }
    count
}
