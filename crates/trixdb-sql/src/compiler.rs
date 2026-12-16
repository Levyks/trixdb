//! SQL implementation of the parser-independent compiler port.
//!
//! Compilation preserves the original source text, parses it with the
//! requested frontend, classifies its effects and returns an owned [`Program`]
//! carrying a typed [`Command`]. The engine consumes only the port types; the
//! parser-aware artifact is opaque to it.

use std::sync::Arc;

use sqlparser::ast::{Set, Statement};
use trixdb_compiler_port::{
    AccessChange, CatalogDelta, ColumnDesc, Command, CompileInput, Compiler, DialectPolicy,
    DialectPolicyOp, DialectPolicyResult, Effects, GrantChange, Invocation, MutationKind,
    MutationPlan, Program, QueryPlan, SchemaChange, SessionChange, StatementDescription,
    StatementKind, TxnAction,
};
use trixdb_core::{DbError, Dialect, Fault, FaultContext, Phase};
use trixdb_ir::Validity;

use crate::dialect::SEMANTICS_VERSION;
use crate::parser::{ParsedStatement, parse_statement};

/// Opaque frontend artifact carried by a compiled [`Program`].
#[derive(Debug)]
pub struct SqlArtifact {
    pub parsed: Arc<ParsedStatement>,
    pub effects: Effects,
}

/// The SQL frontend compiler implementation. It owns only parsing, binding and
/// lowering; runtime state remains with the engine.
#[derive(Debug, Default)]
pub struct SqlCompiler;

/// Shared stateless instance for composition roots.
pub static SQL_COMPILER: SqlCompiler = SqlCompiler;

impl Compiler for SqlCompiler {
    fn compile(&self, input: CompileInput<'_>) -> Result<Arc<Program>, Fault> {
        compile_with(input, self).map_err(|error| {
            Fault::new(error, FaultContext::in_phase(Phase::Prepare))
        })
    }
}

fn compile_with(input: CompileInput<'_>, compiler: &SqlCompiler) -> Result<Arc<Program>, DbError> {
    let source = input.source;
    let frontend = crate::dialect::Frontend::for_dialect(source.dialect);
    if let Some(entry) = frontend.procedural_entry(source.text) {
        let (sql, callee) = match entry {
            trixdb_frontend_support::script::ProceduralEntry::Block { block, callee } => {
                (block.into_owned(), callee)
            }
            trixdb_frontend_support::script::ProceduralEntry::StoredCall { block, callee } => {
                (block, Some(callee))
            }
        };
        let command = Command::Invoke(Invocation {
            source: Arc::from(sql.as_str()),
            creation: trixdb_catalog::CreationContext::new(
                source.dialect,
                input.context.schema.clone(),
                input.context.empty_string_as_null,
            ),
            callee,
            out_binds: Vec::new(),
            scope: trixdb_ir::Scope::default(),
        });
        return Ok(Arc::new(program_for(
            input,
            command,
            StatementKind::Invoke,
            Vec::new(),
            Effects::code(),
            None,
        )));
    }
    let parsed = Arc::new(parse_statement(source.text, source.dialect)?);
    let effects = parsed.effects();
    let (command, kind, output) = classify(&parsed, input.context)?;
    let artifact = Arc::new(SqlArtifact {
        parsed: Arc::clone(&parsed),
        effects,
    });
    let _ = compiler;
    Ok(Arc::new(program_for(
        input,
        command,
        kind,
        output,
        effects,
        Some(artifact),
    )))
}

