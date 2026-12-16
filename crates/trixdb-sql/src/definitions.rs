//! Compiled forms of stored definitions and what they refer to.
//!
//! Parsing depends only on a definition's own text and creation language, so
//! the parsed forms are kept with the catalog (`CatalogState::definitions`) or
//! with the definition object itself, as are bound checks, generated columns
//! and column defaults. Views are bound per statement. References
//! are read from the parsed text and resolved against the cut that asks, so a
//! dependency that is dropped and created again is simply found again.

use std::cell::OnceCell;
use std::collections::HashSet;
use std::ops::ControlFlow;
use std::sync::{Arc, Mutex};

use sqlparser::ast::{
    Expr, ObjectName, Query, Statement, Visit, Visitor, visit_expressions,
};
use sqlparser::dialect::{MySqlDialect, OracleDialect};
use sqlparser::tokenizer::{Token, Tokenizer};
use trixdb_core::{DbError, Dialect, Span};
use trixdb_ir::expr::BoundExpr;
use trixdb_ir::{RuntimeSlotFrame, Scope};

use crate::catalog::{
    CatalogState, DefinitionKey, ProgramUnitDef, ProgramUnitKind, TableDef, ViewDef,
};
use crate::config::{CreationContext, CreationContextExt as _, LanguageState};
use crate::expr::Binder;
use crate::parser::{ParsedStatement, parse_statement};

/// The parsed query of a stored view.
pub(crate) fn view_statement(
    catalog: &CatalogState,
    view: &ViewDef,
) -> Result<Arc<ParsedStatement>, DbError> {
    let key = DefinitionKey::View {
        id: view.id,
        version: view.definition_version,
    };
    catalog
        .definitions()
        .get_or_try_init(key, || parse_statement(&view.query_sql, view.creation.dialect))
}

/// The parsed default or generated expression of one column.
pub(crate) fn column_expression(
    catalog: &CatalogState,
    key: DefinitionKey,
    sql: &str,
    config: &LanguageState,
) -> Result<Arc<Expr>, DbError> {
    catalog
        .definitions()
        .get_or_try_init(key, || crate::dml::parse_default_expr(sql, config))
}

/// Name the definition a bind failure of stored text came out of, in the
/// statement's definition chain (G13.B). The condition is returned unchanged,
/// so it keeps its vendor code. Failures that are not the definition's fault
/// name nothing: a conflict restarts the statement.
pub(crate) fn note_definition(
    output: &crate::rights::FunctionOutput,
    definition: std::fmt::Arguments<'_>,
    sql: &str,
    dialect: Dialect,
    error: DbError,
) -> DbError {
    if !matches!(
        error,
        DbError::Storage(_)
            | DbError::Internal(_)
            | DbError::SerializationConflict
            | DbError::Partition(_)
    ) {
        output.note_origin(trixdb_core::DefinitionFrame {
            definition: definition.to_string(),
            span: Some(source_span(sql, dialect, &error)),
        });
    }
    error
}

/// Where in a definition's stored `sql` a bind failure points: the first token
/// spelling the table or column the error reports missing, else the whole text.
pub(crate) fn source_span(sql: &str, dialect: Dialect, error: &DbError) -> Span {
    let whole = Span {
        start: 0,
        end: u32::try_from(sql.len()).unwrap_or(u32::MAX),
    };
    let missing = match error {
        DbError::ColumnNotFound(name) | DbError::TableNotFound(name) => {
            name.rsplit('.').next().unwrap_or(name)
        }
        _ => return whole,
    };
    let tokens = match dialect {
        Dialect::MySql => Tokenizer::new(&MySqlDialect {}, sql).tokenize_with_location(),
        Dialect::Oracle => Tokenizer::new(&OracleDialect {}, sql).tokenize_with_location(),
    };
    let Ok(tokens) = tokens else {
        return whole;
    };
    tokens
        .iter()
        .find_map(|token| {
            let Token::Word(word) = &token.token else {
                return None;
            };
            if !word.value.eq_ignore_ascii_case(missing) {
                return None;
            }
            let start = byte_offset(sql, token.span.start.line, token.span.start.column)?;
            let end = byte_offset(sql, token.span.end.line, token.span.end.column)?;
            Some(Span {
                start: u32::try_from(start).ok()?,
                end: u32::try_from(end).ok()?,
            })
        })
        .unwrap_or(whole)
}

