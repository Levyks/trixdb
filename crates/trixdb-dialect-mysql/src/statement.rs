//! One MySQL statement, from client text to tree, bind layout and
//! classification (G14.B).

use sqlparser::ast::{Expr, Query, SelectItem, SetExpr, Statement};
use sqlparser::dialect::MySqlDialect;
use sqlparser::parser::Parser;
use trixdb_core::DbError;

use crate::command::MysqlCommand;
use crate::stored::show::Show;
use trixdb_frontend_support::bind::{BindLayout, reject_reserved_markers, scan_statement};
use trixdb_frontend_support::classify::Classification;
use trixdb_frontend_support::origin::relocate_message;
use trixdb_frontend_support::shape;

/// A parsed MySQL statement.
#[derive(Debug)]
pub struct MysqlStatement {
    pub statement: Statement,
    pub bind_layout: BindLayout,
    pub class: Classification,
    /// Set for a statement `sqlparser` cannot represent; the tree is then a
    /// placeholder that nothing executes.
    pub command: Option<Box<MysqlCommand>>,
}

impl MysqlStatement {
    /// A statement whose tree nothing executes.
    fn of_command(command: MysqlCommand) -> Self {
        Self {
            statement: Statement::Discard {
                object_type: sqlparser::ast::DiscardObject::ALL,
            },
            bind_layout: BindLayout::default(),
            class: if command.is_query() {
                Classification::default()
            } else {
                Classification {
                    effects: trixdb_compiler_port::Effects::schema(),
                    ddl: true,
                    ..Classification::default()
                }
            },
            command: Some(Box::new(command)),
        }
    }
}

/// Parse `sql` as a single query statement.
pub fn parse_select_query(sql: &str) -> Result<Query, DbError> {
    let statement = parse(sql)?.statement;
    let Statement::Query(query) = statement else {
        return Err(DbError::Internal("expected a query statement".into()));
    };
    Ok(*query)
}

/// Parse one scalar SQL expression by wrapping it in a single-item select,
/// rejecting trailing clause tokens that would parse as an alias.
pub fn parse_scalar_expression(sql: &str) -> Result<Expr, DbError> {
    let query = parse_select_query(&format!("SELECT ({sql})"))?;
    let SetExpr::Select(select) = query.body.as_ref() else {
        return Err(DbError::Internal("default did not parse as SELECT".into()));
    };
    let Some(SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. }) =
        select.projection.first()
    else {
        return Err(DbError::Unsupported(
            "default expression must be a single scalar expression".into(),
        ));
    };
    if select.projection.len() != 1 {
        return Err(DbError::Unsupported(
            "default expression must be a single scalar expression".into(),
        ));
    }
    Ok(match expr {
        Expr::Nested(inner) => inner.as_ref().clone(),
        other => other.clone(),
    })
}

/// Parse the one statement `sql` holds, without leading comments.
pub fn parse(sql: &str) -> Result<MysqlStatement, DbError> {
    reject_reserved_markers(sql, &MySqlDialect {})?;
    if let Some(command) = crate::command::parse(sql)? {
        return Ok(MysqlStatement::of_command(command));
    }
    if sql
        .get(..4)
        .is_some_and(|word| word.eq_ignore_ascii_case("SHOW"))
    {
        match crate::stored::show::parse(sql)? {
            Some(Show::Listing(query)) => {
                let statement = Statement::Query(query);
                return Ok(MysqlStatement {
                    class: Classification::of(&statement),
                    statement,
                    bind_layout: BindLayout::default(),
                    command: None,
                });
            }
            Some(Show::Create { kind, name }) => {
                return Ok(MysqlStatement::of_command(MysqlCommand::ShowCreateUnit {
                    kind,
                    name,
                }));
            }
            None => {}
        }
    }
    let (mut statements, bind_layout) = crate::grammar::parse_statements(sql, |text| {
        let scanned = scan_statement(text, &MySqlDialect {}, &crate::binds::RULES)?;
        let statements = shape::parse_with(scanned.tokens, |tokens| {
            Parser::new(&MySqlDialect {})
                .with_tokens_with_locations(tokens)
                .parse_statements()
                // Positions name the text the client sent, not the rewritten one.
                .map_err(|error| DbError::Syntax(relocate_message(error.to_string(), text, sql)))
        })?;
        Ok((statements, scanned.layout))
    })?;
    if statements.len() != 1 {
        return Err(DbError::Syntax(format!(
            "expected one statement, parsed {}",
            statements.len()
        )));
    }
    let mut statement = statements.remove(0);
    crate::headings::pin_headings(&mut statement, sql);
    let class = Classification::of(&statement);
    Ok(MysqlStatement {
        statement,
        bind_layout,
        class,
        command: None,
    })
}
