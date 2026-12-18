//! One MySQL statement, from client text to tree, bind layout and
//! classification (G14.B).

use sqlparser::ast::{AssignmentTarget, Expr, Insert, Query, SelectItem, SetExpr, Statement};
use sqlparser::parser::Parser;
use sqlparser::tokenizer::{Token, TokenWithSpan};
use trixdb_catalog::ViewCheckOption;
use trixdb_compiler_port::schema::Partitioning;
use trixdb_core::DbError;

use crate::command::MysqlCommand;
use crate::lexical::loose_call;
use crate::stored::show::Show;
use trixdb_frontend_support::bind::{BindLayout, reject_reserved_markers, scan_statement};
use trixdb_frontend_support::classify::Classification;
use trixdb_frontend_support::origin::relocate_message;
use trixdb_frontend_support::shape;
use trixdb_ir::mysql::SqlModes;

/// A parsed MySQL statement.
#[derive(Debug)]
pub struct MysqlStatement {
    pub statement: Statement,
    pub bind_layout: BindLayout,
    pub class: Classification,
    /// Set for a statement `sqlparser` cannot represent; the tree is then a
    /// placeholder that nothing executes.
    pub command: Option<Box<MysqlCommand>>,
    /// The trailing `WITH [CASCADED | LOCAL] CHECK OPTION` sqlparser does not
    /// carry in its `CREATE VIEW` tree.
    pub view_check_option: Option<ViewCheckOption>,
    /// The `CREATE TABLE` partitioning clause sqlparser cannot represent.
    pub partition_clause: Option<Partitioning>,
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
            view_check_option: None,
            partition_clause: None,
        }
    }
}

