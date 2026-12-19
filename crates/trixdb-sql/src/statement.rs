//! What a parsed statement means to the engine, and its compilation on one
//! catalog cut.

use std::sync::Arc;

use sqlparser::ast::{
    Expr, Set, Statement as Ast, TransactionAccessMode, TransactionIsolationLevel, TransactionMode,
    Value as AstValue,
};
use trixdb_compiler_port::dml::Mutation;
use trixdb_compiler_port::{
    AccessPlan, Assigned, Command, CompileInput, Program, SessionChange, SessionStatement,
    SettingScope, Statement, StatementAction, StatementClass, StatementSource, TxnAction,
};
use trixdb_core::sqltext::skip_leading_comments;
use trixdb_core::{DbError, Dialect, IsolationLevel, Language, SqlModes, Value};
use trixdb_dialect_mysql::command::MysqlCommand;
use trixdb_dialect_mysql::session::{SessionCommand, session_command, value_query};
use trixdb_dialect_oracle::ddl::OracleDdlCommand;
use trixdb_engine::result::ContextFingerprint;
use trixdb_frontend_support::classify::Classification;
use trixdb_ir::Validity;

use crate::dialect::{BindConfig, semantics_for};
use crate::frontend_compiler::dml;
use crate::names;
use crate::parser::{ParsedStatement, StatementExtension, object_last_name, parse_statement};
use crate::query;

/// Parse the one statement in `sql`.
pub(crate) fn parse(sql: &str, language: impl Into<Language>) -> Result<Arc<Statement>, DbError> {
    let language = language.into();
    let dialect = language.dialect;
    let modes = language.modes;
    if semantics_for(dialect).session_commands
        && let Some(command) = session_command(skip_leading_comments(sql), modes)
    {
        return session_statement(sql, dialect, modes, command).map(Arc::new);
    }
    if dialect == Dialect::MySql
        && let Some(action) = trixdb_dialect_mysql::transaction::parse(skip_leading_comments(sql))?
    {
        return Ok(Arc::new(Statement {
            source: Arc::from(skip_leading_comments(sql)),
            layout: Default::default(),
            class: StatementClass {
                tx_control: true,
                ..StatementClass::default()
            },
            family: "transaction control",
            preparable: false,
            action: StatementAction::Transaction(action),
        }));
    }
    if dialect == Dialect::MySql
        && let Some(program) = crate::stored::client_statement(skip_leading_comments(sql), modes)?
    {
        return Ok(Arc::new(program));
    }
    from_parsed(parse_statement(sql, language)?)
}

/// The engine's form of a statement a frontend read.
pub(crate) fn from_parsed(parsed: ParsedStatement) -> Result<Arc<Statement>, DbError> {
    if let Some(account) = &parsed.account {
        let action = StatementAction::Account(account.as_ref().clone());
        return Ok(Arc::new(described(&parsed, "account", action)));
    }
    if let Some(action) = mysql_account_action(&parsed.statement)? {
        return Ok(Arc::new(described(
            &parsed,
            family(&parsed.statement),
            StatementAction::Account(action),
        )));
    }
    if let Some(action) = transaction_action(&parsed.statement)? {
        return Ok(Arc::new(described(
            &parsed,
            family(&parsed.statement),
            StatementAction::Transaction(action),
        )));
    }
    Ok(Arc::new(compiled(parsed)))
}

/// MySQL account statements sqlparser can read as AST nodes.
fn mysql_account_action(
    statement: &Ast,
) -> Result<Option<trixdb_compiler_port::account::AccountStatement>, DbError> {
    use trixdb_compiler_port::account::AccountStatement;
    let role_name = |name: &sqlparser::ast::ObjectName| {
        name.0
            .last()
            .map(|part| {
                part.to_string()
                    .trim_matches(['`', '"', '\''])
                    .to_lowercase()
            })
            .unwrap_or_default()
    };
    Ok(match statement {
        Ast::CreateRole(role) if role.names.len() == 1 => {
            Some(AccountStatement::CreateRole(role_name(&role.names[0])))
        }
        Ast::Drop {
            object_type: sqlparser::ast::ObjectType::Role,
            names,
            ..
        } if names.len() == 1 => Some(AccountStatement::DropRole(role_name(&names[0]))),
        _ => None,
    })
}

