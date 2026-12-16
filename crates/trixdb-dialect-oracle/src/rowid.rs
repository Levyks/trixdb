//! Oracle `ROWID` pseudo-column and function-based index matching, lowered
//! before binding.
//!
//! An expression equal to one a function-based index was built over becomes
//! a reference to the index's hidden key column, so the ordinary access path
//! selection can use the index.
//!
//!
//! A row's `ROWID` is the encoding of its primary key (or the hidden row
//! counter of key-less tables), so it is stable and survives a round trip
//! through the client. `ROWID` references in a single-table query block
//! become `ROWID_ENC(key columns)`, and `ROWID = x` becomes a key equality
//! over `ROWID_DEC(x, i)` so the access path stays a key lookup.

use std::borrow::Cow;
use std::ops::ControlFlow;

use sqlparser::ast::{
    BinaryOperator, Expr, Ident, Query, SetExpr, TableFactor, VisitMut, VisitorMut,
    visit_expressions, visit_expressions_mut,
};
use sqlparser::dialect::GenericDialect;
use sqlparser::parser::Parser;
use trixdb_core::DbError;

use trixdb_frontend_support::lower::{RelationShapes, RowAddress};

use crate::naming::normalize_ident;

fn is_rowid(ident: &Ident) -> bool {
    ident.quote_style.is_none() && ident.value.eq_ignore_ascii_case("ROWID")
}

fn mentions_rowid(query: &Query) -> bool {
    visit_expressions(query, |expr| match expr {
        Expr::Identifier(ident) if is_rowid(ident) => ControlFlow::Break(()),
        Expr::CompoundIdentifier(parts) if parts.last().is_some_and(is_rowid) => {
            ControlFlow::Break(())
        }
        _ => ControlFlow::Continue(()),
    })
    .is_break()
}

fn has_call(query: &Query) -> bool {
    visit_expressions(query, |expr| match expr {
        Expr::Function(_) => ControlFlow::Break(()),
        _ => ControlFlow::Continue(()),
    })
    .is_break()
}

struct NoShapes;

impl RelationShapes for NoShapes {
    fn column_names(&self, _: &sqlparser::ast::ObjectName) -> Option<Vec<String>> {
        None
    }

    fn row_address(&self, _: &sqlparser::ast::ObjectName) -> Option<RowAddress> {
        None
    }

    fn output_columns(&self, _: &Query) -> Result<Vec<String>, DbError> {
        Err(DbError::Internal(
            "no relation shapes in DML rowid lowering".into(),
        ))
    }
}

/// Lower `ROWID` references in one DML expression against its target table.
pub fn lower_table_expr<'a>(
    expr: &'a Expr,
    address: RowAddress,
    alias: Option<&str>,
) -> Cow<'a, Expr> {
    let mentions = visit_expressions(expr, |node| match node {
        Expr::Identifier(ident) if is_rowid(ident) => ControlFlow::Break(()),
        Expr::CompoundIdentifier(parts) if parts.last().is_some_and(is_rowid) => {
            ControlFlow::Break(())
        }
        _ => ControlFlow::Continue(()),
    })
    .is_break();
    if !mentions {
        return Cow::Borrowed(expr);
    }
    let mut qualifiers = vec![address.table.clone()];
    let qualifier = if let Some(alias) = alias {
        qualifiers.push(alias.to_string());
        alias.to_string()
    } else {
        address.table.clone()
    };
    let frame = Frame {
        qualifiers,
        qualifier,
        address,
    };
    let mut lowering = Lowering {
        shapes: &NoShapes,
        frames: vec![vec![frame]],
    };
    let mut owned = expr.clone();
    let _ = VisitMut::visit(&mut owned, &mut lowering);
    Cow::Owned(owned)
}

/// `query` with `ROWID` references and function-indexed expressions rewritten
/// to the columns that hold them; borrowed when it names neither.
pub fn lower_query<'a>(
    query: &'a Query,
    shapes: &impl RelationShapes,
) -> Result<Cow<'a, Query>, DbError> {
    if !(mentions_rowid(query) || has_call(query)) {
        return Ok(Cow::Borrowed(query));
    }
    let mut owned = query.clone();
    let mut lowering = Lowering {
        shapes,
        frames: Vec::new(),
    };
    let _ = VisitMut::visit(&mut owned, &mut lowering);
    Ok(Cow::Owned(owned))
}

#[derive(Clone)]
struct Frame {
    qualifiers: Vec<String>,
    qualifier: String,
    address: RowAddress,
}

struct Lowering<'a, S> {
    shapes: &'a S,
    frames: Vec<Vec<Frame>>,
}

fn is_rowid_expr(expr: &Expr) -> bool {
    match expr {
        Expr::Identifier(ident) => is_rowid(ident),
        Expr::CompoundIdentifier(parts) => parts.last().is_some_and(is_rowid),
        _ => false,
    }
}

fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn parse(sql: &str) -> Expr {
    Parser::new(&GenericDialect)
        .try_with_sql(sql)
        .and_then(|mut parser| parser.parse_expr())
        .expect("generated ROWID expression parses")
}

