//! Running MySQL session statements.
//!
//! They read or change session state rather than data. The MySQL frontend owns
//! their grammar; this adapter turns each parsed command into a parser-free
//! engine `SessionChange` (plus a scalar evaluation where needed).

use sqlparser::ast::Expr;
use trixdb_compiler_port::SessionChange;
use trixdb_engine::SessionChangeAuthorization;
use trixdb_core::{ColumnMeta, DataType, DbError, Row, Value};
use trixdb_dialect_mysql::session::{SessionCommand, like_matches, session_command, value_query};

use super::execute::SqlProgramObserver;
use super::Session;
use crate::catalog::CatalogState;
use crate::parser::ParsedStatement;
use crate::prepared::{Execution, Outcome, QueryCursor, SessionStatus};
use crate::rights::EffectiveRights;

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
        let observer = SqlProgramObserver::new(
            #[cfg(feature = "test-support")]
            self.admission_recorder.clone(),
        );
        let authorization = MysqlSessionAuthorization {
            rights: self.effective_rights(),
        };
        let done = match command {
            SessionCommand::Assign { name, value } => {
                let evaluated = self.scalar_of(&value)?;
                let change = if name
                    .strip_prefix('@')
                    .is_some_and(|n| !n.starts_with('@'))
                {
                    SessionChange::SetUserVariable {
                        name,
                        value: evaluated,
                    }
                } else {
                    SessionChange::SetSystemVariable {
                        name,
                        value: evaluated,
                    }
                };
                self.apply_session_change(change, &authorization, &observer)?;
                self.session_done()
            }
            SessionCommand::SetNames => {
                self.apply_session_change(SessionChange::SetNames, &authorization, &observer)?;
                self.session_done()
            }
            SessionCommand::Use(name) => {
                let schema = crate::parser::object_last_name(&name, self.core.language.dialect)?;
                self.apply_session_change(
                    SessionChange::UseSchema(schema),
                    &authorization,
                    &observer,
                )?;
                self.session_done()
            }
            SessionCommand::ShowDatabases { pattern } => {
                let mut names = self.core.mysql_database_names(&self.engine);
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
                let schema = crate::parser::object_last_name(&name, self.core.language.dialect)?;
                self.apply_session_change(
                    SessionChange::CreateDatabase {
                        name: schema,
                        if_not_exists,
                    },
                    &authorization,
                    &observer,
                )?;
                self.session_done()
            }
            SessionCommand::DropDatabase { name, if_exists } => {
                let schema = crate::parser::object_last_name(&name, self.core.language.dialect)?;
                self.apply_session_change(
                    SessionChange::DropDatabase {
                        name: schema,
                        if_exists,
                    },
                    &authorization,
                    &observer,
                )?;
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

    fn apply_session_change<A>(
        &mut self,
        change: SessionChange,
        authorization: &A,
        observer: &SqlProgramObserver,
    ) -> Result<(), DbError>
    where
        A: SessionChangeAuthorization + ?Sized,
    {
        self.core.apply_session_change(
            &self.engine,
            &mut self.txn_manager,
            change,
            authorization,
            observer,
        )?;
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

/// System-authorization snapshot for MySQL database DDL through the engine's
/// session-change dispatcher.
struct MysqlSessionAuthorization {
    rights: EffectiveRights,
}

impl SessionChangeAuthorization for MysqlSessionAuthorization {
    fn authorize_system(
        &self,
        cut: &CatalogState,
        privilege: Option<&str>,
    ) -> Result<(), DbError> {
        if let Some(who) = &self.rights.principal {
            let access = crate::security::Access::of_subject(cut, who.as_subject())
                .ok_or_else(|| crate::rights::no_longer_exists(&who.name))?;
            if let Some(privilege) = privilege
                && !access.has_system(privilege)
            {
                return Err(DbError::InsufficientPrivileges(privilege.to_string()));
            }
        }
        Ok(())
    }
}
