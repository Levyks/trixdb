//! The grammar of MySQL session statements: `SET`, `USE`, `SHOW DATABASES`,
//! database DDL and `DESCRIBE` (G14.B). The engine runs them; only the reading
//! of the text is decided here.

use sqlparser::ast::{
    Expr, ObjectName, ObjectType, SchemaName, SelectItem, SetExpr, ShowStatementFilter,
    ShowStatementFilterPosition, ShowStatementIn, ShowStatementInClause, ShowStatementOptions,
    Statement, Use,
};
use sqlparser::keywords::Keyword;
use sqlparser::parser::{Parser, ParserError};
use sqlparser::tokenizer::Token;
use trixdb_compiler_port::{Target, VariableScope};
use trixdb_core::DbError;
use trixdb_ir::mysql::SqlModes;

/// One session statement, ready to run.
#[derive(Debug)]
pub enum SessionCommand {
    /// `SET` with its assignments in order; `None` is `DEFAULT`.
    Assign(Vec<(Target, Option<Expr>)>),
    Use(ObjectName),
    /// `SHOW DATABASES [LIKE pattern]`.
    ShowDatabases {
        pattern: Option<String>,
    },
    /// `SHOW WARNINGS`, `SHOW ERRORS` and their counts.
    ShowConditions {
        errors: bool,
        count: bool,
        skip: u64,
        limit: Option<u64>,
    },
    CreateDatabase {
        name: ObjectName,
        if_not_exists: bool,
    },
    DropDatabase {
        name: ObjectName,
        if_exists: bool,
    },
    /// Another statement that reads the same: `SHOW COLUMNS` for `DESCRIBE
    /// table`, a query for the lists kept in system tables.
    Stands(Box<Statement>),
    /// `DO expr, ...`: evaluate expressions and discard their values.
    Do(Vec<Expr>),
    /// A recognized form that is refused.
    Refused(DbError),
}

