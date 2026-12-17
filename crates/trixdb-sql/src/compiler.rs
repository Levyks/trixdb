//! The SQL implementation of the compiler port. It parses, resolves and lowers;
//! it holds no session, and nothing it returns is a syntax tree the engine
//! could see into.

use std::sync::Arc;

use trixdb_catalog::{
    CatalogState, CreationContext, DefinitionKey, ProgramUnitDef, TableDef, ViewDef,
};
use trixdb_compiler_port::schema::DefinitionTables;
use trixdb_compiler_port::{
    BindConfig, BindLayout, ColumnDefault, Compiler, DefinitionExpr, DefinitionRole, DialectPolicy,
    DialectPolicyOp, DialectPolicyResult, NormalizedText, ProceduralEntry, ProceduralRuntime,
    ScriptAnalysis, Source, Statement, TriggerCompiler, ViewAccess,
};
use trixdb_core::{DbError, Dialect, Fault, FaultContext, Phase, Span, SqlModes};
use trixdb_frontend_support::CatalogScope as _;
use trixdb_frontend_support::expr_bind::{
    Binder, bind_default, bound_default, instantiate_default,
};
use trixdb_ir::expr::BoundExpr;

use crate::dialect::{BindConfigExt as _, Frontend, creation_binding, definition_ops};
use crate::parser::parse_statement;
use crate::stored::{SqlProcedures, SqlTriggerCompiler};

fn prepare_fault(condition: DbError) -> Fault {
    Fault::new(condition, FaultContext::in_phase(Phase::Prepare))
}

/// The SQL frontends behind the compiler port.
#[derive(Debug, Default)]
pub struct SqlCompiler;

impl Compiler for SqlCompiler {
    fn mysql_condition(&self, error: &DbError) -> (u16, String) {
        let fault = Fault::new(error.clone(), FaultContext::in_phase(Phase::Execute));
        let shown = trixdb_dialect_mysql::render(&fault, &Default::default());
        (u16::try_from(shown.code).unwrap_or(1105), shown.text)
    }

    fn parse(&self, source: &Source<'_>) -> Result<Arc<Statement>, Fault> {
        crate::statement::parse(source.text, source.language).map_err(prepare_fault)
    }

    fn procedural_entry(&self, source: &Source<'_>) -> Option<ProceduralEntry> {
        let entry = Frontend::for_dialect(source.language.dialect).procedural_entry(source.text)?;
        Some(ProceduralEntry {
            block: entry.block.into_owned(),
            callee: entry.callee,
        })
    }

    fn normalize(&self, source: &Source<'_>, empty_string_as_null: bool) -> Option<NormalizedText> {
        crate::normalize::literals(
            source.text,
            source.language.dialect,
            source.language.modes,
            empty_string_as_null,
        )
        .map(|(text, binds)| NormalizedText { text, binds })
    }

    fn analyze_source(&self, source: &Source<'_>) -> Result<ScriptAnalysis, Fault> {
        Ok(analyze(
            source.text,
            source.language.dialect,
            source.language.modes,
        ))
    }

    fn view_access(&self, catalog: &CatalogState, view: &ViewDef) -> Result<ViewAccess, Fault> {
        crate::security::view_access(catalog, view).map_err(prepare_fault)
    }

    fn view_tables(
        &self,
        catalog: &CatalogState,
        view: &ViewDef,
    ) -> Result<DefinitionTables, Fault> {
        crate::definitions::view_tables(catalog, view).map_err(prepare_fault)
    }

    fn unit_tables(&self, catalog: &CatalogState, unit: &ProgramUnitDef) -> DefinitionTables {
        crate::definitions::unit_tables(catalog, unit)
    }

