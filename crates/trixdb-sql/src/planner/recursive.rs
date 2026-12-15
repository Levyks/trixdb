//! Recursive `WITH`: the anchor branches seed a working table and the
//! recursive branches run over the previous level until a level is empty.

use std::hash::{Hash, Hasher};
use std::sync::Arc;

use sqlparser::ast::{Cte, Query, SetExpr, SetOperator, SetQuantifier};
use trixdb_core::{DbError, Row};

use super::{CteRows, ReadContext, collect_planned};
use crate::ident::normalize_ident;

/// Ceiling on the rows one recursion may produce. A level depends only on the
/// one before it, so a repeated level is a cycle; the ceiling catches the
/// recursions that grow without ever repeating.
const ROW_LIMIT: usize = 1_000_000;

fn oracle(code: u32, message: &str) -> DbError {
    DbError::Oracle {
        code,
        message: message.into(),
    }
}

fn cycle() -> DbError {
    oracle(32044, "cycle detected while executing recursive WITH query")
}

/// The branches of a `UNION ALL` tree, left to right.
fn branches<'q>(body: &'q SetExpr, out: &mut Vec<&'q SetExpr>) -> Result<(), DbError> {
    match body {
        SetExpr::SetOperation {
            op: SetOperator::Union,
            set_quantifier: SetQuantifier::All,
            left,
            right,
        } => {
            branches(left, out)?;
            branches(right, out)
        }
        SetExpr::SetOperation { .. } => Err(oracle(
            32040,
            "recursive WITH clause must use a UNION ALL operation",
        )),
        other => {
            out.push(other);
            Ok(())
        }
    }
}

pub(super) fn materialize(
    cte: &Cte,
    visible: &[CteRows],
    ctx: &ReadContext<'_, '_>,
) -> Result<CteRows, DbError> {
    let dialect = ctx.config.dialect;
    let name = normalize_ident(&cte.alias.name, dialect);
    if cte.query.order_by.is_some()
        || cte.query.limit_clause.is_some()
        || cte.query.fetch.is_some()
        || cte.query.with.is_some()
    {
        return Err(DbError::Unsupported(
            "a recursive WITH query takes no WITH, ORDER BY or row limit of its own".into(),
        ));
    }
    let mut all = Vec::new();
    branches(&cte.query.body, &mut all)?;
    let (recursive, anchors): (Vec<_>, Vec<_>) = all.into_iter().partition(|branch| {
        sqlparser::ast::visit_relations(*branch, |relation| {
            let found = relation.0.len() == 1
                && relation.0[0]
                    .as_ident()
                    .is_some_and(|ident| normalize_ident(ident, dialect) == name);
            if found {
                std::ops::ControlFlow::Break(())
            } else {
                std::ops::ControlFlow::Continue(())
            }
        })
        .is_break()
    });
    if anchors.is_empty() || recursive.is_empty() {
        return Err(oracle(
            32040,
            "recursive WITH clause needs an anchor and a recursive member",
        ));
    }
    let run = |branch: &SetExpr, tables: &[CteRows]| {
        let query = Query {
            body: Box::new(branch.clone()),
            ..cte.query.as_ref().clone()
        };
        collect_planned(&query, &ctx.with_cte_rows(tables))
    };

    let mut columns = Vec::new();
    let mut level: Vec<Row> = Vec::new();
    for (at, branch) in anchors.iter().enumerate() {
        let (schema, rows) = run(branch, visible)?;
        if at == 0 {
            columns = schema;
        } else if schema.len() != columns.len() {
            return Err(oracle(1789, "query block has incorrect number of result columns"));
        }
        level.extend(rows);
    }
    if !cte.alias.columns.is_empty() {
        if cte.alias.columns.len() != columns.len() {
            return Err(oracle(32038, "number of column names does not match the query"));
        }
        for (column, alias) in columns.iter_mut().zip(&cte.alias.columns) {
            column.name = normalize_ident(&alias.name, dialect);
        }
    }

    let mut tables = visible.to_vec();
    tables.push(CteRows {
        name: name.clone(),
        columns: columns.clone(),
        rows: Arc::new(Vec::new()),
    });
    let working = tables.len() - 1;
    let mut result = level.clone();
    let mut seen = std::collections::HashSet::new();
    while !level.is_empty() {
        ctx.cancel.check()?;
        let mut signature = std::hash::DefaultHasher::new();
        format!("{level:?}").hash(&mut signature);
        if !seen.insert(signature.finish()) {
            return Err(cycle());
        }
        tables[working].rows = Arc::new(level);
        level = Vec::new();
        for branch in &recursive {
            let (schema, rows) = run(branch, &tables)?;
            if schema.len() != columns.len() {
                return Err(oracle(1789, "query block has incorrect number of result columns"));
            }
            level.extend(rows);
            if result.len() + level.len() > ROW_LIMIT {
                return Err(cycle());
            }
        }
        result.extend_from_slice(&level);
    }
    Ok(CteRows {
        name,
        columns,
        rows: Arc::new(result),
    })
}
