//! Query bodies evaluated while a plan is opened: recursive `WITH`, where the
//! anchor branches seed a working table and the recursive branches run over
//! the previous level until a level is empty, and `LATERAL` bodies. Each is
//! compiled when the enclosing statement is bound.

use std::hash::{Hash, Hasher};
use std::sync::Arc;

use crate::frontend::expr_bind::Binder;
use trixdb_core::{ColumnMeta, DbError, Row, Rule, Value};
use trixdb_executor::operators::DistinctRows;
use trixdb_ir::expr::BoundExpr;
use trixdb_ir::spec::{FetchCount, RowLimit};
use trixdb_syntax::ast::{Cte, Query, SetExpr, SetOperator};
use trixdb_syntax::visit;

use crate::dialect::BindConfigExt as _;

use super::{
    CteRows, QueryColumnUsage, QueryProgram, ReadContext, analyze_query_column_usage, bind, drain,
    plan_query_with_column_usage,
};

/// Ceiling on the rows one recursion may produce. A level depends only on the
/// one before it, so a repeated level is a cycle; the ceiling catches the
/// recursions that grow without ever repeating.
const ROW_LIMIT: usize = 1_000_000;

/// How deep a bounded recursion runs when the session does not say.
const DEFAULT_DEPTH: u64 = 1000;

/// Drop the rows of `level` the recursion has produced before.
fn keep_new(known: &mut DistinctRows, level: &mut Vec<Row>) -> Result<(), DbError> {
    let mut kept = Vec::with_capacity(level.len());
    for row in level.drain(..) {
        if known.insert(&row.values)? {
            kept.push(row);
        }
    }
    *level = kept;
    Ok(())
}

/// Feed `row` to `state` so that rows that differ rarely hash alike.
fn hash_row(row: &Row, state: &mut impl Hasher) {
    row.values.len().hash(state);
    for value in &row.values {
        std::mem::discriminant(value).hash(state);
        match value {
            Value::Int64(value) => value.hash(state),
            Value::Decimal(value) => value.hash(state),
            Value::Varchar(value) => value.hash(state),
            Value::Null => {}
            other => format!("{other:?}").hash(state),
        }
    }
}

fn cycle() -> DbError {
    DbError::Rule(Rule::RecursiveCycle)
}

/// The branches of a `UNION` tree, left to right, and whether one of the
/// unions drops duplicates.
fn branches<'q>(
    body: &'q SetExpr,
    may_drop: bool,
    out: &mut Vec<&'q SetExpr>,
) -> Result<bool, DbError> {
    match body {
        SetExpr::SetOperation {
            op: SetOperator::Union,
            all,
            left,
            right,
        } if may_drop || *all => {
            let left = branches(left, may_drop, out)?;
            let right = branches(right, may_drop, out)?;
            Ok(left || right || !all)
        }
        SetExpr::SetOperation { .. } => Err(DbError::Rule(Rule::RecursiveWithoutUnionAll)),
        other => {
            out.push(other);
            Ok(false)
        }
    }
}

/// One body opened during execution.
pub(crate) struct Member {
    query: Query,
    usage: QueryColumnUsage,
    /// `None` when every evaluation has to bind the syntax tree.
    program: Option<QueryProgram>,
}

impl std::fmt::Debug for Member {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Member")
            .field("compiled", &self.program.is_some())
            .finish()
    }
}

impl Member {
    /// Compile `query`, returning it with its columns and how many enclosing
    /// blocks out it reads.
    pub(super) fn compile(
        query: Query,
        ctx: &ReadContext<'_, '_>,
    ) -> Result<(Self, Vec<ColumnMeta>, usize), DbError> {
        let usage = analyze_query_column_usage(&query, ctx.config.dialect());
        // A template that does not bind may still bind with values; binding it
        // that way reports the error it really has.
        let program = QueryProgram::compile_body(&query, ctx, &usage)
            .ok()
            .flatten();
        let (columns, outer_reach) = match &program {
            Some(program) => (program.output_schema().to_vec(), program.outer_reach()),
            None => {
                let logical = bind::bind_query(&query, ctx, &usage)?;
                (logical.output_schema, logical.outer_reach)
            }
        };
        let member = Self {
            query,
            usage,
            program,
        };
        Ok((member, columns, outer_reach))
    }

