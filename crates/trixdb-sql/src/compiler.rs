//! SQL implementation of the parser-independent compiler port.
//!
//! Compilation preserves the original source text, parses it once with the
//! requested frontend, reuses the existing binder and query program builder,
//! and returns an owned executable [`Program`]. The engine receives typed
//! operations and opens them against its own pinned state; no parsed tree is
//! hidden in the result or recovered at execution time.

use std::collections::BTreeMap;
use std::ops::ControlFlow;
use std::sync::Arc;

use sqlparser::ast::{Expr, Statement, visit_expressions, visit_relations, visit_statements};
use trixdb_compiler_port::{
    Command, CompileInput, Compiler, DialectPolicy, DialectPolicyOp, DialectPolicyResult,
    Program, QueryContext, QueryProgram as PortQueryProgram, ResolutionContext, ScriptAnalysis,
    Source as PortSource,
};
use trixdb_compiler_port::CatalogScope as _;
use trixdb_core::{ColumnMeta, DataType, DbError, Dialect, Fault, FaultContext, Phase, Value};
use trixdb_executor::PlannedQuery;
use trixdb_ir::{BindKey, ObjectKind, ObjectVersion, Validity};
use trixdb_storage::FrozenReadView;

use crate::dialect::{BindConfig, FrontendOps};
use crate::frontend_compiler::{ReadContext, analyze_query_column_usage};
use crate::parser::parse_statement;

/// The SQL frontend compiler implementation. It owns only parsing, binding and
/// lowering; runtime state remains with the engine.
#[derive(Debug, Default)]
pub struct SqlCompiler;

impl Compiler for SqlCompiler {
    fn compile(&self, input: CompileInput<'_>) -> Result<Arc<Program>, Fault> {
        compile_query(input).map_err(|error| {
            Fault::new(error, FaultContext::in_phase(Phase::Prepare))
        })
    }

    fn access_plan(
        &self,
        input: CompileInput<'_>,
    ) -> Result<trixdb_compiler_port::AccessPlan, Fault> {
        let parsed = parse_statement(input.source.text, input.source.dialect)
            .map_err(|error| Fault::new(error, FaultContext::in_phase(Phase::Prepare)))?;
        let context = creation_context(input.context);
        Ok(crate::security::access_plan(
            input.catalog.catalog(),
            &parsed.statement,
            &context,
        ))
    }

    fn compile_check(
        &self,
        catalog: &trixdb_catalog::CatalogState,
        table: &trixdb_catalog::TableDef,
        check: &trixdb_catalog::CheckDef,
    ) -> Result<trixdb_ir::expr::BoundExpr, Fault> {
        let _ = catalog;
        let creation = check.creation.as_ref().unwrap_or(&table.creation);
        let binding = crate::dialect::creation_binding(creation);
        let frontend = crate::dialect::frontend_ops_static(creation.dialect);
        let expr = frontend
            .parse_scalar_expression(&check.expr_sql)
            .map_err(|error| Fault::new(error, FaultContext::in_phase(Phase::Prepare)))?;
        let mut binder = trixdb_frontend_support::expr_bind::Binder::new(
            &[],
            &binding,
            frontend,
            trixdb_compiler_port::BindLayout::empty(),
        );
        binder
            .bind(&expr, &table.scope(None))
            .map_err(|error| Fault::new(error, FaultContext::in_phase(Phase::Prepare)))
    }