/// The session command `sql` is, if it is one. `SET autocommit` is not: it
/// runs through the statement driver.
pub fn session_command(sql: &str, modes: SqlModes) -> Option<SessionCommand> {
    let keyword: String = sql
        .trim_start()
        .chars()
        .take_while(char::is_ascii_alphabetic)
        .collect::<String>()
        .to_ascii_uppercase();
    let database_ddl = matches!(keyword.as_str(), "CREATE" | "DROP") && {
        let mut words = sql.split_whitespace().skip(1);
        matches!(
            words.next().map(str::to_ascii_uppercase).as_deref(),
            Some("DATABASE" | "SCHEMA")
        )
    };
    if !database_ddl
        && !matches!(
            keyword.as_str(),
            "SET" | "USE" | "DESCRIBE" | "DESC" | "SHOW" | "DO" | "RESET" | "KILL"
        )
    {
        return None;
    }
    let grammar = crate::lexical::grammar(modes);
    let mut parser = Parser::new(grammar).try_with_sql(sql).ok()?;
    match keyword.as_str() {
        "DO" => {
            parser.next_token();
            let expressions = parser.parse_comma_separated(Parser::parse_expr).ok()?;
            let _ = parser.consume_token(&Token::SemiColon);
            parser.expect_token(&Token::EOF).ok()?;
            return Some(SessionCommand::Do(expressions));
        }
        "SET" => return set(&mut parser),
        "SHOW" => {
            if let Some(command) = show(&mut parser, modes) {
                return Some(command);
            }
        }
        "RESET" => {
            return Some(SessionCommand::Refused(DbError::Syntax(format!(
                "You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version for the right syntax to use near '{sql}' at line 1"
            ))));
        }
        "KILL" => {
            parser.next_token();
            let modifier = match &parser.peek_token_ref().token {
                Token::Word(word) if word.quote_style.is_none() => {
                    Some(word.value.to_ascii_uppercase())
                }
                _ => None,
            };
            if matches!(modifier.as_deref(), Some("CONNECTION" | "QUERY")) {
                parser.next_token();
            }
            let id = parser.parse_literal_uint().ok()?;
            let _ = parser.consume_token(&Token::SemiColon);
            parser.expect_token(&Token::EOF).ok()?;
            return Some(SessionCommand::Refused(DbError::Mysql {
                code: 1094,
                message: format!("Unknown thread id: {id}"),
            }));
        }
        _ => {}
    }
    let mut statements = Parser::parse_sql(grammar, sql).ok()?;
    if statements.len() != 1 {
        return None;
    }
    Some(match statements.remove(0) {
        // sqlparser reads any word here; DEFAULT is reserved and names a
        // database only when it is quoted.
        Statement::Use(Use::Object(name))
            if name.0.iter().any(|part| {
                part.as_ident().is_some_and(|ident| {
                    ident.quote_style.is_none() && ident.value.eq_ignore_ascii_case("DEFAULT")
                })
            }) =>
        {
            SessionCommand::Refused(DbError::Syntax(
                "DEFAULT is a reserved word; quote it to select that database".into(),
            ))
        }
        Statement::Use(Use::Object(name) | Use::Database(name) | Use::Schema(name)) => {
            SessionCommand::Use(name)
        }
        Statement::ShowDatabases { show_options, .. } => {
            let pattern = match show_options.filter_position {
                Some(
                    ShowStatementFilterPosition::Infix(ShowStatementFilter::Like(pattern))
                    | ShowStatementFilterPosition::Suffix(ShowStatementFilter::Like(pattern)),
                ) => Some(pattern),
                _ => None,
            };
            SessionCommand::ShowDatabases { pattern }
        }
        Statement::CreateDatabase {
            db_name,
            if_not_exists,
            ..
        } => SessionCommand::CreateDatabase {
            name: db_name,
            if_not_exists,
        },
        Statement::CreateSchema {
            schema_name,
            if_not_exists,
            ..
        } => match schema_name {
            SchemaName::Simple(name) => SessionCommand::CreateDatabase {
                name,
                if_not_exists,
            },
            other => SessionCommand::Refused(DbError::Unsupported(format!(
                "CREATE SCHEMA form `{other}`"
            ))),
        },
        Statement::Drop {
            object_type: ObjectType::Database | ObjectType::Schema,
            if_exists,
            mut names,
            ..
        } => {
            // One name only, as in MariaDB and MySQL (error 1064). Nothing
            // has been committed or dropped when this is refused.
            if names.len() != 1 {
                SessionCommand::Refused(DbError::Syntax(
                    "DROP DATABASE takes exactly one database name".into(),
                ))
            } else {
                SessionCommand::DropDatabase {
                    name: names.remove(0),
                    if_exists,
                }
            }
        }
        Statement::ExplainTable { table_name, .. } => {
            let statement = Statement::ShowColumns {
                extended: false,
                full: false,
                show_options: ShowStatementOptions {
                    show_in: Some(ShowStatementIn {
                        clause: ShowStatementInClause::FROM,
                        parent_type: None,
                        parent_name: Some(table_name),
                    }),
                    starts_with: None,
                    limit: None,
                    limit_from: None,
                    filter_position: None,
                },
            };
            SessionCommand::Stands(Box::new(statement))
        }
        _ => return None,
    })
}

fn word(parser: &Parser) -> Option<String> {
    match &parser.peek_token_ref().token {
        Token::Word(word) if word.quote_style.is_none() => Some(word.value.to_ascii_uppercase()),
        _ => None,
    }
}

fn eat(parser: &mut Parser, wanted: &str) -> bool {
    let found = word(parser).as_deref() == Some(wanted);
    if found {
        parser.next_token();
    }
    found
}

/// `SET`, unless it is one of the statements that only share the keyword.
fn set(parser: &mut Parser) -> Option<SessionCommand> {
    parser.next_token();
    let next_word = |parser: &Parser, at: usize| match &parser.peek_nth_token_ref(at).token {
        Token::Word(word) if word.quote_style.is_none() => {
            Some(word.value.to_ascii_uppercase())
        }
        _ => None,
    };
    let transaction = match word(parser).as_deref() {
        Some("TRANSACTION" | "PASSWORD" | "ROLE" | "RESOURCE") => true,
        Some("SESSION" | "LOCAL" | "GLOBAL") => {
            next_word(parser, 1).as_deref() == Some("TRANSACTION")
        }
        _ => false,
    };
    if transaction {
        return None;
    }
    let parsed = parser
        .parse_comma_separated(assignment)
        .and_then(|assignments| {
            let _ = parser.consume_token(&Token::SemiColon);
            parser.expect_token(&Token::EOF).map(|_| assignments)
        });
    Some(match parsed {
        // `SET autocommit = 0` runs through the statement driver.
        Ok(assignments)
            if matches!(
                assignments.as_slice(),
                [(Target::System { scope: VariableScope::Session, name }, Some(Expr::Value(_)))]
                    if name.eq_ignore_ascii_case("autocommit")
            ) =>
        {
            return None;
        }
        Ok(assignments) => SessionCommand::Assign(assignments),
        Err(error) => SessionCommand::Refused(DbError::Syntax(error.to_string())),
    })
}

