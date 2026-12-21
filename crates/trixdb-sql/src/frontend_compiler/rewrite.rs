//! AST lowering every frontend shares, run before binding: non-recursive
//! `WITH` names become derived tables at each reference. A query without them
//! is returned borrowed.

use std::borrow::Cow;
use std::ops::ControlFlow;
use trixdb_frontend_support::walk;

use sqlparser::ast::{Ident, Query, TableAlias, TableFactor, Visitor, VisitorMut};
use trixdb_core::{DbError, Dialect};

pub(crate) fn lower_query<'a>(
    query: &'a Query,
    dialect: Dialect,
) -> Result<Cow<'a, Query>, DbError> {
    if !needs_lowering(query) {
        return Ok(Cow::Borrowed(query));
    }
    let mut owned = query.clone();
    let mut lowering = Lowering {
        dialect,
        frames: Vec::new(),
        error: None,
    };
    let _ = walk::visit_mut(&mut owned, &mut lowering);
    match lowering.error {
        Some(error) => Err(error),
        None => Ok(Cow::Owned(owned)),
    }
}

fn needs_lowering(query: &Query) -> bool {
    struct Probe;
    impl Visitor for Probe {
        type Break = ();
        fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
            if query.with.is_some() {
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        }
    }
    walk::visit(query, &mut Probe).is_break()
}

struct Cte {
    name: String,
    columns: TableAlias,
    body: Box<Query>,
}

struct Lowering {
    dialect: Dialect,
    /// One frame per enclosing query, holding the names its `WITH` declares.
    frames: Vec<Vec<Cte>>,
    error: Option<DbError>,
}

impl Lowering {
    fn name(&self, ident: &Ident) -> String {
        normalize_ident(ident, self.dialect)
    }

    fn lookup(&self, name: &str) -> Option<&Cte> {
        self.frames
            .iter()
            .rev()
            .flat_map(|frame| frame.iter().rev())
            .find(|cte| cte.name == name)
    }

    fn fail(&mut self, error: DbError) -> ControlFlow<()> {
        self.error = Some(error);
        ControlFlow::Break(())
    }
}

impl VisitorMut for Lowering {
    type Break = ();

    fn pre_visit_query(&mut self, query: &mut Query) -> ControlFlow<()> {
        let mut frame = Vec::new();
        // Recursive entries cannot be inlined: they stay on their query, and
        // the planner computes their rows.
        let mut recursive = Vec::new();
        if let Some(mut with) = query.with.take() {
            for mut cte in std::mem::take(&mut with.cte_tables) {
                let name = self.name(&cte.alias.name);
                let self_referencing = walk::visit_relations(&cte.query, |relation| {
                    let matches = relation.0.len() == 1
                        && relation.0[0]
                            .as_ident()
                            .is_some_and(|ident| self.name(ident) == name);
                    if matches {
                        ControlFlow::Break(())
                    } else {
                        ControlFlow::Continue(())
                    }
                })
                .is_break();
                if self_referencing {
                    recursive.push(cte);
                    continue;
                }
                // Earlier names of the same list are visible to later bodies.
                self.frames.push(std::mem::take(&mut frame));
                let flow = walk::visit_mut(cte.query.as_mut(), self);
                frame = self.frames.pop().unwrap_or_default();
                flow?;
                if frame.iter().any(|c: &Cte| c.name == name) {
                    return self.fail(DbError::Rule(trixdb_core::Rule::DuplicateWithName));
                }
                frame.push(Cte {
                    name,
                    columns: cte.alias,
                    body: cte.query,
                });
            }
            if !recursive.is_empty() {
                with.cte_tables = recursive;
                query.with = Some(with);
            }
        }
        self.frames.push(frame);
        ControlFlow::Continue(())
    }

    fn post_visit_query(&mut self, _query: &mut Query) -> ControlFlow<()> {
        self.frames.pop();
        ControlFlow::Continue(())
    }

    fn pre_visit_table_factor(&mut self, factor: &mut TableFactor) -> ControlFlow<()> {
        let TableFactor::Table {
            name, alias, args, ..
        } = factor
        else {
            return ControlFlow::Continue(());
        };
        if args.is_some() || name.0.len() != 1 {
            return ControlFlow::Continue(());
        }
        let Some(wanted) = name.0[0].as_ident().map(|ident| self.name(ident)) else {
            return ControlFlow::Continue(());
        };
        let Some(cte) = self.lookup(&wanted) else {
            return ControlFlow::Continue(());
        };
        let mut derived_alias = cte.columns.clone();
        if let Some(alias) = alias.take() {
            derived_alias.name = alias.name;
        }
        *factor = TableFactor::Derived {
            lateral: false,
            subquery: cte.body.clone(),
            alias: Some(derived_alias),
            sample: None,
        };
        ControlFlow::Continue(())
    }
}

/// Normalize one parsed identifier under `dialect`.
fn normalize_ident(ident: &sqlparser::ast::Ident, dialect: trixdb_core::Dialect) -> String {
    crate::dialect::Frontend::for_dialect(dialect).normalize_ident(ident)
}
