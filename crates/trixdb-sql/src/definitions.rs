//! Compiled forms of stored definitions and what they refer to.
//!
//! Parsing depends only on a definition's own text and creation language, so
//! the parsed forms are kept with the catalog (`CatalogState::definitions`) or
//! with the definition object itself, as are bound checks, generated columns
//! and column defaults. Views are bound per statement. References
//! are read from the parsed text and resolved against the cut that asks, so a
//! dependency that is dropped and created again is simply found again.

use std::sync::Arc;

use trixdb_compiler_port::schema::DefinitionTables;
use trixdb_core::DbError;
use trixdb_syntax::ast::{Query, Statement};
use trixdb_syntax::{Dialect, Tk, Token};

use crate::catalog::{CatalogState, ProgramUnitDef, ProgramUnitKind, TableDef, ViewDef};
use crate::config::{CreationContext, CreationContextExt as _};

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
    let mut valid = true;
    for name in &crate::names::relations(query, &config) {
        let Ok(parts) = crate::parser::object_name_parts(name, &config) else {
            valid = false;
            continue;
        };
        if let [bare] = parts.as_slice()
            && bare == "DUAL"
        {
            continue;
        }
        let (schema, object) = crate::dialect::resolve_schema_name(&parts, &config);
        let (schema, object) = catalog.resolve_object_name(&schema, &object);
        if let Some(table) = catalog.table(&schema, &object) {
            if !tables.iter().any(|seen| seen.id == table.id) {
                tables.push(table);
            }
        } else if let Some(view) = catalog.view(&schema, &object) {
            valid &= depth < MAX_VIEW_DEPTH && resolve_view(catalog, &view, depth + 1, tables);
        } else if crate::dialect::Frontend::for_dialect(config.dialect)
            .virtual_relation(&parts)
            .is_none()
        {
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
    let Ok(parsed) = crate::parser::view_statement(catalog, view) else {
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
    let Ok(parsed) = crate::parser::view_statement(ctx.catalog, view) else {
        return false;
    };
    let Statement::Query(query) = &parsed.statement else {
        return false;
    };
    let config = ctx.session.caller_binding(&view.creation);
    let frozen = Arc::new(trixdb_storage::FrozenReadView::capture(ctx.txn));
    let view_path = [(view.schema.clone(), view.name.clone())];
    let read = crate::frontend_compiler::ReadContext {
        explain_only: true,
        view_path: &view_path,
        catalog_pin: ctx.catalog_pin.clone(),
        ..crate::frontend_compiler::ReadContext::new(
            ctx.txn,
            &frozen,
            ctx.catalog,
            config.as_ref(),
            (&[], &parsed.bind_layout),
            match view.rights {
                trixdb_catalog::RightsPolicy::CurrentUser => ctx.rights.clone(),
                trixdb_catalog::RightsPolicy::Definer => ctx
                    .rights
                    .definer(view.definer_name(), view.definer_owner_id()),
            },
            ctx.cancel.clone(),
        )
    };
    let usage = crate::frontend_compiler::analyze_query_column_usage(query, config.dialect());
    match crate::frontend_compiler::bind::bind_query_template(query, &read, &usage) {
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

/// The base tables a stored view reads, through other views.
pub(crate) fn view_tables(
    catalog: &CatalogState,
    view: &ViewDef,
) -> Result<DefinitionTables, DbError> {
    let parsed = crate::parser::view_statement(catalog, view)?;
    let mut tables = Vec::new();
    if let Statement::Query(query) = &parsed.statement {
        resolve_query(catalog, query, &view.creation, 0, &mut tables);
    }
    Ok(tables
        .iter()
        .map(|table| (table.schema.clone(), table.name.clone()))
        .collect())
}

/// The tokens of a stored unit; none when it cannot be read.
fn unit_tokens(source: &str) -> Vec<Token> {
    trixdb_syntax::lex(source, Dialect::Oracle).unwrap_or_default()
}

/// The name at `at`, folded as Oracle folds it.
fn name_at(source: &str, tokens: &[Token], at: usize) -> Option<String> {
    let token = tokens.get(at)?;
    match token.kind {
        Tk::Word => Some(token.text(source).to_uppercase()),
        Tk::QuotedName => trixdb_syntax::decode(source, *token, Dialect::Oracle)
            .ok()
            .map(Into::into),
        _ => None,
    }
}

fn is_kind(tokens: &[Token], at: usize, kinds: &[Tk]) -> bool {
    tokens
        .get(at)
        .is_some_and(|token| kinds.contains(&token.kind))
}

/// The base tables the text of a program unit names. PL/SQL is read as tokens,
/// so a variable or column spelled like a table counts too: the result records
/// possible dependencies and decides nothing.
pub(crate) fn unit_tables(catalog: &CatalogState, unit: &ProgramUnitDef) -> DefinitionTables {
    let source = &*unit.source;
    let tokens = unit_tokens(source);
    let mut found = DefinitionTables::new();
    for at in 0..tokens.len() {
        let Some(first) = name_at(source, &tokens, at) else {
            continue;
        };
        let mut candidates = vec![(unit.creation.schema.clone(), first.clone())];
        if is_kind(&tokens, at + 1, &[Tk::Period])
            && let Some(second) = name_at(source, &tokens, at + 2)
        {
            candidates.push((first, second));
        }
        for (schema, object) in candidates {
            let target = catalog.resolve_object_name(&schema, &object);
            if catalog.table(&target.0, &target.1).is_some() {
                found.insert(target);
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
            ProgramUnitKind::Type,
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
    schema: &str,
) -> Vec<(String, String)> {
    let tokens = unit_tokens(source);
    let mut found: Vec<(String, String)> = Vec::new();
    let mut at = 0;
    while at < tokens.len() {
        let Some(first) = name_at(source, &tokens, at) else {
            at += 1;
            continue;
        };
        let mut parts = vec![first];
        let mut end = at + 1;
        while is_kind(&tokens, end, &[Tk::Period])
            && let Some(part) = name_at(source, &tokens, end + 1)
        {
            parts.push(part);
            end += 2;
        }
        let before = at
            .checked_sub(1)
            .and_then(|at| name_at(source, &tokens, at));
        let relation = matches!(
            before.as_deref(),
            Some("FROM" | "JOIN" | "INTO" | "UPDATE" | "DELETE")
        ) || is_kind(&tokens, end, &[Tk::Percent]);
        let call = is_kind(&tokens, end, &[Tk::LParen, Tk::Semicolon]);
        if relation || call || parts.len() > 1 {
            // `object`, `schema.object`, `package.member`, `table.column%TYPE`.
            let mut candidates = vec![(schema.to_string(), parts[0].clone())];
            if let Some(second) = parts.get(1) {
                candidates.push((parts[0].clone(), second.clone()));
            }
            for (schema, object) in candidates {
                let reference = (schema, object);
                if object_exists(catalog, &reference.0, &reference.1) && !found.contains(&reference)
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
        ProgramUnitKind::Trigger => {
            crate::trigger::header(unit, &crate::stored::SqlTriggerCompiler).is_ok_and(|trigger| {
                trigger
                    .target(&unit.creation.schema)
                    .is_some_and(|(schema, name)| {
                        catalog.table(&schema, &name).is_some()
                            || catalog.view(&schema, &name).is_some()
                    })
            })
        }
        _ => crate::stored::unit_compiles(unit),
    }
}
