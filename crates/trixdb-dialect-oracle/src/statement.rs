//! One Oracle statement, from client text to tree, extensions, bind layout and
//! classification (G14.B).

use sqlparser::ast::{Expr, Query, SelectItem, SetExpr, Statement};
use sqlparser::dialect::OracleDialect;
use sqlparser::parser::Parser;
use sqlparser::tokenizer::Token;
use trixdb_core::{DbError, Release};
use trixdb_frontend_support::bind::{BindLayout, reject_reserved_markers, scan_statement};
use trixdb_frontend_support::classify::{Classification, Effects};
use trixdb_frontend_support::origin::relocate_message;
use trixdb_frontend_support::shape;

use crate::account::AccountStatement;
use crate::ddl::{OracleCreateHints, OracleDdlCommand};
use crate::grammar;
use crate::partition::PartitionClause;

/// What `sqlparser` cannot represent; the statement tree is then a placeholder
/// that nothing executes.
#[derive(Debug, Clone)]
pub enum StatementExtension {
    Ddl(OracleDdlCommand),
    /// Multitable `INSERT ALL` / `INSERT FIRST`, parsed again by its executor.
    InsertAll(crate::insert_all::MultiTableInsertAst),
}

/// A parsed Oracle statement.
#[derive(Debug)]
pub struct OracleStatement {
    pub statement: Statement,
    pub bind_layout: BindLayout,
    pub partition_clause: Option<PartitionClause>,
    /// Seconds of `FOR UPDATE ... WAIT <n>`.
    pub for_update_wait: Option<u64>,
    pub extension: Option<Box<StatementExtension>>,
    /// Set for the account and session statements of the native grammar.
    pub account: Option<Box<AccountStatement>>,
    /// `CREATE TABLE` clauses the sqlparser tree has no place for.
    pub create_hints: OracleCreateHints,
    pub class: Classification,
}

