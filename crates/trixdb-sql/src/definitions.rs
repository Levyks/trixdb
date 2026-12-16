//! Compiled forms of stored definitions and what they refer to.
//!
//! Parsing depends only on a definition's own text and creation language, so
//! the parsed forms are kept with the catalog (`CatalogState::definitions`) or
//! with the definition object itself. Binding stays per statement. References
//! are read from the parsed text and resolved against the cut that asks, so a
//! dependency that is dropped and created again is simply found again.

use std::collections::HashSet;
use std::ops::ControlFlow;
use std::sync::Arc;

use sqlparser::ast::{Expr, ObjectName, Query, Statement, Visit, Visitor};
use sqlparser::dialect::OracleDialect;
use sqlparser::tokenizer::{Token, Tokenizer};
use trixdb_core::DbError;

use crate::catalog::{
    CatalogState, DefinitionKey, ProgramUnitDef, ProgramUnitKind, TableDef, ViewDef,
};
use crate::config::{CreationContext, CreationContextExt as _, LanguageState};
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
        } else if crate::sysrel::resolve(config.dialect, &parts, &config).is_none() {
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

/// Whether every relation the view reaches exists on this cut.
pub(crate) fn view_is_valid(catalog: &CatalogState, view: &ViewDef) -> bool {
    resolve_view(catalog, view, 0, &mut Vec::new())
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

/// Whether a stored unit compiles, and a trigger's table still exists.
pub(crate) fn unit_is_valid(catalog: &CatalogState, unit: &Arc<ProgramUnitDef>) -> bool {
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
