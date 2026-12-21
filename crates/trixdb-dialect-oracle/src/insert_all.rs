//! The multitable `INSERT ALL` / `INSERT FIRST` grammar (G14.B).

use sqlparser::ast::{Expr, ObjectName, Query};
use sqlparser::dialect::OracleDialect;
use sqlparser::keywords::Keyword;
use sqlparser::parser::Parser;
use sqlparser::tokenizer::Token;
use trixdb_core::DbError;
use trixdb_frontend_support::bind::{BindLayout, scan_statement};
use trixdb_frontend_support::walk;

#[derive(Debug, Clone)]
pub struct MultiTableIntoAst {
    pub table: ObjectName,
    pub columns: Vec<ObjectName>,
    pub values: Option<Vec<Expr>>,
}

#[derive(Debug, Clone)]
pub struct MultiTableWhenAst {
    pub condition: Expr,
    pub into_clauses: Vec<MultiTableIntoAst>,
}

#[derive(Debug, Clone)]
pub enum MultiTableInsertAst {
    Unconditional {
        into_clauses: Vec<MultiTableIntoAst>,
        source: Box<Query>,
    },
    Conditional {
        is_first: bool,
        when_clauses: Vec<MultiTableWhenAst>,
        else_clauses: Vec<MultiTableIntoAst>,
        source: Box<Query>,
    },
}

fn parse_multi_table_into_clause(parser: &mut Parser<'_>) -> Result<MultiTableIntoAst, DbError> {
    parser
        .expect_keyword(Keyword::INTO)
        .map_err(|e| DbError::Syntax(e.to_string()))?;
    let table = parser
        .parse_object_name(false)
        .map_err(|e| DbError::Syntax(e.to_string()))?;
    let mut columns = Vec::new();
    if parser.consume_token(&Token::LParen) {
        let idents = parser
            .parse_comma_separated(|p| p.parse_identifier())
            .map_err(|e| DbError::Syntax(e.to_string()))?;
        parser
            .expect_token(&Token::RParen)
            .map_err(|e| DbError::Syntax(e.to_string()))?;
        columns = idents
            .into_iter()
            .map(|ident| ObjectName::from(vec![ident]))
            .collect();
    }
    let values = if parser.parse_keyword(Keyword::VALUES) {
        parser
            .expect_token(&Token::LParen)
            .map_err(|e| DbError::Syntax(e.to_string()))?;
        let exprs = parser
            .parse_comma_separated(Parser::parse_expr)
            .map_err(|e| DbError::Syntax(e.to_string()))?;
        parser
            .expect_token(&Token::RParen)
            .map_err(|e| DbError::Syntax(e.to_string()))?;
        Some(exprs)
    } else {
        None
    };
    Ok(MultiTableIntoAst {
        table,
        columns,
        values,
    })
}