/// Peel MySQL's trailing `WITH [CASCADED | LOCAL] CHECK OPTION` from a
/// `CREATE VIEW` token stream; sqlparser's `CREATE VIEW` tree has no field for
/// it and would otherwise reject the suffix as trailing syntax.
fn extract_view_check_option(tokens: &mut Vec<TokenWithSpan>) -> Option<ViewCheckOption> {
    let word = |token: &TokenWithSpan| match &token.token {
        Token::Word(word) if word.quote_style.is_none() => Some(word.value.to_ascii_uppercase()),
        _ => None,
    };
    let significant: Vec<usize> = (0..tokens.len())
        .filter(|at| {
            !matches!(
                tokens[*at].token,
                Token::Whitespace(_) | Token::EOF
            )
        })
        .collect();
    let mut end = significant.len();
    if end > 0 && tokens[significant[end - 1]].token == Token::SemiColon {
        end -= 1;
    }
    let at_word = |index: usize| word(&tokens[significant[index]]);
    if end < 3
        || at_word(end - 1).as_deref() != Some("OPTION")
        || at_word(end - 2).as_deref() != Some("CHECK")
    {
        return None;
    }
    let (length, option) = if end >= 4
        && at_word(end - 4).as_deref() == Some("WITH")
        && at_word(end - 3).as_deref() == Some("CASCADED")
    {
        (4, ViewCheckOption::Cascaded)
    } else if end >= 4
        && at_word(end - 4).as_deref() == Some("WITH")
        && at_word(end - 3).as_deref() == Some("LOCAL")
    {
        (4, ViewCheckOption::Local)
    } else if at_word(end - 3).as_deref() == Some("WITH") {
        (3, ViewCheckOption::Cascaded)
    } else {
        return None;
    };
    if at_word(0).as_deref() != Some("CREATE")
        || !(0..end - length).any(|index| at_word(index).as_deref() == Some("VIEW"))
    {
        return None;
    }
    let start = significant[end - length];
    tokens.truncate(start);
    Some(option)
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

/// `INSERT ... SET a = 1, b = 2` names its columns and values in pairs.
fn assignments_as_values(insert: &mut Insert, modes: SqlModes) -> Result<(), DbError> {
    if insert.assignments.is_empty() {
        return Ok(());
    }
    let mut row = Vec::with_capacity(insert.assignments.len());
    for assignment in std::mem::take(&mut insert.assignments) {
        let AssignmentTarget::ColumnName(name) = assignment.target else {
            return Err(DbError::Syntax(
                "INSERT ... SET assigns one column at a time".into(),
            ));
        };
        insert.columns.push(name);
        row.push(assignment.value);
    }
    let mut source = parse_select_query("VALUES ROW(1)", modes)?;
    if let SetExpr::Values(values) = source.body.as_mut() {
        values.explicit_row = false;
        if let Some(first) = values.rows.first_mut() {
            first.content = row;
        }
    }
    insert.source = Some(Box::new(source));
    Ok(())
}

/// `ALTER TABLE ... DROP CHECK name` and `DROP KEY name` are other spellings of
/// clauses the parser reads: `DROP CONSTRAINT` and `DROP INDEX`.
fn respell_drops(tokens: &mut [TokenWithSpan]) {
    let word = |token: &TokenWithSpan| match &token.token {
        Token::Word(word) if word.quote_style.is_none() => Some(word.value.to_ascii_uppercase()),
        _ => None,
    };
    let significant: Vec<usize> = (0..tokens.len())
        .filter(|at| !matches!(tokens[*at].token, Token::Whitespace(_)))
        .collect();
    if significant
        .first()
        .is_none_or(|at| word(&tokens[*at]).as_deref() != Some("ALTER"))
    {
        return;
    }
    for pair in significant.windows(2) {
        if word(&tokens[pair[0]]).as_deref() != Some("DROP") {
            continue;
        }
        let spelled = match word(&tokens[pair[1]]).as_deref() {
            Some("CHECK") => "CONSTRAINT",
            Some("KEY") => "INDEX",
            _ => continue,
        };
        tokens[pair[1]].token = Token::make_keyword(spelled);
    }
}


/// Syntax the shared parser accepts for other products but MySQL rejects with
/// errno 1064.
fn reject_non_mysql_syntax(statement: &Statement, sql: &str) -> Result<(), DbError> {
    if matches!(statement, Statement::CreateSequence { .. }) {
        return Err(DbError::Unsupported(
            "CREATE SEQUENCE is Oracle syntax".into(),
        ));
    }
    let rejected = match statement {
        Statement::Merge(_) => true,
        Statement::Insert(insert) => insert.returning.is_some(),
        Statement::Update(update) => update.returning.is_some(),
        Statement::Delete(delete) => delete.returning.is_some(),
        _ => false,
    };
    if rejected {
        return Err(DbError::Mysql {
            code: 1064,
            message: format!(
                "You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version for the right syntax to use near '{sql}' at line 1"
            ),
        });
    }
    Ok(())
}

/// MySQL options sqlparser spells differently: `UPDATE IGNORE` is the SQLite
/// `OR IGNORE` conflict clause, and an invisible index option is carried as a
/// private comment the lowering recognizes.
fn rewrite_mysql_tokens(tokens: &mut [TokenWithSpan]) {
    let word = |token: &TokenWithSpan| match &token.token {
        Token::Word(word) if word.quote_style.is_none() => {
            Some(word.value.to_ascii_uppercase())
        }
        _ => None,
    };
    let significant: Vec<usize> = (0..tokens.len())
        .filter(|at| !matches!(tokens[*at].token, Token::Whitespace(_)))
        .collect();
    if significant.len() >= 2
        && word(&tokens[significant[0]]).as_deref() == Some("UPDATE")
        && word(&tokens[significant[1]]).as_deref() == Some("IGNORE")
    {
        let at = significant[1];
        if at > 0 && matches!(tokens[at - 1].token, Token::Whitespace(_)) {
            tokens[at - 1].token = Token::make_keyword("OR");
        }
    }
    for pair in significant.windows(2).rev() {
        let (previous, at) = (pair[0], pair[1]);
        if word(&tokens[at]).as_deref() != Some("INVISIBLE")
            || !matches!(tokens[previous].token, Token::RParen)
        {
            continue;
        }
        if at > 0 && matches!(tokens[at - 1].token, Token::Whitespace(_)) {
            tokens[at - 1].token = Token::make_keyword("COMMENT");
            tokens[at].token =
                Token::SingleQuotedString(trixdb_frontend_support::ddl::INVISIBLE_INDEX.to_string());
        }
    }
    // sqlparser reads `DEFINER = CURRENT_USER` but not the optional empty
    // parentheses MySQL also accepts. Hiding them as whitespace keeps the
    // original token positions and leaves the account name recognizable.
    for window in significant.windows(5) {
        if word(&tokens[window[0]]).as_deref() == Some("DEFINER")
            && tokens[window[1]].token == Token::Eq
            && word(&tokens[window[2]]).as_deref() == Some("CURRENT_USER")
            && tokens[window[3]].token == Token::LParen
            && tokens[window[4]].token == Token::RParen
        {
            tokens[window[3]].token =
                Token::Whitespace(sqlparser::tokenizer::Whitespace::Space);
            tokens[window[4]].token =
                Token::Whitespace(sqlparser::tokenizer::Whitespace::Space);
        }
    }
    for token in tokens.iter_mut() {
        let Token::Word(ident) = &token.token else { continue };
        if ident.quote_style.is_some()
            || !(ident.value.starts_with("0b") || ident.value.starts_with("0B"))
        {
            continue;
        }
        let digits = &ident.value[2..];
        if !digits.is_empty() && digits.bytes().all(|b| matches!(b, b'0' | b'1')) {
            token.token = Token::SingleQuotedByteStringLiteral(digits.to_string());
        }
    }
    let _ = word;
}

/// Parse the one statement `sql` holds, without leading comments.
fn refused_file_io() -> DbError {
    DbError::Mysql {
        code: 1290,
        message: "The MySQL server is running with the --secure-file-priv option so it cannot execute this statement".into(),
    }
}

/// Whether `tokens` contain the `LOAD DATA|XML` or `INTO OUTFILE|DUMPFILE`
/// file-transfer forms, which this server refuses like MySQL with
/// `secure_file_priv` set.
fn file_transfer(tokens: &[TokenWithSpan]) -> bool {
    let words: Vec<String> = tokens
        .iter()
        .filter_map(|token| match &token.token {
            Token::Word(word) if word.quote_style.is_none() => {
                Some(word.value.to_ascii_uppercase())
            }
            Token::Whitespace(_) => None,
            _ => Some(String::new()),
        })
        .collect();
    if matches!(words.first().map(String::as_str), Some("LOAD"))
        && matches!(words.get(1).map(String::as_str), Some("DATA" | "XML"))
    {
        return true;
    }
    words.windows(2).any(|pair| {
        pair == ["LOAD", "DATA"]
            || pair == ["LOAD", "XML"]
            || pair == ["INTO", "OUTFILE"]
            || pair == ["INTO", "DUMPFILE"]
    })
}

pub fn parse(sql: &str, modes: SqlModes) -> Result<MysqlStatement, DbError> {
    let dialect = crate::lexical::grammar(modes);
    reject_reserved_markers(sql, dialect)?;
    if file_transfer(&scan_statement(sql, dialect, &crate::binds::RULES)?.tokens) {
        return Err(refused_file_io());
    }
    if let Some(command) = crate::command::parse(sql, modes)? {
        return Ok(MysqlStatement::of_command(command));
    }
    if sql
        .get(..4)
        .is_some_and(|word| word.eq_ignore_ascii_case("SHOW"))
    {
        match crate::stored::show::parse(sql, modes)? {
            Some(Show::Listing(query)) => {
                let statement = Statement::Query(query);
                return Ok(MysqlStatement {
                    class: Classification::of(&statement),
                    statement,
                    bind_layout: BindLayout::default(),
                    command: None,
                    view_check_option: None,
                    partition_clause: None,
                });
            }
            Some(Show::Create { kind, name }) => {
                return Ok(MysqlStatement::of_command(MysqlCommand::ShowCreateUnit {
                    kind,
                    name,
                }));
            }
            Some(Show::Command(command)) => {
                return Ok(MysqlStatement::of_command(MysqlCommand::Show(command)));
            }
            None => {}
        }
    }
    let view_check = std::cell::Cell::new(None);
    let partition_clause = std::cell::Cell::new(None);
    let (mut statements, layout) = crate::grammar::parse_statements(sql, |text| {
        let mut scanned = scan_statement(text, dialect, &crate::binds::RULES)?;
        if !modes.has(SqlModes::IGNORE_SPACE)
            && let Some((name, star)) = loose_call(scanned.tokens.iter().map(|token| &token.token))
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
        respell_drops(&mut scanned.tokens);
        rewrite_mysql_tokens(&mut scanned.tokens);
        if let Some(partitioning) = crate::partition::extract_partition_clause(&mut scanned.tokens)?
        {
            partition_clause.set(Some(partitioning));
        }
        if let Some(option) = extract_view_check_option(&mut scanned.tokens) {
            view_check.set(Some(option));
        }
        let statements = shape::parse_with(scanned.tokens, |tokens| {
            Parser::new(dialect)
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
    reject_non_mysql_syntax(&statement, sql)?;
    if let Statement::Insert(insert) = &mut statement {
        assignments_as_values(insert, modes)?;
    }
    crate::grammar::adjust(&mut statement, modes);
    crate::table::resolve_charsets(&mut statement);
    crate::headings::pin_headings(&mut statement, sql);
    let mut class = Classification::of(&statement);
    class.temporary_ddl = matches!(
        &statement,
        Statement::CreateTable(create) if create.temporary
    ) || matches!(
        &statement,
        Statement::Drop {
            object_type: sqlparser::ast::ObjectType::Table,
            temporary: true,
            ..
        }
    );
    Ok(MysqlStatement {
        statement,
        bind_layout: layout,
        class,
        command: None,
        view_check_option: view_check.get(),
        partition_clause: partition_clause.into_inner(),
    })
}
