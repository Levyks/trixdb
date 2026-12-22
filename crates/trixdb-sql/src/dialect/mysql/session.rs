//! The grammar of MySQL session statements: `SET`, `USE`, `SHOW DATABASES`,
//! database DDL and `DESCRIBE` (G14.B). The engine runs them; only the reading
//! of the text is decided here.

use trixdb_compiler_port::{Target, VariableScope};
use trixdb_core::DbError;
use trixdb_ir::mysql::SqlModes;
use trixdb_syntax::ast::{
    Expr, Ident, ObjectName, ObjectType, SelectItem, SetExpr, Show, ShowFilter, ShowKind,
    Statement, Value,
};
use trixdb_syntax::{Dialect, Kw, Parser, SmolStr, Tk};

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
    let mut parser = Parser::new(sql, Dialect::MySql(modes)).ok()?;
    match keyword.as_str() {
        "DO" => {
            parser.advance();
            let mut expressions = parser.comma_separated(Parser::parse_expr).ok()?;
            parser.finish_statement().ok()?;
            crate::dialect::mysql::conditions::mark(&mut expressions);
            return Some(SessionCommand::Do(expressions));
        }
        "SET" => return set(&mut parser),
        "SHOW" => {
            if let Some(command) = show(&mut parser) {
                return Some(command);
            }
            parser.rewind(0);
        }
        "RESET" => {
            return Some(SessionCommand::Refused(DbError::Syntax(format!(
                "You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version for the right syntax to use near '{sql}' at line 1"
            ))));
        }
        "KILL" => {
            parser.advance();
            let _ = parser.eat_word("CONNECTION") || parser.eat_word("QUERY");
            let id = parser.parse_uint().ok()?;
            parser.finish_statement().ok()?;
            return Some(SessionCommand::Refused(DbError::Mysql {
                code: 1094,
                message: format!("Unknown thread id: {id}"),
            }));
        }
        _ => {}
    }
    let statement = parser.parse_statement().ok()?;
    parser.finish_statement().ok()?;
    Some(match statement {
        // DEFAULT is reserved and names a database only when it is quoted.
        Statement::Use(name) if name.0.iter().any(|part| part.is_word("DEFAULT")) => {
            SessionCommand::Refused(DbError::Syntax(
                "DEFAULT is a reserved word; quote it to select that database".into(),
            ))
        }
        Statement::Use(name) => SessionCommand::Use(name),
        Statement::Show(show) if show.kind == ShowKind::Databases => {
            SessionCommand::ShowDatabases {
                pattern: match show.filter {
                    Some(ShowFilter::Like(pattern)) => Some(pattern.into()),
                    _ => None,
                },
            }
        }
        Statement::CreateDatabase {
            name,
            if_not_exists,
        } => SessionCommand::CreateDatabase {
            name,
            if_not_exists,
        },
        Statement::Drop(mut drop) if drop.object_type == ObjectType::Database => {
            // One name only, as in MariaDB and MySQL (error 1064). Nothing
            // has been committed or dropped when this is refused.
            if drop.names.len() != 1 {
                SessionCommand::Refused(DbError::Syntax(
                    "DROP DATABASE takes exactly one database name".into(),
                ))
            } else {
                SessionCommand::DropDatabase {
                    name: drop.names.remove(0),
                    if_exists: drop.if_exists,
                }
            }
        }
        Statement::ExplainTable(table) => {
            SessionCommand::Stands(Box::new(Statement::Show(Box::new(Show {
                kind: ShowKind::Columns,
                full: false,
                extended: false,
                global: false,
                object: Some(table),
                schema: None,
                filter: None,
            }))))
        }
        _ => return None,
    })
}

/// `SET`, unless it is one of the statements that only share the keyword.
fn set(parser: &mut Parser<'_>) -> Option<SessionCommand> {
    parser.advance();
    let scoped = ["SESSION", "LOCAL", "GLOBAL"]
        .iter()
        .any(|scope| parser.is_word(scope));
    if ["TRANSACTION", "PASSWORD", "ROLE", "RESOURCE"]
        .iter()
        .any(|word| parser.is_word(word))
        || scoped && parser.nth(1).is(Kw::Transaction)
    {
        return None;
    }
    let parsed = parser
        .comma_separated(assignment)
        .and_then(|assignments| parser.finish_statement().map(|()| assignments));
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
        Err(error) => SessionCommand::Refused(error),
    })
}

