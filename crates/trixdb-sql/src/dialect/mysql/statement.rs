//! One MySQL statement, from client text to tree, bind layout and
//! classification (G14.B).

use trixdb_compiler_port::schema::Partitioning;
use trixdb_core::DbError;
use trixdb_ir::mysql::SqlModes;
use trixdb_syntax::ast::{Expr, ObjectType, Query, Statement, Temporary};
use trixdb_syntax::{Dialect, Kw, Parser, Tk};

use crate::dialect::mysql::command::{self, MysqlCommand};
use crate::dialect::mysql::stored::{lex::syntax_error, show, show::Show};
use crate::dialect::mysql::{binds, conditions, headings, partition, table};
use crate::frontend::bind::{BindLayout, layout_of, reject_reserved_names};
use crate::frontend::classify::Classification;

/// A parsed MySQL statement.
#[derive(Debug)]
pub struct MysqlStatement {
    pub statement: Statement,
    pub bind_layout: BindLayout,
    pub class: Classification,
    /// Set for a statement the shared tree has no node for; the tree is then
    /// [`Statement::Extension`].
    pub command: Option<Box<MysqlCommand>>,
    pub partition_clause: Option<Partitioning>,
}

impl MysqlStatement {
    /// A statement whose tree nothing executes.
    fn of_command(command: MysqlCommand) -> Self {
        Self {
            statement: Statement::Extension,
            bind_layout: BindLayout::default(),
            class: match command {
                MysqlCommand::Role(_) => Classification::of(&Statement::Extension),
                _ if command.is_query() => Classification::default(),
                _ => Classification {
                    effects: trixdb_compiler_port::Effects::schema(),
                    ddl: true,
                    ..Classification::default()
                },
            },
            command: Some(Box::new(command)),
            partition_clause: None,
        }
    }

    fn of_query(query: Box<Query>) -> Self {
        let statement = Statement::Query(query);
        Self {
            class: Classification::of(&statement),
            statement,
            bind_layout: BindLayout::default(),
            command: None,
            partition_clause: None,
        }
    }
}

/// Parse `sql` as a single query statement.
pub fn parse_select_query(sql: &str, modes: SqlModes) -> Result<Query, DbError> {
    let Statement::Query(query) = parse(sql, modes)?.statement else {
        return Err(DbError::Internal("expected a query statement".into()));
    };
    Ok(*query)
}

/// Parse one scalar SQL expression.
pub fn parse_scalar_expression(sql: &str, modes: SqlModes) -> Result<Expr, DbError> {
    let mut parser = Parser::new(sql, Dialect::MySql(modes))?;
    let mut expr = parser.parse_only_expr()?;
    conditions::mark(&mut expr);
    Ok(expr)
}

/// Statements this product has and MySQL answers with errno 1064.
fn is_foreign(statement: &Statement) -> bool {
    match statement {
        Statement::CreateSequence(_) => true,
        Statement::Insert(insert) => insert.returning.is_some(),
        Statement::Update(update) => update.returning.is_some(),
        Statement::Delete(delete) => delete.returning.is_some(),
        _ => false,
    }
}

/// Whether the statement is one of the file-transfer forms `LOAD DATA|XML` and
/// `INTO OUTFILE|DUMPFILE`, which this server refuses like MySQL with
/// `secure_file_priv` set.
fn transfers_file(parser: &Parser<'_>) -> bool {
    let sql = parser.sql();
    parser.tokens().windows(2).any(|pair| {
        let next = |words: [&str; 2]| words.iter().any(|word| pair[1].is_word(sql, word));
        pair[0].is_word(sql, "LOAD") && next(["DATA", "XML"])
            || pair[0].is(Kw::Into) && next(["OUTFILE", "DUMPFILE"])
    })
}

