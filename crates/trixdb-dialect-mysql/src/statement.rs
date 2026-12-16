//! One MySQL statement, from client text to tree, bind layout and
//! classification (G14.B).

use sqlparser::ast::Statement;
use sqlparser::dialect::MySqlDialect;
use sqlparser::parser::Parser;
use trixdb_core::DbError;
use trixdb_frontend_support::bind::{BindLayout, reject_reserved_markers, scan_statement};
use trixdb_frontend_support::classify::Classification;
use trixdb_frontend_support::origin::relocate_message;

/// A parsed MySQL statement.
#[derive(Debug)]
pub struct MysqlStatement {
    pub statement: Statement,
    pub bind_layout: BindLayout,
    pub class: Classification,
}

/// Parse the one statement `sql` holds, without leading comments.
pub fn parse(sql: &str) -> Result<MysqlStatement, DbError> {
    reject_reserved_markers(sql, &MySqlDialect {})?;
    let (mut statements, bind_layout) = crate::grammar::parse_statements(sql, |text| {
        let scanned = scan_statement(text, &MySqlDialect {}, &crate::binds::RULES)?;
        Parser::new(&MySqlDialect {})
            .with_tokens_with_locations(scanned.tokens)
            .parse_statements()
            .map(|statements| (statements, scanned.layout))
            // Positions name the text the client sent, not the rewritten one.
            .map_err(|error| {
                DbError::Syntax(relocate_message(error.to_string(), text, sql))
            })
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
    })
}