/// A statement the engine asks this frontend to compile.
fn compiled(parsed: ParsedStatement) -> Statement {
    let family = match parsed.extension.as_deref() {
        Some(StatementExtension::InsertAll(_)) => "INSERT ALL",
        Some(StatementExtension::Ddl(command)) => command_family(command),
        None => match &parsed.command {
            Some(command) => command.family(),
            None => family(&parsed.statement),
        },
    };
    let parsed = Arc::new(parsed);
    let source = Arc::new(SqlStatement {
        parsed: Arc::clone(&parsed),
    });
    Statement {
        preparable: match parsed.extension.as_deref() {
            Some(extension) => matches!(extension, StatementExtension::InsertAll(_)),
            None => matches!(
                parsed.statement,
                Ast::Query(_) | Ast::Insert(_) | Ast::Update(_) | Ast::Delete(_) | Ast::Merge(_)
            ),
        },
        ..described(&parsed, family, StatementAction::Compiled(source))
    }
}

fn described(parsed: &ParsedStatement, family: &'static str, action: StatementAction) -> Statement {
    Statement {
        source: Arc::clone(&parsed.original_sql),
        layout: parsed.bind_layout.clone(),
        class: StatementClass {
            effects: parsed.effects(),
            ddl: parsed.is_ddl(),
            temporary_ddl: parsed.is_temporary_ddl(),
            tx_control: parsed.is_tx_control(),
            session_state: parsed.is_session_state(),
            dml: parsed.is_dml(),
            returning: parsed.has_returning(),
            query: match &parsed.command {
                Some(command) => command.is_query(),
                None => {
                    parsed.extension.is_none()
                        && matches!(
                            parsed.statement,
                            Ast::Query(_)
                                | Ast::Explain { .. }
                                | Ast::ShowTables { .. }
                                | Ast::ShowColumns { .. }
                                | Ast::ShowCreate { .. }
                        )
                }
            },
        },
        family,
        preparable: false,
        action,
    }
}

/// The MySQL statements that read or change session state.
fn session_statement(
    sql: &str,
    dialect: Dialect,
    modes: SqlModes,
    command: SessionCommand,
) -> Result<Statement, DbError> {
    let (family, statement) = match command {
        SessionCommand::Assign(assignments) => {
            let assignments = assignments
                .into_iter()
                .map(|(target, value)| {
                    let assigned = match &value {
                        None => Assigned::Default,
                        Some(Expr::Value(literal)) => match &literal.value {
                            AstValue::SingleQuotedString(text)
                            | AstValue::DoubleQuotedString(text) => {
                                Assigned::Literal(Value::Varchar(text.clone()))
                            }
                            AstValue::Null => Assigned::Literal(Value::Null),
                            _ => value_of(&value, modes, sql)?,
                        },
                        Some(_) => value_of(&value, modes, sql)?,
                    };
                    Ok((target, assigned))
                })
                .collect::<Result<_, DbError>>()?;
            ("SET", SessionStatement::Assign(assignments))
        }
        SessionCommand::ShowConditions {
            errors,
            count,
            skip,
            limit,
        } => (
            "SHOW",
            SessionStatement::ShowConditions {
                errors,
                count,
                skip,
                limit,
            },
        ),
        SessionCommand::Use(name) => (
            "USE",
            SessionStatement::Change(SessionChange::UseSchema(object_last_name(&name, dialect)?)),
        ),
        SessionCommand::ShowDatabases { pattern } => {
            ("SHOW", SessionStatement::ShowDatabases { pattern })
        }
        SessionCommand::CreateDatabase {
            name,
            if_not_exists,
        } => (
            "CREATE DATABASE",
            SessionStatement::Change(SessionChange::CreateDatabase {
                name: object_last_name(&name, dialect)?,
                if_not_exists,
            }),
        ),
        SessionCommand::DropDatabase { name, if_exists } => (
            "DROP DATABASE",
            SessionStatement::Change(SessionChange::DropDatabase {
                name: object_last_name(&name, dialect)?,
                if_exists,
            }),
        ),
        SessionCommand::Stands(statement) => {
            return Ok(compiled(ParsedStatement::synthetic(*statement, sql)));
        }
        SessionCommand::Do(expressions) => {
            let mut queries = Vec::with_capacity(expressions.len());
            for expression in expressions {
                let statement = value_query(&expression, modes)?;
                queries.push(Arc::new(compiled(ParsedStatement::synthetic(
                    statement, sql,
                ))));
            }
            ("DO", SessionStatement::Do(queries))
        }
        SessionCommand::Refused(error) => return Err(error),
    };
    let database = matches!(
        statement,
        SessionStatement::Change(
            SessionChange::CreateDatabase { .. } | SessionChange::DropDatabase { .. }
        )
    );
    Ok(Statement {
        source: Arc::from(skip_leading_comments(sql)),
        layout: Default::default(),
        class: StatementClass {
            effects: if database {
                trixdb_compiler_port::Effects::schema()
            } else {
                trixdb_compiler_port::Effects::none()
            },
            ddl: database,
            session_state: !database,
            ..StatementClass::default()
        },
        family,
        preparable: false,
        action: StatementAction::Session(statement),
    })
}