/// The tree and bind layout of `sql` when it is a multitable insert.
pub fn parse(sql: &str) -> Result<Option<(MultiTableInsertAst, BindLayout)>, DbError> {
    let scanned = scan_statement(sql, &OracleDialect {}, &crate::binds::RULES)?;
    let mut non_ws = scanned
        .tokens
        .iter()
        .filter(|t| !matches!(t.token, Token::Whitespace(_)));
    let Some(first) = non_ws.next() else {
        return Ok(None);
    };
    let Some(second) = non_ws.next() else {
        return Ok(None);
    };
    let is_insert = matches!(&first.token, Token::Word(w) if w.keyword == Keyword::INSERT);
    let is_all_or_first = matches!(
        &second.token,
        Token::Word(w) if w.keyword == Keyword::ALL || w.keyword == Keyword::FIRST
    );
    if !is_insert || !is_all_or_first {
        return Ok(None);
    }

    trixdb_frontend_support::shape::refuse_long_chains(&scanned.tokens)?;
    let mut parser = Parser::new(&OracleDialect {}).with_tokens_with_locations(scanned.tokens);
    parser
        .expect_keyword(Keyword::INSERT)
        .map_err(|e| DbError::Syntax(e.to_string()))?;
    let is_first = if parser.parse_keyword(Keyword::FIRST) {
        true
    } else {
        parser
            .expect_keyword(Keyword::ALL)
            .map_err(|e| DbError::Syntax(e.to_string()))?;
        false
    };

    let ast = if parser.peek_keyword(Keyword::WHEN) {
        let mut when_clauses = Vec::new();
        while parser.parse_keyword(Keyword::WHEN) {
            let condition = parser
                .parse_expr()
                .map_err(|e| DbError::Syntax(e.to_string()))?;
            parser
                .expect_keyword(Keyword::THEN)
                .map_err(|e| DbError::Syntax(e.to_string()))?;
            let mut into_clauses = Vec::new();
            while parser.peek_keyword(Keyword::INTO) {
                into_clauses.push(parse_multi_table_into_clause(&mut parser)?);
            }
            if into_clauses.is_empty() {
                return Err(DbError::Syntax(
                    "INSERT ALL/FIRST WHEN clause requires at least one INTO clause".into(),
                ));
            }
            when_clauses.push(MultiTableWhenAst {
                condition,
                into_clauses,
            });
        }
        let mut else_clauses = Vec::new();
        if parser.parse_keyword(Keyword::ELSE) {
            while parser.peek_keyword(Keyword::INTO) {
                else_clauses.push(parse_multi_table_into_clause(&mut parser)?);
            }
            if else_clauses.is_empty() {
                return Err(DbError::Syntax(
                    "INSERT ALL/FIRST ELSE clause requires at least one INTO clause".into(),
                ));
            }
        }
        let source = parser
            .parse_query()
            .map_err(|e| DbError::Syntax(e.to_string()))?;
        MultiTableInsertAst::Conditional {
            is_first,
            when_clauses,
            else_clauses,
            source,
        }
    } else {
        if is_first {
            return Err(DbError::Syntax(
                "INSERT FIRST requires at least one WHEN clause".into(),
            ));
        }
        let mut into_clauses = Vec::new();
        while parser.peek_keyword(Keyword::INTO) {
            into_clauses.push(parse_multi_table_into_clause(&mut parser)?);
        }
        if into_clauses.is_empty() {
            return Err(DbError::Syntax(
                "INSERT ALL requires at least one INTO clause".into(),
            ));
        }
        let source = parser
            .parse_query()
            .map_err(|e| DbError::Syntax(e.to_string()))?;
        MultiTableInsertAst::Unconditional {
            into_clauses,
            source,
        }
    };

    let _ = parser.consume_token(&Token::SemiColon);
    if parser.peek_token().token != Token::EOF {
        return Err(DbError::Syntax(format!(
            "unexpected trailing token in multi-table INSERT: {}",
            parser.peek_token()
        )));
    }
    Ok(Some((ast, scanned.layout)))
}

/// The tables a multitable insert writes and the relations it reads.
pub fn objects(ast: &MultiTableInsertAst) -> (Vec<ObjectName>, Vec<ObjectName>) {
    let mut targets = Vec::new();
    let mut sources = Vec::new();
    let mut read = |name: &ObjectName| {
        sources.push(name.clone());
        std::ops::ControlFlow::<()>::Continue(())
    };
    match ast {
        MultiTableInsertAst::Unconditional {
            into_clauses,
            source,
        } => {
            targets.extend(into_clauses.iter().map(|into| into.table.clone()));
            let _ = walk::visit_relations(source, &mut read);
        }
        MultiTableInsertAst::Conditional {
            when_clauses,
            else_clauses,
            source,
            ..
        } => {
            targets.extend(else_clauses.iter().map(|into| into.table.clone()));
            for when in when_clauses {
                targets.extend(when.into_clauses.iter().map(|into| into.table.clone()));
                let _ = walk::visit_relations(&when.condition, &mut read);
            }
            let _ = walk::visit_relations(source, &mut read);
        }
    }
    (targets, sources)
}
