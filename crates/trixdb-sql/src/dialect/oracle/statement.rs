//! One Oracle statement, from client text to tree, extensions, bind layout and
//! classification (G14.B).

use trixdb_core::{DbError, Release};
use trixdb_syntax::ast::{Expr, Query, Statement};
use trixdb_syntax::{Dialect, Kw, Parser};

use crate::dialect::oracle::account::AccountStatement;
use crate::dialect::oracle::ddl::OracleDdlCommand;
use crate::dialect::oracle::insert_all::MultiTableInsertAst;
use crate::dialect::oracle::{account, binds, ddl, insert_all, partition, release};
use crate::frontend::bind::{BindLayout, layout_of, reject_reserved_names};
use crate::frontend::classify::{Classification, Effects};
use trixdb_compiler_port::schema::Partitioning;

/// What the shared tree has no statement for; it is then
/// [`Statement::Extension`].
#[derive(Debug, Clone)]
pub enum StatementExtension {
    Ddl(OracleDdlCommand),
    /// Multitable `INSERT ALL` / `INSERT FIRST`.
    InsertAll(MultiTableInsertAst),
}

/// A parsed Oracle statement.
#[derive(Debug)]
pub struct OracleStatement {
    pub statement: Statement,
    pub bind_layout: BindLayout,
    pub partition_clause: Option<Partitioning>,
    pub extension: Option<Box<StatementExtension>>,
    /// Set for the account and session statements of the native grammar.
    pub account: Option<Box<AccountStatement>>,
    pub class: Classification,
}

impl OracleStatement {
    fn new(statement: Statement, bind_layout: BindLayout, class: Classification) -> Self {
        Self {
            statement,
            bind_layout,
            partition_clause: None,
            extension: None,
            account: None,
            class,
        }
    }

    fn extended(
        bind_layout: BindLayout,
        extension: StatementExtension,
        class: Classification,
    ) -> Self {
        Self {
            extension: Some(Box::new(extension)),
            ..Self::new(Statement::Extension, bind_layout, class)
        }
    }
}

fn schema_change() -> Classification {
    Classification {
        effects: Effects::schema(),
        ..Classification::default()
    }
}

fn account_class(account: &AccountStatement) -> Classification {
    if matches!(account, AccountStatement::AlterSession(_)) {
        Classification {
            session_state: true,
            ..Classification::default()
        }
    } else {
        schema_change()
    }
}

/// Parse `sql` as a single query. Stored definitions were checked when their
/// statement was parsed.
pub fn parse_select_query(sql: &str) -> Result<Query, DbError> {
    Parser::new(sql, Dialect::Oracle)?.parse_only_query()
}

/// Parse one scalar SQL expression.
pub fn parse_scalar_expression(sql: &str) -> Result<Expr, DbError> {
    Parser::new(sql, Dialect::Oracle)?.parse_only_expr()
}

/// Parse the one statement `sql` holds, without leading comments.
pub fn parse(sql: &str, release: Release) -> Result<OracleStatement, DbError> {
    let mut parser = Parser::new(sql, Dialect::Oracle)?;
    if let Some(account) = account::parse(&parser) {
        let account = account?;
        let class = account_class(&account);
        return Ok(OracleStatement {
            account: Some(Box::new(account)),
            ..OracleStatement::new(Statement::Extension, BindLayout::default(), class)
        });
    }
    reject_reserved_names(&parser)?;
    release::check(&parser, release)?;
    if let Some(command) = ddl::parse(&mut parser)? {
        let class = match &command {
            OracleDdlCommand::LockTable { .. } => Classification {
                effects: Effects {
                    locks_rows: true,
                    ..Effects::NONE
                },
                ..Classification::default()
            },
            _ => Classification {
                ddl: true,
                ..schema_change()
            },
        };
        return Ok(OracleStatement::extended(
            BindLayout::default(),
            StatementExtension::Ddl(command),
            class,
        ));
    }
    if let Some(insert) = insert_all::parse(&mut parser)? {
        let class = Classification {
            effects: Effects {
                reads: true,
                writes: true,
                invokes_code: true,
                allocates_sequence: parser
                    .tokens()
                    .iter()
                    .any(|token| token.is_word(sql, "NEXTVAL")),
                ..Effects::NONE
            },
            dml: true,
            ..Classification::default()
        };
        return Ok(OracleStatement::extended(
            layout_of(&mut parser, binds::number)?,
            StatementExtension::InsertAll(insert),
            class,
        ));
    }
    let mut statement = parser.parse_statement()?;
    let mut partition_clause = None;
    match &mut statement {
        Statement::CreateTable(create) if parser.is_kw(Kw::Partition) => {
            partition_clause = Some(partition::parse(&mut parser)?);
            parser.create_table_tail(create)?;
        }
        // Database DDL is MySQL namespace management; Oracle rejects it before
        // any implicit DDL commit or session state change.
        Statement::CreateDatabase { .. } => {
            return Err(DbError::Unsupported(
                "CREATE DATABASE/SCHEMA is not supported in Oracle mode".into(),
            ));
        }
        _ => {}
    }
    parser.finish_statement()?;
    let class = Classification::of(&statement);
    Ok(OracleStatement {
        partition_clause,
        ..OracleStatement::new(statement, layout_of(&mut parser, binds::number)?, class)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use trixdb_syntax::ast::{SetExpr, Value};

    #[test]
    fn u_literal_parses_as_a_national_string_literal() {
        let parsed = parse(
            "INSERT INTO ty_nat VALUES (u'\\00e9', u'a\\00f1\\20ac\\65e5')",
            Release::Current,
        )
        .unwrap();
        let Statement::Insert(insert) = parsed.statement else {
            panic!("expected INSERT");
        };
        let source = insert.source.expect("INSERT has a source");
        let SetExpr::Values(values) = source.body.as_ref() else {
            panic!("expected VALUES");
        };
        let row = &values.rows[0];
        assert_eq!(row[0], Expr::Value(Value::National("\u{e9}".into())));
        assert_eq!(
            row[1],
            Expr::Value(Value::National("a\u{f1}\u{20ac}\u{65e5}".into()))
        );
    }
}