/// The query behind a computed `SET` value.
fn value_of(value: &Option<Expr>, modes: SqlModes, sql: &str) -> Result<Assigned, DbError> {
    let Some(value) = value else {
        return Ok(Assigned::Default);
    };
    let query = ParsedStatement::synthetic(value_query(value, modes)?, sql);
    Ok(Assigned::Query(Arc::new(compiled(query))))
}

fn transaction_modes(
    modes: &[TransactionMode],
    refuse: impl Fn(&TransactionIsolationLevel) -> DbError,
) -> Result<(bool, Option<IsolationLevel>), DbError> {
    let mut read_only = false;
    let mut isolation = None;
    for mode in modes {
        match mode {
            TransactionMode::AccessMode(access) => {
                read_only |= matches!(access, TransactionAccessMode::ReadOnly);
            }
            TransactionMode::IsolationLevel(TransactionIsolationLevel::ReadCommitted) => {
                isolation = Some(IsolationLevel::ReadCommitted);
            }
            TransactionMode::IsolationLevel(TransactionIsolationLevel::Serializable) => {
                isolation = Some(IsolationLevel::Snapshot);
            }
            TransactionMode::IsolationLevel(level) => return Err(refuse(level)),
        }
    }
    Ok((read_only, isolation))
}

/// The transaction command a statement is; `None` for any other statement.
fn transaction_action(statement: &Ast) -> Result<Option<TxnAction>, DbError> {
    Ok(Some(match statement {
        Ast::Commit { .. } => TxnAction::Commit,
        Ast::Rollback {
            savepoint: Some(name),
            ..
        } => TxnAction::RollbackToSavepoint(name.value.clone()),
        Ast::Rollback { .. } => TxnAction::Rollback,
        Ast::Savepoint { name } => TxnAction::Savepoint(name.value.clone()),
        Ast::ReleaseSavepoint { name } => TxnAction::ReleaseSavepoint(name.value.clone()),
        Ast::StartTransaction { modes, .. } => {
            let (read_only, isolation) = transaction_modes(modes, |level| {
                DbError::Unsupported(format!(
                    "transaction characteristics are not supported: {level}"
                ))
            })?;
            TxnAction::Begin {
                read_only: read_only.then_some(true),
                isolation,
                consistent_snapshot: false,
            }
        }
        Ast::Set(Set::SetTransaction { modes, .. }) => {
            let (read_only, isolation) = transaction_modes(modes, |level| {
                DbError::Unsupported(format!(
                    "SET TRANSACTION ISOLATION LEVEL {level} is not supported"
                ))
            })?;
            TxnAction::SetTransaction {
                scope: SettingScope::NextTransaction,
                read_only: read_only.then_some(true),
                isolation,
            }
        }
        Ast::Set(Set::SingleAssignment {
            variable, values, ..
        }) if variable
            .0
            .last()
            .and_then(|part| part.as_ident())
            .is_some_and(|ident| ident.value.eq_ignore_ascii_case("autocommit")) =>
        {
            let [Expr::Value(value)] = values.as_slice() else {
                return Err(DbError::Unsupported(
                    "autocommit accepts a single 0/1 value".into(),
                ));
            };
            TxnAction::SetAutocommit(match &value.value {
                AstValue::Number(number, _) if number == "1" => true,
                AstValue::Number(number, _) if number == "0" => false,
                AstValue::Boolean(enabled) => *enabled,
                _ => {
                    return Err(DbError::Rule(trixdb_core::Rule::WrongVariableValue {
                        name: "autocommit".into(),
                        value: value.value.to_string().trim_matches('\'').to_string(),
                    }));
                }
            })
        }
        _ => return Ok(None),
    }))
}