fn assignment(parser: &mut Parser) -> Result<(Target, Option<Expr>), ParserError> {
    let string = |parser: &mut Parser| -> Result<Option<String>, ParserError> {
        if parser.parse_keyword(Keyword::DEFAULT) {
            return Ok(None);
        }
        match parser.next_token().token {
            Token::Word(word) => Ok(Some(word.value)),
            Token::SingleQuotedString(text) | Token::DoubleQuotedString(text) => Ok(Some(text)),
            other => Err(ParserError::ParserError(format!(
                "Expected: a name, found: {other}"
            ))),
        }
    };
    let text = |text: String| Expr::value(sqlparser::ast::Value::SingleQuotedString(text));
    let follows_name = |parser: &Parser| {
        !matches!(
            parser.peek_nth_token_ref(1).token,
            Token::Eq | Token::Assignment
        )
    };
    if word(parser).as_deref() == Some("NAMES") && follows_name(parser) {
        parser.next_token();
        let charset = string(parser)?;
        let collation = if eat(parser, "COLLATE") {
            string(parser)?
        } else {
            None
        };
        return Ok((Target::Names(collation), charset.map(text)));
    }
    if matches!(
        word(parser).as_deref(),
        Some("CHARSET" | "CHARACTER" | "CHAR")
    ) && follows_name(parser)
    {
        if !eat(parser, "CHARSET") {
            parser.next_token();
            parser.expect_keyword_is(Keyword::SET)?;
        }
        return Ok((Target::CharacterSet, string(parser)?.map(text)));
    }
    let mut scope = match word(parser).as_deref() {
        Some("GLOBAL") => Some(VariableScope::Global),
        Some("SESSION" | "LOCAL") => Some(VariableScope::Session),
        Some("PERSIST" | "PERSIST_ONLY") => {
            return Err(ParserError::ParserError(
                "persisted variables are not supported".into(),
            ));
        }
        _ => None,
    }
    .filter(|_| follows_name(parser));
    if scope.is_some() {
        parser.next_token();
    }
    let Token::Word(written) = parser.next_token().token else {
        return Err(ParserError::ParserError("Expected: a variable".into()));
    };
    let mut name = written.value;
    if let Some(user) = name.strip_prefix('@').filter(|name| !name.starts_with('@')) {
        let user = match (user, &parser.peek_token_ref().token) {
            // @'quoted name'
            ("", _) => string(parser)?.unwrap_or_default(),
            _ => user.to_string(),
        };
        if !parser.consume_token(&Token::Assignment) {
            parser.expect_token(&Token::Eq)?;
        }
        return Ok((Target::User(user), Some(parser.parse_expr()?)));
    }
    if let Some(system) = name.strip_prefix("@@") {
        name = system.to_string();
        let prefix = match name.to_ascii_uppercase().as_str() {
            "GLOBAL" => Some(VariableScope::Global),
            "SESSION" | "LOCAL" => Some(VariableScope::Session),
            _ => None,
        };
        if prefix.is_some() && parser.consume_token(&Token::Period) {
            scope = prefix;
            let Token::Word(written) = parser.next_token().token else {
                return Err(ParserError::ParserError("Expected: a variable".into()));
            };
            name = written.value;
        }
    }
    while parser.consume_token(&Token::Period) {
        let Token::Word(written) = parser.next_token().token else {
            return Err(ParserError::ParserError("Expected: a variable".into()));
        };
        name = format!("{name}.{}", written.value);
    }
    if !parser.consume_token(&Token::Assignment) {
        parser.expect_token(&Token::Eq)?;
    }
    let target = Target::System {
        scope: scope.unwrap_or(VariableScope::Session),
        name,
    };
    // A word that is no expression of its own names a value.
    if matches!(word(parser).as_deref(), Some("DEFAULT")) {
        parser.next_token();
        return Ok((target, None));
    }
    let bare = match word(parser).as_deref() {
        Some(word @ ("ON" | "ALL" | "BINARY" | "ROW" | "SYSTEM")) => Some(word.to_string()),
        _ => None,
    };
    if let Some(bare) = bare {
        parser.next_token();
        return Ok((target, Some(text(bare))));
    }
    Ok((
        target,
        Some(match parser.parse_expr()? {
            Expr::Identifier(ident) if !ident.value.starts_with('@') => text(ident.value),
            other => other,
        }),
    ))
}

