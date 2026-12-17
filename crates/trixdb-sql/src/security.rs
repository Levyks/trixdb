//! What a statement needs the privilege to do.
//!
//! This is the half of authorization that reads syntax: it resolves the names a
//! statement uses on a catalog cut and lists one requirement per use. The
//! engine decides each of them against the grants current on that cut.

use sqlparser::ast::{
    CreateTableLikeKind, FromTable, MergeAction, ObjectName, ObjectType, Statement, TableFactor,
    TableObject, Visit,
};
use trixdb_catalog::{CatalogState, ProgramUnitKind, ViewDef};
use trixdb_compiler_port::{AccessPlan, AccessRequirement, ViewAccess};
use trixdb_core::DbError;
use trixdb_dialect_oracle::ddl::OracleDdlCommand;

pub use trixdb_catalog::{
    Action, BUILTIN_ROLES, CONNECT_ID, DBA_ID, GrantKey, ObjectClass, PUBLIC_ID, Principal,
    PrincipalKind, Privilege, RESOURCE_ID, SYS_ID, SYSTEM_PRIVILEGES,
};
pub use trixdb_engine::access::{Access, CatalogPrivileges, Subject};

use crate::dialect::{BindConfig, creation_binding};
use crate::names;
use crate::parser::{ParsedStatement, StatementExtension};

struct Plan<'a> {
    catalog: &'a CatalogState,
    config: &'a dyn BindConfig,
    requirements: AccessPlan,
    /// The statement may go on when an object is invisible to the user.
    allow_invisible: bool,
}

/// The requirements of `parsed`, in the order they are reported.
pub(crate) fn access_plan(
    catalog: &CatalogState,
    parsed: &ParsedStatement,
    config: &dyn BindConfig,
) -> Result<AccessPlan, DbError> {
    let mut plan = Plan {
        catalog,
        config,
        requirements: AccessPlan::default(),
        allow_invisible: false,
    };
    match parsed.extension.as_deref() {
        Some(StatementExtension::Ddl(command)) => plan.oracle_command(command)?,
        Some(StatementExtension::InsertAll(insert)) => {
            let (targets, sources) = trixdb_dialect_oracle::insert_all::objects(insert);
            for target in &targets {
                plan.relation(target, Action::Insert)?;
            }
            for source in &sources {
                plan.relation(source, Action::Select)?;
            }
        }
        None => match parsed.command.as_deref() {
            Some(command) => plan.mysql_command(command),
            None => plan.statement(&parsed.statement)?,
        },
    }
    Ok(plan.requirements)
}

/// The base objects the stored query of `view` reads and calls.
pub(crate) fn view_access(catalog: &CatalogState, view: &ViewDef) -> Result<ViewAccess, DbError> {
    let parsed = crate::parser::view_statement(catalog, view)?;
    let config = creation_binding(&view.creation);
    Ok(ViewAccess {
        relations: names::relations(&parsed.statement, &config)
            .iter()
            .map(|name| names::object(name, &config))
            .collect::<Result<_, _>>()?,
        units: called_units(&parsed.statement, catalog, &config),
    })
}

fn called_units<V: Visit>(
    tree: &V,
    catalog: &CatalogState,
    config: &dyn BindConfig,
) -> Vec<(String, String)> {
    crate::routine::called_units(
        tree,
        catalog,
        config.dialect(),
        config.schema(),
        config.routine_package(),
    )
}