    pub(super) fn rows(&self, ctx: &ReadContext<'_, '_>) -> Result<Vec<Row>, DbError> {
        let planned = match &self.program {
            Some(program) => program.open(ctx)?,
            None => plan_query_with_column_usage(&self.query, ctx, &self.usage)?,
        };
        let (_, rows, deferred) = drain(planned)?;
        if deferred.is_some() {
            return Err(DbError::Internal(
                "sequence-carrying query reached the synchronous collector".into(),
            ));
        }
        Ok(rows)
    }
}

/// One recursive `WITH` entry.
pub(crate) struct RecursiveTable {
    name: String,
    columns: Vec<ColumnMeta>,
    anchors: Vec<Member>,
    recursive: Vec<Member>,
    outer_reach: usize,
    /// Rows the result already has are dropped, and recurse no further.
    distinct: bool,
    limit: Option<RowLimit<BoundExpr>>,
}

impl std::fmt::Debug for RecursiveTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecursiveTable")
            .field("name", &self.name)
            .finish()
    }
}

impl RecursiveTable {
    pub(super) fn outer_reach(&self) -> usize {
        self.outer_reach
    }

    /// The working table with `rows` in it, as names resolve it.
    pub(super) fn holding(&self, rows: Vec<Row>) -> CteRows {
        CteRows {
            name: self.name.clone(),
            columns: self.columns.clone(),
            rows: Arc::new(rows),
        }
    }
}

fn column_count() -> DbError {
    DbError::Rule(Rule::RecursiveColumnCount)
}

/// Compile the members of `cte`, which may read `visible`. The second value is
/// the entry's shape, for binding what reads it.
pub(super) fn compile(
    cte: &Cte,
    visible: &[CteRows],
    ctx: &ReadContext<'_, '_>,
) -> Result<(RecursiveTable, CteRows), DbError> {
    let dialect = ctx.config.dialect();
    let name = normalize_ident(&cte.alias.name, dialect);
    let bounded = ctx.config.semantics().bounded_recursion;
    if cte.query.order_by.is_some()
        || (cte.query.limit_clause.is_some() && !bounded)
        || cte.query.fetch.is_some()
        || cte.query.with.is_some()
    {
        return Err(DbError::Unsupported(
            "a recursive WITH query takes no WITH, ORDER BY or row limit of its own".into(),
        ));
    }
    let mut all = Vec::new();
    let distinct = branches(&cte.query.body, bounded, &mut all)?;
    let (recursive, anchors): (Vec<_>, Vec<_>) = all.into_iter().partition(|branch| {
        visit::visit_relations(*branch, |relation| {
            let found = relation.0.len() == 1 && normalize_ident(&relation.0[0], dialect) == name;
            if found {
                std::ops::ControlFlow::Break(())
            } else {
                std::ops::ControlFlow::Continue(())
            }
        })
        .is_break()
    });
    if anchors.is_empty() || recursive.is_empty() {
        return Err(DbError::Rule(Rule::RecursiveWithoutAnchor));
    }
    let branch_query = |branch: &SetExpr| Query {
        body: Box::new(branch.clone()),
        limit_clause: None,
        ..cte.query.as_ref().clone()
    };
    let mut table = RecursiveTable {
        name,
        columns: Vec::new(),
        anchors: Vec::with_capacity(anchors.len()),
        recursive: Vec::with_capacity(recursive.len()),
        outer_reach: 0,
        distinct,
        limit: {
            let mut binder = Binder::new(ctx.binds, ctx.config, ctx.config.frontend(), ctx.layout);
            binder.defer_binds = true;
            binder.capture_bind_slots = true;
            bind::bind_row_limit(
                &cte.query,
                &mut binder,
                ctx.config.semantics().clamps_row_limit,
            )?
        },
    };
    for branch in anchors {
        let (member, columns, outer_reach) =
            Member::compile(branch_query(branch), &ctx.with_cte_rows(visible))?;
        if table.anchors.is_empty() {
            table.columns = columns;
        } else if columns.len() != table.columns.len() {
            return Err(column_count());
        }
        table.outer_reach = table.outer_reach.max(outer_reach);
        table.anchors.push(member);
    }
    if !cte.alias.columns.is_empty() {
        if cte.alias.columns.len() != table.columns.len() {
            return Err(DbError::Rule(Rule::AliasColumnCount));
        }
        for (column, alias) in table.columns.iter_mut().zip(&cte.alias.columns) {
            column.name = normalize_ident(alias, dialect);
        }
    }
    // A later step may yield NULL where the anchor cannot.
    for column in &mut table.columns {
        column.nullable = true;
    }
    let shape = table.holding(Vec::new());
    let mut tables = visible.to_vec();
    tables.push(shape.clone());
    for branch in recursive {
        let (member, columns, outer_reach) =
            Member::compile(branch_query(branch), &ctx.with_cte_rows(&tables))?;
        if columns.len() != table.columns.len() {
            return Err(column_count());
        }
        table.outer_reach = table.outer_reach.max(outer_reach);
        table.recursive.push(member);
    }
    Ok((table, shape))
}

