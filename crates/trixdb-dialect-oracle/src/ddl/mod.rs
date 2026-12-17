//! Oracle schema statements: their syntax trees and the grammar around the
//! expressions, types and queries `sqlparser` reads. Execution stays with the
//! engine.

mod constraint;
mod index;
mod object;
mod partition;
mod physical;
mod reader;
mod sequence;
mod table;

use sqlparser::ast::{Ident, ObjectName};
use sqlparser::tokenizer::Token;
use trixdb_catalog::catalog::ProgramUnitKind;
use trixdb_core::DbError;

pub use constraint::{
    Constraint, ConstraintKind, ConstraintTarget, DeleteAction, KeyIndex, StateWords,
};
pub use index::{
    AlterIndex, AlterIndexOp, CreateIndex, IndexKey, IndexMethod, IndexOptions, IndexPartitioning,
};
pub use object::{AlterUnitOp, CommentTarget, DropObject, ObjectKind, Truncate};
pub use partition::{
    BoundValue, PartitionChange, PartitionItem, PartitionMethod, PartitionOp, PartitionRef,
    Partitioning,
};
pub use reader::StoredExpr;
pub use sequence::{AlterSequence, CreateSequence, SequenceOptions, StartWith};
pub use table::{
    AlterTable, AlterTableOp, Column, ColumnValue, CreateTable, Identity, IdentityKind,
    TemporaryTable,
};

use reader::Reader;

#[derive(Debug, Clone, PartialEq)]
pub enum OracleDdlCommand {
    Comment {
        on: CommentTarget,
        target: ObjectName,
        comment: String,
    },
    CreateSynonym {
        or_replace: bool,
        public: bool,
        if_not_exists: bool,
        name: ObjectName,
        target: ObjectName,
    },
    DropSynonym {
        public: bool,
        if_exists: bool,
        name: ObjectName,
    },
    CreateTable(Box<CreateTable>),
    AlterTable(AlterTable),
    CreateIndex(Box<CreateIndex>),
    AlterIndex(AlterIndex),
    CreateSequence(CreateSequence),
    AlterSequence(AlterSequence),
    Drop(DropObject),
    Truncate(Truncate),
    /// `RENAME old TO new`: a table, view, sequence or private synonym.
    Rename {
        from: Ident,
        to: Ident,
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
        if_not_exists: bool,
        kind: ProgramUnitKind,
        name: ObjectName,
        source: String,
    },
    DropProgramUnit {
        kind: ProgramUnitKind,
        if_exists: bool,
        name: ObjectName,
    },
    AlterProgramUnit {
        kind: ProgramUnitKind,
        name: ObjectName,
        op: AlterUnitOp,
    },
}

/// Read a schema statement of the native grammar. `None` leaves the statement
/// to the ordinary parser.
pub fn parse_oracle_ddl_statement(sql: &str) -> Result<Option<OracleDdlCommand>, DbError> {
    let first: String = sql
        .trim_start()
        .chars()
        .take_while(char::is_ascii_alphabetic)
        .collect::<String>()
        .to_ascii_uppercase();
    if !matches!(
        first.as_str(),
        "COMMENT" | "CREATE" | "DROP" | "ALTER" | "LOCK" | "RENAME" | "TRUNCATE"
    ) {
        return Ok(None);
    }
    if let Some(command) = object::create_program_unit(sql)? {
        return Ok(Some(command));
    }
    let Some(mut reader) = Reader::new(sql) else {
        return Ok(None);
    };
    trixdb_frontend_support::shape::refuse_long_chains(reader.tokens())?;
    let Some(command) = command(&mut reader)? else {
        return Ok(None);
    };
    reader.eat_token(&Token::SemiColon);
    reader.finish()?;
    Ok(Some(command))
}

fn command(reader: &mut Reader<'_>) -> Result<Option<OracleDdlCommand>, DbError> {
    Ok(Some(if reader.eat("CREATE") {
        return create(reader);
    } else if reader.eat("ALTER TABLE") {
        OracleDdlCommand::AlterTable(table::alter(reader)?)
    } else if reader.eat("ALTER INDEX") {
        OracleDdlCommand::AlterIndex(index::alter(reader)?)
    } else if reader.eat("ALTER SEQUENCE") {
        OracleDdlCommand::AlterSequence(sequence::alter(reader)?)
    } else if reader.eat("ALTER") {
        return object::alter_program_unit(reader);
    } else if reader.eat("DROP") {
        return object::drop(reader);
    } else if reader.eat("COMMENT ON") {
        object::comment(reader)?
    } else if reader.eat("TRUNCATE TABLE") {
        OracleDdlCommand::Truncate(object::truncate(reader)?)
    } else if reader.eat("RENAME") {
        let from = reader.name()?;
        reader.expect("TO")?;
        OracleDdlCommand::Rename {
            from,
            to: reader.name()?,
        }
    } else if reader.eat("LOCK TABLE") {
        object::lock_table(reader)?
    } else {
        return Ok(None);
    }))
}

fn create(reader: &mut Reader<'_>) -> Result<Option<OracleDdlCommand>, DbError> {
    let temporary = if reader.eat("GLOBAL TEMPORARY TABLE") {
        Some(TemporaryTable::Global {
            preserve_rows: false,
        })
    } else if reader.eat("PRIVATE TEMPORARY TABLE") {
        Some(TemporaryTable::Private {
            preserve_definition: false,
        })
    } else {
        None
    };
    if temporary.is_some() || reader.eat("TABLE") {
        let create = table::create(reader, temporary)?;
        return Ok(Some(OracleDdlCommand::CreateTable(Box::new(create))));
    }
    if reader.at("INDEX") || reader.at("UNIQUE INDEX") || reader.at("BITMAP INDEX") {
        let create = index::create(reader)?;
        return Ok(Some(OracleDdlCommand::CreateIndex(Box::new(create))));
    }
    if reader.eat("SEQUENCE") {
        return Ok(Some(OracleDdlCommand::CreateSequence(sequence::create(
            reader,
        )?)));
    }
    object::create_synonym(reader)
}
