//! Session settings and MySQL database commands.

use std::sync::Arc;

use trixdb_catalog::{
    commit_metadata_mutation, delete_namespace_in_txn, ensure_namespace_registered,
};
use trixdb_compiler_port::{Effects, SessionChange, SettingScope, TxnAction};
use trixdb_core::{DbError, IsolationLevel, Rule, Value};

use crate::admission::AdmissionEvent;
use crate::engine::Engine;
use crate::session::{Session, SessionCore};
use crate::transaction::TransactionManager;

impl SessionCore {
    /// Refresh a READ COMMITTED statement snapshot and pinned catalog cut.
    pub fn refresh_read_committed(
        &mut self,
        engine: &Engine,
        txn_manager: &mut TransactionManager,
    ) -> Result<(), DbError> {
        let catalog = Arc::clone(&engine.inner.catalog);
        let generation = Arc::clone(&engine.inner.schema_generation);
        let (_, (new_pinned, new_gen)) = txn_manager
            .txn
            .as_mut()
            .expect("transaction ensured")
            .refresh_snapshot_with(&engine.inner.storage, move || {
                (
                    catalog.pin(),
                    generation.load(std::sync::atomic::Ordering::Acquire),
                )
            })?;
        txn_manager.pinned_catalog = Some(new_pinned);
        // Writes already buffered were shaped by the old definitions: keep
        // their generation so a schema change still rejects them at commit.
        let written = txn_manager.txn.as_ref().is_some_and(|txn| {
            !txn.context().write_buf.is_empty() || !txn.context().conflict_keys.is_empty()
        });
        if !written {
            txn_manager.txn_generation = new_gen;
        }
        Ok(())
    }

    /// Apply a setting that lives in this session alone.
    fn apply_setting(
        &mut self,
        engine: &Engine,
        txn_manager: &mut TransactionManager,
        change: SessionChange,
    ) -> Result<(), DbError> {
        match change {
            SessionChange::SetCurrentSchema(schema) => {
                if schema != "SYS"
                    && engine
                        .inner
                        .catalog
                        .pin()
                        .namespace_user_id(&schema)
                        .is_none()
                {
                    return Err(DbError::UnknownSchema(schema));
                }
                self.language.schema = schema.clone();
                self.namespace_ensured = Some(schema);
                Ok(())
            }
            SessionChange::SetDateFormat(format) => {
                self.language.date_format = format;
                Ok(())
            }
            SessionChange::SetTimestampFormat(format) => {
                self.language.timestamp_format = format;
                Ok(())
            }
            SessionChange::SetDisplayParameter { name, value } => {
                self.language.set_display_parameter(&name, &value)
            }
            SessionChange::SetTimeZone { minutes, region } => {
                self.language.time_zone_minutes = minutes;
                self.language.time_zone_region = region;
                Ok(())
            }
            SessionChange::SetIsolation(isolation) => {
                txn_manager.session_isolation = isolation;
                Ok(())
            }
            SessionChange::SetAutocommit(enabled) => {
                self.apply_txn_action(engine, txn_manager, TxnAction::SetAutocommit(enabled))
            }
            SessionChange::SetUserVariable { name, value } => {
                self.language.set_user_variable(&name, value);
                Ok(())
            }
            SessionChange::SetSystemVariable { name, value } => {
                let key = name
                    .trim_start_matches("@@")
                    .rsplit('.')
                    .next()
                    .unwrap_or(&name)
                    .to_uppercase();
                let wrong = || {
                    DbError::Rule(Rule::WrongVariableValue {
                        name: key.to_lowercase(),
                        value: match &value {
                            Value::Null => "NULL".into(),
                            Value::Varchar(text) => text.clone(),
                            Value::Int64(number) => number.to_string(),
                            other => format!("{other:?}"),
                        },
                    })
                };
                // These steer the transaction, so the assignment is the change
                // itself and not a value to be read back.
                let switch = || match &value {
                    Value::Int64(0) | Value::Bool(false) => Some(false),
                    Value::Int64(1) | Value::Bool(true) => Some(true),
                    Value::Varchar(text) if text.eq_ignore_ascii_case("off") => Some(false),
                    Value::Varchar(text) if text.eq_ignore_ascii_case("on") => Some(true),
                    _ => None,
                };
                let action = match key.as_str() {
                    "AUTOCOMMIT" => TxnAction::SetAutocommit(switch().ok_or_else(wrong)?),
                    "TRANSACTION_READ_ONLY" => TxnAction::SetTransaction {
                        scope: SettingScope::Session,
                        read_only: Some(switch().ok_or_else(wrong)?),
                        isolation: None,
                    },
                    "TRANSACTION_ISOLATION" => TxnAction::SetTransaction {
                        scope: SettingScope::Session,
                        read_only: None,
                        isolation: Some(match &value {
                            Value::Varchar(text) => match text.to_ascii_uppercase().as_str() {
                                "REPEATABLE-READ" => IsolationLevel::RepeatableRead,
                                "READ-COMMITTED" => IsolationLevel::ReadCommitted,
                                level @ ("READ-UNCOMMITTED" | "SERIALIZABLE") => {
                                    return Err(DbError::Unsupported(format!(
                                        "transaction isolation {level}"
                                    )));
                                }
                                _ => return Err(wrong()),
                            },
                            _ => return Err(wrong()),
                        }),
                    },
                    _ => {
                        self.language.set_system_variable(&name, value);
                        return Ok(());
                    }
                };
                self.apply_txn_action(engine, txn_manager, action)
            }
            SessionChange::SetNames => {
                for name in [
                    "CHARACTER_SET_CLIENT",
                    "CHARACTER_SET_CONNECTION",
                    "CHARACTER_SET_RESULTS",
                ] {
                    self.language
                        .set_system_variable(name, Value::Varchar("utf8mb4".into()));
                }
                Ok(())
            }
            SessionChange::UseSchema(schema) => {
                if !self.mysql_database_exists(engine, &schema) {
                    return Err(DbError::UnknownSchema(schema));
                }
                self.language.schema = schema;
                self.language.schema_selected = true;
                self.namespace_ensured = None;
                Ok(())
            }
            SessionChange::CreateDatabase { .. } | SessionChange::DropDatabase { .. } => Err(
                DbError::Internal("database commands are not session settings".into()),
            ),
        }
    }

