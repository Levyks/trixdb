//! Lowering of schema statements to typed commands.
//!
//! Names, types, vendor options and the text of stored expressions are resolved
//! here. Whether the change is legal on the catalog cut, and every write it
//! takes, is the engine's.

use std::ops::ControlFlow;

use sqlparser::ast::{
    self, AlterColumnOperation, AlterTable as AstAlterTable, AlterTableOperation,
    CreateIndex as AstCreateIndex, CreateTable as AstCreateTable, CreateTableLikeDefaults,
    CreateTableLikeKind, CreateTableOptions, CreateView as AstCreateView,
    CreateViewAlgorithm as AstViewAlgorithm, CreateViewSecurity as AstViewSecurity, DropBehavior,
    Expr, ForeignKeyConstraint, GranteeName, Ident, IndexOption, ObjectName, ObjectType, OnCommit,
    ReferentialAction, RenameTableNameKind, SequenceOptions, Statement, visit_expressions,
};
use trixdb_catalog::{
    ColumnDef, DeleteRule, FUNCTION_INDEX_PREFIX, IdentityGeneration, IndexKind, Label,
    ProgramUnitKind, RightsPolicy, TableDef, TempTableScope, ViewAlgorithm, ViewCheckOption,
};
use trixdb_compiler_port::schema::{
    AlterOperation, AlterTable, ColumnChange, ColumnEdit, ColumnPosition, ColumnRedefinition,
    CreateIndex, CreateProgramUnit, CreateTable, CreateView, DropKind, DropObjects, IdentityColumn,
    IndexKey, NewIndex, NewObject, ObjectTarget, Partitioning, SequenceChange,
    TableColumn, TableConstraint, TableOptions, TableSource,
};
use trixdb_compiler_port::{
    AnalyzeTable, BindLayout, Command, CompileInput, CreateSequence, LockTables, RenameTable,
    SchemaCommand, SessionLockTables, SessionTableLock, TriggerTiming, TruncateTable,
};
use trixdb_core::{ConstraintState, DbError, Row, Rule, Value};
use trixdb_dialect_oracle::ddl::{
    AlterSequenceOption, OracleAlterTable, OracleAlterTableOp, OracleConstraintKind,
    OracleCreateHints, OracleDdlCommand,
};
use trixdb_dialect_oracle::raise;
use trixdb_frontend_support::ddl::{
    ColumnChange as ChangeSpec, ColumnEdit as EditSpec, ColumnSpec, ConstraintSpec, INVISIBLE_INDEX,
    IdentityKind, IndexSpec, KeySpec, index_attributes,
};
use trixdb_frontend_support::expr_bind::Binder;
use trixdb_ir::Scope;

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
    /// MySQL `CREATE VIEW ... WITH [CASCADED | LOCAL] CHECK OPTION`.
    view_check_option: Option<ViewCheckOption>,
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
        view_check_option: parsed.view_check_option,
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
            Statement::LockTables { tables } => {
                let mut locks = Vec::with_capacity(tables.len());
                for lock in tables {
                    if lock.alias.is_some() {
                        return Err(DbError::Unsupported(
                            "LOCK TABLES with a table alias is not supported".into(),
                        ));
                    }
                    let name = ObjectName::from(vec![lock.table.clone()]);
                    let ObjectTarget { schema, name } = lowering.resolved(&name)?;
                    let write = matches!(
                        lock.lock_type,
                        sqlparser::ast::LockTableType::Write { .. }
                    );
                    locks.push(SessionTableLock {
                        schema,
                        name,
                        write,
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
            let mut table = lowering.create_table(
                create,
                parsed.partition_clause.as_ref(),
                &parsed.create_hints,
            )?;
            if input.config.dialect() == trixdb_core::Dialect::MySql
                && matches!(
                    &table.partitioning,
                    Some(Partitioning::Fixed { method, key, .. }) if method.is_key() && key.is_empty()
                )
            {
                table.options.recorded.insert("MYSQL_IMPLICIT_PARTITION_KEY".into(), "YES".into());
            }
            if parsed.partition_clause.is_some()
                && input.config.dialect() == trixdb_core::Dialect::Oracle
            {
                let movement = if parsed.create_hints.row_movement == Some(true) {
                    "ENABLED"
                } else {
                    "DISABLED"
                };
                table.options.recorded.insert("ROW_MOVEMENT".into(), movement.into());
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
        Statement::CreateSequence {
            temporary,
            if_not_exists,
            name,
            data_type,
            sequence_options,
            owned_by,
        } => {
            let target = lowering.target(name)?;
            SchemaCommand::CreateSequence(CreateSequence {
                if_not_exists: *if_not_exists,
                temporary: *temporary,
                has_data_type: data_type.is_some(),
                has_owned_by: owned_by.is_some(),
                ..lowering.sequence(target, sequence_options)?
            })
        }
        Statement::AlterTable(alter) => lowering.alter_table(alter)?,
        Statement::Drop {
            object_type,
            if_exists,
            names,
            cascade,
            temporary,
            ..
        } => {
            let targets = lowering.targets(names)?;
            let mysql = lowering.config.dialect() == trixdb_core::Dialect::MySql;
            let table = matches!(object_type, ObjectType::Table);
            let session_temporary = mysql
                && table
                && (*temporary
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
                kind: match object_type {
                    ObjectType::Table => DropKind::Table,
                    ObjectType::MaterializedView => DropKind::MaterializedView,
                    ObjectType::View => DropKind::View,
                    ObjectType::Index => DropKind::Index,
                    ObjectType::Sequence => DropKind::Sequence,
                    other => {
                        return Err(DbError::Unsupported(format!(
                            "DROP {other} is not supported"
                        )));
                    }
                },
                targets,
                if_exists: *if_exists,
                cascade: *cascade,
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
        Statement::Truncate(truncate) => {
            let [table] = truncate.table_names.as_slice() else {
                return Err(one_plain_table());
            };
            if table.only || table.has_asterisk {
                return Err(one_plain_table());
            }
            let target = lowering.target(&table.name)?;
            SchemaCommand::Truncate(TruncateTable {
                schema: target.schema,
                name: target.name,
                partitions: truncate
                    .partitions
                    .as_deref()
                    .map(|partitions| lowering.partition_names(partitions))
                    .transpose()?,
            })
        }
        Statement::Analyze(analyze) => {
            let Some(name) = &analyze.table_name else {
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

fn one_plain_table() -> DbError {
    DbError::Unsupported("TRUNCATE supports exactly one plain table name".into())
}

fn cascades(behavior: Option<&DropBehavior>) -> bool {
    matches!(behavior, Some(DropBehavior::Cascade))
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
                    KeySpec::Expression(expr) => {
                        self.check_pure(&expr, Purity::Deterministic)?;
                        IndexKey::Expression {
                            sql: self.text(None, &expr),
                            canonical: canonical(&expr),
                        }
                    }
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
            spelling: raw_object_spelling(name).unwrap_or_default(),
        })
    }

    fn text(&self, name: Option<&str>, expr: &Expr) -> String {
        self.frontend.expression_text(self.source, name, expr)
    }

    fn partition_names(&self, exprs: &[Expr]) -> Result<Vec<String>, DbError> {
        let mut names = Vec::with_capacity(exprs.len());
        for expr in exprs {
            let Expr::Identifier(ident) = expr else {
                return Err(DbError::Unsupported(format!(
                    "partition name must be an identifier, got `{expr}`"
                )));
            };
            let name = self.name(ident);
            if !names.contains(&name) {
                names.push(name);
            }
        }
        Ok(names)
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
        let _ = visit_expressions(expr, |node| {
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
        options: &[SequenceOptions],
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
                SequenceOptions::IncrementBy(expr, _) => {
                    create.increment = self.sequence_number(expr)?;
                }
                SequenceOptions::StartWith(expr, _) => create.start = self.sequence_number(expr)?,
                SequenceOptions::MinValue(expr) => create.min_value = bound(expr)?,
                SequenceOptions::MaxValue(expr) => create.max_value = bound(expr)?,
                SequenceOptions::Cycle(no_cycle) => create.cycle = !*no_cycle,
                SequenceOptions::Cache(_) => {}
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
    fn column(
        &self,
        ast: &ast::ColumnDef,
        hints: Option<&OracleCreateHints>,
    ) -> Result<(TableColumn, Vec<ConstraintSpec>), DbError> {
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
        } = self.frontend.lower_column(ast, hints)?;
        let written = Some(ast.name.value.as_str());
        if let Some(expr) = &generated {
            self.check_pure(expr, Purity::Deterministic)?;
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
                default: default.as_ref().map(|expr| self.text(written, expr)),
                default_on_null,
                generated: generated.as_ref().map(|expr| self.text(written, expr)),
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
                // The text is looked for under the constraint's name, or the
                // column that declares it.
                let written = name
                    .as_ref()
                    .map(|label| label.key.as_str())
                    .or(column.as_deref());
                TableConstraint::Check {
                    sql: self.text(written, &check.expr),
                    name,
                    column,
                    state,
                }
            }
            ConstraintSpec::ForeignKey {
                name,
                columns,
                key,
                state,
            } => self.foreign_key(name, columns, &key, state)?,
        })
    }

    fn foreign_key(
        &self,
        name: Option<Label>,
        columns: Vec<String>,
        key: &ForeignKeyConstraint,
        state: ConstraintState,
    ) -> Result<TableConstraint, DbError> {
        if key.match_kind.is_some() {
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
            index: key.index_name.as_ref().map(|ident| self.label(ident)),
            columns,
            parent: self.target(&key.foreign_table)?,
            parent_columns: key
                .referred_columns
                .iter()
                .map(|ident| self.name(ident))
                .collect(),
            on_delete: rule(key.on_delete)?,
            on_update: rule(key.on_update)?,
            state,
        })
    }

    fn create_table(
        &self,
        create: &AstCreateTable,
        partitioning: Option<&Partitioning>,
        hints: &OracleCreateHints,
    ) -> Result<CreateTable, DbError> {
        if create.or_replace
            || create.external
            || create.dynamic
            || create.transient
            || create.volatile
            || create.iceberg
            || create.snapshot
            || create.clone.is_some()
            || create.partition_of.is_some()
            || create.partition_by.is_some()
            || (create.query.is_some() && create.like.is_some())
        {
            return Err(DbError::Unsupported("unsupported CREATE TABLE form".into()));
        }
        let mut columns = Vec::with_capacity(create.columns.len());
        let mut specs = Vec::new();
        for column in &create.columns {
            let (column, constraints) = self.column(column, Some(hints))?;
            columns.push(column);
            specs.extend(constraints);
        }
        for constraint in &create.constraints {
            specs.push(self.frontend.lower_constraint(constraint)?);
        }
        apply_constraint_states(&mut specs, hints);
        let session_temporary =
            create.temporary && self.config.dialect() == trixdb_core::Dialect::MySql;
        let temporary = if session_temporary {
            if create.on_commit.is_some() {
                return Err(DbError::Unsupported(
                    "ON COMMIT is not MySQL temporary-table syntax".into(),
                ));
            }
            Some(TempTableScope::PreserveRows)
        } else {
            temporary_scope(create)?
        };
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
            options: self.frontend.table_options(&create.table_options)?,
        })
    }

    fn table_source(&self, create: &AstCreateTable) -> Result<TableSource, DbError> {
        if let Some(query) = &create.query {
            return Ok(self.query_source(query, None));
        }
        let Some(CreateTableLikeKind::Plain(like) | CreateTableLikeKind::Parenthesized(like)) =
            &create.like
        else {
            return Ok(TableSource::Columns);
        };
        if matches!(like.defaults, Some(CreateTableLikeDefaults::Excluding)) {
            return Err(DbError::Unsupported(
                "CREATE TABLE LIKE EXCLUDING DEFAULTS is not supported".into(),
            ));
        }
        self.resolved(&like.name).map(TableSource::Like)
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
        if create.or_replace
            || create.if_not_exists
            || create.secure
            || create.temporary
            || !create.columns.is_empty()
            || create.to.is_some()
        {
            return Err(DbError::Unsupported(
                "unsupported CREATE MATERIALIZED VIEW form".into(),
            ));
        }
        let text = self.frontend.view_query_text(self.source, &create.query);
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
        if create.or_alter
            || create.secure
            || create.temporary
            || create.copy_grants
            || create.to.is_some()
            || create.options != CreateTableOptions::None
            || !create.cluster_by.is_empty()
            || create.comment.is_some()
            || create.with_no_schema_binding
        {
            return Err(DbError::Unsupported("unsupported CREATE VIEW form".into()));
        }
        let mysql = self.config.dialect() == trixdb_core::Dialect::MySql;
        if !mysql && (create.params.is_some() || self.view_check_option.is_some()) {
            return Err(DbError::Unsupported("unsupported CREATE VIEW form".into()));
        }
        let mut algorithm = ViewAlgorithm::Undefined;
        let mut rights = RightsPolicy::Definer;
        let mut check_option = ViewCheckOption::None;
        let mut definer_user = String::new();
        let mut definer_host = String::new();
        let mut definer_id = 0;
        if mysql {
            check_option = self.view_check_option.unwrap_or(ViewCheckOption::None);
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
                    if let Some(security) = &params.security {
                        rights = match security {
                            AstViewSecurity::Definer => RightsPolicy::Definer,
                            AstViewSecurity::Invoker => RightsPolicy::CurrentUser,
                        };
                    }
                    match &params.definer {
                        None => (current_user(), "%".to_string()),
                        Some(GranteeName::UserHost { user, host }) => {
                            explicit_definer = true;
                            (user.value.clone(), host.value.clone())
                        }
                        Some(GranteeName::ObjectName(name)) => {
                            let parts = self.frontend.object_name_parts(name)?;
                            match parts.as_slice() {
                                [only] if only.eq_ignore_ascii_case("CURRENT_USER") => {
                                    (current_user(), "%".to_string())
                                }
                                [only] => {
                                    explicit_definer = true;
                                    let spelling = name
                                        .0
                                        .last()
                                        .and_then(|part| part.as_ident())
                                        .map(|ident| ident.value.clone())
                                        .unwrap_or_else(|| only.clone());
                                    (spelling, "%".to_string())
                                }
                                _ => {
                                    return Err(DbError::Unsupported(
                                        "unsupported CREATE VIEW definer account".into(),
                                    ));
                                }
                            }
                        }
                    }
                }
            };
            let caller = current_user();
            let principal = self
                .input
                .catalog
                .principal(&user)
                .filter(|principal| principal.kind == trixdb_catalog::PrincipalKind::User);
            if explicit_definer
                && !user.eq_ignore_ascii_case(&caller)
                && principal.is_none()
            {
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
        let explicit = create
            .columns
            .iter()
            .map(|column| {
                if column.data_type.is_some() || column.options.is_some() {
                    return Err(DbError::Unsupported(
                        "view column types/options are not supported".into(),
                    ));
                }
                Ok(self.name(&column.name))
            })
            .collect::<Result<Vec<_>, _>>()?;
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
            query_sql: self.frontend.view_query_text(self.source, &create.query),
            algorithm,
            rights,
            check_option,
            definer_user,
            definer_host,
            definer_id,
        })))
    }

    fn create_index(&self, create: &AstCreateIndex) -> Result<CreateIndex, DbError> {
        if create.concurrently
            || !create.include.is_empty()
            || !create.with.is_empty()
            || create.predicate.is_some()
            || create
                .index_options
                .iter()
                .any(|option| !matches!(option, IndexOption::Comment(text) if text == INVISIBLE_INDEX))
            || !create.alter_options.is_empty()
        {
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
                let descending = key.column.options.asc == Some(false);
                let key = match &key.column.expr {
                    Expr::Identifier(ident) => IndexKey::Column {
                        name: self.name(ident),
                        prefix: None,
                    },
                    Expr::CompoundIdentifier(parts) if parts.len() == 1 => IndexKey::Column {
                        name: self.name(&parts[0]),
                        prefix: None,
                    },
                    Expr::CompoundIdentifier(_) => {
                        return Err(DbError::Unsupported(format!(
                            "index expression `{}` is not supported",
                            key.column.expr
                        )));
                    }
                    Expr::Function(call) => match prefix_length(call) {
                        Some(prefix) => {
                            let name = call
                                .name
                                .0
                                .last()
                                .and_then(|part| part.as_ident())
                                .ok_or_else(|| {
                                    DbError::Syntax(format!("index key `{call}`"))
                                })?;
                            IndexKey::Column {
                                name: self.name(name),
                                prefix: Some(prefix),
                            }
                        }
                        None => {
                            self.check_pure(&key.column.expr, Purity::Deterministic)?;
                            IndexKey::Expression {
                                sql: self.text(None, &key.column.expr),
                                canonical: canonical(&key.column.expr),
                            }
                        }
                    },
                    expr => {
                        self.check_pure(expr, Purity::Deterministic)?;
                        IndexKey::Expression {
                            sql: self.text(None, expr),
                            canonical: canonical(expr),
                        }
                    }
                };
                Ok((key, descending))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let existing_expressions = match self.input.catalog.table(&table.schema, &table.name) {
            Some(table) => self.indexed_expressions(&table),
            None => Vec::new(),
        };
        let Some(ident) = name.0.last().and_then(|part| part.as_ident()) else {
            return Err(DbError::Syntax("CREATE INDEX requires a name".into()));
        };
        Ok(CreateIndex {
            table,
            if_not_exists: create.if_not_exists,
            index: NewIndex {
                name: Some(self.label(ident)),
                kind: IndexKind::Secondary,
                unique: create.unique,
                declared_constraint: false,
                keys,
                existing_expressions,
                attributes: index_attributes(&create.index_options),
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
        if let Some(AlterTableOperation::DropPartitions {
            partitions,
            if_exists,
        }) = alter
            .operations
            .iter()
            .find(|operation| matches!(operation, AlterTableOperation::DropPartitions { .. }))
        {
            if alter.operations.len() != 1 {
                return Err(DbError::Unsupported(
                    "ALTER TABLE supports one partition operation at a time".into(),
                ));
            }
            return Ok(SchemaCommand::DropPartitions {
                table,
                partitions: self.partition_names(partitions)?,
                if_exists: *if_exists,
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
        ast: &ast::ColumnDef,
        default_on_null: bool,
        if_not_exists: bool,
        position: Option<&ast::MySQLColumnPosition>,
    ) -> Result<AlterOperation, DbError> {
        let (mut column, constraints) = self.column(ast, None)?;
        column.default_on_null |= default_on_null;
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

    fn position(&self, position: &ast::MySQLColumnPosition) -> ColumnPosition {
        match position {
            ast::MySQLColumnPosition::First => ColumnPosition::First,
            ast::MySQLColumnPosition::After(name) => ColumnPosition::After(self.name(name)),
        }
    }

    /// `MODIFY` and `CHANGE` of MySQL declare the whole column again.
    fn redefine(
        &self,
        column: &Ident,
        rename: Option<&Ident>,
        data_type: &ast::DataType,
        options: &[ast::ColumnOption],
        position: Option<&ast::MySQLColumnPosition>,
    ) -> Result<AlterOperation, DbError> {
        let auto_increment = options.iter().any(|option| {
            matches!(option, ast::ColumnOption::DialectSpecific(tokens)
                if tokens.iter().any(|token| token.to_string().eq_ignore_ascii_case("AUTO_INCREMENT")))
        });
        let options: Vec<_> = options.iter().collect();
        let change = self
            .frontend
            .lower_change(column, Some(data_type), &options, false)?;
        let AlterOperation::ModifyColumn(change) = self.modify(change) else {
            return Err(DbError::Internal("a change is a change".into()));
        };
        Ok(AlterOperation::RedefineColumn(Box::new(
            ColumnRedefinition {
                change,
                rename: rename.map(|name| (self.name(name), raw_spelling(name))),
                position: position.map(|position| self.position(position)),
                auto_increment,
            },
        )))
    }

    fn alter_operation(&self, operation: &AlterTableOperation) -> Result<AlterOperation, DbError> {
        Ok(match operation {
            AlterTableOperation::AddColumn {
                if_not_exists,
                column_def,
                column_position,
                ..
            } => self.add_column(column_def, false, *if_not_exists, column_position.as_ref())?,
            AlterTableOperation::ModifyColumn {
                col_name,
                data_type,
                options,
                column_position,
            } if self.config.semantics().session_commands => {
                self.redefine(col_name, None, data_type, options, column_position.as_ref())?
            }
            AlterTableOperation::ChangeColumn {
                old_name,
                new_name,
                data_type,
                options,
                column_position,
            } => self.redefine(
                old_name,
                Some(new_name),
                data_type,
                options,
                column_position.as_ref(),
            )?,
            AlterTableOperation::AutoIncrement { value, .. } => {
                let next = match &value.value {
                    ast::Value::Number(digits, _) => digits.parse().ok(),
                    _ => None,
                };
                AlterOperation::RestartKeys(next.ok_or_else(|| {
                    DbError::Syntax(format!("AUTO_INCREMENT takes a number, not {value}"))
                })?)
            }
            AlterTableOperation::DropIndex { name } => AlterOperation::DropIndex(self.name(name)),
            AlterTableOperation::AddConstraint {
                constraint,
                not_valid,
            } => {
                if *not_valid {
                    return Err(DbError::Unsupported(
                        "NOT VALID constraints are not supported".into(),
                    ));
                }
                AlterOperation::AddConstraint(
                    self.constraint(self.frontend.lower_constraint(constraint)?)?,
                )
            }
            AlterTableOperation::DropColumn {
                column_names,
                if_exists,
                drop_behavior,
                ..
            } => AlterOperation::DropColumns {
                names: column_names.iter().map(|name| self.name(name)).collect(),
                if_exists: *if_exists,
                cascade: cascades(drop_behavior.as_ref()),
            },
            AlterTableOperation::DropConstraint {
                if_exists,
                name,
                drop_behavior,
            } => AlterOperation::DropConstraint {
                name: self.name(name),
                if_exists: *if_exists,
                cascade: cascades(drop_behavior.as_ref()),
            },
            AlterTableOperation::DropForeignKey {
                name,
                drop_behavior,
            } => AlterOperation::DropConstraint {
                name: self.name(name),
                if_exists: false,
                cascade: cascades(drop_behavior.as_ref()),
            },
            AlterTableOperation::DropPrimaryKey { drop_behavior } => {
                AlterOperation::DropPrimaryKey {
                    cascade: cascades(drop_behavior.as_ref()),
                }
            }
            AlterTableOperation::ModifyColumn {
                col_name,
                data_type,
                options,
                ..
            } => {
                let options: Vec<_> = options.iter().collect();
                self.modify(self.frontend.lower_change(
                    col_name,
                    Some(data_type),
                    &options,
                    false,
                )?)
            }
            AlterTableOperation::AlterColumn { column_name, op } => {
                self.alter_column(column_name, op)?
            }
            AlterTableOperation::RenameColumn {
                old_column_name,
                new_column_name,
            } => AlterOperation::RenameColumn {
                from: self.name(old_column_name),
                to: self.name(new_column_name),
                spelling: raw_spelling(new_column_name),
            },
            AlterTableOperation::RenameTable {
                table_name: RenameTableNameKind::To(name) | RenameTableNameKind::As(name),
            } => AlterOperation::RenameTable(self.new_object(name)?),
            AlterTableOperation::ValidateConstraint { name } => {
                AlterOperation::ValidateConstraint(self.name(name))
            }
            other => {
                return Err(DbError::Unsupported(format!(
                    "unsupported ALTER TABLE operation `{other}`"
                )));
            }
        })
    }

    fn modify(&self, change: ChangeSpec) -> AlterOperation {
        let written = Some(change.written.value.clone());
        let edits = change
            .edits
            .iter()
            .map(|edit| match edit {
                EditSpec::NotNull => ColumnEdit::NotNull,
                EditSpec::Null => ColumnEdit::Null,
                EditSpec::Default(expr) => {
                    ColumnEdit::Default(self.text(written.as_deref(), expr))
                }
            })
            .collect();
        AlterOperation::ModifyColumn(ColumnChange {
            edits,
            name: change.name,
            data_type: change.data_type,
            declared_type: change.declared_type,
            default_on_null: change.default_on_null,
            options: Some(change.options),
        })
    }

    fn alter_column(
        &self,
        column: &Ident,
        operation: &AlterColumnOperation,
    ) -> Result<AlterOperation, DbError> {
        let edit = |edit| {
            AlterOperation::ModifyColumn(ColumnChange {
                name: self.name(column),
                data_type: None,
                declared_type: None,
                edits: vec![edit],
                default_on_null: false,
                options: None,
            })
        };
        Ok(match operation {
            AlterColumnOperation::SetNotNull => edit(ColumnEdit::NotNull),
            AlterColumnOperation::DropNotNull => edit(ColumnEdit::Null),
            AlterColumnOperation::DropDefault => edit(ColumnEdit::DropDefault),
            AlterColumnOperation::SetDefault { value } => {
                trixdb_frontend_support::ddl::reject_parameters(value, "stored column defaults")?;
                edit(ColumnEdit::Default(self.text(Some(&column.value), value)))
            }
            AlterColumnOperation::SetDataType { data_type, .. } => self.modify(
                self.frontend
                    .lower_change(column, Some(data_type), &[], false)?,
            ),
            other => {
                return Err(DbError::Unsupported(format!(
                    "unsupported ALTER COLUMN operation `{other}`"
                )));
            }
        })
    }

    fn alter_table_oracle(&self, alter: &OracleAlterTable) -> Result<SchemaCommand, DbError> {
        let mut operations = Vec::with_capacity(alter.operations.len());
        for operation in &alter.operations {
            let names = |columns: &[Ident]| {
                columns
                    .iter()
                    .map(|name| self.name(name))
                    .collect::<Vec<_>>()
            };
            operations.push(match operation {
                OracleAlterTableOp::AddColumn {
                    column,
                    default_on_null,
                } => self.add_column(column, *default_on_null, false, None)?,
                OracleAlterTableOp::AddConstraint(constraint) => AlterOperation::AddConstraint(
                    self.constraint(self.frontend.lower_constraint(constraint)?)?,
                ),
                OracleAlterTableOp::SetConstraintState { name, state } => {
                    AlterOperation::SetConstraintState {
                        name: self.name(name),
                        state: *state,
                    }
                }
                OracleAlterTableOp::ModifyColumns(changes) => {
                    for change in changes {
                        let options: Vec<_> =
                            change.options.iter().map(|option| &option.option).collect();
                        operations.push(self.modify(self.frontend.lower_change(
                            &change.name,
                            change.data_type.as_ref(),
                            &options,
                            change.default_on_null,
                        )?));
                    }
                    continue;
                }
                OracleAlterTableOp::DropColumns { columns, cascade } => {
                    AlterOperation::DropColumns {
                        names: names(columns),
                        if_exists: false,
                        cascade: *cascade,
                    }
                }
                OracleAlterTableOp::SetUnusedColumns { columns, cascade } => {
                    AlterOperation::SetUnused {
                        names: names(columns),
                        cascade: *cascade,
                    }
                }
            });
        }
        self.altered(self.target(&alter.table_name)?, operations)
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
            OracleDdlCommand::AlterTable(alter) => self.alter_table_oracle(alter)?,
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
            OracleDdlCommand::AlterTrigger { name, disabled } => {
                SchemaCommand::AlterTrigger {
                    target: self.target(name)?,
                    disabled: *disabled,
                }
            }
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
        use trixdb_dialect_oracle::plsql;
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
                trixdb_dialect_oracle::ddl::parse_oracle_type_header(source)?;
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

fn prefix_length(call: &ast::Function) -> Option<u32> {
    use sqlparser::ast::{FunctionArg, FunctionArgExpr, FunctionArguments, Value as AstValue};
    let FunctionArguments::List(list) = &call.args else {
        return None;
    };
    match list.args.as_slice() {
        [FunctionArg::Unnamed(FunctionArgExpr::Expr(Expr::Value(value)))] => match &value.value {
            AstValue::Number(digits, _) => digits.parse().ok(),
            _ => None,
        },
        _ => None,
    }
}

fn temporary_scope(create: &AstCreateTable) -> Result<Option<TempTableScope>, DbError> {
    if !create.temporary {
        if create.on_commit.is_some() {
            return Err(DbError::Unsupported(
                "ON COMMIT is only supported on temporary tables".into(),
            ));
        }
        return Ok(None);
    }
    match create.on_commit {
        Some(OnCommit::PreserveRows) => Ok(Some(TempTableScope::PreserveRows)),
        Some(OnCommit::DeleteRows) | None => Ok(Some(TempTableScope::DeleteRows)),
        Some(OnCommit::Drop) => Err(DbError::Unsupported(
            "ON COMMIT DROP is not supported for temporary tables".into(),
        )),
    }
}

/// Give each constraint the state its text declared. The grammar pass removed
/// the state words and left one hint per constraint that had any.
fn apply_constraint_states(specs: &mut [ConstraintSpec], hints: &OracleCreateHints) {
    let mut hints: Vec<_> = hints.constraint_states.iter().collect();
    for spec in specs {
        let (kind, name, column, state) = match spec {
            ConstraintSpec::PrimaryKey {
                name,
                columns,
                state,
            } => (OracleConstraintKind::PrimaryKey, name, only(columns), state),
            ConstraintSpec::Unique {
                name,
                columns,
                state,
            } => (OracleConstraintKind::Unique, name, only(columns), state),
            ConstraintSpec::Check {
                name,
                column,
                state,
                ..
            } => (OracleConstraintKind::Check, name, column.as_deref(), state),
            ConstraintSpec::ForeignKey {
                name,
                columns,
                state,
                ..
            } => (OracleConstraintKind::ForeignKey, name, only(columns), state),
            ConstraintSpec::Index(_) => continue,
        };
        let name = name.as_ref().map(|name| name.key.as_str());
        let matching = hints.iter().position(|hint| {
            hint.kind == kind
                && match (name, hint.name.as_deref()) {
                    (Some(name), Some(hinted)) => hinted.eq_ignore_ascii_case(name),
                    (None, None) => match (&hint.column, column) {
                        (Some(hinted), Some(column)) => hinted.eq_ignore_ascii_case(column),
                        (Some(_), None) => false,
                        (None, _) => true,
                    },
                    _ => false,
                }
        });
        if let Some(at) = matching {
            *state = hints.remove(at).state;
        }
    }
}

fn only(columns: &[String]) -> Option<&str> {
    match columns {
        [column] => Some(column),
        _ => None,
    }
}