/// The byte offset of a tokenizer position: lines and columns count from one,
/// columns in characters.
fn byte_offset(sql: &str, line: u64, column: u64) -> Option<usize> {
    let skip = usize::try_from(line.checked_sub(1)?).ok()?;
    let line_start: usize = sql.split_inclusive('\n').take(skip).map(str::len).sum();
    let rest = &sql[line_start..];
    let column = usize::try_from(column.checked_sub(1)?).ok()?;
    Some(
        line_start
            + rest
                .char_indices()
                .nth(column)
                .map_or(rest.len(), |(at, _)| at),
    )
}

/// What a bound column default was built from: its text and everything of the
/// caller's binding reads.
#[derive(PartialEq)]
struct DefaultSettings {
    sql: String,
    dialect: Dialect,
    schema: String,
    empty_string_as_null: bool,
    user: String,
    user_id: u64,
    date_format: Option<String>,
    timestamp_format: Option<String>,
    time_zone_minutes: i16,
    time_zone_region: Option<String>,
    /// The MySQL variables the text reads, with their typed values: they are
    /// folded into the bound form.
    variables: Vec<String>,
}

/// The current value of every MySQL user or system variable `expr` reads.
fn variable_values(expr: &Expr, config: &LanguageState) -> Result<Vec<String>, DbError> {
    let mut values = Vec::new();
    if config.dialect != Dialect::MySql {
        return Ok(values);
    }
    let failed = visit_expressions(expr, |node| {
        let Expr::Identifier(ident) = node else {
            return ControlFlow::Continue(());
        };
        if ident.quote_style.is_some() {
            return ControlFlow::Continue(());
        }
        let name = crate::ident::normalize_ident(ident, config.dialect);
        let value = if let Some(variable) = name.strip_prefix("@@") {
            match crate::mysql_vars::system_variable(config, variable) {
                Ok(value) => value,
                Err(error) => return ControlFlow::Break(error),
            }
        } else if let Some(variable) = name.strip_prefix('@') {
            crate::mysql_vars::user_variable(config, variable)
        } else {
            return ControlFlow::Continue(());
        };
        values.push(format!("{name}={value:?}"));
        ControlFlow::Continue(())
    });
    match failed {
        ControlFlow::Break(error) => Err(error),
        ControlFlow::Continue(()) => Ok(values),
    }
}

/// Distinct caller settings one column default is kept bound for.
const MAX_DEFAULT_SETTINGS: usize = 16;

#[derive(Default)]
struct BoundDefaults(Mutex<Vec<(DefaultSettings, Arc<BoundExpr>)>>);

/// The default of one column bound under `config`, kept in the catalog under
/// the table's version and the caller settings (G13.B). Clock and identity
/// reads are left as runtime slots, which [`instantiate_default`] fills for
/// each statement, and MySQL variables are part of the key. A form that folds
/// any other session value is not kept.
pub(crate) fn bound_default(
    catalog: &CatalogState,
    table: &TableDef,
    column: usize,
    sql: &str,
    config: &LanguageState,
) -> Result<Arc<BoundExpr>, DbError> {
    let version = table.definition_version;
    let parsed = column_expression(
        catalog,
        DefinitionKey::Default {
            table: table.id,
            version,
            column,
        },
        sql,
        config,
    )?;
    let settings = DefaultSettings {
        variables: variable_values(&parsed, config)?,
        sql: sql.to_string(),
        dialect: config.dialect,
        schema: config.schema.clone(),
        empty_string_as_null: config.empty_string_as_null,
        user: config.user.clone(),
        user_id: config.user_id,
        date_format: config.date_format.clone(),
        timestamp_format: config.timestamp_format.clone(),
        time_zone_minutes: config.time_zone_minutes,
        time_zone_region: config.time_zone_region.clone(),
    };
    let key = DefinitionKey::BoundDefault {
        table: table.id,
        version,
        column,
    };
    let cache = catalog
        .definitions()
        .get_or_try_init(key, || Ok::<_, DbError>(BoundDefaults::default()))?;
    let stored = cache
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(known, _)| *known == settings)
        .map(|(_, bound)| Arc::clone(bound));
    if let Some(bound) = stored {
        return Ok(bound);
    }
    let mut binder = Binder::new(&[], config, crate::params::BindLayout::empty());
    binder.allow_sequence_refs = true;
    binder.capture_bind_slots = true;
    binder.slot_definition_values = true;
    let bound = Arc::new(binder.bind(&parsed, &Scope::default())?);
    if !binder.template_uncacheable {
        let mut entries = cache.0.lock().unwrap_or_else(|e| e.into_inner());
        if entries.len() >= MAX_DEFAULT_SETTINGS {
            entries.clear();
        }
        entries.push((settings, Arc::clone(&bound)));
    }
    Ok(bound)
}

