//! MySQL session statements: `SET`, `USE`, `SHOW DATABASES` and `DESCRIBE`.
//!
//! They read or change session state rather than data, so they are parsed
//! with `sqlparser` and answered here instead of going through the planner.

use sqlparser::ast::{
    Expr, ObjectName, SelectItem, Set, SetExpr, ShowStatementIn, ShowStatementInClause,
    ShowStatementOptions, Statement, Use,
};
use sqlparser::dialect::MySqlDialect;
use sqlparser::parser::Parser;
use trixdb_core::{ColumnMeta, DataType, DbError, Row, Value};

use super::{AdmissionEvent, Session};
use crate::parser::ParsedStatement;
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
        let keyword = first_keyword(sql);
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
            return Ok(None);
        }
        let Ok(mut statements) = Parser::parse_sql(&MySqlDialect {}, sql) else {
            return Ok(None);
        };
        if statements.len() != 1 {
            return Ok(None);
        }
        let statement = statements.remove(0);
        // These run before the statement driver's identity gate. `SET
        // autocommit` is not handled here: it continues to the driver, whose
        // commit applies the same rule.
        let is_autocommit = matches!(&statement, Statement::Set(Set::SingleAssignment { variable, .. })
            if name_text(variable).eq_ignore_ascii_case("autocommit"));
        if !is_autocommit {
            self.require_live_identity()?;
        }
        match statement {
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
                self.update_session_config(|config| {
                    for name in ["CHARACTER_SET_CLIENT", "CHARACTER_SET_CONNECTION", "CHARACTER_SET_RESULTS"] {
                        config.session_params.insert(name.into(), "utf8mb4".into());
                    }
                });
                Ok(Some(self.session_done()))
            }
            Statement::Use(Use::Object(name) | Use::Database(name) | Use::Schema(name)) => {
                let schema = crate::ident::object_last_name(&name, trixdb_core::Dialect::MySql)?;
                if !self.mysql_database_exists(&schema) {
                    return Err(DbError::UnknownSchema(schema));
                }
                self.update_session_config(|config| config.schema = schema);
                self.namespace_ensured = None;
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
                    let pattern = format!("(?i)^{}$", re(pattern));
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
            Statement::CreateDatabase { db_name, if_not_exists, .. } => {
                self.create_database(&db_name, if_not_exists)?;
                Ok(Some(self.session_done()))
            }
            Statement::CreateSchema { schema_name, if_not_exists, .. } => {
                let name = match &schema_name {
                    sqlparser::ast::SchemaName::Simple(name) => name.clone(),
                    other => {
                        return Err(DbError::Unsupported(format!("CREATE SCHEMA form `{other}`")));
                    }
                };
                self.create_database(&name, if_not_exists)?;
                Ok(Some(self.session_done()))
            }
            Statement::Drop {
                object_type: sqlparser::ast::ObjectType::Database | sqlparser::ast::ObjectType::Schema,
                if_exists,
                names,
                ..
            } => {
                // One name only, as in MariaDB and MySQL (error 1064). Nothing
                // has been committed or dropped when this is refused.
                let [name] = names.as_slice() else {
                    return Err(DbError::Syntax(
                        "DROP DATABASE takes exactly one database name".into(),
                    ));
                };
                self.drop_database(name, if_exists)?;
                Ok(Some(self.session_done()))
            }
            Statement::ExplainTable { table_name, .. } => {
                // DESCRIBE is SHOW COLUMNS: build that statement from the name
                // as parsed (quoting kept) and run it through the shared driver.
                let sql = format!("SHOW COLUMNS FROM {table_name}");
                let show = Statement::ShowColumns {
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
                self.execute_synthetic(ParsedStatement::synthetic(show, &sql)).map(Some)
            }
            _ => Ok(None),
        }
    }

    fn assign_variable(&mut self, name: &str, value: &Expr) -> Result<(), DbError> {
        let evaluated = self.scalar_of(value)?;
        if let Some(user) = name.strip_prefix('@').filter(|n| !n.starts_with('@')) {
            let encoded = crate::mysql_vars::encode_user_variable(&evaluated);
            self.update_session_config(|config| {
                config
                    .session_params
                    .insert(format!("@{}", user.to_uppercase()), encoded);
            });
            return Ok(());
        }
        let key = name
            .trim_start_matches("@@")
            .rsplit('.')
            .next()
            .unwrap_or(name)
            .to_uppercase();
        let rendered = crate::values::value_to_display_string(&evaluated);
        self.update_session_config(|config| {
            config.session_params.insert(key, rendered);
        });
        Ok(())
    }

    /// The value of a `SET` expression, found by running the parsed
    /// expression as the select list of a query. It is never formatted back
    /// to text and parsed again.
    fn scalar_of(&mut self, expression: &Expr) -> Result<Value, DbError> {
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
        trixdb_dialect_mysql::headings::pin_headings(&mut statement, "");
        // The text is only the plan-cache key; no statement can be spelled so.
        let key = format!("\u{1}SET {expression}");
        let execution = self.execute_synthetic(ParsedStatement::synthetic(statement, &key))?;
        let Outcome::Rows(mut cursor) = execution.outcome else {
            return Ok(Value::Null);
        };
        Ok(cursor
            .next_row()?
            .and_then(|row| row.values.into_iter().next())
            .unwrap_or(Value::Null))
    }

    /// `CREATE DATABASE`: register a namespace. A schema is a user here, so a
    /// restricted session needs `CREATE USER`. MySQL DDL commits implicitly,
    /// and it does so even when the statement is then refused or finds the
    /// database in place; a read-only refusal comes first and commits nothing.
    fn create_database(&mut self, name: &ObjectName, if_not_exists: bool) -> Result<(), DbError> {
        let schema = crate::ident::object_last_name(name, trixdb_core::Dialect::MySql)?;
        let permit = self.admit(crate::effects::Effects::schema())?;
        self.precommit_for_namespace_ddl()?;
        // Existence check and registration happen under exclusive schema
        // admission on a fresh cut, so nothing can appear in between.
        let admission = self.engine.inner.schema_admission.clone().write_owned();
        let live = self.engine.catalog().pin();
        let _authorized = self.authorize_system(&permit, &live, Some("CREATE USER"))?;
        if self.mysql_database_exists(&schema) {
            if if_not_exists {
                return Ok(());
            }
            return Err(crate::dialect::mysql::raise::database_exists(&schema));
        }
        self.note(AdmissionEvent::FirstEffect);
        self.note(AdmissionEvent::NamespaceWrite);
        crate::catalog::ensure_namespace_registered(
            self.engine.storage(),
            self.engine.catalog(),
            &schema,
        )?;
        drop(admission);
        self.note(AdmissionEvent::Executed);
        Ok(())
    }

    /// `DROP DATABASE` (one name; `DROP USER` for a restricted session). Only
    /// an empty namespace is dropped, in one validated catalog mutation.
    /// Dropping a populated one would need every table, view, index, trigger,
    /// grant and dependency removed atomically; the earlier implementation
    /// issued one committing DROP per object, so a failure in the middle left a
    /// half-dropped database. It is refused until G38 can do it atomically (see
    /// review/architecture-v2/results/G02.md). The emptiness check and the
    /// deletion run under exclusive schema admission on one fresh cut, so a
    /// concurrent CREATE TABLE cannot slip in between.
    fn drop_database(&mut self, name: &ObjectName, if_exists: bool) -> Result<(), DbError> {
        let schema = crate::ident::object_last_name(name, trixdb_core::Dialect::MySql)?;
        let permit = self.admit(crate::effects::Effects::schema())?;
        self.precommit_for_namespace_ddl()?;
        let admission = self.engine.inner.schema_admission.clone().write_owned();
        let live = self.engine.catalog().pin();
        let authorized = self.authorize_system(&permit, &live, Some("DROP USER"))?;
        if !self.mysql_database_exists(&schema) || schema.eq_ignore_ascii_case("information_schema") {
            if if_exists {
                return Ok(());
            }
            return Err(crate::dialect::mysql::raise::database_missing(&schema));
        }
        let holds_objects = {
            let state = authorized.cut();
            state.views().any(|v| v.schema == schema) || state.tables().any(|t| t.schema == schema)
        };
        if holds_objects {
            // ER_DB_DROP_RMDIR; nothing has been changed.
            return Err(crate::dialect::mysql::raise::database_not_empty(&schema));
        }
        if self.config.schema == schema {
            self.update_session_config(|config| config.schema = "DEFAULT".into());
            self.namespace_ensured = None;
        }
        self.note(AdmissionEvent::FirstEffect);
        crate::catalog::commit_metadata_mutation(self.engine.storage(), Some(self.engine.catalog()), |txn| {
            crate::catalog::delete_namespace_in_txn(txn, &schema);
            Ok(())
        })?;
        drop(admission);
        self.note(AdmissionEvent::Executed);
        Ok(())
    }

    /// MySQL DDL commits what is pending before it runs, whatever happens to
    /// it next.
    fn precommit_for_namespace_ddl(&mut self) -> Result<(), DbError> {
        self.precommit_before_ddl(false)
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
        names.retain(|n| n != "default");
        let current = self.config.schema.to_lowercase();
        if current != "default" && !names.contains(&current) {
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