impl OracleStatement {
    fn placeholder(bind_layout: BindLayout, class: Classification) -> Self {
        Self {
            statement: Statement::Discard {
                object_type: sqlparser::ast::DiscardObject::ALL,
            },
            bind_layout,
            partition_clause: None,
            for_update_wait: None,
            extension: None,
            account: None,
            create_hints: Default::default(),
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
            ..Self::placeholder(bind_layout, class)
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

/// Parse `sql` as a single query statement.
pub fn parse_select_query(sql: &str) -> Result<Query, DbError> {
    // Stored expressions were checked when their statement was parsed.
    let statement = parse(sql, Release::Current)?.statement;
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
pub fn parse(sql: &str, release: Release) -> Result<OracleStatement, DbError> {
    if let Some(account) = crate::account::parse(sql) {
        let account = account?;
        let class = account_class(&account);
        return Ok(OracleStatement {
            account: Some(Box::new(account)),
            ..OracleStatement::placeholder(Default::default(), class)
        });
    }
    let original = sql;
    reject_reserved_markers(original, &OracleDialect {})?;
    crate::release::check(original, release)?;
    let sql = without_returning_into(sql)?;
    let text = sql;
    let mut create_hints = Default::default();
    let mut rewritten_ddl = None;
    // Every clause pass lexes the whole statement, to find DDL, multitable
    // inserts or clauses a plain query or DML statement cannot contain.
    let plain = grammar::is_plain_statement(sql);
    if !plain {
        if let Some(command) = crate::ddl::parse_oracle_ddl_statement(sql)? {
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
                Default::default(),
                StatementExtension::Ddl(command),
                class,
            ));
        }
        if let Some((insert, layout)) = crate::insert_all::parse(sql)? {
            return Ok(OracleStatement::extended(
                layout,
                StatementExtension::InsertAll(insert),
                Classification {
                    effects: Effects {
                        reads: true,
                        writes: true,
                        invokes_code: true,
                        allocates_sequence: original.to_ascii_uppercase().contains("NEXTVAL"),
                        ..Effects::NONE
                    },
                    dml: true,
                    ..Classification::default()
                },
            ));
        }
        if let Some(preprocessed) = crate::ddl::preprocess_oracle_ddl(sql)? {
            create_hints = preprocessed.hints;
            rewritten_ddl = Some(preprocessed.sql);
        }
    }
    let sql = rewritten_ddl.as_deref().unwrap_or(text);
    // Tokenize once per text variant, rewriting every placeholder occurrence
    // into an internal occurrence token and fixing its slot lexically before
    // the planner ever visits an expression.
    let parse_with = |text: &str| -> Result<(Vec<Statement>, BindLayout), DbError> {
        let scanned = scan_statement(text, &OracleDialect {}, &crate::binds::RULES)?;
        let statements = shape::parse_with(scanned.tokens, |tokens| {
            Parser::new(&OracleDialect {})
                .with_tokens_with_locations(tokens)
                .parse_statements()
                .map(crate::set_order::as_written)
                .map_err(|error| {
                    // Positions name the text the client sent, not the rewritten one.
                    DbError::Syntax(relocate_message(error.to_string(), text, original))
                })
        })?;
        Ok((statements, scanned.layout))
    };
    let parsed = grammar::parse_statements(sql, plain, parse_with, |text| {
        Ok(scan_statement(text, &OracleDialect {}, &crate::binds::RULES)?.layout)
    })?;
    let mut statements = parsed.statements;
    if statements.len() != 1 {
        return Err(DbError::Syntax(format!(
            "expected one statement, parsed {}",
            statements.len()
        )));
    }
    let mut statement = statements.remove(0);
    // Database and bare-schema DDL is MySQL namespace management; Oracle
    // rejects it before any implicit DDL commit or session state change.
    if matches!(
        statement,
        Statement::CreateDatabase { .. } | Statement::CreateSchema { .. }
    ) {
        return Err(DbError::Unsupported(
            "CREATE DATABASE/SCHEMA is not supported in Oracle mode".into(),
        ));
    }
    crate::headings::pin_headings(&mut statement, original);
    let class = Classification::of(&statement);
    Ok(OracleStatement {
        statement,
        bind_layout: parsed.layout,
        partition_clause: parsed.partition_clause,
        for_update_wait: parsed.for_update_wait,
        extension: None,
        account: None,
        create_hints,
        class,
    })
}

/// A client's `RETURNING <items> INTO <binds>` without its `INTO` list. The
/// OUT binds take no input value: the statement's rows carry one column per
/// OUT bind, in order. Other text, stored program bodies included, is returned
/// unchanged.
fn without_returning_into(sql: &str) -> Result<&str, DbError> {
    let verb: String = sql
        .chars()
        .take_while(char::is_ascii_alphabetic)
        .collect::<String>()
        .to_ascii_uppercase();
    if !matches!(verb.as_str(), "INSERT" | "UPDATE" | "DELETE" | "MERGE")
        || !sql.to_ascii_uppercase().contains("RETURNING")
    {
        return Ok(sql);
    }
    let scanned = scan_statement(sql, &OracleDialect {}, &crate::binds::RULES)?;
    let mut depth = 0usize;
    let mut returning = false;
    let mut items = 1usize;
    let mut into = false;
    let mut targets = 0usize;
    for token in &scanned.tokens {
        match &token.token {
            Token::Whitespace(_) | Token::SemiColon | Token::EOF => {}
            Token::Word(word)
                if depth == 0
                    && word.quote_style.is_none()
                    && word.value.eq_ignore_ascii_case("RETURNING") =>
            {
                returning = true;
                items = 1;
                into = false;
            }
            Token::Word(word)
                if depth == 0
                    && returning
                    && !into
                    && word.quote_style.is_none()
                    && word.value.eq_ignore_ascii_case("INTO") =>
            {
                into = true;
            }
            Token::Placeholder(_) if into => targets += 1,
            Token::Comma if into => {}
            _ if into => return Ok(sql),
            Token::LParen => depth += 1,
            Token::RParen => depth = depth.saturating_sub(1),
            Token::Comma if returning && depth == 0 => items += 1,
            _ => {}
        }
    }
    if !into || targets == 0 {
        return Ok(sql);
    }
    if targets != items {
        return Err(DbError::Syntax(format!(
            "RETURNING names {items} expressions but INTO names {targets} binds"
        )));
    }
    let occurrences = &scanned.layout.occurrences;
    let Some(first) = occurrences.get(occurrences.len().saturating_sub(targets)) else {
        return Ok(sql);
    };
    // Only whitespace separates `INTO` from the first OUT bind.
    let head = sql[..first.byte_start].trim_end();
    let cut = head.len().saturating_sub("INTO".len());
    match head.get(cut..) {
        Some(word) if word.eq_ignore_ascii_case("INTO") => Ok(head[..cut].trim_end()),
        _ => Ok(sql),
    }
}
