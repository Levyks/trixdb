//! Lowering of schema statements to typed commands.
//!
//! Names, types, vendor options and the text of stored expressions are resolved
//! here. Whether the change is legal on the catalog cut, and every write it
//! takes, is the engine's.

use std::ops::ControlFlow;
use trixdb_syntax::visit;

use crate::dialect::oracle::ddl::{AlterSequenceOption, OracleDdlCommand};
use crate::dialect::oracle::raise;
use crate::frontend::ddl::{
    ColumnChange as ChangeSpec, ColumnEdit as EditSpec, ColumnSpec, ConstraintSpec, IdentityKind,
    IndexSpec, KeySpec, index_attributes, prefixed_column,
};
use crate::frontend::expr_bind::Binder;
use trixdb_catalog::{
    ColumnDef, DeleteRule, FUNCTION_INDEX_PREFIX, IdentityGeneration, IndexKind, Label,
    ProgramUnitKind, RightsPolicy, TableDef, TempTableScope, ViewAlgorithm, ViewCheckOption,
};
use trixdb_compiler_port::schema::{
    AlterOperation, AlterTable, ColumnChange, ColumnEdit, ColumnPosition, ColumnRedefinition,
    CreateIndex, CreateProgramUnit, CreateTable, CreateView, DropKind, DropObjects, IdentityColumn,
    IndexKey, NewIndex, NewObject, ObjectTarget, Partitioning, SequenceChange, TableColumn,
    TableConstraint, TableOptions, TableSource,
};
use trixdb_compiler_port::{
    AnalyzeTable, BindLayout, Command, CompileInput, CreateSequence, LockTables, RenameTable,
    SchemaCommand, SessionLockTables, SessionTableLock, TriggerTiming, TruncateTable,
};
use trixdb_core::{ConstraintState, DbError, Row, Rule, Value};
use trixdb_ir::Scope;
use trixdb_syntax::ast::{
    self, AlterColumn, AlterTable as AstAlterTable, AlterTableOperation, CheckOption,
    CreateIndex as AstCreateIndex, CreateIndexKind, CreateTable as AstCreateTable,
    CreateView as AstCreateView, Expr, Ident, ObjectName, ObjectType, OnCommit, References,
    ReferentialAction, SequenceOption, Statement, Stored, Temporary,
    ViewAlgorithm as AstViewAlgorithm,
};

use crate::dialect::{BindConfig, BindConfigExt as _, FrontendOps};
use crate::names;
use crate::parser::{ParsedStatement, StatementExtension, raw_object_spelling, raw_spelling};

/// Where one schema statement is lowered.
struct Lowering<'a> {
    input: &'a CompileInput<'a>,
    config: &'a dyn BindConfig,
    frontend: &'static dyn FrontendOps,
    /// The statement as written, for the text of stored expressions.
    source: &'a str,
}

/// The command of a schema, statistics or lock statement; `None` for any other
/// statement.
pub(crate) fn lower(
    parsed: &ParsedStatement,
    input: &CompileInput<'_>,
) -> Result<Option<Command>, DbError> {
    let lowering = Lowering {
        input,
        config: input.config,
        frontend: input.config.frontend(),
        source: &parsed.original_sql,
    };
    if let Some(command) = parsed.command.as_deref() {
        return crate::mysql_ddl::lower(command, input).map(Some);
    }
    match parsed.extension.as_deref() {
        Some(StatementExtension::Ddl(command)) => {
            return lowering.oracle_command(command).map(Some);
        }
        Some(StatementExtension::InsertAll(_)) => return Ok(None),
        None => {}
    }
    if input.config.dialect() == trixdb_core::Dialect::MySql {
        match &parsed.statement {
            Statement::LockTables(tables) => {
                let mut locks = Vec::with_capacity(tables.len());
                for lock in tables {
                    if lock.alias.is_some() {
                        return Err(DbError::Unsupported(
                            "LOCK TABLES with a table alias is not supported".into(),
                        ));
                    }
                    let ObjectTarget { schema, name } = lowering.resolved(&lock.table)?;
                    locks.push(SessionTableLock {
                        schema,
                        name,
                        write: lock.write,
                    });
                }
                return Ok(Some(Command::SessionLockTables(SessionLockTables {
                    tables: locks,
                })));
            }
            Statement::UnlockTables => return Ok(Some(Command::UnlockTables)),
            _ => {}
        }
    }
    Ok(Some(Command::Schema(match &parsed.statement {
        Statement::CreateTable(create) => {
            let mut table = lowering.create_table(create, parsed.partition_clause.as_ref())?;
            if input.config.dialect() == trixdb_core::Dialect::MySql
                && matches!(
                    &table.partitioning,
                    Some(Partitioning::Fixed { method, key, .. }) if method.is_key() && key.is_empty()
                )
            {
                table
                    .options
                    .recorded
                    .insert("MYSQL_IMPLICIT_PARTITION_KEY".into(), "YES".into());
            }
            if parsed.partition_clause.is_some()
                && input.config.dialect() == trixdb_core::Dialect::Oracle
            {
                let movement = if create.row_movement == Some(true) {
                    "ENABLED"
                } else {
                    "DISABLED"
                };
                table
                    .options
                    .recorded
                    .insert("ROW_MOVEMENT".into(), movement.into());
            }
            SchemaCommand::CreateTable(Box::new(table))
        }
        Statement::CreateView(create) if create.materialized => {
            SchemaCommand::CreateTable(Box::new(lowering.create_materialized_view(create)?))
        }
        Statement::CreateView(create) => lowering.create_view(create)?,
        Statement::CreateIndex(create) => {
            SchemaCommand::CreateIndex(Box::new(lowering.create_index(create)?))
        }
        Statement::CreateSequence(create) => {
            let target = lowering.target(&create.name)?;
            SchemaCommand::CreateSequence(CreateSequence {
                if_not_exists: create.if_not_exists,
                ..lowering.sequence(target, &create.options)?
            })
        }
        Statement::AlterTable(alter) => lowering.alter_table(alter)?,
        Statement::Drop(drop) => {
            let targets = lowering.targets(&drop.names)?;
            let mysql = lowering.config.dialect() == trixdb_core::Dialect::MySql;
            let table = drop.object_type == ObjectType::Table;
            let session_temporary = mysql
                && table
                && (drop.temporary
                    || (!targets.is_empty()
                        && targets.iter().all(|target| {
                            lowering
                                .input
                                .catalog
                                .table(&target.schema, &target.name)
                                .is_some_and(|table| {
                                    lowering.input.catalog.is_session_temporary(table.id)
                                })
                        })));
            SchemaCommand::DropObjects(DropObjects {
                kind: match drop.object_type {
                    ObjectType::Table => DropKind::Table,
                    ObjectType::MaterializedView => DropKind::MaterializedView,
                    ObjectType::View => DropKind::View,
                    ObjectType::Index => DropKind::Index,
                    ObjectType::Sequence => DropKind::Sequence,
                    other => {
                        return Err(DbError::Unsupported(format!(
                            "DROP {} is not supported",
                            other.text()
                        )));
                    }
                },
                targets,
                if_exists: drop.if_exists,
                cascade: drop.cascade,
                session_temporary,
            })
        }
        Statement::RenameTable(renames) => SchemaCommand::RenameTables(
            renames
                .iter()
                .map(|rename| {
                    let old = lowering.target(&rename.old_name)?;
                    let new = lowering.new_object(&rename.new_name)?;
                    Ok(RenameTable {
                        old_schema: old.schema,
                        old_name: old.name,
                        new_schema: new.schema,
                        new_name: new.name,
                        spelling: new.spelling,
                    })
                })
                .collect::<Result<_, DbError>>()?,
        ),
        Statement::Truncate { name, partitions } => {
            let target = lowering.target(name)?;
            SchemaCommand::Truncate(TruncateTable {
                schema: target.schema,
                name: target.name,
                partitions: partitions
                    .as_deref()
                    .map(|partitions| lowering.partition_names(partitions)),
            })
        }
        Statement::Analyze(table) => {
            let Some(name) = table else {
                return Err(DbError::Unsupported(
                    "ANALYZE without a table target is not supported".into(),
                ));
            };
            let ObjectTarget { schema, name } = lowering.target(name)?;
            return Ok(Some(Command::Analyze(AnalyzeTable { schema, name })));
        }
        _ => return Ok(None),
    })))
}

