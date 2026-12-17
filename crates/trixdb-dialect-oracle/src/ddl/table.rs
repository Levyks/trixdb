//! `CREATE TABLE` and `ALTER TABLE`.

use sqlparser::ast::{DataType, Ident, ObjectName, Query};
use sqlparser::tokenizer::Token;
use trixdb_core::DbError;

use super::constraint::{self, Constraint, ConstraintKind, ConstraintTarget, StateWords};
use super::partition::{self, PartitionChange, Partitioning};
use super::reader::{Reader, StoredExpr};
use super::sequence::{self, SequenceOptions};
use crate::raise;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityKind {
    Always,
    ByDefault,
    ByDefaultOnNull,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Identity {
    pub kind: IdentityKind,
    pub options: SequenceOptions,
}

/// Where the value of an omitted column comes from.
#[derive(Debug, Clone, PartialEq)]
pub enum ColumnValue {
    Default {
        expr: StoredExpr,
        on_null: bool,
        on_null_update: bool,
    },
    Virtual(StoredExpr),
    Identity(Box<Identity>),
    /// `MODIFY column DROP IDENTITY`.
    DropIdentity,
}

/// A column of a new table, or the change `MODIFY` asks of an existing one.
#[derive(Debug, Clone, PartialEq)]
pub struct Column {
    pub name: Ident,
    pub data_type: Option<DataType>,
    pub visible: Option<bool>,
    pub value: Option<ColumnValue>,
    pub constraints: Vec<Constraint>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemporaryTable {
    /// Its rows go with the transaction or with the session.
    Global { preserve_rows: bool },
    /// A private table, with whether its definition outlives the transaction.
    Private { preserve_definition: bool },
}

#[derive(Debug, Clone, PartialEq)]
pub struct CreateTable {
    pub name: ObjectName,
    pub if_not_exists: bool,
    pub temporary: Option<TemporaryTable>,
    pub columns: Vec<Column>,
    pub constraints: Vec<Constraint>,
    /// `OF type`, for an object table.
    pub of_type: Option<ObjectName>,
    /// `NESTED TABLE column STORE AS name`.
    pub nested_tables: Vec<(Ident, Ident)>,
    pub partitioning: Option<Partitioning>,
    pub row_movement: bool,
    pub read_only: bool,
    pub query: Option<Box<(String, Query)>>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AlterTableOp {
    AddColumn(Column),
    AddConstraint(Constraint),
    ModifyColumn(Column),
    /// `MODIFY CONSTRAINT`, and `ENABLE` and `DISABLE` of one.
    SetConstraint {
        target: ConstraintTarget,
        state: StateWords,
        cascade: bool,
        keep_index: Option<bool>,
    },
    DropConstraint {
        target: ConstraintTarget,
        cascade: bool,
        keep_index: Option<bool>,
    },
    RenameConstraint(Ident, Ident),
    DropColumns {
        columns: Vec<Ident>,
        cascade: bool,
    },
    SetUnused {
        columns: Vec<Ident>,
        cascade: bool,
    },
    DropUnused,
    RenameColumn(Ident, Ident),
    RenameTable(Ident),
    /// `ENABLE ALL TRIGGERS` and `DISABLE ALL TRIGGERS`.
    Triggers(bool),
    /// `ENABLE TRIGGER name`.
    Trigger(Ident, bool),
    RowMovement(bool),
    ReadOnly(bool),
    Partition(PartitionChange),
    /// `MOVE`, `SHRINK SPACE` and storage clauses: the rows stay as they are.
    Reorganize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AlterTable {
    pub name: ObjectName,
    pub if_exists: bool,
    pub operations: Vec<AlterTableOp>,
}

/// Words that start a column's options, so that its type was left out.
const OPTION_WORDS: [&str; 18] = [
    "DEFAULT",
    "GENERATED",
    "AS",
    "CONSTRAINT",
    "NOT",
    "NULL",
    "PRIMARY",
    "UNIQUE",
    "CHECK",
    "REFERENCES",
    "VISIBLE",
    "INVISIBLE",
    "ENCRYPT",
    "DECRYPT",
    "COLLATE",
    "DROP",
    "ENABLE",
    "DISABLE",
];

/// A column after its name.
fn column(reader: &mut Reader<'_>, modify: bool) -> Result<Column, DbError> {
    let mut column = Column {
        name: reader.name()?,
        data_type: None,
        visible: None,
        value: None,
        constraints: Vec::new(),
    };
    let bare = matches!(
        reader.peek(),
        None | Some(Token::Comma | Token::RParen | Token::SemiColon)
    ) || OPTION_WORDS.iter().any(|word| reader.at(word));
    if !bare {
        column.data_type = Some(reader.data_type()?);
        if reader.eat("COLLATE") {
            let collation = reader.name()?;
            let word = collation.value.to_ascii_uppercase();
            if !matches!(word.as_str(), "USING_NLS_COMP" | "BINARY") {
                return Err(DbError::Unsupported(format!(
                    "column collation {collation} is not supported"
                )));
            }
        }
    }
    loop {
        if reader.eat("VISIBLE") {
            column.visible = Some(true);
        } else if reader.eat("INVISIBLE") {
            column.visible = Some(false);
        } else if reader.at("ENCRYPT") || reader.at("DECRYPT") {
            return Err(DbError::Unsupported(
                "encrypted columns are not supported".into(),
            ));
        } else if modify && reader.eat("DROP IDENTITY") {
            column.value = Some(ColumnValue::DropIdentity);
        } else if let Some(value) = column_value(reader)? {
            if column.value.replace(value).is_some() {
                return Err(raise::invalid_option());
            }
        } else if let Some(constraint) = constraint::on_column(reader)? {
            column.constraints.push(constraint);
        } else if !reader.eat("SORT") {
            return Ok(column);
        }
    }
}

fn column_value(reader: &mut Reader<'_>) -> Result<Option<ColumnValue>, DbError> {
    if reader.eat("DEFAULT") {
        let on_null = reader.eat("ON NULL");
        let on_null_update = on_null && reader.eat("FOR INSERT AND UPDATE");
        if on_null && !on_null_update {
            reader.eat("FOR INSERT ONLY");
        }
        if matches!(reader.peek(), None | Some(Token::Comma | Token::RParen)) {
            return Err(raise::missing_expression());
        }
        return Ok(Some(ColumnValue::Default {
            expr: reader.expr()?,
            on_null,
            on_null_update,
        }));
    }
    let kind = if reader.eat("GENERATED BY DEFAULT ON NULL") {
        IdentityKind::ByDefaultOnNull
    } else if reader.eat("GENERATED BY DEFAULT") {
        IdentityKind::ByDefault
    } else if reader.eat("GENERATED ALWAYS") || reader.eat("GENERATED") || reader.at("AS") {
        IdentityKind::Always
    } else {
        return Ok(None);
    };
    reader.expect("AS")?;
    if reader.eat("IDENTITY") {
        let enclosed = reader.eat_token(&Token::LParen);
        let options = sequence::options(reader)?;
        if enclosed {
            reader.close()?;
        }
        return Ok(Some(ColumnValue::Identity(Box::new(Identity {
            kind,
            options,
        }))));
    }
    let expr = reader.enclosed()?;
    if reader.at("STORED") || reader.at("MATERIALIZED") {
        return Err(DbError::Unsupported(
            "stored generated columns are not supported".into(),
        ));
    }
    reader.eat("VIRTUAL");
    Ok(Some(ColumnValue::Virtual(expr)))
}

enum TableItem {
    Column(Box<Column>),
    Constraint(Constraint),
}

fn table_item(reader: &mut Reader<'_>) -> Result<TableItem, DbError> {
    if constraint::starts(reader) {
        return constraint::on_table(reader).map(TableItem::Constraint);
    }
    if reader.at("SUPPLEMENTAL LOG") {
        return Err(DbError::Unsupported(
            "supplemental logging is not supported".into(),
        ));
    }
    column(reader, false).map(|column| TableItem::Column(Box::new(column)))
}

/// `CREATE TABLE` after `TABLE`.
pub(super) fn create(
    reader: &mut Reader<'_>,
    temporary: Option<TemporaryTable>,
) -> Result<CreateTable, DbError> {
    let if_not_exists = reader.eat("IF NOT EXISTS");
    let mut create = CreateTable {
        name: reader
            .object_name()
            .map_err(|_| raise::invalid_table_name())?,
        if_not_exists,
        temporary,
        columns: Vec::new(),
        constraints: Vec::new(),
        of_type: None,
        nested_tables: Vec::new(),
        partitioning: None,
        row_movement: false,
        read_only: false,
        query: None,
    };
    if reader.eat("OF") {
        create.of_type = Some(reader.object_name()?);
    }
    if reader.at_token(&Token::LParen) {
        for item in reader.parenthesized(table_item)? {
            match item {
                TableItem::Column(column) => create.columns.push(*column),
                TableItem::Constraint(constraint) => create.constraints.push(constraint),
            }
        }
    }
    while table_option(reader, &mut create)? {}
    if create.columns.is_empty() && create.query.is_none() && create.of_type.is_none() {
        return Err(if reader.at_end() {
            raise::missing_left_parenthesis()
        } else {
            raise::invalid_option()
        });
    }
    Ok(create)
}

fn table_option(reader: &mut Reader<'_>, create: &mut CreateTable) -> Result<bool, DbError> {
    if reader.eat("ON COMMIT") {
        let preserve = reader.eat("PRESERVE");
        if !preserve && !reader.eat("DELETE") && !reader.eat("DROP") {
            return Err(raise::invalid_option());
        }
        match &mut create.temporary {
            Some(TemporaryTable::Global { preserve_rows }) if reader.eat("ROWS") => {
                *preserve_rows = preserve;
            }
            Some(TemporaryTable::Private {
                preserve_definition,
            }) if reader.eat("DEFINITION") => *preserve_definition = preserve,
            _ => return Err(raise::invalid_option()),
        }
    } else if reader.at("PARTITION BY") {
        create.partitioning = Some(partition::partitioning(reader)?);
    } else if reader.eat("ENABLE ROW MOVEMENT") {
        create.row_movement = true;
    } else if reader.eat("DISABLE ROW MOVEMENT") {
        create.row_movement = false;
    } else if reader.eat("READ ONLY") {
        create.read_only = true;
    } else if reader.eat("READ WRITE") {
        create.read_only = false;
    } else if reader.eat("NESTED TABLE") {
        let column = reader.name()?;
        reader.expect("STORE AS")?;
        let table = reader.name()?;
        if reader.eat_token(&Token::LParen) {
            reader.skip_enclosed()?;
        }
        if !reader.eat("RETURN AS LOCATOR") {
            reader.eat("RETURN AS VALUE");
        }
        create.nested_tables.push((column, table));
    } else if reader.eat("ORGANIZATION INDEX") {
        let keyed = create
            .constraints
            .iter()
            .chain(create.columns.iter().flat_map(|column| &column.constraints))
            .any(|constraint| matches!(constraint.kind, ConstraintKind::PrimaryKey(_)));
        if !keyed {
            return Err(raise::index_organized_without_key());
        }
        // Rows are kept in primary key order anyway.
        if reader.eat("INCLUDING") {
            reader.name()?;
        }
        reader.eat("OVERFLOW");
    } else if reader.at("ORGANIZATION EXTERNAL") || reader.at("CLUSTER") {
        return Err(DbError::Unsupported(
            "external and clustered tables are not supported".into(),
        ));
    } else if reader.eat("AS") {
        create.query = Some(Box::new(reader.query()?));
    } else {
        return super::physical::attribute(reader);
    }
    Ok(true)
}

fn cascade_constraints(reader: &mut Reader<'_>) -> Result<bool, DbError> {
    if !reader.eat("CASCADE") {
        return Ok(false);
    }
    if reader.eat("CONSTRAINTS") || reader.eat("CONSTRAINT") {
        Ok(true)
    } else {
        Err(raise::missing_keyword("CONSTRAINTS"))
    }
}

/// `CASCADE`, `KEEP INDEX` and `DROP INDEX` after a constraint operation.
fn constraint_tail(reader: &mut Reader<'_>) -> (bool, Option<bool>) {
    let (mut cascade, mut keep_index) = (false, None);
    loop {
        if reader.eat("CASCADE") {
            cascade = true;
        } else if reader.eat("KEEP INDEX") {
            keep_index = Some(true);
        } else if reader.eat("DROP INDEX") {
            keep_index = Some(false);
        } else {
            return (cascade, keep_index);
        }
    }
}

fn columns(reader: &mut Reader<'_>) -> Result<Vec<Ident>, DbError> {
    if reader.eat("COLUMN") {
        return Ok(vec![reader.name()?]);
    }
    reader.names()
}

pub(super) fn alter(reader: &mut Reader<'_>) -> Result<AlterTable, DbError> {
    let if_exists = reader.eat("IF EXISTS");
    let name = reader
        .object_name()
        .map_err(|_| raise::invalid_table_name())?;
    if reader.at_end() {
        return Err(raise::no_alter_table_option());
    }
    let mut operations = Vec::new();
    while !reader.at_end() {
        alter_operation(reader, &mut operations)?;
    }
    Ok(AlterTable {
        name,
        if_exists,
        operations,
    })
}

fn alter_operation(
    reader: &mut Reader<'_>,
    operations: &mut Vec<AlterTableOp>,
) -> Result<(), DbError> {
    if let Some(change) = partition::change(reader)? {
        operations.push(AlterTableOp::Partition(change));
    } else if reader.eat("ADD") {
        add(reader, operations)?;
    } else if reader.eat("MODIFY") {
        modify(reader, operations)?;
    } else if reader.eat("ENABLE") {
        operations.push(switch(reader, true)?);
    } else if reader.eat("DISABLE") {
        operations.push(switch(reader, false)?);
    } else if reader.eat("DROP UNUSED COLUMNS") || reader.eat("DROP COLUMNS CONTINUE") {
        if reader.eat("CHECKPOINT") && reader.at_number() {
            reader.integer()?;
        }
        operations.push(AlterTableOp::DropUnused);
    } else if reader.eat("DROP") {
        if let Some(target) = constraint::target(reader)? {
            let (cascade, keep_index) = constraint_tail(reader);
            operations.push(AlterTableOp::DropConstraint {
                target,
                cascade,
                keep_index,
            });
        } else {
            let columns = columns(reader)?;
            let cascade = cascade_constraints(reader)?;
            reader.eat("INVALIDATE");
            operations.push(AlterTableOp::DropColumns { columns, cascade });
        }
    } else if reader.eat("SET UNUSED") {
        let columns = columns(reader)?;
        let cascade = cascade_constraints(reader)?;
        reader.eat("INVALIDATE");
        reader.eat("ONLINE");
        operations.push(AlterTableOp::SetUnused { columns, cascade });
    } else if reader.eat("RENAME TO") {
        operations.push(AlterTableOp::RenameTable(reader.name()?));
    } else if reader.at("RENAME COLUMN") || reader.at("RENAME CONSTRAINT") {
        let column = reader.eat("RENAME COLUMN");
        if !column {
            reader.expect("RENAME CONSTRAINT")?;
        }
        let from = reader.name()?;
        reader.expect("TO")?;
        let to = reader.name()?;
        operations.push(if column {
            AlterTableOp::RenameColumn(from, to)
        } else {
            AlterTableOp::RenameConstraint(from, to)
        });
    } else if reader.eat("READ ONLY") {
        operations.push(AlterTableOp::ReadOnly(true));
    } else if reader.eat("READ WRITE") {
        operations.push(AlterTableOp::ReadOnly(false));
    } else if reader.eat("MOVE") || reader.eat("SHRINK SPACE") || reader.eat("DEALLOCATE UNUSED") {
        while reader.eat("ONLINE")
            || reader.eat("COMPACT")
            || reader.eat("CASCADE")
            || reader.eat("UPDATE INDEXES")
            || super::physical::attribute(reader)?
        {}
        operations.push(AlterTableOp::Reorganize);
    } else if super::physical::attribute(reader)? {
        operations.push(AlterTableOp::Reorganize);
    } else {
        return Err(raise::invalid_alter_table_option());
    }
    Ok(())
}

fn add(reader: &mut Reader<'_>, operations: &mut Vec<AlterTableOp>) -> Result<(), DbError> {
    let item = |item| match item {
        TableItem::Column(column) => AlterTableOp::AddColumn(*column),
        TableItem::Constraint(constraint) => AlterTableOp::AddConstraint(constraint),
    };
    if reader.at_token(&Token::LParen) {
        operations.extend(reader.parenthesized(table_item)?.into_iter().map(item));
        return Ok(());
    }
    reader.eat("COLUMN");
    operations.push(item(table_item(reader)?));
    // Several constraints may follow one `ADD`.
    while constraint::starts(reader) {
        operations.push(item(table_item(reader)?));
    }
    Ok(())
}

fn modify(reader: &mut Reader<'_>, operations: &mut Vec<AlterTableOp>) -> Result<(), DbError> {
    if let Some(target) = constraint::target(reader)? {
        let state = constraint::state(reader)?;
        if state == StateWords::default() {
            return Err(raise::invalid_alter_table_option());
        }
        let (cascade, keep_index) = constraint_tail(reader);
        operations.push(AlterTableOp::SetConstraint {
            target,
            state,
            cascade,
            keep_index,
        });
    } else if reader.eat("DEFAULT ATTRIBUTES") {
        while super::physical::attribute(reader)? {}
        operations.push(AlterTableOp::Reorganize);
    } else if reader.at_token(&Token::LParen) {
        operations.extend(
            reader
                .parenthesized(|reader| column(reader, true))?
                .into_iter()
                .map(AlterTableOp::ModifyColumn),
        );
    } else {
        reader.eat("COLUMN");
        operations.push(AlterTableOp::ModifyColumn(column(reader, true)?));
    }
    Ok(())
}

/// What follows `ENABLE` or `DISABLE`.
fn switch(reader: &mut Reader<'_>, enable: bool) -> Result<AlterTableOp, DbError> {
    if reader.eat("ALL TRIGGERS") {
        return Ok(AlterTableOp::Triggers(enable));
    }
    if reader.eat("ROW MOVEMENT") {
        return Ok(AlterTableOp::RowMovement(enable));
    }
    if reader.eat("TRIGGER") {
        return Ok(AlterTableOp::Trigger(reader.name()?, enable));
    }
    if enable && reader.eat("TABLE LOCK") {
        return Ok(AlterTableOp::Reorganize);
    }
    if reader.at("TABLE LOCK") {
        return Err(DbError::Unsupported(
            "DISABLE TABLE LOCK is not supported".into(),
        ));
    }
    let mut state = StateWords {
        enabled: Some(enable),
        ..StateWords::default()
    };
    if reader.eat("VALIDATE") {
        state.validated = Some(true);
    } else if reader.eat("NOVALIDATE") {
        state.validated = Some(false);
    }
    let Some(target) = constraint::target(reader)? else {
        return Err(raise::invalid_alter_table_option());
    };
    if enable {
        state.index = constraint::state(reader)?.index;
    }
    let (cascade, keep_index) = constraint_tail(reader);
    Ok(AlterTableOp::SetConstraint {
        target,
        state,
        cascade,
        keep_index,
    })
}