    fn compile_generated_column(
        &self,
        catalog: &trixdb_catalog::CatalogState,
        table: &trixdb_catalog::TableDef,
        column: usize,
        sql: &str,
        creation: &trixdb_catalog::CreationContext,
    ) -> Result<trixdb_ir::expr::BoundExpr, Fault> {
        use trixdb_engine::config::CreationContextExt as _;
        let binding = creation.binding_config();
        let frontend = crate::dialect::frontend_ops_static(creation.dialect);
        let key = trixdb_catalog::DefinitionKey::Generated {
            table: table.id,
            version: table.definition_version,
            column,
        };
        let expr = frontend
            .cached_expression(catalog, key, sql)
            .map_err(|error| Fault::new(error, FaultContext::in_phase(Phase::Prepare)))?;
        let mut binder = trixdb_frontend_support::expr_bind::Binder::new(
            &[],
            &binding,
            frontend,
            trixdb_compiler_port::BindLayout::empty(),
        );
        binder
            .bind(&expr, &table.scope(None))
            .map_err(|error| Fault::new(error, FaultContext::in_phase(Phase::Prepare)))
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_column_default(
        &self,
        catalog: &trixdb_catalog::CatalogState,
        table: &trixdb_catalog::TableDef,
        column: usize,
        sql: &str,
        creation: &trixdb_catalog::CreationContext,
        caller: &dyn trixdb_compiler_port::BindConfig,
        clock: i64,
    ) -> Result<trixdb_ir::expr::BoundExpr, Fault> {
        let mut creation_config = caller.caller_binding(creation);
        if catalog.column_identity(table.id, &table.columns[column].name).is_some() {
            creation_config = creation_config.with_dialect(trixdb_core::Dialect::Oracle);
        }
        let frontend = crate::dialect::frontend_ops_static(creation_config.dialect());
        let template = trixdb_frontend_support::expr_bind::bound_default(
            catalog,
            table,
            column,
            sql,
            creation_config.as_ref(),
            frontend,
        )
        .and_then(|template| {
            trixdb_frontend_support::expr_bind::instantiate_default(
                &template,
                creation_config.as_ref(),
                clock,
                &|| creation_config.capture_runtime_frame(),
            )
        })
        .map_err(|error| Fault::new(error, FaultContext::in_phase(Phase::Prepare)))?;
        Ok(template)
    }

    fn analyze_source(&self, source: &PortSource<'_>) -> Result<ScriptAnalysis, Fault> {
        let sql = source.text;
        let dialect = source.dialect;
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
        let parsed = parse_statement(sql, dialect);
        let has_returning = parsed.as_ref().map(|p| p.has_returning()).unwrap_or(false);
        let settles_transaction = first_keyword_is_transaction_settlement(sql);
        let read_only = if plsql_block {
            true
        } else {
            let parts = match dialect {
                Dialect::Oracle => trixdb_dialect_oracle::script::split_statements(sql),
                Dialect::MySql => trixdb_dialect_mysql::script::split_statements(sql),
            };
            match parts {
                Err(_) => !looks_mutating_keyword(sql),
                Ok(parts) => parts.iter().all(|stmt| match parse_statement(stmt, dialect) {
                    Ok(parsed) => parsed.is_read_only(),
                    Err(_) => !looks_mutating_keyword(stmt),
                }),
            }
        };
        Ok(ScriptAnalysis {
            needs_raw_binds,
            has_returning,
            read_only,
            plsql_block,
            settles_transaction,
        })
    }
}

fn first_keyword_is_transaction_settlement(sql: &str) -> bool {
    let rest = trixdb_core::sqltext::skip_leading_comments(sql);
    let first = rest
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .find(|word| !word.is_empty());
    first.is_some_and(|word| {
        word.eq_ignore_ascii_case("COMMIT") || word.eq_ignore_ascii_case("ROLLBACK")
    })
}

fn looks_mutating_keyword(sql: &str) -> bool {
    let rest = trixdb_core::sqltext::skip_leading_comments(sql);
    let mut words = rest
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty());
    let first = words.next().map(str::to_ascii_uppercase);
    let second = words.next().map(str::to_ascii_uppercase);
    let Some(first) = first else {
        return false;
    };
    if first == "ALTER" {
        return second.as_deref() != Some("SESSION");
    }
    matches!(
        first.as_str(),
        "INSERT"
            | "UPDATE"
            | "DELETE"
            | "MERGE"
            | "CREATE"
            | "DROP"
            | "TRUNCATE"
            | "GRANT"
            | "REVOKE"
            | "RENAME"
            | "REPLACE"
            | "CALL"
            | "LOCK"
            | "COMMENT"
            | "FLASHBACK"
            | "PURGE"
            | "ANALYZE"
    )
}

/// Binding configuration projected from the immutable compile context.
#[derive(Clone)]
struct CompileBindConfig {
    context: ResolutionContext,
    frontend: &'static dyn FrontendOps,
}