/// The `SHOW` forms `sqlparser` has no tree for.
fn show(parser: &mut Parser, modes: SqlModes) -> Option<SessionCommand> {
    parser.next_token();
    let count = if eat(parser, "COUNT") {
        parser.expect_token(&Token::LParen).ok()?;
        parser.expect_token(&Token::Mul).ok()?;
        parser.expect_token(&Token::RParen).ok()?;
        true
    } else {
        false
    };
    if let Some(kind @ ("WARNINGS" | "ERRORS")) = word(parser).as_deref() {
        let errors = kind == "ERRORS";
        parser.next_token();
        let (mut skip, mut limit) = (0, None);
        if !count && parser.parse_keyword(Keyword::LIMIT) {
            let first = parser.parse_literal_uint().ok()?;
            limit = Some(first);
            if parser.consume_token(&Token::Comma) {
                (skip, limit) = (first, Some(parser.parse_literal_uint().ok()?));
            } else if eat(parser, "OFFSET") {
                skip = parser.parse_literal_uint().ok()?;
            }
        }
        let _ = parser.consume_token(&Token::SemiColon);
        parser.expect_token(&Token::EOF).ok()?;
        return Some(SessionCommand::ShowConditions {
            errors,
            count,
            skip,
            limit,
        });
    }
    let mut table = "performance_schema.session_variables";
    if eat(parser, "GLOBAL") {
        table = "performance_schema.global_variables";
    } else if !eat(parser, "SESSION") {
        eat(parser, "LOCAL");
    }
    let (list, filtered) = match word(parser).as_deref() {
        Some("VARIABLES") => (
            format!(
                "SELECT VARIABLE_NAME AS `Variable_name`, VARIABLE_VALUE AS `Value` FROM {table}"
            ),
            "`Variable_name`",
        ),
        Some("COLLATION") => (
            "SELECT COLLATION_NAME AS `Collation`, CHARACTER_SET_NAME AS `Charset`, ID AS `Id`, \
             IS_DEFAULT AS `Default`, IS_COMPILED AS `Compiled`, SORTLEN AS `Sortlen`, \
             PAD_ATTRIBUTE AS `Pad_attribute` FROM information_schema.COLLATIONS"
                .to_string(),
            "`Collation`",
        ),
        Some("CHARSET" | "CHARACTER") => {
            if !eat(parser, "CHARSET") {
                parser.next_token();
                parser.expect_keyword_is(Keyword::SET).ok()?;
                parser.prev_token();
            } else {
                parser.prev_token();
            }
            (
                "SELECT CHARACTER_SET_NAME AS `Charset`, DESCRIPTION AS `Description`, \
                 DEFAULT_COLLATE_NAME AS `Default collation`, MAXLEN AS `Maxlen` FROM \
                 information_schema.CHARACTER_SETS"
                    .to_string(),
                "`Charset`",
            )
        }
        _ => return None,
    };
    parser.next_token();
    let condition = if parser.parse_keyword(Keyword::LIKE) {
        let pattern = parser.parse_prefix().ok()?;
        Some(Expr::Like {
            negated: false,
            any: false,
            expr: Box::new(Expr::Identifier(sqlparser::ast::Ident::with_quote(
                '`',
                filtered.trim_matches('`'),
            ))),
            pattern: Box::new(pattern),
            escape_char: None,
        })
    } else if parser.parse_keyword(Keyword::WHERE) {
        Some(parser.parse_expr().ok()?)
    } else {
        None
    };
    let _ = parser.consume_token(&Token::SemiColon);
    parser.expect_token(&Token::EOF).ok()?;
    let filter = if condition.is_some() {
        " WHERE NULL"
    } else {
        ""
    };
    let text = format!("SELECT * FROM ({list}) AS `shown`{filter} ORDER BY 1");
    let mut statement = match crate::statement::parse(&text, SqlModes(0)) {
        Ok(parsed) => parsed.statement,
        Err(error) => return Some(SessionCommand::Refused(error)),
    };
    if let (Some(condition), Statement::Query(query)) = (condition, &mut statement)
        && let SetExpr::Select(select) = query.body.as_mut()
    {
        select.selection = Some(condition);
        crate::grammar::adjust(&mut statement, modes);
    }
    Some(SessionCommand::Stands(Box::new(statement)))
}