impl Plan<'_> {
    fn require(&mut self, requirement: AccessRequirement) {
        self.requirements.require(requirement);
    }

    fn schema_of(&self, name: &ObjectName) -> Result<String, DbError> {
        names::object(name, self.config).map(|(schema, _)| schema)
    }

    fn relation(&mut self, name: &ObjectName, action: Action) -> Result<(), DbError> {
        let target = names::resolved(name, self.config, self.catalog)?;
        self.relation_at(target, action);
        Ok(())
    }

    fn relation_at(&mut self, (schema, name): (String, String), action: Action) {
        self.require(AccessRequirement::Relation {
            schema,
            name,
            action,
            allow_invisible: self.allow_invisible,
        });
    }

    /// Everything `tree` reads needs `SELECT`; `target`, named once among it,
    /// needs `action` instead. Functions it calls need `EXECUTE`.
    fn data<V: Visit>(
        &mut self,
        tree: &V,
        target: Option<(&ObjectName, Action)>,
    ) -> Result<(), DbError> {
        let mut named = names::relations(tree, self.config)
            .iter()
            .map(|name| names::resolved(name, self.config, self.catalog))
            .collect::<Result<Vec<_>, _>>()?;
        if let Some((name, action)) = target {
            let target = names::resolved(name, self.config, self.catalog)?;
            if let Some(at) = named.iter().position(|found| *found == target) {
                named.remove(at);
            }
            self.relation_at(target, action);
        }
        for source in named {
            self.relation_at(source, Action::Select);
        }
        for (schema, name) in names::sequences(tree, self.config) {
            let (schema, name) = self.catalog.resolve_object_name(&schema, &name);
            self.require(AccessRequirement::Sequence { schema, name });
        }
        for (owner, unit) in called_units(tree, self.catalog, self.config) {
            self.require(AccessRequirement::Execute { owner, unit });
        }
        Ok(())
    }

    /// A write to `target`. Reading the rows it returns is reading: `RETURNING`
    /// needs `SELECT` on the target besides the write privilege. Oracle's DML
    /// documentation states that READ or SELECT is needed for the returning
    /// clause; a live reference run has not yet confirmed the error it raises.
    fn write(
        &mut self,
        statement: &Statement,
        target: &ObjectName,
        action: Action,
        returning: bool,
    ) -> Result<(), DbError> {
        self.data(statement, Some((target, action)))?;
        if returning {
            self.relation(target, Action::Select)?;
        }
        Ok(())
    }

    fn create(
        &mut self,
        name: &ObjectName,
        own: &'static str,
        any: &'static str,
    ) -> Result<(), DbError> {
        let schema = self.schema_of(name)?;
        self.require(AccessRequirement::Create { schema, own, any });
        Ok(())
    }

    fn own_or(&mut self, name: &ObjectName, any: &'static str) -> Result<(), DbError> {
        let schema = self.schema_of(name)?;
        self.require(AccessRequirement::Owner { schema, any });
        Ok(())
    }

    /// A form no created user may run.
    fn refuse(&mut self, what: impl Into<String>) {
        self.require(AccessRequirement::Refused(what.into()));
    }

    fn write_target<'s>(&mut self, factor: Option<&'s TableFactor>) -> Option<&'s ObjectName> {
        match factor {
            Some(TableFactor::Table { name, .. }) => Some(name),
            _ => {
                self.refuse("this DML target");
                None
            }
        }
    }

    fn statement(&mut self, statement: &Statement) -> Result<(), DbError> {
        match statement {
            Statement::Query(_) => self.data(statement, None)?,
            Statement::Insert(insert) => {
                let TableObject::TableName(name) = &insert.table else {
                    self.refuse("this DML target");
                    return Ok(());
                };
                if insert.replace_into {
                    self.data(statement, Some((name, Action::Delete)))?;
                }
                if insert.on.is_some() {
                    self.data(statement, Some((name, Action::Update)))?;
                }
                self.write(statement, name, Action::Insert, insert.returning.is_some())?;
            }
            Statement::Update(update) => {
                if let Some(name) = self.write_target(Some(&update.table.relation)) {
                    self.write(statement, name, Action::Update, update.returning.is_some())?;
                }
            }
            Statement::Delete(delete) => {
                let (FromTable::WithFromKeyword(tables) | FromTable::WithoutKeyword(tables)) =
                    &delete.from;
                if let Some(name) = self.write_target(tables.first().map(|table| &table.relation)) {
                    self.write(statement, name, Action::Delete, delete.returning.is_some())?;
                }
            }
            Statement::Merge(merge) => {
                let Some(name) = self.write_target(Some(&merge.table)) else {
                    return Ok(());
                };
                let target = names::resolved(name, self.config, self.catalog)?;
                if merge.output.is_some() {
                    self.relation_at(target.clone(), Action::Select);
                }
                for clause in &merge.clauses {
                    self.relation_at(
                        target.clone(),
                        match clause.action {
                            MergeAction::Insert(_) => Action::Insert,
                            MergeAction::Update(_) => Action::Update,
                            MergeAction::Delete { .. } => Action::Delete,
                        },
                    );
                }
                self.data(statement, None)?;
            }
            Statement::Explain { statement, .. } => self.statement(statement)?,
            Statement::CreateTable(table) => {
                self.create(&table.name, "CREATE TABLE", "CREATE ANY TABLE")?;
                if let Some(
                    CreateTableLikeKind::Plain(like) | CreateTableLikeKind::Parenthesized(like),
                ) = &table.like
                {
                    self.relation(&like.name, Action::Select)?;
                }
                // The table being created is not in the catalog yet.
                self.allow_invisible = table.query.is_none();
                self.data(statement, Some((&table.name, Action::Insert)))?;
            }
            Statement::CreateView(view) => {
                self.create(&view.name, "CREATE VIEW", "CREATE ANY VIEW")?;
                for name in names::relations(&*view.query, self.config) {
                    self.relation(&name, Action::Select)?;
                }
            }
            Statement::CreateIndex(index) => self.own_or(&index.table_name, "CREATE ANY INDEX")?,
            Statement::CreateSequence { name, .. } => {
                self.create(name, "CREATE SEQUENCE", "CREATE ANY SEQUENCE")?;
            }
            Statement::Drop {
                object_type, names, ..
            } => {
                let any = match object_type {
                    ObjectType::Table => "DROP ANY TABLE",
                    ObjectType::View => "DROP ANY VIEW",
                    ObjectType::Index => "DROP ANY INDEX",
                    ObjectType::Sequence => "DROP ANY SEQUENCE",
                    other => {
                        self.refuse(format!("DROP {other}"));
                        return Ok(());
                    }
                };
                for name in names {
                    self.own_or(name, any)?;
                }
            }
            Statement::AlterTable(alter) => self.own_or(&alter.name, "ALTER ANY TABLE")?,
            Statement::RenameTable(renames) => {
                for rename in renames {
                    self.own_or(&rename.old_name, "ALTER ANY TABLE")?;
                    self.create(&rename.new_name, "CREATE TABLE", "CREATE ANY TABLE")?;
                }
            }
            Statement::Truncate(truncate) => {
                for table in &truncate.table_names {
                    self.own_or(&table.name, "DROP ANY TABLE")?;
                }
            }
            Statement::LockTables { .. } => {
                self.require(AccessRequirement::Owner {
                    schema: self.config.schema().to_string(),
                    any: "LOCK ANY TABLE",
                });
            }
            Statement::UnlockTables => {}
            Statement::Analyze(analyze) => match &analyze.table_name {
                // Same rule and same refusal as DBMS_STATS.GATHER_TABLE_STATS.
                Some(name) => {
                    let (schema, name) = names::object(name, self.config)?;
                    self.require(AccessRequirement::Statistics { schema, name });
                }
                None => self.require(AccessRequirement::System("ANALYZE ANY")),
            },
            Statement::ShowTables { .. }
            | Statement::ShowStatus { .. }
            | Statement::ShowVariables { .. }
            | Statement::ShowCollation { .. }
            | Statement::ShowCharset(_) => {}
            // `DESCRIBE` and `SHOW COLUMNS` reveal an object's columns, `SHOW
            // CREATE` its definition: any privilege on it for the first,
            // `SELECT` for the second.
            Statement::ShowColumns { show_options, .. } => {
                if let Some(name) = show_options
                    .show_in
                    .as_ref()
                    .and_then(|show| show.parent_name.as_ref())
                {
                    let (schema, name) = names::resolved(name, self.config, self.catalog)?;
                    self.require(AccessRequirement::Visible { schema, name });
                }
            }
            Statement::ShowCreate { obj_name, .. } => {
                let (schema, name) = names::resolved(obj_name, self.config, self.catalog)?;
                self.require(AccessRequirement::Definition { schema, name });
            }
            other => self.refuse(crate::statement::family(other)),
        }
        Ok(())
    }

    fn oracle_command(&mut self, command: &OracleDdlCommand) -> Result<(), DbError> {
        match command {
            OracleDdlCommand::CommentOnTable { target, .. } => {
                self.own_or(target, "COMMENT ANY TABLE")?;
            }
            OracleDdlCommand::CommentOnColumn { target, .. } => {
                // The last part names the column.
                let mut table = target.clone();
                table.0.pop();
                self.own_or(&table, "COMMENT ANY TABLE")?;
            }
            OracleDdlCommand::CreateSynonym { public: true, .. } => {
                self.require(AccessRequirement::System("CREATE PUBLIC SYNONYM"));
            }
            OracleDdlCommand::CreateSynonym { name, .. } => {
                let schema = self.schema_of(name)?;
                self.require(AccessRequirement::CreateOwn {
                    schema,
                    own: "CREATE SYNONYM",
                    any: "CREATE ANY SYNONYM",
                });
            }
            OracleDdlCommand::DropSynonym { public: true, .. } => {
                self.require(AccessRequirement::System("DROP PUBLIC SYNONYM"));
            }
            OracleDdlCommand::DropSynonym { name, .. } => {
                self.own_or(name, "DROP ANY SYNONYM")?;
            }
            OracleDdlCommand::AlterSequence { name, .. } => {
                self.own_or(name, "ALTER ANY SEQUENCE")?;
            }
            OracleDdlCommand::CreateProgramUnit {
                kind, name, source, ..
            } => {
                let (own, any, _) = unit_privileges(*kind);
                let schema = self.schema_of(name)?;
                let table_schema = if *kind == ProgramUnitKind::Trigger {
                    let header = trixdb_dialect_oracle::plsql::parse_trigger(source)?;
                    let (schema, table) = header
                        .target(self.config.schema())
                        .ok_or_else(|| DbError::Syntax("invalid trigger table name".into()))?;
                    Some(self.catalog.resolve_object_name(&schema, &table).0)
                } else {
                    None
                };
                self.require(AccessRequirement::CreateUnit {
                    schema,
                    own,
                    any,
                    table_schema,
                });
            }
            OracleDdlCommand::DropProgramUnit { kind, name } => {
                self.own_or(name, unit_privileges(*kind).2)?;
            }
            OracleDdlCommand::AlterTrigger { name, .. } => {
                self.own_or(name, "ALTER ANY TRIGGER")?;
            }
            OracleDdlCommand::AlterTable(alter) => {
                self.own_or(&alter.table_name, "ALTER ANY TABLE")?;
            }
            OracleDdlCommand::LockTable { tables, .. } => {
                for table in tables {
                    self.own_or(table, "LOCK ANY TABLE")?;
                }
            }
        }
        Ok(())
    }
}