impl std::fmt::Debug for CompileBindConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompileBindConfig")
            .field("dialect", &self.context.dialect)
            .finish_non_exhaustive()
    }
}

impl CompileBindConfig {
    fn new(context: &ResolutionContext) -> Self {
        Self {
            context: context.clone(),
            frontend: crate::dialect::configured_ops(
                context.dialect,
                context.modes & trixdb_ir::ModeBits::STRICT_VENDOR != 0,
            ),
        }
    }
}

impl BindConfig for CompileBindConfig {
    fn strict_vendor(&self) -> bool {
        self.context.modes & trixdb_ir::ModeBits::STRICT_VENDOR != 0
    }

    fn dialect(&self) -> Dialect {
        self.context.dialect
    }

    fn semantics(&self) -> trixdb_ir::dialect::DialectSemantics {
        self.frontend.semantics()
    }

    fn offset_at(&self, utc_micros: i64) -> i16 {
        self.context
            .time_zone_region
            .as_deref()
            .and_then(|region| trixdb_ir::zone::region_offset_minutes(region, utc_micros))
            .unwrap_or(self.context.time_zone_minutes)
    }

    fn time_zone_minutes(&self) -> i16 {
        self.context.time_zone_minutes
    }

    fn time_zone_region(&self) -> Option<&str> {
        self.context.time_zone_region.as_deref()
    }

    fn last_insert_id(&self) -> u64 {
        self.context.last_insert_id
    }

    fn row_count(&self) -> i64 {
        self.context.row_count
    }

    fn user(&self) -> &str {
        &self.context.user
    }

    fn user_id(&self) -> u64 {
        self.context.user_id
    }

    fn schema(&self) -> &str {
        &self.context.schema
    }

    fn empty_string_as_null(&self) -> bool {
        self.context.empty_string_as_null
    }

    fn operator_budget_bytes(&self) -> u64 {
        self.context.operator_budget_bytes
    }

    fn routine_package(&self) -> Option<&str> {
        self.context.routine_package.as_deref()
    }

    fn spill(&self) -> Option<trixdb_ir::SpillPolicy> {
        None
    }

    fn system_variable(&self, name: &str) -> Result<Value, DbError> {
        trixdb_dialect_mysql::variables::system_variable(
            &trixdb_dialect_mysql::variables::SessionValues {
                assigned: &self.context.system_variables,
                autocommit: self.context.autocommit,
                last_insert_id: self.context.last_insert_id,
            },
            name,
        )
    }

    fn user_variable(&self, name: &str) -> Value {
        let key = format!("@{}", name.trim_start_matches('@').to_uppercase());
        self.context
            .user_variables
            .get(&key)
            .cloned()
            .unwrap_or(Value::Null)
    }

    fn user_variables(&self) -> &BTreeMap<String, Value> {
        &self.context.user_variables
    }

    fn system_variables(&self) -> &BTreeMap<String, Value> {
        &self.context.system_variables
    }

    fn display_params(&self) -> &BTreeMap<String, String> {
        &self.context.display_params
    }

    fn display_parameter(&self, name: &str) -> Option<&str> {
        self.context
            .display_params
            .get(name)
            .map(String::as_str)
            .or_else(|| trixdb_dialect_oracle::parameters::display_parameter_default(name))
    }

    fn date_format(&self) -> Option<&str> {
        self.context.date_format.as_deref()
    }

    fn timestamp_format(&self) -> Option<&str> {
        self.context.timestamp_format.as_deref()
    }

    fn capture_creation(&self) -> trixdb_catalog::CreationContext {
        creation_context(&self.context)
    }