fn program_for(
    input: CompileInput<'_>,
    command: Command,
    kind: StatementKind,
    output: Vec<ColumnDesc>,
    _effects: Effects,
    artifact: Option<Arc<dyn std::any::Any + Send + Sync>>,
) -> Program {
    let context = input.context;
    let bind = trixdb_ir::BindKey {
        dialect: context.dialect,
        schema: context.schema.clone(),
        search_path: vec![context.schema.clone()],
        empty_string_as_null: context.empty_string_as_null,
        date_format: context.date_format.clone(),
        timestamp_format: context.timestamp_format.clone(),
        time_zone_minutes: context.time_zone_minutes,
        time_zone_region: context.time_zone_region.clone(),
        routine_package: context.routine_package.clone(),
        semantics_version: context.semantics_version,
        language_epoch: 1,
        modes: trixdb_ir::ModeBits(0),
        collation: 0,
        bind_types: input.parameters.to_vec(),
    };
    Program {
        validity: Validity {
            engine_id: context.engine_id,
            bind,
            catalog_generation: input.catalog.catalog().generation(),
            objects: Arc::from([]),
        },
        command,
        description: StatementDescription {
            output: output.clone(),
            kind: Some(kind),
        },
        artifact,
    }
}

fn classify(
    parsed: &ParsedStatement,
    context: &trixdb_compiler_port::ResolutionContext,
) -> Result<(Command, StatementKind, Vec<ColumnDesc>), DbError> {
    let _ = context;
    if let Some(account) = &parsed.account {
        use trixdb_dialect_oracle::account::AccountStatement;
        let change = match account.as_ref() {
            AccountStatement::CreateUser { .. } => AccessChange::CreateUser,
            AccountStatement::AlterUser { .. } => AccessChange::AlterUser,
            AccountStatement::DropUser { .. } => AccessChange::DropUser,
            AccountStatement::CreateRole(_) => AccessChange::CreateRole,
            AccountStatement::DropRole(_) => AccessChange::DropRole,
            AccountStatement::Grant { .. }
            | AccountStatement::GrantObject { .. }
            | AccountStatement::GrantExecute { .. } => AccessChange::Grant,
            AccountStatement::Revoke { .. }
            | AccountStatement::RevokeObject { .. }
            | AccountStatement::RevokeExecute { .. } => AccessChange::Revoke,
            AccountStatement::AlterSession(_) => AccessChange::AlterSession,
            AccountStatement::BootstrapAdmin { .. } => AccessChange::BootstrapAdmin,
        };
        let subject = match account.as_ref() {
            AccountStatement::CreateUser { name, .. }
            | AccountStatement::AlterUser { name, .. }
            | AccountStatement::DropUser { name, .. } => Some(name.clone()),
            AccountStatement::CreateRole(name) | AccountStatement::DropRole(name) => {
                Some(name.clone())
            }
            _ => None,
        };
        return Ok((
            Command::Access(GrantChange { change, subject }),
            StatementKind::Command,
            Vec::new(),
        ));
    }
    if let Some(extension) = parsed.extension.as_deref() {
        use trixdb_dialect_oracle::statement::StatementExtension;
        return match extension {
            StatementExtension::InsertAll => Ok((
                Command::Mutation(MutationPlan {
                    kind: MutationKind::InsertAll,
                    returning: false,
                    effects: parsed.effects(),
                }),
                StatementKind::Mutation,
                Vec::new(),
            )),
            StatementExtension::Ddl(command) => {
                use trixdb_dialect_oracle::ddl::OracleDdlCommand;
                let change = match command {
                    OracleDdlCommand::CommentOnTable { .. }
                    | OracleDdlCommand::CommentOnColumn { .. } => SchemaChange::Comment,
                    OracleDdlCommand::CreateSynonym { .. } => SchemaChange::CreateSynonym,
                    OracleDdlCommand::DropSynonym { .. } => SchemaChange::Drop,
                    OracleDdlCommand::AlterSequence { .. } => SchemaChange::AlterSequence,
                    OracleDdlCommand::AlterTable(_) => SchemaChange::AlterTable,
                    OracleDdlCommand::LockTable { .. } => SchemaChange::AlterTable,
                    OracleDdlCommand::CreateProgramUnit { .. } => {
                        SchemaChange::CreateProgramUnit
                    }
                    OracleDdlCommand::DropProgramUnit { .. } => SchemaChange::Drop,
                };
                Ok((
                    Command::Schema(CatalogDelta {
                        change,
                        objects: Vec::new(),
                    }),
                    StatementKind::Command,
                    Vec::new(),
                ))
            }
        };
    }
    match &parsed.statement {
        Statement::Query(_) => Ok((
            Command::Query(QueryPlan {
                output: Vec::new(),
                effects: parsed.effects(),
                read_committed_retryable: false,
            }),
            StatementKind::Query,
            Vec::new(),
        )),
        Statement::Insert(insert) => Ok((
            Command::Mutation(MutationPlan {
                kind: MutationKind::Insert,
                returning: insert.returning.is_some(),
                effects: parsed.effects(),
            }),
            if insert.returning.is_some() {
                StatementKind::MutationReturning
            } else {
                StatementKind::Mutation
            },
            Vec::new(),
        )),
        Statement::Update(update) => Ok((
            Command::Mutation(MutationPlan {
                kind: MutationKind::Update,
                returning: update.returning.is_some(),
                effects: parsed.effects(),
            }),
            if update.returning.is_some() {
                StatementKind::MutationReturning
            } else {
                StatementKind::Mutation
            },
            Vec::new(),
        )),
        Statement::Delete(delete) => Ok((
            Command::Mutation(MutationPlan {
                kind: MutationKind::Delete,
                returning: delete.returning.is_some(),
                effects: parsed.effects(),
            }),
            if delete.returning.is_some() {
                StatementKind::MutationReturning
            } else {
                StatementKind::Mutation
            },
            Vec::new(),
        )),
        Statement::Merge(merge) => Ok((
            Command::Mutation(MutationPlan {
                kind: MutationKind::Merge,
                returning: merge.output.is_some(),
                effects: parsed.effects(),
            }),
            if merge.output.is_some() {
                StatementKind::MutationReturning
            } else {
                StatementKind::Mutation
            },
            Vec::new(),
        )),
        Statement::Commit { .. } => Ok((
            Command::Transaction(TxnAction::Commit),
            StatementKind::Command,
            Vec::new(),
        )),
        Statement::Rollback { savepoint, .. } => Ok((
            Command::Transaction(match savepoint {
                Some(name) => TxnAction::RollbackToSavepoint(name.value.clone()),
                None => TxnAction::Rollback,
            }),
            StatementKind::Command,
            Vec::new(),
        )),
        Statement::Savepoint { name } => Ok((
            Command::Transaction(TxnAction::Savepoint(name.value.clone())),
            StatementKind::Command,
            Vec::new(),
        )),
        Statement::ReleaseSavepoint { name } => Ok((
            Command::Transaction(TxnAction::ReleaseSavepoint(name.value.clone())),
            StatementKind::Command,
            Vec::new(),
        )),
        Statement::StartTransaction { modes, .. } => {
            let read_only = modes.iter().any(|mode| {
                matches!(
                    mode,
                    sqlparser::ast::TransactionMode::AccessMode(
                        sqlparser::ast::TransactionAccessMode::ReadOnly
                    )
                )
            });
            Ok((
                Command::Transaction(TxnAction::Begin {
                    read_only,
                    isolation: None,
                }),
                StatementKind::Command,
                Vec::new(),
            ))
        }
        Statement::Set(Set::SetTransaction { modes, .. }) => {
            let read_only = modes.iter().any(|mode| {
                matches!(
                    mode,
                    sqlparser::ast::TransactionMode::AccessMode(
                        sqlparser::ast::TransactionAccessMode::ReadOnly
                    )
                )
            });
            let isolation = modes.iter().find_map(|mode| match mode {
                sqlparser::ast::TransactionMode::IsolationLevel(
                    sqlparser::ast::TransactionIsolationLevel::ReadCommitted,
                ) => Some(trixdb_core::IsolationLevel::ReadCommitted),
                sqlparser::ast::TransactionMode::IsolationLevel(
                    sqlparser::ast::TransactionIsolationLevel::Serializable,
                ) => Some(trixdb_core::IsolationLevel::Snapshot),
                _ => None,
            });
            Ok((
                Command::Transaction(TxnAction::SetTransaction {
                    read_only,
                    isolation,
                }),
                StatementKind::Command,
                Vec::new(),
            ))
        }
        Statement::Set(Set::SingleAssignment { variable, values, .. })
            if variable
                .0
                .last()
                .and_then(|part| part.as_ident())
                .is_some_and(|ident| ident.value.eq_ignore_ascii_case("autocommit")) =>
        {
            let enabled = match values.as_slice() {
                [sqlparser::ast::Expr::Value(value)] => match &value.value {
                    sqlparser::ast::Value::Number(number, _) if number == "1" => true,
                    sqlparser::ast::Value::Number(number, _) if number == "0" => false,
                    sqlparser::ast::Value::Boolean(flag) => *flag,
                    _ => {
                        return Err(DbError::Unsupported(
                            "autocommit accepts only 0/1".into(),
                        ));
                    }
                },
                _ => {
                    return Err(DbError::Unsupported(
                        "autocommit accepts a single 0/1 value".into(),
                    ));
                }
            };
            Ok((
                Command::Transaction(TxnAction::SetAutocommit(enabled)),
                StatementKind::Command,
                Vec::new(),
            ))
        }
        Statement::Use(name) => Ok((
            Command::Session(SessionChange::UseSchema(name.to_string())),
            StatementKind::Command,
            Vec::new(),
        )),
        Statement::CreateTable(_) => Ok((
            Command::Schema(CatalogDelta {
                change: SchemaChange::CreateTable,
                objects: Vec::new(),
            }),
            StatementKind::Command,
            Vec::new(),
        )),
        Statement::CreateView(view) => Ok((
            Command::Schema(CatalogDelta {
                change: if view.materialized {
                    SchemaChange::CreateMaterializedView
                } else {
                    SchemaChange::CreateView
                },
                objects: Vec::new(),
            }),
            StatementKind::Command,
            Vec::new(),
        )),
        Statement::CreateIndex(_) => Ok((
            Command::Schema(CatalogDelta {
                change: SchemaChange::CreateIndex,
                objects: Vec::new(),
            }),
            StatementKind::Command,
            Vec::new(),
        )),
        Statement::CreateSequence { .. } => Ok((
            Command::Schema(CatalogDelta {
                change: SchemaChange::CreateSequence,
                objects: Vec::new(),
            }),
            StatementKind::Command,
            Vec::new(),
        )),
        Statement::Drop { .. } => Ok((
            Command::Schema(CatalogDelta {
                change: SchemaChange::Drop,
                objects: Vec::new(),
            }),
            StatementKind::Command,
            Vec::new(),
        )),
        Statement::AlterTable(_) => Ok((
            Command::Schema(CatalogDelta {
                change: SchemaChange::AlterTable,
                objects: Vec::new(),
            }),
            StatementKind::Command,
            Vec::new(),
        )),
        Statement::RenameTable(_) => Ok((
            Command::Schema(CatalogDelta {
                change: SchemaChange::Rename,
                objects: Vec::new(),
            }),
            StatementKind::Command,
            Vec::new(),
        )),
        Statement::Truncate(_) => Ok((
            Command::Schema(CatalogDelta {
                change: SchemaChange::Truncate,
                objects: Vec::new(),
            }),
            StatementKind::Command,
            Vec::new(),
        )),
        Statement::Analyze(_) => Ok((
            Command::Schema(CatalogDelta {
                change: SchemaChange::Analyze,
                objects: Vec::new(),
            }),
            StatementKind::Command,
            Vec::new(),
        )),
        other => Err(DbError::Unsupported(format!(
            "unsupported statement in compiler port: `{other}`"
        ))),
    }
}