/// The statement family, for refusals that name it.
pub(crate) fn family(statement: &Ast) -> &'static str {
    match statement {
        Ast::Query(_) => "SELECT",
        Ast::Insert(_) => "INSERT",
        Ast::Update(_) => "UPDATE",
        Ast::Delete(_) => "DELETE",
        Ast::Merge(_) => "MERGE",
        Ast::CreateTable(_) => "CREATE TABLE",
        Ast::CreateView(_) => "CREATE VIEW",
        Ast::CreateIndex(_) => "CREATE INDEX",
        Ast::CreateSequence { .. } => "CREATE SEQUENCE",
        Ast::Drop { .. } => "DROP",
        Ast::AlterTable(_) => "ALTER TABLE",
        Ast::RenameTable(_) => "RENAME TABLE",
        Ast::Truncate(_) => "TRUNCATE",
        Ast::Analyze(_) => "ANALYZE",
        Ast::Savepoint { .. } | Ast::ReleaseSavepoint { .. } => "savepoint control",
        Ast::Commit { .. } | Ast::Rollback { .. } | Ast::StartTransaction { .. } | Ast::Set(_) => {
            "transaction control"
        }
        Ast::LockTables { .. } => "LOCK TABLES",
        Ast::UnlockTables => "UNLOCK TABLES",
        Ast::Explain { .. } => "EXPLAIN",
        Ast::ShowTables { .. } | Ast::ShowColumns { .. } | Ast::ShowCreate { .. } => "SHOW",
        _ => "this",
    }
}

fn command_family(command: &OracleDdlCommand) -> &'static str {
    match command {
        OracleDdlCommand::CommentOnTable { .. } | OracleDdlCommand::CommentOnColumn { .. } => {
            "COMMENT"
        }
        OracleDdlCommand::CreateSynonym { .. } => "CREATE SYNONYM",
        OracleDdlCommand::DropSynonym { .. } => "DROP SYNONYM",
        OracleDdlCommand::AlterSequence { .. } => "ALTER SEQUENCE",
        OracleDdlCommand::AlterTable(_) => "ALTER TABLE",
        OracleDdlCommand::LockTable { .. } => "LOCK TABLE",
        OracleDdlCommand::CreateProgramUnit { .. } => "CREATE program unit",
        OracleDdlCommand::DropProgramUnit { .. } => "DROP program unit",
        OracleDdlCommand::AlterTrigger { .. } => "ALTER TRIGGER",
    }
}

/// The catalog-dependent half of one parsed statement.
struct SqlStatement {
    parsed: Arc<ParsedStatement>,
}

impl SqlStatement {
    fn command(&self, input: &CompileInput<'_>) -> Result<Command, DbError> {
        let config = input.config;
        let parsed = &self.parsed;
        if let Some(MysqlCommand::ShowCreateUnit { kind, name }) = parsed.command.as_deref() {
            return Ok(Command::Query(Arc::new(query::ShowCreateUnit::new(
                *kind,
                name.clone(),
                config,
            ))));
        }
        if let Some(MysqlCommand::Show(command)) = parsed.command.as_deref() {
            return Ok(Command::Query(Arc::new(query::MysqlShow::new(
                command.clone(),
            ))));
        }
        if let Some(StatementExtension::InsertAll(insert)) = parsed.extension.as_deref() {
            return Ok(Command::Mutation(Mutation::InsertAll(Arc::new(
                dml::InsertAllLowering::new(insert.clone(), config),
            ))));
        }
        if let Some(command) = crate::ddl::lower(parsed, input)? {
            return Ok(command);
        }
        Ok(match &parsed.statement {
            Ast::Query(_) => Command::Query(Arc::new(query::SqlQuery::compile(
                Arc::clone(parsed),
                input,
            )?)),
            Ast::Explain { .. } => {
                Command::Query(Arc::new(query::Explain::compile(Arc::clone(parsed))?))
            }
            Ast::ShowTables { .. }
            | Ast::ShowColumns { .. }
            | Ast::ShowCreate { .. }
            | Ast::ShowStatus { .. }
                if config.semantics().session_commands =>
            {
                Command::Query(Arc::new(query::Show::new(Arc::clone(parsed))))
            }
            Ast::Insert(_) | Ast::Update(_) | Ast::Delete(_) | Ast::Merge(_) => {
                Command::Mutation(match crate::view_write::lower(parsed, input)? {
                    Some(crate::view_write::ViewWriteLower::InsteadOf(write)) => {
                        Mutation::View(write)
                    }
                    Some(crate::view_write::ViewWriteLower::Updatable { schema, name }) => {
                        dml::lower_view(parsed, config, schema, name)?
                    }
                    None => dml::lower(parsed, config)?,
                })
            }
            other => {
                return Err(DbError::Unsupported(format!(
                    "unsupported SQL statement `{other}`"
                )));
            }
        })
    }
}