    fn capture_runtime_frame(&self) -> trixdb_ir::RuntimeSlotFrame {
        let minutes = self.context.time_zone_minutes;
        let sign = if minutes < 0 { '-' } else { '+' };
        let abs = minutes.unsigned_abs();
        let session_time_zone = match &self.context.time_zone_region {
            Some(region) => region.clone(),
            None => format!("{sign}{:02}:{:02}", abs / 60, abs % 60),
        };
        let clock_micros = trixdb_core::datetime::now_micros();
        trixdb_ir::RuntimeSlotFrame {
            user: self.context.user.clone(),
            user_id: i64::try_from(self.context.user_id).unwrap_or(i64::MAX),
            current_schema: self.context.schema.clone(),
            clock_micros,
            session_time_zone,
            time_zone_minutes: minutes,
            clock_offset_minutes: self.offset_at(clock_micros),
            last_insert_id: i64::try_from(self.context.last_insert_id).unwrap_or(i64::MAX),
            previous_row_count: self.context.row_count,
            user_variables: self
                .context
                .user_variables
                .iter()
                .filter_map(|(name, value)| {
                    name.strip_prefix('@')
                        .map(|key| (key.to_string(), value.clone()))
                })
                .collect(),
            system_variables: self
                .context
                .system_variables
                .iter()
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect(),
        }
    }

    fn snapshot(&self) -> Arc<dyn BindConfig> {
        Arc::new(self.clone())
    }

    fn view_binding(&self, creation: &trixdb_catalog::CreationContext) -> Arc<dyn BindConfig> {
        let mut state = self.clone();
        state.context.dialect = creation.dialect;
        state.context.schema = creation.schema.clone();
        state.context.empty_string_as_null = creation.empty_string_as_null;
        state.context.autocommit = false;
        state.context.last_insert_id = 0;
        state.context.row_count = -1;
        state.context.operator_budget_bytes = 1 << 30;
        state.context.routine_package = None;
        state.frontend = crate::dialect::frontend_ops_static(creation.dialect);
        Arc::new(state)
    }

    fn caller_binding(&self, creation: &trixdb_catalog::CreationContext) -> Arc<dyn BindConfig> {
        let mut state = self.clone();
        state.context.dialect = creation.dialect;
        state.context.schema = creation.schema.clone();
        state.context.empty_string_as_null = creation.empty_string_as_null;
        state.context.date_format = creation.settings.date_format.clone();
        state.context.timestamp_format = creation.settings.timestamp_format.clone();
        state.context.time_zone_minutes = creation.settings.time_zone_minutes;
        state.context.time_zone_region = creation.settings.time_zone_region.clone();
        state.context.autocommit = false;
        state.context.last_insert_id = 0;
        state.context.row_count = -1;
        state.context.operator_budget_bytes = 1 << 30;
        state.context.routine_package = None;
        state.frontend = crate::dialect::frontend_ops_static(creation.dialect);
        Arc::new(state)
    }

    fn with_dialect(&self, dialect: Dialect) -> Arc<dyn BindConfig> {
        let mut state = self.clone();
        state.context.dialect = dialect;
        state.frontend = crate::dialect::frontend_ops_static(dialect);
        Arc::new(state)
    }

    fn scoped_config(
        &self,
        dialect: Option<Dialect>,
        empty_string_as_null: Option<bool>,
        schema: Option<&str>,
    ) -> Arc<dyn BindConfig> {
        let mut state = self.clone();
        if let Some(dialect) = dialect {
            state.context.dialect = dialect;
            state.frontend = crate::dialect::frontend_ops_static(dialect);
        }
        if let Some(empty) = empty_string_as_null {
            state.context.empty_string_as_null = empty;
        }
        if let Some(schema) = schema {
            state.context.schema = schema.to_string();
        }
        Arc::new(state)
    }
}

fn creation_context(context: &ResolutionContext) -> trixdb_catalog::CreationContext {
    trixdb_catalog::CreationContext {
        dialect: context.dialect,
        schema: context.schema.clone(),
        empty_string_as_null: context.empty_string_as_null,
        settings: trixdb_catalog::BindSettings {
            date_format: context.date_format.clone(),
            timestamp_format: context.timestamp_format.clone(),
            time_zone_minutes: context.time_zone_minutes,
            time_zone_region: context.time_zone_region.clone(),
        },
        owner_id: 0,
    }
}

/// Bridge from the parser-free session binding contract to the parser-aware
/// SQL binder contract. The engine supplies only parser-free values.
struct PortBindConfigRef<'a> {
    inner: &'a dyn trixdb_compiler_port::BindConfig,
}