/// Typed dialect policy service implemented with the real frontends.
#[derive(Debug, Default)]
pub struct SqlDialectPolicy;

impl DialectPolicy for SqlDialectPolicy {
    fn apply(&self, op: DialectPolicyOp) -> Result<DialectPolicyResult, Fault> {
        let normal = |error: DbError| Fault::new(error, FaultContext::in_phase(Phase::Prepare));
        let _ = normal;
        Ok(match op {
            DialectPolicyOp::FoldUnquoted(name) => {
                DialectPolicyResult::Name(crate::dialect::fold_unquoted(&name, Dialect::Oracle))
            }
            DialectPolicyOp::DisplayParameterDefault(name) => DialectPolicyResult::Text(
                trixdb_dialect_oracle::parameters::display_parameter_default(&name)
                    .map(str::to_string),
            ),
            DialectPolicyOp::SystemVariableDefault(name) => {
                let config = crate::config::LanguageState::mysql();
                let value = trixdb_dialect_mysql::variables::system_variable(
                    &trixdb_dialect_mysql::variables::SessionValues {
                        assigned: &config.system_variables,
                        autocommit: config.autocommit,
                        last_insert_id: config.last_insert_id,
                    },
                    &name,
                )
                .map_err(normal)?;
                DialectPolicyResult::Value(value)
            }
            DialectPolicyOp::SourceSpanForMissingName(_) => DialectPolicyResult::Span(None),
        })
    }
}