    fn bind_definition(&self, request: DefinitionExpr<'_>) -> Result<BoundExpr, Fault> {
        let DefinitionExpr {
            table,
            sql,
            creation,
            role,
        } = request;
        match role {
            DefinitionRole::Row => {
                let expr = definition_ops(creation)
                    .parse_scalar_expression(sql)
                    .map_err(prepare_fault)?;
                bind_row(&expr, table, creation).map_err(prepare_fault)
            }
            DefinitionRole::Default {
                caller,
                clock,
                identity,
            } => {
                let config = default_config(caller, creation, identity);
                let (bound, _) =
                    bind_default(sql, config.as_ref(), config.frontend()).map_err(prepare_fault)?;
                instantiate_default(&bound, config.as_ref(), clock, &|| {
                    config.capture_runtime_frame()
                })
                .map_err(prepare_fault)
            }
        }
    }

    fn compile_generated_column(
        &self,
        catalog: &CatalogState,
        table: &TableDef,
        column: usize,
        sql: &str,
        creation: &CreationContext,
    ) -> Result<BoundExpr, Fault> {
        let key = DefinitionKey::Generated {
            table: table.id,
            version: table.definition_version,
            column,
        };
        let expr = definition_ops(creation)
            .cached_expression(catalog, key, sql)
            .map_err(prepare_fault)?;
        bind_row(&expr, table, creation).map_err(prepare_fault)
    }

    fn compile_column_default(
        &self,
        catalog: &CatalogState,
        table: &TableDef,
        column: usize,
        sql: &str,
        creation: &CreationContext,
        caller: &dyn BindConfig,
        clock: i64,
    ) -> Result<ColumnDefault, Fault> {
        let identity = catalog
            .column_identity(table.id, &table.columns[column].name)
            .is_some();
        let config = default_config(caller, creation, identity);
        let (template, reusable) = bound_default(
            catalog,
            table,
            column,
            sql,
            config.as_ref(),
            config.frontend(),
        )
        .map_err(prepare_fault)?;
        let env_dependent = config.dialect() == Dialect::MySql && template.needs_env();
        Ok(ColumnDefault {
            fixed: reusable && !template.has_slots() && !env_dependent,
            expr: instantiate_default(&template, config.as_ref(), clock, &|| {
                config.capture_runtime_frame()
            })
            .map_err(prepare_fault)?,
        })
    }

    fn triggers(&self) -> &dyn TriggerCompiler {
        &SqlTriggerCompiler
    }

    fn procedures(&self) -> &dyn ProceduralRuntime {
        &SqlProcedures
    }

    fn source_span(&self, sql: &str, dialect: Dialect, error: &DbError) -> Span {
        crate::dialect::source_span(sql, dialect, error)
    }
}

/// Bind an expression over the rows of `table` in the context it was stored in.
fn bind_row(
    expr: &sqlparser::ast::Expr,
    table: &TableDef,
    creation: &CreationContext,
) -> Result<BoundExpr, DbError> {
    let config = creation_binding(creation);
    Binder::new(&[], &config, config.frontend(), BindLayout::empty()).bind(expr, &table.scope(None))
}

/// The binding of a column default: the definition's language and schema with
/// the caller's identity and settings.
fn default_config(
    caller: &dyn BindConfig,
    creation: &CreationContext,
    identity: bool,
) -> Arc<dyn BindConfig> {
    let config = caller.caller_binding(creation);
    if identity {
        config.with_dialect(Dialect::Oracle)
    } else {
        config
    }
}