/// A bound default with the values of this statement: `clock` is its instant,
/// the rest comes from `config`, which is read only if the default needs it.
pub(crate) fn instantiate_default(
    expr: &BoundExpr,
    config: &LanguageState,
    clock: i64,
) -> Result<BoundExpr, DbError> {
    fn fill(
        expr: BoundExpr,
        frame: &OnceCell<RuntimeSlotFrame>,
        config: &LanguageState,
        clock: i64,
    ) -> Result<BoundExpr, DbError> {
        match expr {
            BoundExpr::RuntimeSlot { slot, .. } => {
                let frame = frame.get_or_init(|| {
                    let mut frame = crate::session::execute::capture_runtime_frame(config);
                    frame.clock_micros = clock;
                    frame.clock_offset_minutes = config.offset_at(clock);
                    frame
                });
                Ok(BoundExpr::Literal(frame.resolve(&slot)))
            }
            other => trixdb_ir::expr::map_bound_children(other, |child| {
                fill(child, frame, config, clock)
            }),
        }
    }
    fill(expr.clone(), &OnceCell::new(), config, clock)
}

/// What a bound form of a table's stored expressions was built from. A
/// definition being altered keeps its version until it is persisted, so a
/// cached form is reused only when this still matches.
#[derive(PartialEq)]
struct BoundSource {
    columns: Vec<(String, trixdb_core::DataType)>,
    text: Vec<(String, String, CreationContext)>,
}

/// The bound form of `text` (name, source, context) over `table`, cached in
/// the catalog under the table's version (G13.B). Only for expressions that
/// bind from their creation context alone: checks and generated columns.
pub(crate) fn bound_table_expressions<T: Send + Sync + 'static>(
    catalog: &CatalogState,
    key: DefinitionKey,
    table: &TableDef,
    text: Vec<(String, String, CreationContext)>,
    build: impl Fn() -> Result<T, DbError>,
) -> Result<Arc<T>, DbError> {
    let source = BoundSource {
        columns: table
            .columns
            .iter()
            .map(|column| (column.name.clone(), column.data_type.clone()))
            .collect(),
        text,
    };
    let cached = catalog.definitions().get_or_try_init(key, || {
        let bound = Arc::new(build()?);
        Ok::<_, DbError>((source.clone_source(), bound))
    })?;
    if cached.0 == source {
        return Ok(Arc::clone(&cached.1));
    }
    Ok(Arc::new(build()?))
}

impl BoundSource {
    fn clone_source(&self) -> Self {
        Self {
            columns: self.columns.clone(),
            text: self.text.clone(),
        }
    }
}

/// Relation names a query reads, without the names its own `WITH` clauses bind.
#[derive(Default)]
struct Relations {
    names: Vec<ObjectName>,
    local: HashSet<String>,
}