/// Functions whose name MySQL reads only with the parenthesis touching it,
/// unless `IGNORE_SPACE` is set.
const TIGHT: [&str; 35] = [
    "ADDDATE",
    "BIT_AND",
    "BIT_OR",
    "BIT_XOR",
    "CAST",
    "COUNT",
    "CURDATE",
    "CURTIME",
    "DATE_ADD",
    "DATE_SUB",
    "EXTRACT",
    "GROUP_CONCAT",
    "JSON_ARRAYAGG",
    "JSON_OBJECTAGG",
    "MAX",
    "MID",
    "MIN",
    "NOW",
    "POSITION",
    "SESSION_USER",
    "STD",
    "STDDEV",
    "STDDEV_POP",
    "STDDEV_SAMP",
    "SUBDATE",
    "SUBSTR",
    "SUBSTRING",
    "SUM",
    "SYSDATE",
    "SYSTEM_USER",
    "TRIM",
    "VARIANCE",
    "VAR_POP",
    "VAR_SAMP",
    "AVG",
];

/// Refuse a call of one of [`TIGHT`] with whitespace before its parenthesis.
fn reject_loose_call(parser: &Parser<'_>) -> Result<(), DbError> {
    let sql = parser.sql();
    let tokens = parser.tokens();
    for (at, pair) in tokens.windows(2).enumerate() {
        let [word, paren] = pair else { continue };
        if word.kind != Tk::Word || paren.kind != Tk::LParen || word.end == paren.start {
            continue;
        }
        let name = word.text(sql);
        // Only comments may stand between them.
        let gap = &sql[word.end as usize..paren.start as usize];
        let spaced = gap.starts_with(char::is_whitespace) || gap.ends_with(char::is_whitespace);
        let member = at > 0 && tokens[at - 1].kind == Tk::Period;
        if !spaced || member || !TIGHT.iter().any(|tight| tight.eq_ignore_ascii_case(name)) {
            continue;
        }
        return Err(if tokens[at + 2].kind == Tk::Star {
            DbError::Syntax(format!("`{name}` must touch its parenthesis"))
        } else {
            DbError::Mysql {
                code: 1630,
                message: format!(
                    "FUNCTION {name} does not exist. Check the 'Function Name Parsing and \
                     Resolution' section in the Reference Manual"
                ),
            }
        });
    }
    Ok(())
}

/// Parse the one statement `sql` holds, without leading comments.
pub fn parse(sql: &str, modes: SqlModes) -> Result<MysqlStatement, DbError> {
    let mut parser = Parser::new(sql, Dialect::MySql(modes))?;
    reject_reserved_names(&parser)?;
    if transfers_file(&parser) {
        return Err(DbError::Mysql {
            code: 1290,
            message: "The MySQL server is running with the --secure-file-priv option so it cannot execute this statement".into(),
        });
    }
    if let Some(command) = command::parse(sql, modes)? {
        return Ok(MysqlStatement::of_command(command));
    }
    if parser.is_kw(Kw::Show)
        && let Some(show) = show::parse(sql, modes)?
    {
        return Ok(match show {
            Show::Listing(query) => MysqlStatement::of_query(query),
            Show::Create { kind, name } => {
                MysqlStatement::of_command(MysqlCommand::ShowCreateUnit { kind, name })
            }
            Show::Command(command) => MysqlStatement::of_command(MysqlCommand::Show(command)),
        });
    }
    if !modes.has(SqlModes::IGNORE_SPACE) {
        reject_loose_call(&parser)?;
    }
    if parser.is_kw(Kw::Merge) {
        return Err(syntax_error(sql, 0));
    }
    let mut statement = parser.parse_statement()?;
    let mut partition_clause = None;
    if let Statement::CreateTable(create) = &mut statement {
        partition_clause = partition::parse(&mut parser)?;
        if partition_clause.is_some() {
            parser.create_table_tail(create)?;
        }
    }
    parser.finish_statement()?;
    if is_foreign(&statement) {
        return Err(syntax_error(sql, 0));
    }
    conditions::mark(&mut statement);
    table::resolve_charsets(&mut statement);
    headings::pin_headings(&mut statement);
    let temporary_ddl = match &statement {
        Statement::CreateTable(create) => create.temporary == Some(Temporary::Session),
        Statement::Drop(drop) => drop.object_type == ObjectType::Table && drop.temporary,
        _ => false,
    };
    Ok(MysqlStatement {
        class: Classification {
            temporary_ddl,
            ..Classification::of(&statement)
        },
        statement,
        bind_layout: layout_of(&mut parser, binds::number)?,
        command: None,
        partition_clause,
    })
}
