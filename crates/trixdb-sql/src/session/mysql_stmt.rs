//! Running MySQL session statements.
//!
//! They read or change session state rather than data, so they are answered
//! here instead of going through the planner. The MySQL frontend owns their
//! grammar.

use sqlparser::ast::{Expr, ObjectName};
use trixdb_core::{ColumnMeta, DataType, DbError, Row, Value};
use trixdb_dialect_mysql::session::{SessionCommand, like_matches, session_command, value_query};

use super::{AdmissionEvent, Session};
use crate::parser::ParsedStatement;
use crate::prepared::{Execution, Outcome, QueryCursor, SessionStatus};

impl Session {
    /// Run `sql` when it is a MySQL session statement; `None` otherwise.
    pub(super) fn try_mysql_session_statement(
        &mut self,
        sql: &str,
    ) -> Result<Option<Execution>, DbError> {
        let Some(command) = session_command(sql) else {
            return Ok(None);
        };
        // These run before the statement driver's identity gate.
        self.require_live_identity()?;
        let done = match command {
            SessionCommand::Assign { name, value } => {
                self.assign_variable(&name, &value)?;
                self.session_done()
            }
            SessionCommand::SetNames => {
                for name in [
                    "CHARACTER_SET_CLIENT",
                    "CHARACTER_SET_CONNECTION",
                    "CHARACTER_SET_RESULTS",
                ] {
                    self.core.language
                        .set_system_variable(name, Value::Varchar("utf8mb4".into()));
                }
                self.clear_plan_caches();
                self.session_done()
            }
            SessionCommand::Use(name) => {
                let schema = crate::parser::object_last_name(&name, self.core.language.dialect)?;
                if !self.mysql_database_exists(&schema) {
                    return Err(DbError::UnknownSchema(schema));
                }
                self.core.language.schema = schema;
                self.clear_plan_caches();
                self.core.namespace_ensured = None;
                self.session_done()
            }
            SessionCommand::ShowDatabases { pattern } => {
                let mut names = self.mysql_databases();
                if let Some(pattern) = pattern.as_deref() {
                    names.retain(|name| like_matches(pattern, name));
                }
                let schema = vec![ColumnMeta::new(
                    "Database",
                    DataType::Varchar { max_len: None },
                    false,
                )];
                let rows = names
                    .into_iter()
                    .map(|n| Row {
                        values: vec![Value::Varchar(n)],
                    })
                    .collect();
                self.session_rows(schema, rows)
            }
            SessionCommand::CreateDatabase {
                name,
                if_not_exists,
            } => {
                self.create_database(&name, if_not_exists)?;
                self.session_done()
            }
            SessionCommand::DropDatabase { name, if_exists } => {
                self.drop_database(&name, if_exists)?;
                self.session_done()
            }
            SessionCommand::Describe { statement, sql } => {
                return self
                    .execute_synthetic(ParsedStatement::synthetic(*statement, &sql))
                    .map(Some);
            }
            SessionCommand::Refused(error) => return Err(error),
        };
        Ok(Some(done))
    }

    fn assign_variable(&mut self, name: &str, value: &Expr) -> Result<(), DbError> {
        let evaluated = self.scalar_of(value)?;
        if let Some(user) = name.strip_prefix('@').filter(|n| !n.starts_with('@')) {
            self.core.language.set_user_variable(user, evaluated);
            self.clear_plan_caches();
            return Ok(());
        }
        self.core.language.set_system_variable(name, evaluated);
        self.clear_plan_caches();
        Ok(())
    }

    /// The value of a `SET` expression, found by running the parsed
    /// expression as the select list of a query.
    fn scalar_of(&mut self, expression: &Expr) -> Result<Value, DbError> {
        let statement = value_query(expression)?;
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
        let schema = crate::parser::object_last_name(name, self.core.language.dialect)?;
        let permit = self.admit(trixdb_frontend_support::classify::Effects::schema())?;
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
    /// half-dropped database. Refuse nonempty databases until removal is atomic.
    /// The emptiness check and the
    /// deletion run under exclusive schema admission on one fresh cut, so a
    /// concurrent CREATE TABLE cannot slip in between.
    fn drop_database(&mut self, name: &ObjectName, if_exists: bool) -> Result<(), DbError> {
        let schema = crate::parser::object_last_name(name, self.core.language.dialect)?;
        let permit = self.admit(trixdb_frontend_support::classify::Effects::schema())?;
        self.precommit_for_namespace_ddl()?;
        let admission = self.engine.inner.schema_admission.clone().write_owned();
        let live = self.engine.catalog().pin();
        let authorized = self.authorize_system(&permit, &live, Some("DROP USER"))?;
        if !self.mysql_database_exists(&schema) || schema.eq_ignore_ascii_case("information_schema")
        {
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
        if self.core.language.schema == schema {
            self.core.language.schema = "DEFAULT".into();
            self.clear_plan_caches();
            self.core.namespace_ensured = None;
        }
        self.note(AdmissionEvent::FirstEffect);
        crate::catalog::commit_metadata_mutation(
            self.engine.storage(),
            Some(self.engine.catalog()),
            |txn| {
                crate::catalog::delete_namespace_in_txn(txn, &schema);
                Ok(())
            },
        )?;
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
        let current = self.core.language.schema.to_lowercase();
        if current != "default" && !names.contains(&current) {
            names.push(current);
        }
        names.sort();
        names
    }

    fn mysql_database_exists(&self, schema: &str) -> bool {
        schema.eq_ignore_ascii_case("information_schema")
            || schema.eq_ignore_ascii_case(&self.core.language.schema)
            || self
                .mysql_databases()
                .iter()
                .any(|n| n.eq_ignore_ascii_case(schema))
    }

    fn session_status(&self) -> SessionStatus {
        SessionStatus {
            in_transaction: self.txn_manager.txn.is_some(),
            autocommit: self.effective_autocommit(),
            warning_count: self.core.language.warning_count,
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