/// What an expression stored by a definition may not do.
#[derive(Clone, Copy)]
enum Purity {
    /// `CHECK`: ORA-02436 for a session value.
    Check,
    /// Virtual columns and index keys.
    Deterministic,
}

impl Lowering<'_> {
    fn name(&self, ident: &Ident) -> String {
        self.frontend.normalize_ident(ident)
    }

    /// A constraint or index name with its declared spelling.
    fn label(&self, ident: &Ident) -> Label {
        Label {
            key: self.name(ident),
            spelling: if self.config.semantics().session_commands {
                raw_spelling(ident)
            } else {
                String::new()
            },
        }
    }

    fn new_index(&self, spec: IndexSpec) -> Result<NewIndex, DbError> {
        let keys = spec
            .keys
            .into_iter()
            .map(|(key, desc)| {
                let key = match key {
                    KeySpec::Column { name, prefix } => IndexKey::Column { name, prefix },
                    KeySpec::Expression(stored) => self.expression_key(&stored)?,
                };
                Ok((key, desc))
            })
            .collect::<Result<Vec<_>, DbError>>()?;
        Ok(NewIndex {
            name: spec.name,
            kind: spec.kind,
            unique: spec.unique,
            declared_constraint: spec.declared_constraint,
            keys,
            existing_expressions: Vec::new(),
            attributes: spec.attributes,
        })
    }

    fn target(&self, name: &ObjectName) -> Result<ObjectTarget, DbError> {
        names::object(name, self.config).map(|(schema, name)| ObjectTarget { schema, name })
    }

    fn targets(&self, names: &[ObjectName]) -> Result<Vec<ObjectTarget>, DbError> {
        names.iter().map(|name| self.target(name)).collect()
    }

    /// The table or view a name denotes after synonyms.
    fn resolved(&self, name: &ObjectName) -> Result<ObjectTarget, DbError> {
        names::resolved(name, self.config, self.input.catalog)
            .map(|(schema, name)| ObjectTarget { schema, name })
    }

    fn new_object(&self, name: &ObjectName) -> Result<NewObject, DbError> {
        let target = self.target(name)?;
        Ok(NewObject {
            schema: target.schema,
            name: target.name,
            spelling: raw_object_spelling(name),
        })
    }

    /// What a definition keeps of an expression: its text as written.
    fn text(&self, stored: &Stored) -> String {
        stored.span.text(self.source).trim().to_string()
    }

    fn expression_key(&self, stored: &Stored) -> Result<IndexKey, DbError> {
        self.check_pure(&stored.expr, Purity::Deterministic)?;
        Ok(IndexKey::Expression {
            sql: self.text(stored),
            canonical: canonical(&stored.expr),
        })
    }

    fn partition_names(&self, idents: &[Ident]) -> Vec<String> {
        let mut names = Vec::with_capacity(idents.len());
        for ident in idents {
            let name = self.name(ident);
            if !names.contains(&name) {
                names.push(name);
            }
        }
        names
    }

    /// Refuse what a stored expression must not read: another query, the
    /// session or the clock. The engine binds the rest once it has the table.
    fn check_pure(&self, expr: &Expr, purity: Purity) -> Result<(), DbError> {
        let impure = || {
            DbError::Rule(match purity {
                Purity::Check => Rule::CheckSystemVariable,
                Purity::Deterministic => Rule::ImpureExpression,
            })
        };
        let mut failure = None;
        let _ = visit::visit_expressions(expr, |node| {
            match node {
                Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. } => {
                    failure = Some(DbError::Rule(Rule::CheckSubquery));
                }
                Expr::Function(call)
                    if self
                        .frontend
                        .is_nondeterministic_call(&call.name.to_string().to_ascii_uppercase()) =>
                {
                    failure = Some(impure());
                }
                Expr::Identifier(ident)
                    if ident.quote_style.is_none()
                        && self
                            .frontend
                            .is_system_value(&ident.value.to_ascii_uppercase()) =>
                {
                    failure = Some(impure());
                }
                _ => {}
            }
            ControlFlow::<()>::Continue(())
        });
        failure.map_or(Ok(()), Err)
    }

    fn sequence(
        &self,
        target: ObjectTarget,
        options: &[SequenceOption],
    ) -> Result<CreateSequence, DbError> {
        let mut create = CreateSequence {
            schema: target.schema,
            name: target.name,
            if_not_exists: false,
            temporary: false,
            has_data_type: false,
            has_owned_by: false,
            start: 1,
            increment: 1,
            min_value: None,
            max_value: None,
            cycle: false,
        };
        let bound = |expr: &Option<Expr>| {
            expr.as_ref()
                .map(|expr| self.sequence_number(expr))
                .transpose()
        };
        for option in options {
            match option {
                SequenceOption::IncrementBy(expr) => {
                    create.increment = self.sequence_number(expr)?;
                }
                SequenceOption::StartWith(expr) => create.start = self.sequence_number(expr)?,
                SequenceOption::MinValue(expr) => create.min_value = bound(expr)?,
                SequenceOption::MaxValue(expr) => create.max_value = bound(expr)?,
                SequenceOption::Cycle(cycle) => create.cycle = *cycle,
                SequenceOption::Cache(_) | SequenceOption::Order(_) => {}
            }
        }
        Ok(create)
    }

    fn sequence_number(&self, expr: &Expr) -> Result<i64, DbError> {
        let mut binder = Binder::new(&[], self.config, self.frontend, BindLayout::empty());
        let bound = binder.bind(expr, &Scope::default())?;
        match bound.eval(&Row::new(Vec::new()))? {
            Value::Int64(value) => Ok(value),
            other => Err(DbError::TypeMismatch(format!(
                "sequence option must be an integer, got {other:?}"
            ))),
        }
    }

    /// A column as a definition stores it, and the constraints written on it.
    fn column(&self, ast: &ast::ColumnDef) -> Result<(TableColumn, Vec<ConstraintSpec>), DbError> {
        let ColumnSpec {
            name,
            data_type,
            declared_type,
            nullable,
            default,
            default_on_null,
            generated,
            identity,
            constraints,
            options,
        } = self.frontend.lower_column(ast)?;
        if let Some(generated) = &generated {
            self.check_pure(&generated.expr, Purity::Deterministic)?;
        }
        let identity = identity
            .map(|identity| {
                Ok::<_, DbError>(IdentityColumn {
                    generation: match identity.kind {
                        IdentityKind::Always => IdentityGeneration::Always,
                        IdentityKind::ByDefault => IdentityGeneration::ByDefault,
                        IdentityKind::ByDefaultOnNull => IdentityGeneration::ByDefaultOnNull,
                        IdentityKind::AutoIncrement => IdentityGeneration::AutoIncrement,
                    },
                    // The engine names it after the table's id.
                    sequence: self.sequence(
                        ObjectTarget {
                            schema: String::new(),
                            name: String::new(),
                        },
                        &identity.options,
                    )?,
                })
            })
            .transpose()?;
        Ok((
            TableColumn {
                name,
                spelling: raw_spelling(&ast.name),
                data_type,
                declared_type,
                nullable,
                default: default.as_ref().map(|default| self.text(default)),
                default_on_null,
                generated: generated.as_ref().map(|expr| self.text(expr)),
                identity,
                options,
            },
            constraints,
        ))
    }

    fn constraint(&self, spec: ConstraintSpec) -> Result<TableConstraint, DbError> {
        Ok(match spec {
            ConstraintSpec::PrimaryKey {
                name,
                columns,
                state,
            } => TableConstraint::PrimaryKey {
                name,
                columns,
                state,
            },
            ConstraintSpec::Unique {
                name,
                columns,
                state,
            } => TableConstraint::Unique {
                name,
                columns,
                state,
            },
            ConstraintSpec::Index(spec) => TableConstraint::Index(Box::new(self.new_index(*spec)?)),
            ConstraintSpec::Check {
                name,
                column,
                check,
                state,
            } => {
                self.check_pure(&check.expr, Purity::Check)?;
                TableConstraint::Check {
                    sql: self.text(&check),
                    name,
                    column,
                    state,
                }
            }
            ConstraintSpec::ForeignKey {
                name,
                index_name,
                columns,
                key,
                state,
            } => self.foreign_key(name, index_name.as_ref(), columns, &key, state)?,
        })
    }

    fn foreign_key(
        &self,
        name: Option<Label>,
        index_name: Option<&Ident>,
        columns: Vec<String>,
        key: &References,
        state: ConstraintState,
    ) -> Result<TableConstraint, DbError> {
        if key.matching {
            return Err(DbError::Unsupported(
                "MATCH and deferrable foreign keys are not supported".into(),
            ));
        }
        let rule = |action: Option<ReferentialAction>| match action {
            None | Some(ReferentialAction::NoAction) => Ok(DeleteRule::NoAction),
            Some(ReferentialAction::Cascade) => Ok(DeleteRule::Cascade),
            Some(ReferentialAction::SetNull) => Ok(DeleteRule::SetNull),
            Some(ReferentialAction::Restrict) => Ok(DeleteRule::Restrict),
            Some(_) => Err(DbError::Rule(Rule::ForeignKeyAction)),
        };
        Ok(TableConstraint::ForeignKey {
            name,
            index: index_name.map(|ident| self.label(ident)),
            columns,
            parent: self.target(&key.table)?,
            parent_columns: key.columns.iter().map(|ident| self.name(ident)).collect(),
            on_delete: rule(key.on_delete)?,
            on_update: rule(key.on_update)?,
            state,
        })
    }

    fn create_table(
        &self,
        create: &AstCreateTable,
        partitioning: Option<&Partitioning>,
    ) -> Result<CreateTable, DbError> {
        if create.query.is_some() && create.like.is_some() {
            return Err(DbError::Unsupported("unsupported CREATE TABLE form".into()));
        }
        let mut columns = Vec::with_capacity(create.columns.len());
        let mut specs = Vec::new();
        for column in &create.columns {
            let (column, constraints) = self.column(column)?;
            columns.push(column);
            specs.extend(constraints);
        }
        for constraint in &create.constraints {
            specs.push(self.frontend.lower_constraint(constraint)?);
        }
        let options = self.frontend.table_options(&create.options)?;
        // The sequence behind the generated column starts at the first key. Zero
        // asks for the default, as MySQL reads it.
        if let Some(first) = options.next_key.filter(|first| *first > 0) {
            for identity in columns
                .iter_mut()
                .filter_map(|column| column.identity.as_mut())
            {
                identity.sequence.start = first;
            }
        }
        let session_temporary = create.temporary == Some(Temporary::Session);
        let temporary = create.temporary.map(|temporary| match temporary {
            Temporary::Session | Temporary::Global(OnCommit::PreserveRows) => {
                TempTableScope::PreserveRows
            }
            Temporary::Global(OnCommit::DeleteRows | OnCommit::Unspecified) => {
                TempTableScope::DeleteRows
            }
        });
        Ok(CreateTable {
            name: self.new_object(&create.name)?,
            if_not_exists: create.if_not_exists,
            temporary,
            session_temporary,
            columns,
            constraints: specs
                .into_iter()
                .map(|spec| self.constraint(spec))
                .collect::<Result<_, _>>()?,
            partitioning: partitioning.cloned(),
            source: self.table_source(create)?,
            options,
        })
    }

    fn table_source(&self, create: &AstCreateTable) -> Result<TableSource, DbError> {
        if let Some(query) = &create.query {
            return Ok(self.query_source(query, None));
        }
        match &create.like {
            Some(like) => self.resolved(like).map(TableSource::Like),
            None => Ok(TableSource::Columns),
        }
    }

    fn query_source(&self, query: &ast::Query, materialized: Option<String>) -> TableSource {
        TableSource::Query {
            query: crate::subquery_runner::source_query(query.clone(), self.config),
            // Both languages find a column by its folded key; the spelling of the
            // heading is kept beside it.
            fold_names: {
                let semantics = self.config.semantics();
                semantics.upper_cases_view_columns || semantics.folds_inferred_names
            },
            merge_by_name: self.config.semantics().session_commands,
            materialized,
        }
    }

    /// `CREATE MATERIALIZED VIEW name AS query`: a table holding the query's
    /// rows, with the query kept so `DBMS_MVIEW.REFRESH` can rebuild them. It
    /// is the `ON DEMAND` kind, never refreshed on its own.
    fn create_materialized_view(&self, create: &AstCreateView) -> Result<CreateTable, DbError> {
        if create.or_replace || create.if_not_exists || !create.columns.is_empty() {
            return Err(DbError::Unsupported(
                "unsupported CREATE MATERIALIZED VIEW form".into(),
            ));
        }
        let text = create.query_span.text(self.source).to_string();
        Ok(CreateTable {
            name: self.new_object(&create.name)?,
            if_not_exists: false,
            temporary: None,
            session_temporary: false,
            columns: Vec::new(),
            constraints: Vec::new(),
            partitioning: None,
            source: self.query_source(&create.query, Some(text)),
            options: TableOptions::default(),
        })
    }

    /// The defining query is bound now, so a view that cannot run is refused;
    /// every use binds the stored query again on its own cut.
    fn create_view(&self, create: &AstCreateView) -> Result<SchemaCommand, DbError> {
        let mysql = self.config.dialect() == trixdb_core::Dialect::MySql;
        if !mysql && (create.params.is_some() || create.check_option.is_some()) {
            return Err(DbError::Unsupported("unsupported CREATE VIEW form".into()));
        }
        let mut algorithm = ViewAlgorithm::Undefined;
        let mut rights = RightsPolicy::Definer;
        let mut check_option = ViewCheckOption::None;
        let mut definer_user = String::new();
        let mut definer_host = String::new();
        let mut definer_id = 0;
        if mysql {
            check_option = match create.check_option {
                None => ViewCheckOption::None,
                Some(CheckOption::Cascaded) => ViewCheckOption::Cascaded,
                Some(CheckOption::Local) => ViewCheckOption::Local,
            };
            let current_user = || {
                if self.config.user().is_empty() {
                    self.config.schema().to_string()
                } else {
                    self.config.user().to_string()
                }
            };
            let mut explicit_definer = false;
            let (user, host) = match create.params.as_ref() {
                None => (current_user(), "%".to_string()),
                Some(params) => {
                    if let Some(algorithm_opt) = &params.algorithm {
                        algorithm = match algorithm_opt {
                            AstViewAlgorithm::Undefined => ViewAlgorithm::Undefined,
                            AstViewAlgorithm::Merge => ViewAlgorithm::Merge,
                            AstViewAlgorithm::TempTable => ViewAlgorithm::TempTable,
                        };
                    }
                    if params.invoker == Some(true) {
                        rights = RightsPolicy::CurrentUser;
                    }
                    match &params.definer {
                        Some(account) if !account.user.is_word("CURRENT_USER") => {
                            explicit_definer = true;
                            let host = account.host.as_ref();
                            (
                                account.user.value.to_string(),
                                host.map_or("%", |host| &host.value).to_string(),
                            )
                        }
                        _ => (current_user(), "%".to_string()),
                    }
                }
            };
            let caller = current_user();
            let principal = self
                .input
                .catalog
                .principal(&user)
                .filter(|principal| principal.kind == trixdb_catalog::PrincipalKind::User);
            if explicit_definer && !user.eq_ignore_ascii_case(&caller) && principal.is_none() {
                return Err(DbError::Rule(trixdb_core::Rule::DefinerMissing {
                    user: user.to_string(),
                    host: host.to_string(),
                }));
            }
            definer_id = principal.map(|principal| principal.id).unwrap_or(0);
            definer_user = user;
            definer_host = host;
        }
        let name = self.new_object(&create.name)?;
        let catalog = self.input.catalog;
        if catalog.view(&name.schema, &name.name).is_some()
            && catalog.table(&name.schema, &name.name).is_none()
        {
            if create.if_not_exists {
                return Ok(SchemaCommand::AlreadyExists);
            }
            if !create.or_replace {
                return Err(DbError::TableAlreadyExists(format!(
                    "view {}.{}",
                    name.schema, name.name
                )));
            }
        }
        // A stored definition has no parameters: an occurrence id means
        // something only inside the statement that was sent.
        if self.input.layout.arity > 0 {
            return Err(DbError::Unsupported(
                "parameters are not supported in stored view definitions".into(),
            ));
        }
        let inferred = crate::query::view_columns(
            &create.query,
            self.input,
            // The view being defined starts the expansion path, which refuses
            // a definition that reads itself, also through other views.
            &[(name.schema.clone(), name.name.clone())],
        )?;
        let explicit: Vec<String> = create
            .columns
            .iter()
            .map(|column| self.name(column))
            .collect();
        if !explicit.is_empty() && explicit.len() != inferred.len() {
            return Err(DbError::TypeMismatch(format!(
                "view column list has {} names but query produces {} columns",
                explicit.len(),
                inferred.len()
            )));
        }
        let folds = self.config.semantics().folds_inferred_names;
        let mut columns: Vec<ColumnDef> = Vec::with_capacity(inferred.len());
        for (index, heading) in inferred.iter().enumerate() {
            // A MySQL heading keeps the spelling the query wrote (`id`), but
            // the resolution key is the shared fold, or another dialect could
            // never name the column.
            let name = match explicit.get(index) {
                Some(name) => name.clone(),
                None if folds => self.frontend.fold_unquoted(&heading.name),
                None => heading.name.clone(),
            };
            if columns.iter().any(|column| column.name == name) {
                return Err(DbError::ColumnAlreadyExists(name));
            }
            let mut column =
                ColumnDef::visible(name.clone(), heading.data_type.clone(), heading.nullable)?;
            if folds && explicit.is_empty() && heading.name != name {
                column.spelling.clone_from(&heading.name);
            }
            columns.push(column);
        }
        if columns.is_empty() {
            return Err(DbError::Syntax("CREATE VIEW query has no columns".into()));
        }
        Ok(SchemaCommand::CreateView(Box::new(CreateView {
            name,
            or_replace: create.or_replace,
            if_not_exists: create.if_not_exists,
            columns,
            query_sql: create.query_span.text(self.source).to_string(),
            algorithm,
            rights,
            check_option,
            definer_user,
            definer_host,
            definer_id,
        })))
    }

    fn create_index(&self, create: &AstCreateIndex) -> Result<CreateIndex, DbError> {
        if create.options.hash || create.options.comment.is_some() {
            return Err(DbError::Unsupported(
                "unsupported CREATE INDEX options".into(),
            ));
        }
        if matches!(
            create.kind,
            CreateIndexKind::Fulltext | CreateIndexKind::Spatial
        ) {
            return Err(DbError::Unsupported(
                "unsupported CREATE INDEX options".into(),
            ));
        }
        let Some(name) = &create.name else {
            return Err(DbError::Syntax("CREATE INDEX requires a name".into()));
        };
        if create.columns.is_empty() {
            return Err(DbError::Syntax("CREATE INDEX requires columns".into()));
        }
        let table = self.target(&create.table_name)?;
        let keys = create
            .columns
            .iter()
            .map(|key| {
                let descending = key.options.asc == Some(false);
                let prefixed = match &key.key.expr {
                    Expr::Function(call) => prefixed_column(call),
                    _ => None,
                };
                let key = match (&key.key.expr, prefixed) {
                    (_, Some((name, length))) => IndexKey::Column {
                        name: self.name(name),
                        prefix: Some(length),
                    },
                    (Expr::Identifier(ident), _) => IndexKey::Column {
                        name: self.name(ident),
                        prefix: None,
                    },
                    (expr @ Expr::CompoundIdentifier(_), _) => {
                        return Err(DbError::Unsupported(format!(
                            "index expression `{expr}` is not supported"
                        )));
                    }
                    _ => self.expression_key(&key.key)?,
                };
                Ok((key, descending))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let existing_expressions = match self.input.catalog.table(&table.schema, &table.name) {
            Some(table) => self.indexed_expressions(&table),
            None => Vec::new(),
        };
        Ok(CreateIndex {
            table,
            if_not_exists: create.if_not_exists,
            index: NewIndex {
                name: Some(self.label(name.last())),
                kind: IndexKind::Secondary,
                unique: create.kind == CreateIndexKind::Unique,
                declared_constraint: false,
                keys,
                existing_expressions,
                attributes: index_attributes(&create.options),
            },
        })
    }

    /// The hidden columns that hold an indexed expression of `table`.
    fn indexed_expressions(&self, table: &TableDef) -> Vec<(String, String)> {
        let catalog = self.input.catalog;
        table
            .columns
            .iter()
            .filter(|column| column.hidden && column.name.starts_with(FUNCTION_INDEX_PREFIX))
            .filter_map(|column| {
                let sql = catalog.column_generated_expr(table.id, &column.name)?;
                let expr = self.frontend.parse_scalar_expression(sql).ok()?;
                Some((canonical(&expr), column.name.clone()))
            })
            .collect()
    }

    fn alter_table(&self, alter: &AstAlterTable) -> Result<SchemaCommand, DbError> {
        let table = self.target(&alter.name)?;
        if let Some(AlterTableOperation::DropPartitions(partitions)) = alter
            .operations
            .iter()
            .find(|operation| matches!(operation, AlterTableOperation::DropPartitions(_)))
        {
            if alter.operations.len() != 1 {
                return Err(DbError::Unsupported(
                    "ALTER TABLE supports one partition operation at a time".into(),
                ));
            }
            return Ok(SchemaCommand::DropPartitions {
                table,
                partitions: self.partition_names(partitions),
                if_exists: false,
            });
        }
        self.altered(
            table,
            alter
                .operations
                .iter()
                .map(|operation| self.alter_operation(operation))
                .collect::<Result<_, _>>()?,
        )
    }

    fn altered(
        &self,
        table: ObjectTarget,
        operations: Vec<AlterOperation>,
    ) -> Result<SchemaCommand, DbError> {
        if operations.is_empty() {
            return Err(DbError::Syntax("ALTER TABLE requires an operation".into()));
        }
        Ok(SchemaCommand::AlterTable(AlterTable { table, operations }))
    }

    fn add_column(
        &self,
        column: &ast::ColumnDef,
        if_not_exists: bool,
        position: Option<&ast::ColumnPosition>,
    ) -> Result<AlterOperation, DbError> {
        let (column, constraints) = self.column(column)?;
        Ok(AlterOperation::AddColumn {
            column,
            constraints: constraints
                .into_iter()
                .map(|spec| self.constraint(spec))
                .collect::<Result<_, _>>()?,
            if_not_exists,
            position: position.map(|position| self.position(position)),
            implicit_default: self.config.semantics().session_commands,
        })
    }

    fn position(&self, position: &ast::ColumnPosition) -> ColumnPosition {
        match position {
            ast::ColumnPosition::First => ColumnPosition::First,
            ast::ColumnPosition::After(name) => ColumnPosition::After(self.name(name)),
        }
    }

    /// `MODIFY` and `CHANGE` of MySQL declare the whole column again.
    fn redefine(
        &self,
        old_name: &Ident,
        column: &ast::ColumnDef,
        rename: bool,
        position: Option<&ast::ColumnPosition>,
    ) -> Result<AlterOperation, DbError> {
        let change = self.frontend.lower_change(column)?;
        let auto_increment = change.auto_increment;
        Ok(AlterOperation::RedefineColumn(Box::new(
            ColumnRedefinition {
                change: ColumnChange {
                    name: self.name(old_name),
                    ..self.modify(change)
                },
                rename: rename.then(|| (self.name(&column.name), raw_spelling(&column.name))),
                position: position.map(|position| self.position(position)),
                auto_increment,
            },
        )))
    }

    fn alter_operation(&self, operation: &AlterTableOperation) -> Result<AlterOperation, DbError> {
        let names = |idents: &[Ident]| idents.iter().map(|name| self.name(name)).collect();
        Ok(match operation {
            AlterTableOperation::AddColumn {
                column,
                if_not_exists,
                position,
            } => self.add_column(column, *if_not_exists, position.as_ref())?,
            AlterTableOperation::ModifyColumn { column, position }
                if self.config.semantics().session_commands =>
            {
                self.redefine(&column.name, column, false, position.as_ref())?
            }
            AlterTableOperation::ModifyColumn { column, .. } => {
                AlterOperation::ModifyColumn(self.modify(self.frontend.lower_change(column)?))
            }
            AlterTableOperation::ChangeColumn {
                old_name,
                column,
                position,
            } => self.redefine(old_name, column, true, position.as_ref())?,
            AlterTableOperation::Option(option) if option.name == "AUTO_INCREMENT" => {
                AlterOperation::RestartKeys(option.value.parse().map_err(|_| {
                    DbError::Syntax(format!(
                        "AUTO_INCREMENT takes a number, not {}",
                        option.value
                    ))
                })?)
            }
            AlterTableOperation::Option(option) => {
                return Err(DbError::Unsupported(format!(
                    "unsupported ALTER TABLE operation `{} = {}`",
                    option.name, option.value
                )));
            }
            AlterTableOperation::DropIndex(name) => AlterOperation::DropIndex(self.name(name)),
            AlterTableOperation::AddConstraint(constraint) => AlterOperation::AddConstraint(
                self.constraint(self.frontend.lower_constraint(constraint)?)?,
            ),
            AlterTableOperation::DropColumns {
                names: columns,
                cascade,
                unused: true,
                ..
            } => AlterOperation::SetUnused {
                names: names(columns),
                cascade: *cascade,
            },
            AlterTableOperation::DropColumns {
                names: columns,
                if_exists,
                cascade,
                ..
            } => AlterOperation::DropColumns {
                names: names(columns),
                if_exists: *if_exists,
                cascade: *cascade,
            },
            AlterTableOperation::DropConstraint {
                name,
                if_exists,
                cascade,
            } => AlterOperation::DropConstraint {
                name: self.name(name),
                if_exists: *if_exists,
                cascade: *cascade,
            },
            AlterTableOperation::DropForeignKey(name) => AlterOperation::DropConstraint {
                name: self.name(name),
                if_exists: false,
                cascade: false,
            },
            AlterTableOperation::DropPrimaryKey { cascade } => {
                AlterOperation::DropPrimaryKey { cascade: *cascade }
            }
            AlterTableOperation::AlterColumn { name, change } => {
                AlterOperation::ModifyColumn(self.alter_column(name, change)?)
            }
            AlterTableOperation::RenameColumn { from, to } => AlterOperation::RenameColumn {
                from: self.name(from),
                to: self.name(to),
                spelling: raw_spelling(to),
            },
            AlterTableOperation::RenameTable(name) => {
                AlterOperation::RenameTable(self.new_object(name)?)
            }
            AlterTableOperation::SetConstraintState { name, state } => {
                AlterOperation::SetConstraintState {
                    name: self.name(name),
                    state: *state,
                }
            }
            AlterTableOperation::ValidateConstraint(name) => {
                AlterOperation::ValidateConstraint(self.name(name))
            }
            AlterTableOperation::DropPartitions(_) => {
                return Err(DbError::Internal(
                    "partitions are dropped by their own command".into(),
                ));
            }
        })
    }

    fn modify(&self, change: ChangeSpec) -> ColumnChange {
        let edits = change
            .edits
            .iter()
            .map(|edit| match edit {
                EditSpec::NotNull => ColumnEdit::NotNull,
                EditSpec::Null => ColumnEdit::Null,
                EditSpec::Default(value) => ColumnEdit::Default(self.text(value)),
            })
            .collect();
        ColumnChange {
            edits,
            name: change.name,
            data_type: change.data_type,
            declared_type: change.declared_type,
            default_on_null: change.default_on_null,
            options: Some(change.options),
        }
    }

    fn alter_column(&self, column: &Ident, change: &AlterColumn) -> Result<ColumnChange, DbError> {
        let edit = match change {
            AlterColumn::SetNotNull => ColumnEdit::NotNull,
            AlterColumn::DropNotNull => ColumnEdit::Null,
            AlterColumn::DropDefault => ColumnEdit::DropDefault,
            AlterColumn::SetDefault(value) => {
                crate::frontend::ddl::reject_parameters(&value.expr, "stored column defaults")?;
                ColumnEdit::Default(self.text(value))
            }
            AlterColumn::SetDataType(data_type) => {
                return Ok(self.modify(self.frontend.lower_change(&ast::ColumnDef {
                    name: column.clone(),
                    data_type: Some(data_type.clone()),
                    options: Vec::new(),
                })?));
            }
        };
        Ok(ColumnChange {
            name: self.name(column),
            data_type: None,
            declared_type: None,
            edits: vec![edit],
            default_on_null: false,
            options: None,
        })
    }

    /// A synonym's own name. A public one lives in the `PUBLIC` schema.
    fn synonym(&self, public: bool, name: &ObjectName) -> Result<ObjectTarget, DbError> {
        if !public {
            return self.target(name);
        }
        match self.frontend.object_name_parts(name)?.as_slice() {
            [name] => Ok(name),
            [schema, name] if schema == "PUBLIC" => Ok(name),
            _ => Err(DbError::Syntax(
                "PUBLIC synonym name cannot have a non-PUBLIC schema qualifier".into(),
            )),
        }
        .map(|name: &String| ObjectTarget {
            schema: "PUBLIC".into(),
            name: name.clone(),
        })
    }

    fn oracle_command(&self, command: &OracleDdlCommand) -> Result<Command, DbError> {
        Ok(Command::Schema(match command {
            OracleDdlCommand::CommentOnTable { target, comment } => SchemaCommand::CommentOnTable {
                target: self.target(target)?,
                comment: comment.clone().unwrap_or_default(),
            },
            OracleDdlCommand::CommentOnColumn { target, comment } => {
                let parts = self.frontend.object_name_parts(target)?;
                let (schema, table, column) = match parts.as_slice() {
                    [table, column] => (self.config.schema(), table, column),
                    [schema, table, column] => (schema.as_str(), table, column),
                    _ => {
                        return Err(DbError::Syntax(
                            "COMMENT ON COLUMN requires table.column or schema.table.column".into(),
                        ));
                    }
                };
                SchemaCommand::CommentOnColumn {
                    table: ObjectTarget {
                        schema: schema.to_string(),
                        name: table.clone(),
                    },
                    column: column.clone(),
                    comment: comment.clone().unwrap_or_default(),
                }
            }
            OracleDdlCommand::CreateSynonym {
                or_replace,
                public,
                name,
                target,
            } => SchemaCommand::CreateSynonym {
                or_replace: *or_replace,
                public: *public,
                name: self.synonym(*public, name)?,
                target: self.target(target)?,
            },
            OracleDdlCommand::DropSynonym {
                public,
                if_exists,
                name,
                ..
            } => SchemaCommand::DropSynonym {
                public: *public,
                if_exists: *if_exists,
                name: self.synonym(*public, name)?,
            },
            OracleDdlCommand::AlterSequence { name, options } => {
                if options.is_empty() {
                    return Err(DbError::Syntax(
                        "ALTER SEQUENCE requires at least one option".into(),
                    ));
                }
                SchemaCommand::AlterSequence {
                    target: self.target(name)?,
                    changes: options
                        .iter()
                        .filter_map(|option| {
                            Some(match option {
                                AlterSequenceOption::IncrementBy(value) => {
                                    SequenceChange::Increment(*value)
                                }
                                AlterSequenceOption::MinValue(value) => {
                                    SequenceChange::MinValue(*value)
                                }
                                AlterSequenceOption::MaxValue(value) => {
                                    SequenceChange::MaxValue(*value)
                                }
                                AlterSequenceOption::Cycle(cycle) => SequenceChange::Cycle(*cycle),
                                AlterSequenceOption::Cache(size) => SequenceChange::Cache((*size)?),
                                AlterSequenceOption::Order(_) => return None,
                            })
                        })
                        .collect(),
                }
            }
            OracleDdlCommand::LockTable {
                tables,
                exclusive,
                wait_seconds,
                nowait,
            } => {
                return Ok(Command::LockTables(LockTables {
                    tables: tables
                        .iter()
                        .map(|name| self.resolved(name))
                        .collect::<Result<_, _>>()?,
                    exclusive: *exclusive,
                    wait_seconds: *wait_seconds,
                    nowait: *nowait,
                }));
            }
            OracleDdlCommand::CreateProgramUnit {
                or_replace,
                kind,
                name,
                source,
            } => {
                let target = self.target(name)?;
                let (rights, disabled) = self.check_unit(*kind, &target, source)?;
                SchemaCommand::CreateProgramUnit(Box::new(CreateProgramUnit {
                    or_replace: *or_replace,
                    kind: *kind,
                    target,
                    source: source.clone(),
                    rights,
                    references: crate::definitions::unit_references(
                        self.input.catalog,
                        source,
                        self.config.schema(),
                    ),
                    name_scope: self.config.schema().to_string(),
                    exclusive_name: true,
                    attributes: trixdb_catalog::UnitAttributes {
                        disabled,
                        ..Default::default()
                    },
                    reordered: Vec::new(),
                    renamed_from: None,
                }))
            }
            OracleDdlCommand::DropProgramUnit { kind, name } => SchemaCommand::DropProgramUnit {
                kind: *kind,
                target: self.target(name)?,
                reordered: Vec::new(),
            },
            OracleDdlCommand::AlterTrigger { name, disabled } => SchemaCommand::AlterTrigger {
                target: self.target(name)?,
                disabled: *disabled,
            },
        }))
    }

    /// Refuse a unit the interpreter could not run, and read the rights its
    /// text asks for.
    fn check_unit(
        &self,
        kind: ProgramUnitKind,
        target: &ObjectTarget,
        source: &str,
    ) -> Result<(RightsPolicy, bool), DbError> {
        use crate::dialect::oracle::plsql;
        let catalog = self.input.catalog;
        match kind {
            ProgramUnitKind::PackageBody => {
                // Parsing rejects package variables, cursors and
                // initialisation blocks at creation.
                plsql::validate_package_body(source)?;
                let rights = catalog
                    .program_unit(&target.schema, ProgramUnitKind::PackageSpec, &target.name)
                    .map(|specification| specification.rights)
                    .ok_or_else(|| raise::package_without_specification(&target.name))?;
                Ok((rights, false))
            }
            // AUTHID is honored when it is CURRENT_USER or DEFINER and refused
            // otherwise: a unit does not silently run with other rights than
            // the ones its text asks for.
            ProgramUnitKind::Procedure
            | ProgramUnitKind::Function
            | ProgramUnitKind::PackageSpec => Ok((
                if plsql::unit_invoker_rights(source)? {
                    RightsPolicy::CurrentUser
                } else {
                    RightsPolicy::Definer
                },
                false,
            )),
            ProgramUnitKind::Event => Err(DbError::Unsupported(
                "scheduled events are defined in the MySQL dialect".into(),
            )),
            ProgramUnitKind::Type => {
                crate::dialect::oracle::ddl::parse_oracle_type_header(source)?;
                Ok((RightsPolicy::Definer, false))
            }
            ProgramUnitKind::Trigger => {
                let header = plsql::parse_trigger(source)?;
                let (schema, table) = header
                    .target(self.config.schema())
                    .ok_or_else(|| DbError::Syntax("invalid trigger table name".into()))?;
                let (schema, table) = catalog.resolve_object_name(&schema, &table);
                let on_view = catalog.view(&schema, &table).is_some();
                if !on_view && catalog.table(&schema, &table).is_none() {
                    return Err(DbError::TableNotFound(format!("{schema}.{table}")));
                }
                if on_view != (header.timing == TriggerTiming::InsteadOf) {
                    return Err(raise::trigger_type_for_object(on_view));
                }
                Ok((RightsPolicy::Definer, header.disabled))
            }
        }
    }
}

/// The form two spellings of one indexed expression share.
fn canonical(expr: &Expr) -> String {
    expr.to_string()
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_uppercase)
        .collect()
}
