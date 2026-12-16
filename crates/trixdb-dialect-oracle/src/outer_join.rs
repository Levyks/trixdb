//! `(+)` predicates become ANSI `LEFT OUTER JOIN ... ON`, per query block,
//! before binding.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::ops::ControlFlow;

use sqlparser::ast::{
    BinaryOperator, Expr, Ident, Join, JoinConstraint, JoinOperator, ObjectName, Query, Select,
    SelectItem, SelectItemQualifiedWildcardKind, TableFactor, TableWithJoins, Visit, VisitMut,
    Visitor, VisitorMut, visit_expressions, visit_expressions_mut,
};
use trixdb_core::DbError;
use trixdb_frontend_support::lower::RelationShapes;

use crate::naming::normalize_ident;

fn ora(code: u32, message: &str) -> DbError {
    DbError::Oracle {
        code,
        message: message.into(),
    }
}

/// `query` with every `(+)` block rewritten; borrowed when it has none.
pub fn lower_query<'a>(
    query: &'a Query,
    shapes: &impl RelationShapes,
) -> Result<Cow<'a, Query>, DbError> {
    if !has_operator(query) {
        return Ok(Cow::Borrowed(query));
    }
    let mut owned = query.clone();
    let mut lowering = Lowering {
        shapes,
        error: None,
    };
    let _ = VisitMut::visit(&mut owned, &mut lowering);
    match lowering.error {
        Some(error) => Err(error),
        None => Ok(Cow::Owned(owned)),
    }
}

fn has_operator(query: &Query) -> bool {
    struct Probe;
    impl Visitor for Probe {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if matches!(expr, Expr::OuterJoin(_)) {
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        }
    }
    Visit::visit(query, &mut Probe).is_break()
}

struct Lowering<'a, S> {
    shapes: &'a S,
    error: Option<DbError>,
}

impl<S: RelationShapes> VisitorMut for Lowering<'_, S> {
    type Break = ();

    fn post_visit_select(&mut self, select: &mut Select) -> ControlFlow<()> {
        match lower_outer_joins(select, self.shapes) {
            Ok(()) => ControlFlow::Continue(()),
            Err(error) => {
                self.error = Some(error);
                ControlFlow::Break(())
            }
        }
    }
}

/// Column names a FROM factor exposes, for attributing unqualified names
/// inside `(+)` predicates.
fn factor_columns(shapes: &impl RelationShapes, factor: &TableFactor) -> Option<Vec<String>> {
    let TableFactor::Table { name, .. } = factor else {
        return None;
    };
    shapes.column_names(name)
}