/// The relations and sequences a statement names.
fn used(
    parsed: &ParsedStatement,
    config: &dyn BindConfig,
) -> (Vec<sqlparser::ast::ObjectName>, Vec<(String, String)>) {
    match parsed.extension.as_deref() {
        Some(StatementExtension::InsertAll(insert)) => {
            let (mut named, sources) = trixdb_dialect_oracle::insert_all::objects(insert);
            named.extend(sources);
            (named, Vec::new())
        }
        Some(StatementExtension::Ddl(_)) => Default::default(),
        None if parsed.command.is_some() => Default::default(),
        None => (
            names::relations(&parsed.statement, config),
            names::sequences(&parsed.statement, config),
        ),
    }
}

impl StatementSource for SqlStatement {
    fn access(&self, input: &CompileInput<'_>) -> Result<AccessPlan, DbError> {
        crate::security::access_plan(input.catalog, &self.parsed, input.config)
    }

    fn compile(&self, input: &CompileInput<'_>) -> Result<Program, DbError> {
        let _span = trixdb_core::stage::enter(trixdb_core::stage::Stage::Lowering);
        let config = input.config;
        let command = self.command(input)?;
        let (relations, sequences) = used(&self.parsed, config);
        let output: Arc<[trixdb_core::ColumnMeta]> = match &command {
            Command::Query(program) => Arc::from(program.output_schema()),
            _ => Arc::default(),
        };
        let program_bytes = match &command {
            Command::Query(program) => program.retained_bytes(),
            _ => 1024,
        };
        let objects = names::object_versions(&relations, &sequences, config, input.catalog);
        // A view's definition is not in the statement, so a write naming one
        // is taken to call whatever the view may.
        let may_call_mysql_routine = matches!(command, Command::Mutation(_))
            && config.dialect() == trixdb_core::Dialect::MySql
            && (objects
                .iter()
                .any(|object| object.kind == trixdb_ir::ObjectKind::View)
                || crate::routine::mentions_mysql_function(
                    &self.parsed.statement,
                    input.catalog,
                    config.dialect(),
                    config.schema(),
                    config.routine_package(),
                ));
        Ok(Program {
            validity: Validity {
                engine_id: input.engine_id,
                bind: ContextFingerprint::of(config)
                    .to_bind_key_with_types(input.layout.declared.clone()),
                catalog_generation: input.catalog.generation(),
                objects,
            },
            parameter_types: crate::parameters::types(
                &self.parsed,
                input.layout,
                config,
                input.catalog,
            ),
            access: self.access(input)?,
            retained_bytes: program_bytes
                + output
                    .iter()
                    .map(|column| column.name.len() + 64)
                    .sum::<usize>(),
            output,
            notes: input.notes.take(),
            command,
            compiled: Default::default(),
            may_call_mysql_routine,
        })
    }

    fn relations(&self, input: &CompileInput<'_>) -> Vec<(String, String)> {
        used(&self.parsed, input.config)
            .0
            .iter()
            .filter_map(|name| names::resolved(name, input.config, input.catalog).ok())
            .collect()
    }

    fn temporary_ddl(
        &self,
        catalog: &trixdb_catalog::CatalogState,
        config: &dyn BindConfig,
    ) -> bool {
        if self.parsed.is_temporary_ddl() {
            return true;
        }
        let Ast::Drop {
            object_type: sqlparser::ast::ObjectType::Table,
            names,
            temporary: false,
            ..
        } = &self.parsed.statement
        else {
            return false;
        };
        config.dialect() == Dialect::MySql
            && !names.is_empty()
            && names.iter().all(|name| {
                names::object(name, config)
                    .ok()
                    .and_then(|(schema, name)| catalog.table(&schema, &name))
                    .is_some_and(|table| catalog.is_session_temporary(table.id))
            })
    }
}

impl ParsedStatement {
    /// A statement the frontend builds itself instead of parsing text. `source`
    /// is the text it stands for.
    fn synthetic(statement: Ast, source: &str) -> Self {
        Self {
            class: Classification::of(&statement),
            statement,
            partition_clause: None,
            original_sql: Arc::from(skip_leading_comments(source)),
            bind_layout: Default::default(),
            account: None,
            for_update_wait: None,
            extension: None,
            command: None,
            view_check_option: None,
            create_hints: Default::default(),
        }
    }
}
