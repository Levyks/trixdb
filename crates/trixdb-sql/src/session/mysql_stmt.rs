//! MySQL session statements: `SET`, `USE`, `SHOW DATABASES` and `DESCRIBE`.
//!
//! They read or change session state rather than data, so they are parsed
//! with `sqlparser` and answered here instead of going through the planner.

use sqlparser::ast::{Expr, ObjectName, Set, Statement, Use};
use sqlparser::dialect::MySqlDialect;
use sqlparser::parser::Parser;
use trixdb_core::{ColumnMeta, DataType, DbError, Row, Value};

use super::Session;
use crate::prepared::{Execution, Outcome, QueryCursor, SessionStatus};

fn first_keyword(sql: &str) -> String {
    sql.trim_start()
        .chars()
        .take_while(char::is_ascii_alphabetic)
        .collect::<String>()
        .to_ascii_uppercase()
}

fn name_text(name: &ObjectName) -> String {
    name.0
        .iter()
        .filter_map(|part| part.as_ident())
        .map(|ident| ident.value.clone())
        .collect::<Vec<_>>()
        .join(".")
}

impl Session {
    /// Run `sql` when it is a MySQL session statement; `None` otherwise.
    pub(super) fn try_mysql_session_statement(
        &mut self,
        sql: &str,
    ) -> Result<Option<Execution>, DbError> {
        if !matches!(first_keyword(sql).as_str(), "SET" | "USE" | "DESCRIBE" | "DESC" | "SHOW") {
            return Ok(None);
        }
        let Ok(mut statements) = Parser::parse_sql(&MySqlDialect {}, sql) else {
            return Ok(None);
        };
        if statements.len() != 1 {
            return Ok(None);
        }
        match statements.remove(0) {
            Statement::Set(Set::SingleAssignment {
                variable, values, ..
            }) => {
                let name = name_text(&variable);
                if name.eq_ignore_ascii_case("autocommit") || values.len() != 1 {
                    return Ok(None);
                }
                self.assign_variable(&name, &values[0])?;
                Ok(Some(self.session_done()))
            }
            Statement::Set(Set::SetNames { .. } | Set::SetNamesDefault {}) => {
                for name in ["CHARACTER_SET_CLIENT", "CHARACTER_SET_CONNECTION", "CHARACTER_SET_RESULTS"] {
                    self.config.session_params.insert(name.into(), "utf8mb4".into());
                }
                Ok(Some(self.session_done()))
            }
            Statement::Use(Use::Object(name) | Use::Database(name) | Use::Schema(name)) => {
                let schema = crate::ident::object_last_name(&name, crate::Dialect::MySql)?;
                if !self.mysql_database_exists(&schema) {
                    return Err(DbError::UnknownSchema(schema));
                }
                self.config.schema = schema;
                self.namespace_ensured = false;
                Ok(Some(self.session_done()))
            }
            Statement::ShowDatabases { show_options, .. } => {
                use sqlparser::ast::{ShowStatementFilter, ShowStatementFilterPosition as At};
                let pattern: Option<String> = match show_options.filter_position {
                    Some(At::Infix(ShowStatementFilter::Like(p)) | At::Suffix(ShowStatementFilter::Like(p))) => {
                        Some(p)
                    }
                    _ => None,
                };
                let mut names = self.mysql_databases();
                if let Some(pattern) = pattern.as_deref() {
                    let re = |p: &str| {
                        p.chars()
                            .map(|c| match c {
                                '%' => ".*".to_string(),
                                '_' => ".".to_string(),
                                c => regex_escape(c),
                            })
                            .collect::<String>()
                    };
                    let pattern = format!("(?i)^{}$", re(&pattern));
                    if let Ok(matcher) = regex::Regex::new(&pattern) {
                        names.retain(|n| matcher.is_match(n));
                    }
                }
                let schema = vec![ColumnMeta::new("Database", DataType::Varchar { max_len: None }, false)];
                let rows = names
                    .into_iter()
                    .map(|n| Row { values: vec![Value::Varchar(n)] })
                    .collect();
                Ok(Some(self.session_rows(schema, rows)))
            }
            Statement::ExplainTable { table_name, .. } => {
                let target = name_text(&table_name);
                self.execute(&format!("SHOW COLUMNS FROM {target}"), &[]).map(Some)
            }
            _ => Ok(None),
        }
    }

    fn assign_variable(&mut self, name: &str, value: &Expr) -> Result<(), DbError> {
        let evaluated = self.scalar_of(&value.to_string())?;
        if let Some(user) = name.strip_prefix('@').filter(|n| !n.starts_with('@')) {
            self.config.session_params.insert(
                format!("@{}", user.to_uppercase()),
                crate::mysql_vars::encode_user_variable(&evaluated),
            );
            return Ok(());
        }
        let key = name
            .trim_start_matches("@@")
            .rsplit('.')
            .next()
            .unwrap_or(name)
            .to_uppercase();
        self.config
            .session_params
            .insert(key, crate::values::value_to_display_string(&evaluated));
        Ok(())
    }

    /// The value of a constant expression, found by running it as a query.
    fn scalar_of(&mut self, expression: &str) -> Result<Value, DbError> {
        let execution = self.execute(&format!("SELECT {expression}"), &[])?;
        let Outcome::Rows(mut cursor) = execution.outcome else {
            return Ok(Value::Null);
        };
        Ok(cursor
            .next_row()?
            .and_then(|row| row.values.into_iter().next())
            .unwrap_or(Value::Null))
    }

    fn mysql_databases(&self) -> Vec<String> {
        let mut names: Vec<String> = vec!["information_schema".into()];
        let state = self.engine.catalog().pin();
        for (schema, _) in state.namespaces() {
            let shown = schema.to_lowercase();
            if !names.contains(&shown) {
                names.push(shown);
            }
        }
        let current = self.config.schema.to_lowercase();
        if !names.contains(&current) {
            names.push(current);
        }
        names.sort();
        names
    }

    fn mysql_database_exists(&self, schema: &str) -> bool {
        schema.eq_ignore_ascii_case("information_schema")
            || schema.eq_ignore_ascii_case(&self.config.schema)
            || self.mysql_databases().iter().any(|n| n.eq_ignore_ascii_case(schema))
    }

    fn session_status(&self) -> SessionStatus {
        SessionStatus {
            in_transaction: self.txn.is_some(),
            autocommit: self.effective_autocommit(),
            warning_count: 0,
        }
    }

    fn session_done(&self) -> Execution {
        Execution {
            outcome: Outcome::Command,
            status: self.session_status(),
        }
    }

    fn session_rows(&self, schema: Vec<ColumnMeta>, rows: Vec<Row>) -> Execution {
        Execution {
            outcome: Outcome::Rows(QueryCursor::from_parts(schema, rows)),
            status: self.session_status(),
        }
    }
}

fn regex_escape(c: char) -> String {
    if c.is_alphanumeric() || c == ' ' {
        c.to_string()
    } else {
        format!("\\{c}")
    }
}