fn has_marker(expr: &Expr) -> bool {
    visit_expressions(expr, |e| {
        if matches!(e, Expr::OuterJoin(_)) {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    })
    .is_break()
}

fn split_and(expr: &Expr, out: &mut Vec<Expr>) {
    match expr {
        Expr::BinaryOp {
            left,
            op: BinaryOperator::And,
            right,
        } => {
            split_and(left, out);
            split_and(right, out);
        }
        Expr::Nested(inner)
            if matches!(
                **inner,
                Expr::BinaryOp {
                    op: BinaryOperator::And,
                    ..
                }
            ) =>
        {
            split_and(inner, out);
        }
        other => out.push(other.clone()),
    }
}

fn conjoin(parts: Vec<Expr>) -> Option<Expr> {
    parts.into_iter().reduce(|left, right| Expr::BinaryOp {
        left: Box::new(left),
        op: BinaryOperator::And,
        right: Box::new(right),
    })
}

/// The FROM entries a predicate references, split by `(+)`.
struct Refs {
    marked: BTreeSet<usize>,
    plain: BTreeSet<usize>,
}

struct Factor {
    name: String,
    columns: Option<Vec<String>>,
}

fn references(expr: &Expr, factors: &[Factor]) -> Result<Refs, DbError> {
    let owner = |e: &Expr| -> Result<Option<usize>, DbError> {
        match e {
            Expr::CompoundIdentifier(parts) if parts.len() >= 2 => {
                let qualifier = normalize_ident(&parts[parts.len() - 2]);
                Ok(factors.iter().position(|f| f.name == qualifier))
            }
            Expr::Identifier(ident) => {
                let column = normalize_ident(ident);
                let mut hits = factors.iter().enumerate().filter(|(_, f)| {
                    f.columns
                        .as_ref()
                        .is_some_and(|cols| cols.contains(&column))
                });
                let first = hits.next().map(|(i, _)| i);
                if hits.next().is_some() {
                    return Err(ora(918, "column ambiguously defined"));
                }
                Ok(first)
            }
            _ => Ok(None),
        }
    };
    let mut marked = BTreeSet::new();
    let mut plain = BTreeSet::new();
    let mut error = None;
    // Columns under a marker are visited again by the plain walk; count the
    // occurrences so only unmarked ones end up in `plain`.
    let mut under_marker: Vec<usize> = Vec::new();
    let mut all: Vec<usize> = Vec::new();
    let _ = visit_expressions(expr, |e| {
        match e {
            Expr::OuterJoin(inner) => match owner(inner) {
                Ok(Some(i)) => {
                    marked.insert(i);
                    under_marker.push(i);
                }
                Ok(None) => {
                    error = Some(ora(
                        936,
                        "(+) must follow a column of a table in this FROM clause",
                    ));
                }
                Err(e) => error = Some(e),
            },
            other => match owner(other) {
                Ok(Some(i)) => all.push(i),
                Ok(None) => {}
                Err(e) => error = Some(e),
            },
        }
        ControlFlow::<()>::Continue(())
    });
    if let Some(error) = error {
        return Err(error);
    }
    for i in under_marker {
        if let Some(at) = all.iter().position(|x| *x == i) {
            all.remove(at);
        }
    }
    plain.extend(all);
    Ok(Refs { marked, plain })
}

fn strip_markers(expr: &mut Expr) {
    let _ = visit_expressions_mut(expr, |e| {
        if let Expr::OuterJoin(inner) = e {
            *e = (**inner).clone();
        }
        ControlFlow::<()>::Continue(())
    });
}

/// Whether every predicate beneath an OR (through AND and parentheses)
/// carries an outer-join marker.
fn or_operands_all_marked(expr: &Expr) -> bool {
    match expr {
        Expr::BinaryOp {
            left,
            op: BinaryOperator::Or | BinaryOperator::And,
            right,
        } => or_operands_all_marked(left) && or_operands_all_marked(right),
        Expr::Nested(inner) => or_operands_all_marked(inner),
        other => has_marker(other),
    }
}

/// OR and `IN (subquery)` may not be applied to an outer-joined column.
fn reject_marked_shape(expr: &Expr) -> Result<(), DbError> {
    let mut error = None;
    let _ = visit_expressions(expr, |e| {
        match e {
            // Oracle 23ai allows OR when every predicate in it carries a
            // (+); one without is ORA-25556 (earlier releases: ORA-01719).
            Expr::BinaryOp {
                op: BinaryOperator::Or,
                ..
            } => {
                if !or_operands_all_marked(e) {
                    error = Some(ora(
                        25556,
                        "A predicate without outer join operator (+) not allowed in operand of OR or IN when outer join operator (+) is present",
                    ));
                }
            }
            Expr::InSubquery { .. } | Expr::Exists { .. } | Expr::Subquery(_) => {
                error = Some(ora(1799, "a column may not be outer-joined to a subquery"))
            }
            _ => {}
        }
        ControlFlow::<()>::Continue(())
    });
    error.map_or(Ok(()), Err)
}

fn lower_outer_joins(select: &mut Select, shapes: &impl RelationShapes) -> Result<(), DbError> {
    let Some(selection) = select.selection.as_ref().filter(|e| has_marker(e)) else {
        return Ok(());
    };
    if select.from.iter().any(|item| !item.joins.is_empty()) {
        return Err(ora(
            25156,
            "old style outer join (+) cannot be used with ANSI joins",
        ));
    }
    let factors: Vec<Factor> = select
        .from
        .iter()
        .map(|item| {
            let name = match &item.relation {
                TableFactor::Table {
                    name, alias: None, ..
                } => name
                    .0
                    .last()
                    .and_then(|p| p.as_ident())
                    .map(normalize_ident),
                TableFactor::Table {
                    alias: Some(alias), ..
                }
                | TableFactor::Derived {
                    alias: Some(alias), ..
                } => Some(normalize_ident(&alias.name)),
                _ => None,
            };
            Factor {
                name: name.unwrap_or_default(),
                columns: factor_columns(shapes, &item.relation),
            }
        })
        .collect();

    let mut conjuncts = Vec::new();
    split_and(selection, &mut conjuncts);
    // ON predicates per outer-joined factor, and the factors each depends on.
    let mut on: Vec<Vec<Expr>> = vec![Vec::new(); factors.len()];
    let mut needs: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); factors.len()];
    let mut rest: Vec<(Expr, BTreeSet<usize>)> = Vec::new();
    for mut conjunct in conjuncts {
        if !has_marker(&conjunct) {
            let refs = references(&conjunct, &factors)?;
            rest.push((conjunct, refs.plain));
            continue;
        }
        reject_marked_shape(&conjunct)?;
        let refs = references(&conjunct, &factors)?;
        let mut marked = refs.marked.iter().copied();
        let (Some(inner), None) = (marked.next(), marked.next()) else {
            return Err(ora(
                1468,
                "a predicate may reference only one outer-joined table",
            ));
        };
        if refs.plain.contains(&inner) {
            return Err(ora(1416, "two tables cannot be outer-joined to each other"));
        }
        needs[inner].extend(refs.plain);
        strip_markers(&mut conjunct);
        on[inner].push(conjunct);
    }

    // A single table has nothing to be preserved against.
    if factors.len() == 1 {
        let all = on
            .into_iter()
            .flatten()
            .chain(rest.into_iter().map(|r| r.0));
        select.selection = conjoin(all.collect());
        return Ok(());
    }

    let mut order: Vec<usize> = (0..factors.len()).filter(|&i| on[i].is_empty()).collect();
    let base = order.len();
    if base == 0 {
        return Err(ora(1416, "two tables cannot be outer-joined to each other"));
    }
    while order.len() < factors.len() {
        let next = (0..factors.len())
            .find(|i| !order.contains(i) && needs[*i].iter().all(|d| order.contains(d)));
        let Some(next) = next else {
            return Err(ora(1416, "two tables cannot be outer-joined to each other"));
        };
        order.push(next);
    }

    let mut relations: Vec<Option<TableFactor>> = std::mem::take(&mut select.from)
        .into_iter()
        .map(|item| Some(item.relation))
        .collect();
    let mut take = |i: usize| relations[i].take().expect("each factor placed once");
    let first = take(order[0]);
    let mut joins = Vec::with_capacity(order.len() - 1);
    let mut placed = BTreeSet::from([order[0]]);
    for (position, &i) in order.iter().enumerate().skip(1) {
        placed.insert(i);
        let operator = if position >= base {
            let predicate = conjoin(std::mem::take(&mut on[i])).expect("outer factor has ON");
            JoinOperator::LeftOuter(JoinConstraint::On(predicate))
        } else {
            // Inner predicates that are complete here join the two inner
            // tables directly instead of filtering a cross product.
            let (ready, later): (Vec<_>, Vec<_>) =
                std::mem::take(&mut rest)
                    .into_iter()
                    .partition(|(_, refs)| {
                        refs.contains(&i) && refs.len() > 1 && refs.is_subset(&placed)
                    });
            rest = later;
            match conjoin(ready.into_iter().map(|r| r.0).collect()) {
                Some(predicate) => JoinOperator::Inner(JoinConstraint::On(predicate)),
                None => JoinOperator::CrossJoin(JoinConstraint::None),
            }
        };
        joins.push(Join {
            relation: take(i),
            global: false,
            join_operator: operator,
        });
    }
    select.from = vec![TableWithJoins {
        relation: first,
        joins,
    }];
    select.selection = conjoin(rest.into_iter().map(|r| r.0).collect());

    // `*` follows FROM order, which the join order may have changed.
    if order.windows(2).any(|w| w[0] > w[1]) {
        let projection = std::mem::take(&mut select.projection);
        for item in projection {
            let SelectItem::Wildcard(options) = item else {
                select.projection.push(item);
                continue;
            };
            for factor in &factors {
                let ident = Ident::with_quote('"', factor.name.clone());
                select.projection.push(SelectItem::QualifiedWildcard(
                    SelectItemQualifiedWildcardKind::ObjectName(ObjectName::from(vec![ident])),
                    options.clone(),
                ));
            }
        }
    }
    Ok(())
}