/// The query whose one row and column is the value of a `SET` expression. The
/// expression tree is placed into it; it is never formatted and parsed again.
pub fn value_query(expression: &Expr, modes: SqlModes) -> Result<Statement, DbError> {
    let mut statement = crate::statement::parse("SELECT NULL", modes)?.statement;
    if let Statement::Query(query) = &mut statement
        && let SetExpr::Select(select) = query.body.as_mut()
    {
        select.projection = vec![SelectItem::UnnamedExpr(expression.clone())];
    }
    // `FROM DUAL` and conditions inside a subquery mean what they mean in any
    // statement.
    crate::grammar::adjust(&mut statement, modes);
    crate::headings::pin_headings(&mut statement, "");
    Ok(statement)
}

/// Whether `name` matches the `LIKE` pattern of a `SHOW` statement, without
/// regard to case.
pub fn like_matches(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.to_lowercase().chars().collect();
    let name: Vec<char> = name.to_lowercase().chars().collect();
    let (mut p, mut n) = (0, 0);
    let mut retry: Option<(usize, usize)> = None;
    while n < name.len() {
        if pattern.get(p) == Some(&'%') {
            retry = Some((p, n));
            p += 1;
        } else if pattern.get(p).is_some_and(|c| *c == '_' || *c == name[n]) {
            p += 1;
            n += 1;
        } else if let Some((star, from)) = retry {
            p = star + 1;
            n = from + 1;
            retry = Some((star, from + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|c| *c == '%')
}

fn name_text(name: &ObjectName) -> String {
    name.0
        .iter()
        .filter_map(|part| part.as_ident())
        .map(|ident| ident.value.clone())
        .collect::<Vec<_>>()
        .join(".")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(sql: &str) -> Option<SessionCommand> {
        session_command(sql, SqlModes::DEFAULT)
    }

    #[test]
    fn session_statements_are_recognized() {
        assert!(command("SET autocommit = 0").is_none());
        assert!(command("SET TRANSACTION READ ONLY").is_none());
        assert!(command("SELECT 1").is_none());
        assert!(matches!(
            command("DROP DATABASE a, b"),
            Some(SessionCommand::Refused(_))
        ));
        assert!(matches!(
            command("SHOW WARNINGS LIMIT 1, 2"),
            Some(SessionCommand::ShowConditions {
                skip: 1,
                limit: Some(2),
                ..
            })
        ));
        assert!(matches!(
            command("SHOW VARIABLES LIKE 'a%'"),
            Some(SessionCommand::Stands(_))
        ));
        assert!(like_matches("a%_c", "Abbc"));
        assert!(!like_matches("a_", "a"));
    }

    #[test]
    fn one_set_assigns_many_targets() {
        let Some(SessionCommand::Assign(assignments)) = command(
            "SET @a = 1, GLOBAL sql_mode = ANSI, @@session.x := DEFAULT, NAMES latin1 COLLATE c",
        ) else {
            panic!("expected assignments");
        };
        let targets: Vec<_> = assignments.into_iter().map(|(target, _)| target).collect();
        assert_eq!(
            targets,
            [
                Target::User("a".into()),
                Target::System {
                    scope: VariableScope::Global,
                    name: "sql_mode".into()
                },
                Target::System {
                    scope: VariableScope::Session,
                    name: "x".into()
                },
                Target::Names(Some("c".into())),
            ]
        );
    }
}