    /// MySQL database names as `SHOW DATABASES` reports them.
    pub fn mysql_database_names(&self, engine: &Engine) -> Vec<String> {
        // The default namespace always exists and can always be selected.
        let mut names: Vec<String> = vec!["information_schema".into(), "default".into()];
        let state = engine.inner.catalog.pin();
        for (schema, _) in state.namespaces() {
            let shown = schema.to_lowercase();
            if !names.contains(&shown) {
                names.push(shown);
            }
        }
        let current = self.language.schema.to_lowercase();
        if !names.contains(&current) {
            names.push(current);
        }
        names.sort();
        names
    }

    pub fn mysql_database_exists(&self, engine: &Engine, schema: &str) -> bool {
        self.mysql_database_names(engine)
            .iter()
            .any(|name| name.eq_ignore_ascii_case(schema))
    }
}

impl Session {
    /// Apply one session change. What it can change, every compiled statement
    /// of the session was bound under, so all of them are dropped.
    pub(crate) fn change_session(&mut self, change: SessionChange) -> Result<(), DbError> {
        match change {
            SessionChange::CreateDatabase {
                name,
                if_not_exists,
            } => self.create_database(&name, if_not_exists)?,
            SessionChange::DropDatabase { name, if_exists } => {
                self.drop_database(&name, if_exists)?;
            }
            setting => self
                .core
                .apply_setting(&self.engine, &mut self.txn_manager, setting)?,
        }
        self.clear_statements();
        Ok(())
    }

    /// The stages every database command passes: restrictions, the implicit
    /// commit, exclusive schema admission and the privilege on the fresh cut.
    fn begin_database_command(
        &mut self,
        privilege: &str,
    ) -> Result<crate::engine::WriteAdmissionGuard, DbError> {
        self.admit(Effects::schema())?;
        self.precommit_before_ddl()?;
        let admission = self.engine.inner.schema_admission.clone().write_owned();
        let live = self.engine.inner.catalog.pin();
        self.effective_rights().check_system(&live, privilege)?;
        self.observe(AdmissionEvent::Authorized);
        Ok(admission)
    }

    fn create_database(&mut self, name: &str, if_not_exists: bool) -> Result<(), DbError> {
        let _admission = self.begin_database_command("CREATE USER")?;
        if self.core.mysql_database_exists(&self.engine, name) {
            if if_not_exists {
                return Ok(());
            }
            return Err(DbError::DatabaseExists(name.to_lowercase()));
        }
        self.observe(AdmissionEvent::FirstEffect);
        self.observe(AdmissionEvent::NamespaceWrite);
        let inner = &self.engine.inner;
        ensure_namespace_registered(&inner.storage, &inner.catalog, name)?;
        self.observe(AdmissionEvent::Executed);
        Ok(())
    }

    fn drop_database(&mut self, name: &str, if_exists: bool) -> Result<(), DbError> {
        let _admission = self.begin_database_command("DROP USER")?;
        if !self.core.mysql_database_exists(&self.engine, name)
            || name.eq_ignore_ascii_case("information_schema")
        {
            if if_exists {
                return Ok(());
            }
            return Err(DbError::DatabaseMissing(name.to_lowercase()));
        }
        let live = self.engine.inner.catalog.pin();
        let holds_objects = live.views().any(|view| view.schema == name)
            || live.tables().any(|table| table.schema == name)
            || live
                .sequences_list()
                .any(|sequence| sequence.schema == name)
            || live.program_units().any(|unit| unit.schema == name);
        if holds_objects {
            return Err(DbError::DatabaseNotEmpty(name.to_lowercase()));
        }
        self.observe(AdmissionEvent::FirstEffect);
        let inner = &self.engine.inner;
        commit_metadata_mutation(&inner.storage, Some(&inner.catalog), |txn| {
            delete_namespace_in_txn(txn, name);
            Ok(())
        })?;
        // Dropping the selected database leaves none selected.
        if self.core.language.schema == name {
            self.core.language.schema = "DEFAULT".into();
            self.core.language.schema_selected = false;
            self.core.namespace_ensured = None;
        }
        self.observe(AdmissionEvent::Executed);
        Ok(())
    }
}