/// The compiler's binding context version for port-side validity keys.
pub fn semantics_version() -> u32 {
    SEMANTICS_VERSION
}

#[cfg(test)]
mod tests {
    use super::*;
    use trixdb_compiler_port::{CatalogRead, ResolutionContext, Source};

    #[test]
    fn compile_returns_typed_commands_and_owned_artifact() {
        let storage = trixdb_storage::Storage::in_memory().unwrap();
        let catalog = trixdb_catalog::Catalog::load(&storage)
            .unwrap()
            .pin();
        let source = Source {
            text: "SELECT 1 FROM dual",
            dialect: Dialect::Oracle,
        };
        let context = ResolutionContext::oracle();
        let input = CompileInput {
            source: &source,
            catalog: &catalog as &dyn CatalogRead,
            context: &context,
            parameters: &[],
        };
        let program = SQL_COMPILER.compile(input).unwrap();
        assert!(matches!(program.command, Command::Query(_)));
        assert_eq!(program.description.kind, Some(StatementKind::Query));
        assert!(program.artifact.is_some());
        assert_eq!(program.validity.bind.dialect, Dialect::Oracle);
    }

    #[test]
    fn compile_selects_tagged_variants_for_each_command_family() {
        let storage = trixdb_storage::Storage::in_memory().unwrap();
        let catalog = trixdb_catalog::Catalog::load(&storage)
            .unwrap()
            .pin();
        for (sql, dialect, check) in [
            (
                "INSERT INTO t VALUES (1)",
                Dialect::Oracle,
                "mutation" as &str,
            ),
            (
                "CREATE TABLE t (id NUMBER)",
                Dialect::Oracle,
                "schema",
            ),
            ("COMMIT", Dialect::Oracle, "transaction"),
            (
                "CREATE USER u IDENTIFIED BY p",
                Dialect::Oracle,
                "access",
            ),
            ("SELECT ?", Dialect::MySql, "query"),
        ] {
            let source = Source {
                text: sql,
                dialect,
            };
            let mut context = ResolutionContext::new(dialect, "DEFAULT");
            context.empty_string_as_null = dialect == Dialect::Oracle;
            let input = CompileInput {
                source: &source,
                catalog: &catalog as &dyn CatalogRead,
                context: &context,
                parameters: &[],
            };
            let program = SQL_COMPILER.compile(input).unwrap();
            let actual = match program.command {
                Command::Query(_) => "query",
                Command::Mutation(_) => "mutation",
                Command::Schema(_) => "schema",
                Command::Access(_) => "access",
                Command::Session(_) => "session",
                Command::Transaction(_) => "transaction",
                Command::Invoke(_) => "invoke",
            };
            assert_eq!(actual, check, "{sql}");
        }
    }
}