impl Visitor for Relations {
    type Break = ();

    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
        if let Some(with) = &query.with {
            self.local.extend(
                with.cte_tables
                    .iter()
                    .map(|cte| cte.alias.name.value.to_uppercase()),
            );
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_relation(&mut self, relation: &ObjectName) -> ControlFlow<()> {
        self.names.push(relation.clone());
        ControlFlow::Continue(())
    }
}

/// How deep views on views are followed.
const MAX_VIEW_DEPTH: usize = 32;

/// The base tables `query` reaches, through synonyms and views, and whether
/// every name in it resolves. Names resolve in the context of `creation`.
fn resolve_query(
    catalog: &CatalogState,
    query: &Query,
    creation: &CreationContext,
    depth: usize,
    tables: &mut Vec<Arc<TableDef>>,
) -> bool {
    let config = creation.binding_config();
    let mut relations = Relations::default();
    let _ = query.visit(&mut relations);
    let mut valid = true;
    for name in &relations.names {
        let Ok(parts) = crate::planner::object_name_parts(name, &config) else {
            valid = false;
            continue;
        };
        if let [bare] = parts.as_slice()
            && (bare == "DUAL" || relations.local.contains(&bare.to_uppercase()))
        {
            continue;
        }
        let (schema, object) = crate::planner::resolve_schema_name(&parts, &config);
        let (schema, object) = catalog.resolve_object_name(&schema, &object);
        if let Some(table) = catalog.table(&schema, &object) {
            if !tables.iter().any(|seen| seen.id == table.id) {
                tables.push(table);
            }
        } else if let Some(view) = catalog.view(&schema, &object) {
            valid &= depth < MAX_VIEW_DEPTH && resolve_view(catalog, &view, depth + 1, tables);
        } else if crate::dialect::Frontend::for_dialect(config.dialect)
            .virtual_relation(&parts)
            .is_none() {
            valid = false;
        }
    }
    valid
}

fn resolve_view(
    catalog: &CatalogState,
    view: &ViewDef,
    depth: usize,
    tables: &mut Vec<Arc<TableDef>>,
) -> bool {
    let Ok(parsed) = view_statement(catalog, view) else {
        return false;
    };
    match &parsed.statement {
        Statement::Query(query) => resolve_query(catalog, query, &view.creation, depth, tables),
        _ => false,
    }
}

/// Whether every relation the view reaches exists on this cut and its stored
/// query still binds to the columns the view declares.
pub(crate) fn view_is_valid(ctx: &crate::sysrel::ScanContext<'_>, view: &ViewDef) -> bool {
    resolve_view(ctx.catalog, view, 0, &mut Vec::new()) && view_binds(ctx, view)
}

/// Bind the view as a query would, without opening any operator.
fn view_binds(ctx: &crate::sysrel::ScanContext<'_>, view: &ViewDef) -> bool {
    let Ok(parsed) = view_statement(ctx.catalog, view) else {
        return false;
    };
    let Statement::Query(query) = &parsed.statement else {
        return false;
    };
    let config = view.creation.caller_binding_config(ctx.session);
    let frozen = Arc::new(trixdb_storage::FrozenReadView::capture(ctx.txn));
    let view_path = [(view.schema.clone(), view.name.clone())];
    let read = crate::planner::ReadContext {
        txn: ctx.txn,
        frozen: &frozen,
        catalog: ctx.catalog,
        config: &config,
        binds: &[],
        layout: &parsed.bind_layout,
        partition_trace: None,
        explain_only: true,
        view_path: &view_path,
        instr: None,
        cancel: ctx.cancel.clone(),
        subquery_outer: None,
        outer_used_out: None,
        storage: None,
        catalog_pin: ctx.catalog_pin.clone(),
        pending_stat_churn: None,
        for_update: None,
        cte_rows: &[],
        rights: ctx.rights.definer(&view.schema, view.creation.owner_id),
        slots: None,
    };
    let usage = crate::planner::analyze_query_column_usage(query, config.dialect);
    match crate::planner::bind::bind_query_template(query, &read, &usage) {
        Ok(Some(bound)) => {
            bound.output_schema.len() == view.columns.len()
                && bound
                    .output_schema
                    .iter()
                    .zip(&view.columns)
                    .all(|(runtime, stored)| runtime.data_type == stored.data_type)
        }
        // A shape that binds only with execution values cannot be judged here.
        Ok(None) => true,
        Err(_) => {
            // The status answers the failure; no later diagnostic names it.
            ctx.rights.output.clear_origin();
            false
        }
    }
}

/// The base tables a view being created depends on.
pub(crate) fn query_tables(
    catalog: &CatalogState,
    query: &Query,
    creation: &CreationContext,
) -> Vec<(String, String)> {
    let mut tables = Vec::new();
    resolve_query(catalog, query, creation, 0, &mut tables);
    tables
        .iter()
        .map(|table| (table.schema.clone(), table.name.clone()))
        .collect()
}

/// The base tables the text of a program unit names. PL/SQL is read as tokens,
/// so a variable or column spelled like a table counts too: the result records
/// possible dependencies and decides nothing.
pub(crate) fn unit_tables(
    catalog: &CatalogState,
    source: &str,
    creation: &CreationContext,
) -> Vec<(String, String)> {
    let Ok(tokens) = Tokenizer::new(&OracleDialect {}, source).tokenize() else {
        return Vec::new();
    };
    let tokens: Vec<Token> = tokens
        .into_iter()
        .filter(|token| !matches!(token, Token::Whitespace(_)))
        .collect();
    let name = |token: Option<&Token>| match token {
        Some(Token::Word(word)) if word.quote_style.is_some() => Some(word.value.clone()),
        Some(Token::Word(word)) => Some(word.value.to_uppercase()),
        _ => None,
    };
    let mut found: Vec<(String, String)> = Vec::new();
    for (at, token) in tokens.iter().enumerate() {
        let Some(first) = name(Some(token)) else {
            continue;
        };
        let mut candidates = vec![(creation.schema.clone(), first.clone())];
        if matches!(tokens.get(at + 1), Some(Token::Period))
            && let Some(second) = name(tokens.get(at + 2))
        {
            candidates.push((first, second));
        }
        for (schema, object) in candidates {
            let target = catalog.resolve_object_name(&schema, &object);
            if catalog.table(&target.0, &target.1).is_some() && !found.contains(&target) {
                found.push(target);
            }
        }
    }
    found
}

/// Whether `name` in `schema` is a relation, sequence or callable unit.
fn object_exists(catalog: &CatalogState, schema: &str, name: &str) -> bool {
    let (target_schema, target_name) = catalog.resolve_object_name(schema, name);
    catalog.table(&target_schema, &target_name).is_some()
        || catalog.view(&target_schema, &target_name).is_some()
        || [
            ProgramUnitKind::Procedure,
            ProgramUnitKind::Function,
            ProgramUnitKind::PackageSpec,
        ]
        .into_iter()
        .any(|kind| {
            catalog
                .program_unit(&target_schema, kind, &target_name)
                .is_some()
        })
}

/// The relations and units a program unit's text names that exist now. Only
/// relation positions (`FROM`, `JOIN`, `INTO`, `UPDATE`, `DELETE`, `%TYPE`)
/// and call positions count, so a variable spelled like an object does not.
pub(crate) fn unit_references(
    catalog: &CatalogState,
    source: &str,
    creation: &CreationContext,
) -> Vec<(String, String)> {
    let Ok(tokens) = Tokenizer::new(&OracleDialect {}, source).tokenize() else {
        return Vec::new();
    };
    let tokens: Vec<Token> = tokens
        .into_iter()
        .filter(|token| !matches!(token, Token::Whitespace(_)))
        .collect();
    let name = |token: Option<&Token>| match token {
        Some(Token::Word(word)) if word.quote_style.is_some() => Some(word.value.clone()),
        Some(Token::Word(word)) => Some(word.value.to_uppercase()),
        _ => None,
    };
    let mut found: Vec<(String, String)> = Vec::new();
    let mut at = 0;
    while at < tokens.len() {
        let Some(first) = name(tokens.get(at)) else {
            at += 1;
            continue;
        };
        let mut parts = vec![first];
        let mut end = at + 1;
        while matches!(tokens.get(end), Some(Token::Period))
            && let Some(part) = name(tokens.get(end + 1))
        {
            parts.push(part);
            end += 2;
        }
        let before = at.checked_sub(1).and_then(|at| name(tokens.get(at)));
        let relation = matches!(
            before.as_deref(),
            Some("FROM" | "JOIN" | "INTO" | "UPDATE" | "DELETE")
        ) || matches!(tokens.get(end), Some(Token::Mod));
        let call = matches!(tokens.get(end), Some(Token::LParen | Token::SemiColon));
        if relation || call || parts.len() > 1 {
            // `object`, `schema.object`, `package.member`, `table.column%TYPE`.
            let mut candidates = vec![(creation.schema.clone(), parts[0].clone())];
            if let Some(second) = parts.get(1) {
                candidates.push((parts[0].clone(), second.clone()));
            }
            for (schema, object) in candidates {
                let reference = (schema, object);
                if object_exists(catalog, &reference.0, &reference.1)
                    && !found.contains(&reference)
                {
                    found.push(reference);
                }
            }
        }
        at = end;
    }
    found
}

/// Whether a stored unit compiles, everything it named when stored still
/// exists, and a trigger's table still exists.
pub(crate) fn unit_is_valid(catalog: &CatalogState, unit: &Arc<ProgramUnitDef>) -> bool {
    if !unit
        .references
        .iter()
        .all(|(schema, name)| object_exists(catalog, schema, name))
    {
        return false;
    }
    match unit.kind {
        ProgramUnitKind::Trigger => crate::trigger::header(unit).is_ok_and(|header| {
            let (schema, name) = match header.table.as_slice() {
                [name] => (unit.creation.schema.as_str(), name.as_str()),
                [schema, name] => (schema.as_str(), name.as_str()),
                _ => return false,
            };
            catalog.table(schema, name).is_some() || catalog.view(schema, name).is_some()
        }),
        ProgramUnitKind::Procedure | ProgramUnitKind::Function => {
            crate::plsql::compile_subprogram(unit).is_ok()
        }
        ProgramUnitKind::PackageBody => crate::plsql::compile_package_body(unit).is_ok(),
        ProgramUnitKind::PackageSpec => true,
    }
}