impl std::fmt::Debug for PortBindConfigRef<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PortBindConfigRef").finish_non_exhaustive()
    }
}

struct PortBindConfigOwned {
    inner: Arc<dyn trixdb_compiler_port::BindConfig>,
}

impl std::fmt::Debug for PortBindConfigOwned {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PortBindConfigOwned").finish_non_exhaustive()
    }
}

macro_rules! impl_port_bind_config {
    ($ty:ty) => {
        impl BindConfig for $ty {
            fn dialect(&self) -> Dialect {
                self.inner.dialect()
            }
            fn semantics(&self) -> trixdb_ir::dialect::DialectSemantics {
                self.inner.semantics()
            }
            fn offset_at(&self, utc_micros: i64) -> i16 {
                self.inner.offset_at(utc_micros)
            }
            fn time_zone_minutes(&self) -> i16 {
                self.inner.time_zone_minutes()
            }
            fn time_zone_region(&self) -> Option<&str> {
                self.inner.time_zone_region()
            }
            fn last_insert_id(&self) -> u64 {
                self.inner.last_insert_id()
            }
            fn row_count(&self) -> i64 {
                self.inner.row_count()
            }
            fn user(&self) -> &str {
                self.inner.user()
            }
            fn user_id(&self) -> u64 {
                self.inner.user_id()
            }
            fn schema(&self) -> &str {
                self.inner.schema()
            }
            fn empty_string_as_null(&self) -> bool {
                self.inner.empty_string_as_null()
            }
            fn operator_budget_bytes(&self) -> u64 {
                self.inner.operator_budget_bytes()
            }
            fn routine_package(&self) -> Option<&str> {
                self.inner.routine_package()
            }
            fn spill(&self) -> Option<trixdb_ir::SpillPolicy> {
                self.inner.spill()
            }
            fn system_variable(&self, name: &str) -> Result<Value, DbError> {
                self.inner.system_variable(name)
            }
            fn user_variable(&self, name: &str) -> Value {
                self.inner.user_variable(name)
            }
            fn user_variables(&self) -> &BTreeMap<String, Value> {
                self.inner.user_variables()
            }
            fn system_variables(&self) -> &BTreeMap<String, Value> {
                self.inner.system_variables()
            }
            fn display_params(&self) -> &BTreeMap<String, String> {
                self.inner.display_params()
            }
            fn display_parameter(&self, name: &str) -> Option<&str> {
                self.inner.display_parameter(name)
            }
            fn date_format(&self) -> Option<&str> {
                self.inner.date_format()
            }
            fn timestamp_format(&self) -> Option<&str> {
                self.inner.timestamp_format()
            }
            fn capture_creation(&self) -> trixdb_catalog::CreationContext {
                self.inner.capture_creation()
            }
            fn capture_runtime_frame(&self) -> trixdb_ir::RuntimeSlotFrame {
                self.inner.capture_runtime_frame()
            }
            fn snapshot(&self) -> Arc<dyn BindConfig> {
                Arc::new(PortBindConfigOwned {
                    inner: self.inner.snapshot(),
                })
            }
            fn view_binding(
                &self,
                creation: &trixdb_catalog::CreationContext,
            ) -> Arc<dyn BindConfig> {
                Arc::new(PortBindConfigOwned {
                    inner: self.inner.view_binding(creation),
                })
            }
            fn caller_binding(
                &self,
                creation: &trixdb_catalog::CreationContext,
            ) -> Arc<dyn BindConfig> {
                Arc::new(PortBindConfigOwned {
                    inner: self.inner.caller_binding(creation),
                })
            }
            fn with_dialect(&self, dialect: Dialect) -> Arc<dyn BindConfig> {
                Arc::new(PortBindConfigOwned {
                    inner: self.inner.with_dialect(dialect),
                })
            }
            fn scoped_config(
                &self,
                dialect: Option<Dialect>,
                empty_string_as_null: Option<bool>,
                schema: Option<&str>,
            ) -> Arc<dyn BindConfig> {
                Arc::new(PortBindConfigOwned {
                    inner: self.inner.scoped_config(dialect, empty_string_as_null, schema),
                })
            }
        }
    };
}

