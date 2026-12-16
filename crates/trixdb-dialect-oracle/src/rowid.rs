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

struct Frame {
    qualifiers: Vec<String>,
    address: RowAddress,
}

struct Lowering<'a, S> {
    shapes: &'a S,
    frames: Vec<Option<Frame>>,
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
    fn frame_for(&self, query: &Query) -> Option<Frame> {
        let SetExpr::Select(select) = query.body.as_ref() else {
            return None;
        };
        let [from] = select.from.as_slice() else {
            return None;
        };
        if !from.joins.is_empty() {
            return None;
        }
        let TableFactor::Table {
            name, alias, args, ..
        } = &from.relation
        else {
            return None;
        };
        if args.is_some() {
            return None;
        }
        let address = self.shapes.row_address(name)?;
        let mut qualifiers = vec![address.table.clone()];
        if let Some(alias) = alias {
            qualifiers.push(normalize_ident(&alias.name));
        }
        Some(Frame {
            qualifiers,
            address,
        })
    }

    fn is_rowid_ref(&self, expr: &Expr) -> bool {
        let Some(Some(frame)) = self.frames.last() else {
            return false;
        };
        match expr {
            Expr::Identifier(ident) => is_rowid(ident),
            Expr::CompoundIdentifier(parts) if parts.len() == 2 && is_rowid(&parts[1]) => {
                let q = normalize_ident(&parts[0]);
                frame.qualifiers.contains(&q)
            }
            _ => false,
        }
    }
}

impl<S: RelationShapes> VisitorMut for Lowering<'_, S> {
    type Break = ();

    fn pre_visit_query(&mut self, query: &mut Query) -> ControlFlow<()> {
        let frame = self.frame_for(query);
        self.frames.push(frame);
        ControlFlow::Continue(())
    }

    fn post_visit_query(&mut self, _query: &mut Query) -> ControlFlow<()> {
        self.frames.pop();
        ControlFlow::Continue(())
    }

    fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<()> {
        let Some(Some(frame)) = self.frames.last() else {
            return ControlFlow::Continue(());
        };
        if !frame.address.indexed.is_empty() && matches!(expr, Expr::Function(_) | Expr::BinaryOp { .. }) {
            let text: String = expr
                .to_string()
                .chars()
                .filter(|ch| !ch.is_whitespace())
                .flat_map(char::to_uppercase)
                .collect();
            if let Some((_, column)) = frame.address.indexed.iter().find(|(wanted, _)| *wanted == text) {
                *expr = Expr::Identifier(Ident::with_quote('"', column.clone()));
                return ControlFlow::Continue(());
            }
        }
        if frame.address.key.is_empty() {
            return ControlFlow::Continue(());
        }
        let key: Vec<String> = frame.address.key.iter().map(|k| quoted(k)).collect();
        if let Expr::BinaryOp {
            left,
            op: BinaryOperator::Eq,
            right,
        } = expr
        {
            let (probe, other) = if self.is_rowid_ref(left) && !self.is_rowid_ref(right) {
                (true, right.as_ref().clone())
            } else if self.is_rowid_ref(right) && !self.is_rowid_ref(left) {
                (true, left.as_ref().clone())
            } else {
                (false, Expr::Identifier(Ident::new("x")))
            };
            if probe {
                let terms: Vec<String> = key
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
        }
        if self.is_rowid_ref(expr) {
            *expr = parse(&format!("ROWID_ENC({})", key.join(", ")));
        }
        ControlFlow::Continue(())
    }
}