fn text(text: SmolStr) -> Expr {
    Expr::Value(Value::String(text))
}

/// A name or a string; `None` is `DEFAULT`.
fn name_or_string(parser: &mut Parser<'_>) -> Result<Option<SmolStr>, DbError> {
    if parser.eat_kw(Kw::Default) {
        return Ok(None);
    }
    match parser.kind() {
        Tk::Word | Tk::QuotedName => Ok(Some(parser.parse_ident()?.value)),
        Tk::String => parser.parse_string().map(Some),
        _ => Err(parser.expected("a name")),
    }
}

fn variable(parser: &mut Parser<'_>) -> Result<SmolStr, DbError> {
    match parser.kind() {
        Tk::Word | Tk::QuotedName => Ok(parser.parse_ident()?.value),
        _ => Err(parser.expected("a variable")),
    }
}

fn equals(parser: &mut Parser<'_>) -> Result<(), DbError> {
    if !parser.eat(Tk::Assign) {
        parser.expect(Tk::Eq)?;
    }
    Ok(())
}

fn assignment(parser: &mut Parser<'_>) -> Result<(Target, Option<Expr>), DbError> {
    let follows_name = !matches!(parser.nth(1).kind, Tk::Eq | Tk::Assign);
    if follows_name && parser.eat_word("NAMES") {
        let charset = name_or_string(parser)?;
        let collation = if parser.eat_word("COLLATE") {
            name_or_string(parser)?
        } else {
            None
        };
        return Ok((
            Target::Names(collation.map(String::from)),
            charset.map(text),
        ));
    }
    if follows_name
        && (parser.eat_kws(&[Kw::Character, Kw::Set])
            || parser.eat_kws(&[Kw::Char, Kw::Set])
            || parser.eat_kw(Kw::Charset))
    {
        return Ok((Target::CharacterSet, name_or_string(parser)?.map(text)));
    }
    let mut scope = VariableScope::Session;
    if follows_name {
        if parser.eat_word("GLOBAL") {
            scope = VariableScope::Global;
        } else if parser.is_word("PERSIST") || parser.is_word("PERSIST_ONLY") {
            return Err(DbError::Syntax(
                "persisted variables are not supported".into(),
            ));
        } else {
            let _ = parser.eat_word("SESSION") || parser.eat_word("LOCAL");
        }
    }
    if parser.eat(Tk::At) {
        // @'quoted name'
        let name = name_or_string(parser)?.unwrap_or_default();
        equals(parser)?;
        return Ok((Target::User(name.into()), Some(parser.parse_expr()?)));
    }
    let mut name = String::from(variable(parser)?);
    if let Some(user) = name.strip_prefix('@').filter(|name| !name.starts_with('@')) {
        let user = user.to_string();
        equals(parser)?;
        return Ok((Target::User(user), Some(parser.parse_expr()?)));
    }
    if let Some(system) = name.strip_prefix("@@") {
        let prefix = match system.to_ascii_uppercase().as_str() {
            "GLOBAL" => Some(VariableScope::Global),
            "SESSION" | "LOCAL" => Some(VariableScope::Session),
            _ => None,
        };
        name = system.to_string();
        if let Some(prefix) = prefix
            && parser.eat(Tk::Period)
        {
            scope = prefix;
            name = variable(parser)?.into();
        }
    }
    while parser.eat(Tk::Period) {
        name = format!("{name}.{}", variable(parser)?);
    }
    equals(parser)?;
    let target = Target::System { scope, name };
    if parser.eat_kw(Kw::Default) {
        return Ok((target, None));
    }
    // A word that is no expression of its own names a value.
    for word in ["ON", "ALL", "BINARY", "ROW", "SYSTEM"] {
        if parser.eat_word(word) {
            return Ok((target, Some(text(word.into()))));
        }
    }
    let value = match parser.parse_expr()? {
        Expr::Identifier(ident) if !ident.value.starts_with('@') => text(ident.value),
        other => other,
    };
    Ok((target, Some(value)))
}

