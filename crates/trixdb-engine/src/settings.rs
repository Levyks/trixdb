//! Session settings and MySQL database commands.

use std::sync::Arc;

use trixdb_catalog::{
    commit_metadata_mutation, delete_namespace_in_txn, ensure_namespace_registered,
};
use trixdb_compiler_port::{Effects, SessionChange, SettingScope, Target, TxnAction, VariableScope};
use trixdb_core::{DbError, Value};
use trixdb_ir::mysql::Ty;

use crate::admission::AdmissionEvent;
use crate::engine::Engine;
use crate::session::{Session, SessionCore};
use crate::transaction::TransactionManager;
use crate::variables::Consequence;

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
            SessionChange::Assign(assignments) => self.assign(engine, txn_manager, assignments),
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

    /// Run a `SET`: nothing changes unless every assignment is accepted.
    fn assign(
        &mut self,
        engine: &Engine,
        txn_manager: &mut TransactionManager,
        assignments: Vec<(Target, Option<(Value, Ty)>)>,
    ) -> Result<(), DbError> {
        let mut variables = self.language.variables.clone();
        let diagnostics = Arc::clone(&self.language.diagnostics);
        let mut consequences = Vec::new();
        let mut assigned = Vec::new();
        let text = |value: &Option<(Value, Ty)>| match value {
            Some((Value::Varchar(text), _)) => Some(text.clone()),
            _ => None,
        };
        // A global value is stored at once, so those wait until the session's
        // own are known to be good.
        let (global, session): (Vec<_>, Vec<_>) =
            assignments.into_iter().partition(|(target, _)| {
                matches!(
                    target,
                    Target::System {
                        scope: VariableScope::Global,
                        ..
                    }
                )
            });
        for (target, value) in session.into_iter().chain(global) {
            match target {
                Target::User(name) => {
                    assigned.push((name, value.unwrap_or((Value::Null, Ty::NULL))));
                }
                Target::System { scope, name } => {
                    let value = value.as_ref().map(|(value, _)| value);
                    consequences.push(variables.assign(scope, &name, value, &diagnostics)?);
                }
                Target::Names(collation) => {
                    variables.set_names(
                        text(&value).as_deref(),
                        collation.as_deref(),
                        &diagnostics,
                    )?;
                }
                Target::CharacterSet => {
                    variables.set_character_set(text(&value).as_deref(), &diagnostics)?;
                }
            }
        }
        self.language.variables = variables;
        for (name, (value, ty)) in assigned {
            self.language.user_variables.set(&name, value, ty);
        }
        for consequence in consequences {
            match consequence {
                Consequence::None => {}
                Consequence::Autocommit(enabled) => {
                    self.apply_txn_action(engine, txn_manager, TxnAction::SetAutocommit(enabled))?;
                }
                Consequence::Isolation(isolation) => self.apply_txn_action(
                    engine,
                    txn_manager,
                    TxnAction::SetTransaction {
                        scope: SettingScope::Session,
                        read_only: None,
                        isolation: Some(isolation),
                    },
                )?,
                Consequence::ReadOnly(read_only) => self.apply_txn_action(
                    engine,
                    txn_manager,
                    TxnAction::SetTransaction {
                        scope: SettingScope::Session,
                        read_only: Some(read_only),
                        isolation: None,
                    },
                )?,
                Consequence::TimeZone(zone) => self.language.set_zone(zone),
                Consequence::InsertId(id) => self.language.last_insert_id = id,
            }
        }
        Ok(())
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
        let inner = &self.engine.inner;
        let catalog = inner.catalog.pin();
        let owned = |owner: &str| owner.eq_ignore_ascii_case(name);
        let nonempty = catalog.tables().any(|table| owned(&table.schema))
            || catalog.views().any(|view| owned(&view.schema))
            || catalog
                .sequences_list()
                .any(|sequence| owned(&sequence.schema))
            || catalog.synonyms().any(|synonym| owned(&synonym.schema))
            || catalog
                .program_units()
                .any(|unit| owned(&unit.schema));
        if nonempty {
            return Err(DbError::DatabaseNotEmpty(name.to_lowercase()));
        }
        self.observe(AdmissionEvent::FirstEffect);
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
