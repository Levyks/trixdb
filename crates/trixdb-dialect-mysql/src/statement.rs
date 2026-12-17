//! One MySQL statement, from client text to tree, bind layout and
//! classification (G14.B).

use sqlparser::ast::{Expr, Query, SelectItem, SetExpr, Statement};
use sqlparser::parser::Parser;
use trixdb_core::DbError;
use trixdb_frontend_support::bind::{BindLayout, reject_reserved_markers, scan_statement};
use trixdb_frontend_support::classify::Classification;
use trixdb_frontend_support::shape;
use trixdb_ir::mysql::SqlModes;

use crate::lexical::loose_call;

/// A parsed MySQL statement.
#[derive(Debug)]
pub struct MysqlStatement {
    pub statement: Statement,
    pub bind_layout: BindLayout,
    pub class: Classification,
}

/// Parse `sql` as a single query statement.
pub fn parse_select_query(sql: &str, modes: SqlModes) -> Result<Query, DbError> {
    let statement = parse(sql, modes)?.statement;
    let Statement::Query(query) = statement else {
        return Err(DbError::Internal("expected a query statement".into()));
    };
    Ok(*query)
}

/// Parse one scalar SQL expression by wrapping it in a single-item select,
/// rejecting trailing clause tokens that would parse as an alias.
pub fn parse_scalar_expression(sql: &str, modes: SqlModes) -> Result<Expr, DbError> {
    let query = parse_select_query(&format!("SELECT ({sql})"), modes)?;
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
pub fn parse(sql: &str, modes: SqlModes) -> Result<MysqlStatement, DbError> {
    let dialect = crate::lexical::grammar(modes);
    reject_reserved_markers(sql, dialect)?;
    let scanned = scan_statement(sql, dialect, &crate::binds::RULES)?;
    if !modes.has(SqlModes::IGNORE_SPACE)
        && let Some((name, star)) =
            loose_call(scanned.tokens.iter().map(|token| &token.token))
    {
        return Err(if star {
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
    let layout = scanned.layout;
    let mut statements = shape::parse_with(scanned.tokens, |tokens| {
        Parser::new(dialect)
            .with_tokens_with_locations(tokens)
            .parse_statements()
            .map_err(|error| DbError::Syntax(error.to_string()))
    })?;
    if statements.len() != 1 {
        return Err(DbError::Syntax(format!(
            "expected one statement, parsed {}",
            statements.len()
        )));
    }
    let mut statement = statements.remove(0);
    crate::grammar::adjust(&mut statement, modes);
    crate::table::resolve_charsets(&mut statement);
    crate::headings::pin_headings(&mut statement, sql);
    let class = Classification::of(&statement);
    Ok(MysqlStatement {
        statement,
        bind_layout: layout,
        class,
    })
}