impl Plan<'_> {
    fn mysql_command(&mut self, command: &trixdb_dialect_mysql::command::MysqlCommand) {
        use trixdb_dialect_mysql::command::MysqlCommand;
        let schema_of = |name: &[String]| match name {
            [schema, _] => schema.to_uppercase(),
            _ => self.config.schema().to_string(),
        };
        let requirement = match command {
            MysqlCommand::CreateUnit(definition) | MysqlCommand::AlterEvent(definition) => {
                let (own, any, _) = unit_privileges(definition.kind);
                let schema = schema_of(&definition.name);
                AccessRequirement::CreateUnit {
                    table_schema: (definition.kind == ProgramUnitKind::Trigger)
                        .then(|| schema.clone()),
                    schema,
                    own,
                    any,
                }
            }
            MysqlCommand::AlterRoutine { kind, name, .. }
            | MysqlCommand::DropUnit { kind, name, .. }
            | MysqlCommand::ShowCreateUnit { kind, name } => AccessRequirement::Owner {
                schema: schema_of(name),
                any: unit_privileges(*kind).2,
            },
            MysqlCommand::Show(_) => return,
        };
        self.require(requirement);
    }
}

/// The system privileges that create a program unit in the user's own schema,
/// create one anywhere, and drop one anywhere.
fn unit_privileges(kind: ProgramUnitKind) -> (&'static str, &'static str, &'static str) {
    match kind {
        ProgramUnitKind::Procedure
        | ProgramUnitKind::Function
        | ProgramUnitKind::PackageSpec
        | ProgramUnitKind::PackageBody => (
            "CREATE PROCEDURE",
            "CREATE ANY PROCEDURE",
            "DROP ANY PROCEDURE",
        ),
        ProgramUnitKind::Trigger => ("CREATE TRIGGER", "CREATE ANY TRIGGER", "DROP ANY TRIGGER"),
        // An event is stored code without parameters; no privilege of its own
        // exists in the shared set.
        ProgramUnitKind::Event => (
            "CREATE PROCEDURE",
            "CREATE ANY PROCEDURE",
            "DROP ANY PROCEDURE",
        ),
    }
}

#[cfg(test)]
mod tests {
    use trixdb_catalog::{GrantKey, Privilege, SYS_ID, decode_grant_key, grant_key};

    #[test]
    fn an_unknown_privilege_tag_is_a_newer_version_not_corruption() {
        let key = grant_key(&GrantKey {
            grantee: 5,
            grantor: SYS_ID,
            privilege: Privilege::System("CREATE TABLE".into()),
        });
        assert!(decode_grant_key(&key).is_ok());
        let mut future = key.clone();
        future[17] = 99;
        let error = decode_grant_key(&future).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("unknown privilege tag 99, written by a newer version"),
            "{error}"
        );
        // A damaged key (too short) is still corruption.
        let error = decode_grant_key(&key[..10]).unwrap_err();
        assert!(error.to_string().contains("corrupt"), "{error}");
    }
}