/// The rows of `table` for this execution.
pub(super) fn materialize(
    table: &RecursiveTable,
    visible: &[CteRows],
    ctx: &ReadContext<'_, '_>,
) -> Result<CteRows, DbError> {
    let bounded = ctx.config.semantics().bounded_recursion;
    let frame = super::program::frame_of(ctx);
    let empty = Row::new(Vec::new());
    let window = table
        .limit
        .as_ref()
        .map(|limit| limit.resolve(|operand| frame.expr(operand)?.eval(&empty)))
        .transpose()?;
    let count = match window.as_ref().and_then(|window| window.count.as_ref()) {
        Some(FetchCount::Rows(count)) => Some(*count),
        _ => None,
    };
    let offset = window.as_ref().map_or(0, |window| window.offset);
    let wanted = count.map(|count| offset.saturating_add(count));
    let depth = if bounded {
        match ctx.config.system_variable("cte_max_recursion_depth") {
            Ok(Value::Int64(depth)) => u64::try_from(depth).unwrap_or(0),
            _ => DEFAULT_DEPTH,
        }
    } else {
        u64::MAX
    };

    let mut known = table.distinct.then(|| DistinctRows::new(&table.columns));
    let mut level: Vec<Row> = Vec::new();
    for member in &table.anchors {
        level.extend(member.rows(&ctx.with_cte_rows(visible))?);
    }
    if let Some(known) = &mut known {
        keep_new(known, &mut level)?;
    }
    let mut tables = visible.to_vec();
    tables.push(table.holding(Vec::new()));
    let working = tables.len() - 1;
    let mut result = level.clone();
    let mut seen = std::collections::HashSet::new();
    let mut steps = 0u64;
    while !level.is_empty() && wanted.is_none_or(|wanted| (result.len() as u64) < wanted) {
        ctx.cancel.check()?;
        steps += 1;
        if steps > depth {
            return Err(DbError::Rule(Rule::RecursionTooDeep(steps)));
        }
        if !bounded {
            let mut signature = std::hash::DefaultHasher::new();
            for row in &level {
                hash_row(row, &mut signature);
            }
            if !seen.insert(signature.finish()) {
                return Err(cycle());
            }
        }
        tables[working].rows = Arc::new(level);
        level = Vec::new();
        for member in &table.recursive {
            level.extend(member.rows(&ctx.with_cte_rows(&tables))?);
            if result.len() + level.len() > ROW_LIMIT {
                return Err(cycle());
            }
        }
        if let Some(known) = &mut known {
            keep_new(known, &mut level)?;
        }
        result.extend_from_slice(&level);
    }
    if window.is_some() {
        let rows = |count: u64| usize::try_from(count).unwrap_or(usize::MAX);
        result = result
            .into_iter()
            .skip(rows(offset))
            .take(count.map_or(usize::MAX, rows))
            .collect();
    }
    Ok(table.holding(result))
}

/// Normalize one parsed identifier under `dialect`.
fn normalize_ident(ident: &trixdb_syntax::ast::Ident, dialect: trixdb_core::Dialect) -> String {
    crate::dialect::Frontend::for_dialect(dialect).normalize_ident(ident)
}
