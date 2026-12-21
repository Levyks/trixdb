//! MySQL result column headings and `FROM DUAL`.

use std::ops::ControlFlow;

use trixdb_syntax::ast::{
    Expr, Ident, MySqlExpr, OrderByKind, Query, Select, SelectItem, SetExpr, Statement,
    TableFactor, Value,
};
use trixdb_syntax::visit::{VisitMut, VisitorMut};

/// MySQL heads a result column with the text the client wrote: a column
/// reference keeps its spelling, an expression is its source text. The
/// engine's resolution keys are case-folded, so pin the written heading as an
/// alias (quoted, hence kept exactly). Derived tables, CTEs and the query of a
/// view or `CREATE TABLE ... AS` name their columns the same way.
pub fn pin_headings(statement: &mut Statement) {
    let pinned = match statement {
        Statement::Query(_) | Statement::CreateView(_) => true,
        Statement::CreateTable(create) => create.query.is_some(),
        _ => false,
    };
    let _ = statement.visit_mut(&mut Queries { pinned });
}

struct Queries {
    pinned: bool,
}

impl VisitorMut for Queries {
    fn pre_visit_query(&mut self, query: &mut Query) -> ControlFlow<()> {
        if self.pinned {
            pin_query(query);
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_select(&mut self, select: &mut Select) -> ControlFlow<()> {
        drop_dual(select);
        ControlFlow::Continue(())
    }
}

fn pin_query(query: &mut Query) {
    let mut aliases = Vec::new();
    pin_set(&mut query.body, true, &mut aliases);
    // `ORDER BY alias` names the alias whatever its case.
    if let Some(order_by) = &mut query.order_by
        && let OrderByKind::Expressions(keys) = &mut order_by.kind
    {
        for key in keys {
            if let Expr::Identifier(ident) = &mut key.expr
                && ident.quote_style.is_none()
                && let Some(alias) = aliases
                    .iter()
                    .find(|alias| alias.value.eq_ignore_ascii_case(&ident.value))
            {
                ident.clone_from(alias);
            }
        }
    }
}

/// `first` is the branch whose headings the result has.
fn pin_set(body: &mut SetExpr, first: bool, aliases: &mut Vec<Ident>) {
    match body {
        SetExpr::Select(select) => pin_select(select, first.then_some(aliases)),
        SetExpr::SetOperation { left, right, .. } => {
            pin_set(left, first, aliases);
            pin_set(right, false, aliases);
        }
        _ => {}
    }
}

fn pin_select(select: &mut Select, mut aliases: Option<&mut Vec<Ident>>) {
    let in_dictionary = select
        .from
        .iter()
        .flat_map(|from| {
            std::iter::once(&from.relation).chain(from.joins.iter().map(|join| &join.relation))
        })
        .any(|relation| {
            matches!(relation, TableFactor::Table { name, .. }
                if name.0.len() == 2
                    && name.0[0].value.eq_ignore_ascii_case("information_schema"))
        });
    for item in &mut select.projection {
        match item {
            // The alias as written: MySQL preserves the declared case whether
            // or not the alias was quoted.
            SelectItem::ExprWithAlias { alias, .. } => {
                if alias.quote_style == Some('"') {
                    continue;
                }
                *alias = exact(&alias.value);
            }
            SelectItem::UnnamedExpr { expr, text } => {
                let heading = match expr {
                    Expr::Identifier(_) | Expr::CompoundIdentifier(_) if in_dictionary => continue,
                    Expr::Identifier(ident) => ident.value.as_str(),
                    Expr::CompoundIdentifier(parts) if !parts[0].value.starts_with('@') => {
                        parts[parts.len() - 1].value.as_str()
                    }
                    // A string literal heads its column with its own text; an
                    // introducer is not part of it.
                    Expr::Value(Value::String(text)) => text,
                    Expr::MySql(form) => match &**form {
                        MySqlExpr::Introduced {
                            value: Value::String(text),
                            ..
                        } => text,
                        _ => text,
                    },
                    _ => text,
                };
                if heading.is_empty() && text.is_empty() {
                    continue;
                }
                let alias = exact(heading);
                *item = SelectItem::ExprWithAlias {
                    expr: std::mem::replace(expr, Expr::Value(Value::Null)),
                    alias,
                };
            }
            _ => continue,
        }
        if let (Some(aliases), SelectItem::ExprWithAlias { alias, .. }) = (&mut aliases, &*item) {
            aliases.push(alias.clone());
        }
    }
}

/// MySQL keeps result headings in utf8mb3 metadata, so characters outside the
/// BMP are shown as `?` even though the row value itself keeps the character.
fn exact(heading: &str) -> Ident {
    let outside = |c: char| u32::from(c) > 0xFFFF;
    if heading.contains(outside) {
        Ident::with_quote('"', heading.replace(outside, "?"))
    } else {
        Ident::with_quote('"', heading)
    }
}

/// MySQL accepts `FROM DUAL` as the absence of a table, but only where a
/// column list does not need one (`SELECT * FROM DUAL` is still an error), so
/// the clause is dropped from every select whose only source is `DUAL`.
fn drop_dual(select: &mut Select) {
    let only_dual = matches!(select.from.as_slice(), [from]
        if from.joins.is_empty()
            && matches!(&from.relation, TableFactor::Table { name, alias: None, .. }
                if name.is_word("DUAL")));
    let star = select.projection.iter().any(|item| {
        matches!(
            item,
            SelectItem::Wildcard | SelectItem::QualifiedWildcard(..)
        )
    });
    if only_dual && !star {
        select.from.clear();
    }
}