impl<S: RelationShapes> Lowering<'_, S> {
    fn frames_for_query(&self, query: &Query) -> Vec<Frame> {
        let SetExpr::Select(select) = query.body.as_ref() else {
            return Vec::new();
        };
        let mut frames = Vec::new();
        let mut add = |factor: &TableFactor| {
            let TableFactor::Table {
                name, alias, args, ..
            } = factor
            else {
                return;
            };
            if args.is_some() {
                return;
            }
            let Some(address) = self.shapes.row_address(name) else {
                return;
            };
            let mut qualifiers = vec![address.table.clone()];
            let qualifier = if let Some(alias) = alias {
                let normalized = normalize_ident(&alias.name);
                qualifiers.push(normalized.clone());
                normalized
            } else {
                address.table.clone()
            };
            frames.push(Frame {
                qualifiers,
                qualifier,
                address,
            });
        };
        for from in &select.from {
            add(&from.relation);
            for join in &from.joins {
                add(&join.relation);
            }
        }
        frames
    }

    fn rowid_frame(&self, expr: &Expr) -> Option<&Frame> {
        let frames = self.frames.last()?;
        match expr {
            Expr::Identifier(ident) if is_rowid(ident) => (frames.len() == 1).then(|| &frames[0]),
            Expr::CompoundIdentifier(parts) if parts.len() == 2 && is_rowid(&parts[1]) => {
                let q = normalize_ident(&parts[0]);
                frames.iter().find(|frame| frame.qualifiers.contains(&q))
            }
            _ => None,
        }
    }

    fn is_rowid_ref(&self, expr: &Expr) -> bool {
        self.rowid_frame(expr).is_some()
    }

    fn qualified_keys(frame: &Frame) -> Vec<String> {
        frame
            .address
            .key
            .iter()
            .map(|key| format!("{}.{}", quoted(&frame.qualifier), quoted(key)))
            .collect()
    }
}

impl<S: RelationShapes> VisitorMut for Lowering<'_, S> {
    type Break = ();

    fn pre_visit_query(&mut self, query: &mut Query) -> ControlFlow<()> {
        let frames = self.frames_for_query(query);
        self.frames.push(frames);
        ControlFlow::Continue(())
    }

    fn post_visit_query(&mut self, _query: &mut Query) -> ControlFlow<()> {
        self.frames.pop();
        ControlFlow::Continue(())
    }

    fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<()> {
        let Some(frames) = self.frames.last() else {
            return ControlFlow::Continue(());
        };
        if frames.len() == 1
            && !frames[0].address.indexed.is_empty()
            && matches!(expr, Expr::Function(_) | Expr::BinaryOp { .. })
        {
            let frame = &frames[0];
            let text: String = expr
                .to_string()
                .chars()
                .filter(|ch| !ch.is_whitespace())
                .flat_map(char::to_uppercase)
                .collect();
            if let Some((_, column)) = frame
                .address
                .indexed
                .iter()
                .find(|(wanted, _)| *wanted == text)
            {
                *expr = Expr::Identifier(Ident::with_quote('"', column.clone()));
                return ControlFlow::Continue(());
            }
        }
        if let Expr::BinaryOp {
            left,
            op: BinaryOperator::Eq,
            right,
        } = expr
        {
            let (probe, probe_frame, other) =
                if self.is_rowid_ref(left) && !self.is_rowid_ref(right) {
                    (
                        true,
                        self.rowid_frame(left).cloned(),
                        Some(right.as_ref().clone()),
                    )
                } else if self.is_rowid_ref(right) && !self.is_rowid_ref(left) {
                    (
                        true,
                        self.rowid_frame(right).cloned(),
                        Some(left.as_ref().clone()),
                    )
                } else {
                    (false, None, None)
                };
            if probe && let (Some(probe_frame), Some(other)) = (probe_frame, other) {
                if probe_frame.address.key.is_empty() {
                    return ControlFlow::Continue(());
                }
                let keys = Self::qualified_keys(&probe_frame);
                let terms: Vec<String> = keys
                    .iter()
                    .enumerate()
                    .map(|(i, k)| format!("{k} = ROWID_DEC(__ROWID_ARG, {i})"))
                    .collect();
                let mut lowered = parse(&terms.join(" AND "));
                let _ = visit_expressions_mut(&mut lowered, |e| {
                    if matches!(e, Expr::Identifier(id) if id.value == "__ROWID_ARG") {
                        *e = other.clone();
                    }
                    ControlFlow::<()>::Continue(())
                });
                *expr = Expr::Nested(Box::new(lowered));
                return ControlFlow::Continue(());
            }
            if !probe {
                return ControlFlow::Continue(());
            }
        }
        let Some(frame) = self.rowid_frame(expr).cloned() else {
            return ControlFlow::Continue(());
        };
        if frame.address.key.is_empty() {
            return ControlFlow::Continue(());
        }
        let key = Self::qualified_keys(&frame);
        // A ROWID reference projected or compared against another ROWID.
        if is_rowid_expr(expr) {
            *expr = parse(&format!("ROWID_ENC({})", key.join(", ")));
        }
        ControlFlow::Continue(())
    }
}
