//! The grammar of MySQL session statements: `SET`, `USE`, `SHOW DATABASES`,
//! database DDL and `DESCRIBE` (G14.B). The engine runs them; only the reading
//! of the text is decided here.

use sqlparser::ast::{
    Expr, ObjectName, ObjectType, SchemaName, SelectItem, Set, SetExpr, ShowStatementFilter,
    ShowStatementFilterPosition, ShowStatementIn, ShowStatementInClause, ShowStatementOptions,
    Statement, Use,
};
use sqlparser::dialect::MySqlDialect;
use sqlparser::parser::Parser;
use trixdb_core::DbError;

/// One session statement, ready to run.
#[derive(Debug)]
pub enum SessionCommand {
    /// `SET name = value`, for a user (`@name`) or system variable.
    Assign { name: String, value: Box<Expr> },
    /// `SET NAMES`.
    SetNames,
    Use(ObjectName),
    /// `SHOW DATABASES [LIKE pattern]`.
    ShowDatabases { pattern: Option<String> },
    CreateDatabase { name: ObjectName, if_not_exists: bool },
    DropDatabase { name: ObjectName, if_exists: bool },
    /// `DESCRIBE table`, as the `SHOW COLUMNS` statement it means and the text
    /// that keys its plan.
    Describe { statement: Box<Statement>, sql: String },
    /// A recognized form that is refused.
    Refused(DbError),
}

/// The session command `sql` is, if it is one. `SET autocommit` is not: it
/// runs through the statement driver.
pub fn session_command(sql: &str) -> Option<SessionCommand> {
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
        && !matches!(keyword.as_str(), "SET" | "USE" | "DESCRIBE" | "DESC" | "SHOW")
    {
        return None;
    }
    let mut statements = Parser::parse_sql(&MySqlDialect {}, sql).ok()?;
    if statements.len() != 1 {
        return None;
    }
    Some(match statements.remove(0) {
        Statement::Set(Set::SingleAssignment {
            variable,
            mut values,
            ..
        }) => {
            let name = name_text(&variable);
            if name.eq_ignore_ascii_case("autocommit") || values.len() != 1 {
                return None;
            }
            SessionCommand::Assign {
                name,
                value: Box::new(values.remove(0)),
            }
        }
        Statement::Set(Set::SetNames { .. } | Set::SetNamesDefault {}) => SessionCommand::SetNames,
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
            let sql = format!("SHOW COLUMNS FROM {table_name}");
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
            SessionCommand::Describe {
                statement: Box::new(statement),
                sql,
            }
        }
        _ => return None,
    })
}

/// The query whose one row and column is the value of a `SET` expression. The
/// expression tree is placed into it; it is never formatted and parsed again.
pub fn value_query(expression: &Expr) -> Result<Statement, DbError> {
    let mut probe = Parser::parse_sql(&MySqlDialect {}, "SELECT NULL")
        .map_err(|error| DbError::Internal(error.to_string()))?;
    let Some(mut statement) = probe.pop() else {
        return Err(DbError::Internal("empty SET probe".into()));
    };
    if let Statement::Query(query) = &mut statement
        && let SetExpr::Select(select) = query.body.as_mut()
    {
        select.projection = vec![SelectItem::UnnamedExpr(expression.clone())];
    }
    // `FROM DUAL` inside a subquery means the same as in any statement.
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

/// MySQL `CALL [schema.]name[(args)]` as the block that runs the same call,
/// with the catalog key of the callee. Arguments are read as PL/SQL
/// expressions. `None` for any other statement or name.
pub fn call_as_block(sql: &str) -> Option<(String, String)> {
    let rest = trixdb_core::sqltext::skip_leading_comments(sql).trim_end();
    let rest = rest.trim_end_matches(';').trim_end();
    let word_end = rest.find(char::is_whitespace)?;
    if !rest[..word_end].eq_ignore_ascii_case("CALL") {
        return None;
    }
    let call = rest[word_end..].trim_start();
    let name_end = call
        .find(|c: char| c == '(' || c.is_whitespace())
        .unwrap_or(call.len());
    let mut parts = Vec::new();
    for part in call[..name_end].split('.') {
        let part = part.trim_matches('`');
        let plain = !part.is_empty()
            && part
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '$' | '#'));
        if !plain {
            return None;
        }
        parts.push(part.to_uppercase());
    }
    let name = parts.join(".");
    let block = format!("BEGIN {name}{}; END;", &call[name_end..]);
    Some((block, name))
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

    #[test]
    fn session_statements_are_recognized() {
        assert!(matches!(
            session_command("SET @a = 1"),
            Some(SessionCommand::Assign { .. })
        ));
        assert!(session_command("SET autocommit = 0").is_none());
        assert!(session_command("SELECT 1").is_none());
        assert!(matches!(
            session_command("DROP DATABASE a, b"),
            Some(SessionCommand::Refused(_))
        ));
        assert!(like_matches("a%_c", "Abbc"));
        assert!(!like_matches("a_", "a"));
    }
}