fn analyze(sql: &str, dialect: Dialect, modes: SqlModes) -> ScriptAnalysis {
    let (needs_raw_binds, plsql_block) = match dialect {
        Dialect::Oracle => (
            trixdb_dialect_oracle::script::is_program_unit_ddl(sql),
            trixdb_dialect_oracle::script::is_plsql_block(sql),
        ),
        Dialect::MySql => (
            trixdb_dialect_mysql::script::is_program_unit_ddl(sql),
            false,
        ),
    };
    let language = trixdb_core::Language {
        dialect,
        release: trixdb_core::Release::default(),
        modes,
    };
    let read_only = |sql: &str| match crate::statement::parse(sql, language) {
        Ok(statement) => !statement.class.effects.refused_by_read_only_session(),
        Err(_) => !looks_mutating(sql),
    };
    ScriptAnalysis {
        needs_raw_binds,
        has_returning: parse_statement(sql, language)
            .is_ok_and(|parsed| parsed.has_returning()),
        read_only: plsql_block
            || match Frontend::for_dialect(dialect).split_statements(sql) {
                Err(_) => !looks_mutating(sql),
                Ok(parts) => parts.iter().all(|part| read_only(part)),
            },
        plsql_block,
        settles_transaction: keywords(sql)
            .next()
            .is_some_and(|word| matches!(word.as_str(), "COMMIT" | "ROLLBACK")),
    }
}

fn keywords(sql: &str) -> impl Iterator<Item = String> + '_ {
    trixdb_core::sqltext::skip_leading_comments(sql)
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_uppercase)
}

/// Whether text that does not parse starts like a statement that writes.
fn looks_mutating(sql: &str) -> bool {
    let mut words = keywords(sql);
    let Some(first) = words.next() else {
        return false;
    };
    match first.as_str() {
        "ALTER" => words.next().as_deref() != Some("SESSION"),
        "INSERT" | "UPDATE" | "DELETE" | "MERGE" | "CREATE" | "DROP" | "TRUNCATE" | "GRANT"
        | "REVOKE" | "RENAME" | "REPLACE" | "CALL" | "LOCK" | "COMMENT" | "FLASHBACK" | "PURGE"
        | "ANALYZE" => true,
        _ => false,
    }
}

/// Typed dialect policy service implemented with the real frontends.
#[derive(Debug, Default)]
pub struct SqlDialectPolicy;

impl DialectPolicy for SqlDialectPolicy {
    fn apply(&self, op: DialectPolicyOp) -> Result<DialectPolicyResult, Fault> {
        Ok(match op {
            DialectPolicyOp::FoldUnquoted(name) => {
                DialectPolicyResult::Name(crate::dialect::fold_unquoted(&name, Dialect::Oracle))
            }
            DialectPolicyOp::DisplayParameterDefault(name) => DialectPolicyResult::Text(
                trixdb_dialect_oracle::parameters::display_parameter_default(&name)
                    .map(str::to_string),
            ),
            DialectPolicyOp::SystemVariableDefault(name) => DialectPolicyResult::Value(
                crate::config::LanguageState::mysql()
                    .system_variable(&name)
                    .map_err(prepare_fault)?,
            ),
            DialectPolicyOp::SourceSpanForMissingName(_) => DialectPolicyResult::Span(None),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use trixdb_compiler_port::{CompileInput, StatementAction};

    #[test]
    fn a_query_compiles_to_a_program_with_its_result_columns() {
        let storage = trixdb_storage::Storage::in_memory().unwrap();
        let catalog = trixdb_catalog::Catalog::load(&storage).unwrap().pin();
        let config = crate::config::LanguageState::oracle();
        let statement = SqlCompiler
            .parse(&Source {
                text: "SELECT 1 FROM dual",
                language: Dialect::Oracle.into(),
            })
            .unwrap();
        assert!(statement.class.query && statement.preparable);
        let StatementAction::Compiled(source) = &statement.action else {
            panic!("expected a compiled statement, got {:?}", statement.action);
        };
        let input = CompileInput {
            engine_id: 1,
            catalog: &catalog,
            config: &config,
            layout: &statement.layout,
            storage: &storage,
            rights: crate::rights::RightsContext::trusted(Arc::clone(&catalog)),
            instr: &Arc::default(),
            notes: Default::default(),
        };
        let program = source.compile(&input).unwrap();
        assert_eq!(program.output.len(), 1);
        assert!(program.retained_bytes > 0);
    }
}