/// The `SHOW` forms that are lists kept in system tables or in the session.
fn show(parser: &mut Parser<'_>) -> Option<SessionCommand> {
    parser.advance();
    let count = parser.eat_word("COUNT");
    if count {
        parser.expect(Tk::LParen).ok()?;
        parser.expect(Tk::Star).ok()?;
        parser.expect(Tk::RParen).ok()?;
    }
    let errors = parser.eat_word("ERRORS");
    if errors || parser.eat_word("WARNINGS") {
        let (mut skip, mut limit) = (0, None);
        if !count && parser.eat_kw(Kw::Limit) {
            let first = parser.parse_uint().ok()?;
            limit = Some(first);
            if parser.eat(Tk::Comma) {
                (skip, limit) = (first, Some(parser.parse_uint().ok()?));
            } else if parser.eat_word("OFFSET") {
                skip = parser.parse_uint().ok()?;
            }
        }
        parser.finish_statement().ok()?;
        return Some(SessionCommand::ShowConditions {
            errors,
            count,
            skip,
            limit,
        });
    }
    let mut table = "performance_schema.session_variables";
    if parser.eat_word("GLOBAL") {
        table = "performance_schema.global_variables";
    } else {
        let _ = parser.eat_word("SESSION") || parser.eat_word("LOCAL");
    }
    let (list, filtered) = if parser.eat_word("VARIABLES") {
        (
            format!(
                "SELECT VARIABLE_NAME AS `Variable_name`, VARIABLE_VALUE AS `Value` FROM {table}"
            ),
            "Variable_name",
        )
    } else if parser.eat_word("COLLATION") {
        (
            "SELECT COLLATION_NAME AS `Collation`, CHARACTER_SET_NAME AS `Charset`, ID AS `Id`, \
             IS_DEFAULT AS `Default`, IS_COMPILED AS `Compiled`, SORTLEN AS `Sortlen`, \
             PAD_ATTRIBUTE AS `Pad_attribute` FROM information_schema.COLLATIONS"
                .to_string(),
            "Collation",
        )
    } else if parser.eat_word("CHARSET") || parser.eat_kws(&[Kw::Character, Kw::Set]) {
        (
            "SELECT CHARACTER_SET_NAME AS `Charset`, DESCRIPTION AS `Description`, \
             DEFAULT_COLLATE_NAME AS `Default collation`, MAXLEN AS `Maxlen` FROM \
             information_schema.CHARACTER_SETS"
                .to_string(),
            "Charset",
        )
    } else {
        return None;
    };
    let condition = if parser.eat_kw(Kw::Like) {
        Some(Expr::Like {
            negated: false,
            fold: false,
            expr: Box::new(Expr::Identifier(Ident::with_quote('`', filtered))),
            pattern: Box::new(text(parser.parse_string().ok()?)),
            escape: None,
        })
    } else if parser.eat_kw(Kw::Where) {
        Some(parser.parse_expr().ok()?)
    } else {
        None
    };
    parser.finish_statement().ok()?;
    let listing = format!("SELECT * FROM ({list}) AS `shown` ORDER BY 1");
    let mut statement = match crate::dialect::mysql::statement::parse(&listing, SqlModes(0)) {
        Ok(parsed) => parsed.statement,
        Err(error) => return Some(SessionCommand::Refused(error)),
    };
    if let (Some(condition), Statement::Query(query)) = (condition, &mut statement)
        && let SetExpr::Select(select) = query.body.as_mut()
    {
        select.selection = Some(condition);
        crate::dialect::mysql::conditions::mark(&mut statement);
    }
    Some(SessionCommand::Stands(Box::new(statement)))
}

/// The query whose one row and column is the value of a `SET` expression. The
/// expression tree is placed into it; it is never formatted and parsed again.
pub fn value_query(expression: &Expr, modes: SqlModes) -> Result<Statement, DbError> {
    let mut statement = crate::dialect::mysql::statement::parse("SELECT NULL", modes)?.statement;
    if let Statement::Query(query) = &mut statement
        && let SetExpr::Select(select) = query.body.as_mut()
    {
        select.projection = vec![SelectItem::UnnamedExpr {
            expr: expression.clone(),
            text: SmolStr::default(),
        }];
    }
    // `FROM DUAL` and conditions inside a subquery mean what they mean in any
    // statement.
    crate::dialect::mysql::conditions::mark(&mut statement);
    crate::dialect::mysql::headings::pin_headings(&mut statement);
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