impl_port_bind_config!(PortBindConfigRef<'_>);
impl_port_bind_config!(PortBindConfigOwned);

/// Owned executable query program that reuses the existing bound query
/// program, access-path compiler and operator builder.
pub struct SqlQueryProgram {
    program: crate::frontend_compiler::QueryProgram,
    output: Vec<ColumnMeta>,
    retained_bytes: usize,
}

impl PortQueryProgram for SqlQueryProgram {
    fn output_schema(&self) -> &[ColumnMeta] {
        &self.output
    }

    fn describe(&self, ctx: &QueryContext<'_>) -> Result<Vec<ColumnMeta>, DbError> {
        let adapter = PortBindConfigRef { inner: ctx.config };
        let read = read_context(ctx, &adapter)?;
        self.program.describe(&read)
    }

    fn open(&self, ctx: &QueryContext<'_>) -> Result<PlannedQuery, DbError> {
        let adapter = PortBindConfigRef { inner: ctx.config };
        let read = read_context(ctx, &adapter)?;
        self.program.open(&read)
    }

    fn retained_bytes(&self) -> usize {
        self.retained_bytes
    }
}

fn read_context<'a, 't>(
    ctx: &'a QueryContext<'t>,
    adapter: &'a dyn BindConfig,
) -> Result<ReadContext<'a, 't>, DbError> {
    Ok(ReadContext {
        txn: ctx.txn,
        frozen: ctx.frozen,
        catalog: ctx.catalog,
        config: adapter,
        binds: ctx.binds,
        layout: ctx.layout,
        partition_trace: None,
        explain_only: false,
        view_path: &[],
        instr: ctx.instr.clone(),
        cancel: ctx.cancel.clone(),
        subquery_outer: None,
        outer_used_out: None,
        storage: ctx.storage.clone(),
        catalog_pin: ctx.catalog_pin.clone(),
        pending_stat_churn: ctx.pending_stat_churn,
        for_update: ctx.for_update.clone(),
        cte_rows: &[],
        rights: ctx.rights.clone(),
        virtual_relation: crate::sysrel::open_relation,
        subquery_runner: crate::subquery_runner::build_subquery_runner,
        slots: ctx.slots,
    })
}

fn compile_query(input: CompileInput<'_>) -> Result<Arc<Program>, DbError> {
    let source = input.source;
    if source.dialect != input.context.dialect {
        return Err(DbError::TypeMismatch(
            "compile source dialect differs from the session profile".into(),
        ));
    }
    let mut parsed = parse_statement(source.text, source.dialect)?;
    if !input.parameters.is_empty() {
        if input.parameters.len() != parsed.bind_layout.arity {
            return Err(DbError::TypeMismatch(format!(
                "statement has {} parameters, but {} types were declared",
                parsed.bind_layout.arity,
                input.parameters.len()
            )));
        }
        parsed.bind_layout.declared = input.parameters.to_vec();
    }
    let Statement::Query(query) = &parsed.statement else {
        return Err(DbError::Unsupported(
            "compiler query port currently accepts query statements".into(),
        ));
    };
    let storage = input
        .storage
        .ok_or_else(|| DbError::Unsupported("query compilation requires storage".into()))?;
    let catalog_arc = input.catalog.catalog_arc();
    let catalog = catalog_arc.as_ref();
    let bind_config = CompileBindConfig::new(input.context);
    let probe = storage.begin()?;
    let frozen = Arc::new(FrozenReadView::capture(&probe));
    let nulls: Vec<Value> = vec![Value::Null; parsed.bind_layout.arity];
    let read = ReadContext {
        txn: &probe,
        frozen: &frozen,
        catalog,
        config: &bind_config,
        binds: &nulls,
        layout: &parsed.bind_layout,
        partition_trace: None,
        explain_only: false,
        view_path: &[],
        instr: None,
        cancel: trixdb_core::cancel::Cancel::never(),
        subquery_outer: None,
        outer_used_out: None,
        storage: Some(storage.clone()),
        catalog_pin: Some(Arc::clone(&catalog_arc)),
        pending_stat_churn: None,
        for_update: None,
        cte_rows: &[],
        rights: input.rights.clone(),
        virtual_relation: crate::sysrel::open_relation,
        subquery_runner: crate::subquery_runner::build_subquery_runner,
        slots: None,
    };
    let usage = analyze_query_column_usage(query, source.dialect);
    let program = crate::frontend_compiler::QueryProgram::compile_body(query, &read, &usage)?
        .ok_or_else(|| {
            DbError::Unsupported(
                "query shape depends on execution values and cannot be a prepared program".into(),
            )
        })?;
    let output = program.describe(&read)?;
    let mut parameter_meta: Vec<crate::prepared::ParameterMeta> =
        (0..parsed.bind_layout.arity)
            .map(|position| crate::prepared::ParameterMeta {
                position,
                data_type: parsed.bind_layout.declared_type(position).cloned(),
                kind: crate::prepared::BindKind::Positional,
                occurrences: 0,
            })
            .collect();
    crate::session::bind_types::infer(&parsed, &bind_config, catalog, &mut parameter_meta);
    let parameter_types: Vec<Option<DataType>> = parameter_meta
        .into_iter()
        .map(|meta| meta.data_type)
        .collect();
    let generation = catalog.generation();
    let bind = BindKey {
        dialect: input.context.dialect,
        schema: input.context.schema.clone(),
        search_path: vec![input.context.schema.clone()],
        empty_string_as_null: input.context.empty_string_as_null,
        date_format: input.context.date_format.clone(),
        timestamp_format: input.context.timestamp_format.clone(),
        time_zone_minutes: input.context.time_zone_minutes,
        time_zone_region: input.context.time_zone_region.clone(),
        routine_package: input.context.routine_package.clone(),
        semantics_version: input.context.semantics_version,
        language_epoch: 1,
        modes: trixdb_ir::ModeBits(input.context.modes.into()),
        collation: input.context.collation_version,
        bind_types: input.parameters.to_vec(),
    };
    let objects = collect_objects(&parsed.statement, &bind_config, catalog);
    let validity = Validity {
        engine_id: input.context.engine_id,
        bind,
        catalog_generation: generation,
        objects: Arc::from(objects),
    };
    let creation = creation_context(input.context);
    let access = crate::security::access_plan(catalog, &parsed.statement, &creation);
    let retained_bytes = parsed
        .original_sql
        .len()
        .saturating_mul(16)
        .saturating_add(4096)
        .saturating_add(output.iter().map(|c| c.name.len() + 64).sum::<usize>());
    let effects = parsed.effects();
    let source: Arc<str> = Arc::from(parsed.original_sql.as_ref());
    let layout = parsed.bind_layout.clone();
    drop(probe);
    Ok(Arc::new(Program {
        validity,
        command: Command::Query(Arc::new(SqlQueryProgram {
            program,
            output: output.clone(),
            retained_bytes,
        })),
        output: output.into(),
        layout,
        parameter_types,
        effects,
        access,
        source,
        retained_bytes,
    }))
}

fn collect_objects(
    statement: &Statement,
    config: &dyn BindConfig,
    catalog: &trixdb_catalog::CatalogState,
) -> Vec<ObjectVersion> {
    let mut local_ctes = std::collections::BTreeSet::new();
    let _ = visit_statements(statement, |inner| {
        if let Statement::Query(query) = inner
            && let Some(with) = &query.with
        {
            for cte in &with.cte_tables {
                local_ctes.insert(crate::parser::normalize_ident(
                    &cte.alias.name,
                    config.dialect(),
                ));
            }
        }
        ControlFlow::<()>::Continue(())
    });
    let mut relations = Vec::new();
    let _ = visit_relations(statement, |name| {
        let mut parts = Vec::new();
        for part in &name.0 {
            if let Some(ident) = part.as_ident() {
                parts.push(crate::parser::normalize_ident(ident, config.dialect()));
            }
        }
        let (schema, object) = crate::dialect::resolve_schema_name(&parts, config);
        if !(name.0.len() == 1 && local_ctes.contains(&object)) {
            relations.push((schema, object));
        }
        ControlFlow::<()>::Continue(())
    });
    let mut sequences = Vec::new();
    let _ = visit_expressions(statement, |expr| {
        if let Expr::CompoundIdentifier(parts) = expr
            && let [prefix @ .., last] = parts.as_slice()
            && (last.value.eq_ignore_ascii_case("nextval")
                || last.value.eq_ignore_ascii_case("currval"))
        {
            let mut names = Vec::new();
            for part in prefix {
                names.push(crate::parser::normalize_ident(part, config.dialect()));
            }
            match names.as_slice() {
                [name] => sequences.push((config.schema().to_string(), name.clone())),
                [schema, name] => sequences.push((schema.clone(), name.clone())),
                _ => {}
            }
        }
        ControlFlow::<()>::Continue(())
    });
    let mut versions: Vec<ObjectVersion> = Vec::new();
    let mut record = |kind: ObjectKind,
                      schema: String,
                      name: String,
                      object_id: Option<u32>,
                      definition_version: u64| {
        if !versions.iter().any(|existing| {
            existing.kind == kind && existing.schema == schema && existing.name == name
        }) {
            versions.push(ObjectVersion {
                kind,
                schema,
                name,
                object_id,
                definition_version,
            });
        }
    };
    let generation = catalog.generation();
    for (schema, object) in relations {
        if catalog.resolve_synonym(&schema, &object).is_some() {
            record(
                ObjectKind::Synonym,
                schema.clone(),
                object.clone(),
                Some(0),
                generation,
            );
        }
        let (resolved_schema, resolved_name) = catalog.resolve_object_name(&schema, &object);
        if let Some(table) = catalog.table(&resolved_schema, &resolved_name) {
            record(
                ObjectKind::Table,
                resolved_schema,
                resolved_name,
                Some(table.id),
                generation,
            );
        } else if let Some(view) = catalog.view(&resolved_schema, &resolved_name) {
            record(
                ObjectKind::View,
                resolved_schema,
                resolved_name,
                Some(view.id),
                generation,
            );
        } else if let Some(sequence) = catalog.sequence(&resolved_schema, &resolved_name) {
            record(
                ObjectKind::Sequence,
                resolved_schema,
                resolved_name,
                Some(sequence.id),
                generation,
            );
        } else {
            record(ObjectKind::Table, schema, object, None, 0);
        }
    }
    for (schema, name) in sequences {
        let (resolved_schema, resolved_name) = catalog.resolve_object_name(&schema, &name);
        let object_id = catalog
            .sequence(&resolved_schema, &resolved_name)
            .map(|sequence| sequence.id);
        record(
            ObjectKind::Sequence,
            resolved_schema,
            resolved_name,
            object_id,
            if object_id.is_some() { generation } else { 0 },
        );
    }
    versions
}

/// Typed dialect policy service implemented with the real frontends.
#[derive(Debug, Default)]
pub struct SqlDialectPolicy;

impl DialectPolicy for SqlDialectPolicy {
    fn apply(&self, op: DialectPolicyOp) -> Result<DialectPolicyResult, Fault> {
        let normal = |error: DbError| Fault::new(error, FaultContext::in_phase(Phase::Prepare));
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

#[cfg(test)]
mod tests {
    use super::*;
    use trixdb_compiler_port::{CatalogRead, Source};

    #[test]
    fn compile_query_program_reuses_binder_and_carries_typed_output() {
        let storage = trixdb_storage::Storage::in_memory().unwrap();
        let catalog = trixdb_catalog::Catalog::load(&storage).unwrap().pin();
        let source = Source {
            text: "SELECT 1 FROM dual",
            dialect: Dialect::Oracle,
        };
        let context = ResolutionContext::new(Dialect::Oracle, "DEFAULT");
        let rights = crate::rights::RightsContext::trusted(Arc::clone(&catalog));
        let input = CompileInput {
            source: &source,
            catalog: &catalog as &dyn CatalogRead,
            context: &context,
            parameters: &[],
            storage: Some(&storage),
            rights,
        };
        let program = SqlCompiler.compile(input).unwrap();
        assert_eq!(program.output.len(), 1);
        assert!(program.retained_bytes > 0);
    }
}
