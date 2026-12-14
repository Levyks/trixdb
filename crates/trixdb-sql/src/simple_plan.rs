//! Conservative cached execution plans for simple single-table SELECTs.
//!
//! This is deliberately not a general prepared-plan cache. It handles the
//! dominant embedded OLTP shape—direct column projection over one base table
//! with ANDed column/bind comparisons—and falls back to the ordinary binder
//! and planner for every other query. Cached plans are keyed by catalog
//! generation, so DDL and interval-partition publication force recompilation.

use std::sync::Arc;

use sqlparser::ast::{
    BinaryOperator, Expr, GroupByExpr, OrderByKind, Query, Select, SelectFlavor, SelectItem,
    SetExpr, TableFactor, Value as AstValue,
};
use trixdb_core::{ColumnMeta, DataType, DbError, Row, Value};
use trixdb_storage::Transaction;

use crate::catalog::TableDef;
use crate::config::SessionConfig;
use crate::executor::compare_values_for_sort;
use crate::expr::BoundExpr;
use crate::ident::normalize_ident;
use crate::planner::{object_name_parts, resolve_schema_name};
use crate::rowstore::scan_table_rows_projected;

#[derive(Debug, Clone)]
pub(crate) struct SimpleSelectPlan {
    pub(crate) catalog_generation: u64,
    /// True when the predicate equality-constrains every column of a unique
    /// key, capping the result at one row regardless of bind values. The
    /// materializing fast path may only fire then (E4): unbounded scans and
    /// sorts must flow through the streaming pipeline, where memory budgets,
    /// cancellation and lazy consumption apply — the fast path has no
    /// incremental production and an unbounded result would materialize in
    /// full inside execute.
    pub(crate) uniquely_bounded: bool,
    table: Arc<TableDef>,
    projection: Vec<SimpleProjection>,
    projection_unique: bool,
    predicate: Vec<SimpleComparison>,
    sort_keys: Vec<SimpleSortKey>,
    needed_columns: Vec<bool>,
    output_schema: Vec<ColumnMeta>,
}

#[derive(Debug, Clone)]
struct SimpleProjection {
    source_idx: usize,
}

#[derive(Debug, Clone)]
struct SimpleComparison {
    left: SimpleOperand,
    op: BinaryOperator,
    right: SimpleOperand,
}

#[derive(Debug, Clone)]
struct SimpleSortKey {
    source_idx: usize,
    desc: bool,
    nulls_first: bool,
}

#[derive(Debug, Clone)]
enum SimpleOperand {
    Column { index: usize, data_type: DataType },
    Bind { index: usize, text: String },
    /// Compile-time constant. Literals convert exactly once at compilation
    /// through the same exact-numeric and string-normalization rules the
    /// generic binder applies — cached plans stay bind-independent.
    Literal(Value),
}

/// Compile `query` into the conservative simple-select shape, or return `None`
/// so the caller uses the fully general planner. Compilation deliberately
/// rejects ambiguous constructs rather than duplicating all binder behavior.
/// Cardinality proof for the fast-path gate: every column of the primary key
/// or of one unique index carries an equality comparison, so at most one row
/// can match no matter what values the binds take. Oracle partial-NULL
/// composite-key duplication does not weaken this — a fully
/// equality-constrained key either matches nothing (any NULL constant never
/// compares equal) or one exact key value, which uniqueness stores once.
fn uniquely_bounded_by_equality(table: &TableDef, predicate: &[SimpleComparison]) -> bool {
    let mut equality_columns = std::collections::BTreeSet::new();
    for comparison in predicate {
        if comparison.op != BinaryOperator::Eq {
            continue;
        }
        for operand in [&comparison.left, &comparison.right] {
            if let SimpleOperand::Column { index, .. } = operand {
                equality_columns.insert(*index);
            }
        }
    }
    if equality_columns.is_empty() {
        return false;
    }
    let covers = |columns: &[usize]| {
        !columns.is_empty() && columns.iter().all(|c| equality_columns.contains(c))
    };
    if covers(&table.primary_key) {
        return true;
    }
    table.indexes.iter().any(|index| {
        index.unique
            && covers(
                &index
                    .columns
                    .iter()
                    .map(|column| column.column_idx)
                    .collect::<Vec<_>>(),
            )
    })
}

pub(crate) fn compile_simple_select(
    query: &Query,
    catalog: &crate::catalog::CatalogState,
    config: &SessionConfig,
    layout: &crate::params::BindLayout,
) -> Option<SimpleSelectPlan> {
    if query.with.is_some()
        || query.limit_clause.is_some()
        || query.fetch.is_some()
        || !query.locks.is_empty()
        || query.for_clause.is_some()
        || query.settings.is_some()
        || query.format_clause.is_some()
        || !query.pipe_operators.is_empty()
    {
        return None;
    }
    let SetExpr::Select(select) = query.body.as_ref() else {
        return None;
    };
    if !simple_select_shape(select) {
        return None;
    }
    // Projections are compiled from direct column references only, so any
    // sequence pseudocolumn — never a plain column — fails compilation here
    // and falls back to the generic planner, whose deferred projection owns
    // per-row allocation (Q2.2).

    let table_with_joins = select.from.first()?;
    if !table_with_joins.joins.is_empty() {
        return None;
    }
    let TableFactor::Table {
        name,
        alias,
        args,
        with_hints,
        partitions,
        index_hints,
        ..
    } = &table_with_joins.relation
    else {
        return None;
    };
    if args.is_some()
        || !with_hints.is_empty()
        || !partitions.is_empty()
        || !index_hints.is_empty()
        || alias
            .as_ref()
            .is_some_and(|alias| !alias.columns.is_empty())
    {
        return None;
    }
    let parts = object_name_parts(name, config).ok()?;
    let (schema, table_name) = resolve_schema_name(&parts, config);
    let catalog_generation = catalog.generation();
    let table = catalog.table(&schema, &table_name)?;
    if catalog_generation != catalog.generation() {
        return None;
    }
    let qualifier = alias
        .as_ref()
        .map(|alias| normalize_ident(&alias.name, config.dialect))
        .unwrap_or_else(|| table.name.clone());

    let mut projection = Vec::new();
    let mut output_schema = Vec::new();
    let mut needed_columns = vec![false; table.columns.len()];
    for item in &select.projection {
        let (expr, output_name) = match item {
            SelectItem::UnnamedExpr(expr) => (expr, inferred_simple_column_name(expr, config)?),
            SelectItem::ExprWithAlias { expr, alias } => {
                (expr, normalize_ident(alias, config.dialect))
            }
            _ => return None,
        };
        let source_idx = column_reference(expr, &table, &qualifier, config)?;
        needed_columns[source_idx] = true;
        projection.push(SimpleProjection { source_idx });
        output_schema.push(ColumnMeta::new(
            output_name,
            table.columns[source_idx].data_type.clone(),
            true,
        ));
    }
    if projection.is_empty() {
        return None;
    }
    let projection_unique = projection
        .iter()
        .map(|projection| projection.source_idx)
        .collect::<std::collections::BTreeSet<_>>()
        .len()
        == projection.len();

    let mut predicate = Vec::new();
    if let Some(selection) = &select.selection {
        let mut conjuncts = Vec::new();
        collect_simple_conjuncts(selection, &mut conjuncts);
        for conjunct in conjuncts {
            let Expr::BinaryOp { left, op, right } = conjunct else {
                return None;
            };
            if !matches!(
                op,
                BinaryOperator::Eq
                    | BinaryOperator::NotEq
                    | BinaryOperator::Gt
                    | BinaryOperator::GtEq
                    | BinaryOperator::Lt
                    | BinaryOperator::LtEq
            ) {
                return None;
            }
            let left = simple_operand(left, &table, &qualifier, config, layout)?;
            let right = simple_operand(right, &table, &qualifier, config, layout)?;
            for operand in [&left, &right] {
                if let SimpleOperand::Column { index, .. } = operand {
                    needed_columns[*index] = true;
                }
            }
            predicate.push(SimpleComparison {
                left,
                op: op.clone(),
                right,
            });
        }
    }

    let mut sort_keys = Vec::new();
    if let Some(order_by) = &query.order_by {
        if order_by.interpolate.is_some() {
            return None;
        }
        let OrderByKind::Expressions(expressions) = &order_by.kind else {
            return None;
        };
        for order in expressions {
            if order.with_fill.is_some() {
                return None;
            }
            let source_idx = if let Expr::Identifier(ident) = &order.expr {
                let output_name = normalize_ident(ident, config.dialect);
                let matches = output_schema
                    .iter()
                    .enumerate()
                    .filter(|(_, column)| column.name == output_name)
                    .map(|(index, _)| index)
                    .collect::<Vec<_>>();
                match matches.as_slice() {
                    [output_index] => projection[*output_index].source_idx,
                    [] => column_reference(&order.expr, &table, &qualifier, config)?,
                    _ => return None,
                }
            } else {
                column_reference(&order.expr, &table, &qualifier, config)?
            };
            needed_columns[source_idx] = true;
            let desc = order.options.asc == Some(false);
            sort_keys.push(SimpleSortKey {
                source_idx,
                desc,
                nulls_first: order
                    .options
                    .nulls_first
                    .unwrap_or_else(|| config.dialect.default_nulls_first(desc)),
            });
        }
    }

    let uniquely_bounded = uniquely_bounded_by_equality(&table, &predicate);

    Some(SimpleSelectPlan {
        catalog_generation,
        uniquely_bounded,
        table,
        projection,
        projection_unique,
        predicate,
        sort_keys,
        needed_columns,
        output_schema,
    })
}

fn simple_select_shape(select: &Select) -> bool {
    let group_by_empty = match &select.group_by {
        GroupByExpr::Expressions(exprs, modifiers) => exprs.is_empty() && modifiers.is_empty(),
        GroupByExpr::All(_) => false,
    };
    select.optimizer_hints.is_empty()
        && select.distinct.is_none()
        && select.select_modifiers.is_none()
        && select.top.is_none()
        && !select.top_before_distinct
        && select.exclude.is_none()
        && select.into.is_none()
        && select.from.len() == 1
        && select.lateral_views.is_empty()
        && select.prewhere.is_none()
        && select.connect_by.is_empty()
        && group_by_empty
        && select.cluster_by.is_empty()
        && select.distribute_by.is_empty()
        && select.sort_by.is_empty()
        && select.having.is_none()
        && select.named_window.is_empty()
        && select.qualify.is_none()
        && !select.window_before_qualify
        && select.value_table_mode.is_none()
        && matches!(select.flavor, SelectFlavor::Standard)
}

fn inferred_simple_column_name(expr: &Expr, config: &SessionConfig) -> Option<String> {
    match expr {
        Expr::Identifier(ident) => Some(normalize_ident(ident, config.dialect)),
        Expr::CompoundIdentifier(parts) => parts
            .last()
            .map(|part| normalize_ident(part, config.dialect)),
        _ => None,
    }
}

fn column_reference(
    expr: &Expr,
    table: &TableDef,
    qualifier: &str,
    config: &SessionConfig,
) -> Option<usize> {
    let column = match expr {
        Expr::Identifier(ident) => normalize_ident(ident, config.dialect),
        Expr::CompoundIdentifier(parts) => {
            let normalized = parts
                .iter()
                .map(|part| normalize_ident(part, config.dialect))
                .collect::<Vec<_>>();
            let matches_qualifier = match normalized.as_slice() {
                [candidate, _] => candidate == qualifier,
                // Mirror the general binder's terminal-table fallback for
                // schema.table.column references. In particular, an aliased
                // table cannot be referenced through its original table name.
                [_, table_name, _] => table_name == qualifier,
                _ => false,
            };
            if !matches_qualifier {
                return None;
            }
            normalized.last()?.clone()
        }
        _ => return None,
    };
    table.column_index(&column)
}

fn simple_operand(
    expr: &Expr,
    table: &TableDef,
    qualifier: &str,
    config: &SessionConfig,
    layout: &crate::params::BindLayout,
) -> Option<SimpleOperand> {
    if let Some(index) = column_reference(expr, table, qualifier, config) {
        return Some(SimpleOperand::Column {
            index,
            data_type: table.columns[index].data_type.clone(),
        });
    }
    let Expr::Value(value) = expr else {
        return None;
    };
    // Literal operands compile as constants — the exact same conversions the
    // generic binder performs (D exactness: integer-or-decimal, never a
    // rounding parse; empty-string normalization per dialect).
    let literal = match &value.value {
        AstValue::Number(text, _) => {
            if !text.contains(['.', 'e', 'E']) {
                if let Ok(v) = text.parse::<i64>() {
                    Some(Value::Int64(v))
                } else {
                    crate::numeric::parse_exact_decimal(text).ok().map(Value::Decimal)
                }
            } else {
                crate::numeric::parse_exact_decimal(text).ok().map(Value::Decimal)
            }
        }
        AstValue::SingleQuotedString(s)
        | AstValue::DoubleQuotedString(s)
        | AstValue::EscapedStringLiteral(s)
        | AstValue::UnicodeStringLiteral(s)
        | AstValue::NationalStringLiteral(s) => Some(if config.empty_string_as_null && s.is_empty() {
            Value::Null
        } else {
            Value::Varchar(s.clone())
        }),
        AstValue::QuoteDelimitedStringLiteral(s) | AstValue::NationalQuoteDelimitedStringLiteral(s) => {
            Some(if config.empty_string_as_null && s.value.is_empty() {
                Value::Null
            } else {
                Value::Varchar(s.value.clone())
            })
        }
        _ => None,
    };
    if let Some(value) = literal {
        return Some(SimpleOperand::Literal(value));
    }
    let AstValue::Placeholder(text) = &value.value else {
        return None;
    };
    // Placeholders carry internal occurrence ids fixed at parse time. Slots
    // are looked up, never allocated here, so cached plans are independent of
    // compilation visitation order.
    let id = crate::params::BindLayout::decode_internal(text)?;
    let occurrence = layout.occurrence(id)?;
    let label = match &occurrence.label {
        crate::params::BindLabel::Numbered(number) => format!(":{number}"),
        crate::params::BindLabel::Named { spelling, .. } => spelling.clone(),
        crate::params::BindLabel::Anonymous => "?".to_string(),
    };
    Some(SimpleOperand::Bind {
        index: occurrence.slot as usize,
        text: label,
    })
}

fn collect_simple_conjuncts<'a>(expr: &'a Expr, out: &mut Vec<&'a Expr>) {
    if let Expr::BinaryOp {
        left,
        op: BinaryOperator::And,
        right,
    } = expr
    {
        collect_simple_conjuncts(left, out);
        collect_simple_conjuncts(right, out);
    } else {
        out.push(expr);
    }
}

fn operand_bound(
    operand: &SimpleOperand,
    binds: &[Value],
    config: &SessionConfig,
) -> Result<BoundExpr, DbError> {
    match operand {
        SimpleOperand::Column { index, data_type } => Ok(BoundExpr::Column {
            index: *index,
            data_type: data_type.clone(),
        }),
        SimpleOperand::Bind { index, text } => {
            let Some(value) = binds.get(*index) else {
                return Err(DbError::TypeMismatch(format!(
                    "bind `{text}` requires value at index {index}, but only {} values were supplied",
                    binds.len()
                )));
            };
            let value = match value {
                Value::Varchar(s) if config.empty_string_as_null && s.is_empty() => Value::Null,
                other => other.clone(),
            };
            Ok(BoundExpr::Literal(value))
        }
        SimpleOperand::Literal(value) => Ok(BoundExpr::Literal(value.clone())),
    }
}

fn instantiate_predicate(
    plan: &SimpleSelectPlan,
    binds: &[Value],
    config: &SessionConfig,
) -> Result<Option<BoundExpr>, DbError> {
    let mut predicate = None;
    for comparison in &plan.predicate {
        let comparison = BoundExpr::Binary {
            left: Box::new(operand_bound(&comparison.left, binds, config)?),
            op: comparison.op.clone(),
            right: Box::new(operand_bound(&comparison.right, binds, config)?),
        };
        predicate = Some(match predicate {
            None => comparison,
            Some(existing) => BoundExpr::Binary {
                left: Box::new(existing),
                op: BinaryOperator::And,
                right: Box::new(comparison),
            },
        });
    }
    Ok(predicate)
}

/// Execute a cached simple plan against the caller's current MVCC transaction.
/// Scanning re-analyzes the instantiated bounds on every execution, so changing
/// bind values can choose point/range/index/full-scan access exactly as the
/// ordinary planner does.
pub(crate) fn execute_simple_select(
    plan: &SimpleSelectPlan,
    txn: &Transaction,
    catalog: &crate::catalog::CatalogState,
    config: &SessionConfig,
    binds: &[Value],
    instr: Option<&crate::controls::PlanInstrumentation>,
    cancel: &crate::cancel::Cancel,
) -> Result<(Vec<ColumnMeta>, Vec<Row>), DbError> {
    if plan.catalog_generation != catalog.generation() {
        return Err(DbError::Internal(
            "stale simple SELECT plan reached execution".into(),
        ));
    }
    let sc = crate::session::st_clock_pub();
    let predicate = instantiate_predicate(plan, binds, config)?;
    crate::session::st_add_extra(0, crate::session::st_elapsed_pub(sc));
    let sc = crate::session::st_clock_pub();
    let partition_list = crate::rowstore::partitions_for_scan_controlled(
        txn,
        catalog,
        &plan.table,
        predicate.as_ref(),
        instr,
    )?;
    crate::session::st_add_extra(1, crate::session::st_elapsed_pub(sc));
    let sc = crate::session::st_clock_pub();
    let frozen = trixdb_storage::FrozenReadView::capture(txn);
    crate::session::st_add_extra(2, crate::session::st_elapsed_pub(sc));
    let sc = crate::session::st_clock_pub();
    let rows = scan_table_rows_projected(
        &frozen,
        &plan.table,
        &partition_list,
        predicate.as_ref(),
        Some(&plan.needed_columns),
        instr,
        cancel,
    )?;
    crate::session::st_add_extra(3, crate::session::st_elapsed_pub(sc));
    let sc_proj = crate::session::st_clock_pub();
    // The residual filter may only be skipped when the scan actually
    // performed enforces the predicate exactly; `scan_exactly_enforces` is
    // the single decision point shared with the scan operator.
    let residual = match predicate {
        Some(predicate)
            if crate::rowstore::scan_exactly_enforces(&predicate, &plan.table, instr) =>
        {
            None
        }
        other => other,
    };

    let mut filtered = Vec::with_capacity(rows.len());
    let mut examined = 0u64;
    let mut charged = 0u64;
    let sorting = !plan.sort_keys.is_empty();
    for located in rows {
        examined += 1;
        if examined.is_multiple_of(256) {
            cancel.check()?;
        }
        let row = Row::new(located.values);
        if let Some(predicate) = &residual
            && predicate.eval(&row, None)?.truthy() != Some(true)
        {
            continue;
        }
        // Rows that survive the filter and then sort are the blocking
        // workspace; charge them against the operator budget exactly as the
        // generic sort executor would.
        if sorting {
            charged += crate::executor::estimate_row_bytes(&row);
            if charged > config.operator_budget_bytes {
                return Err(DbError::ResourceExceeded(format!(
                    "sort materialization exceeds the operator budget of {} bytes",
                    config.operator_budget_bytes
                )));
            }
        }
        filtered.push(row);
    }
    if sorting {
        let mut input_sorted = true;
        for pair in filtered.windows(2) {
            if compare_simple_rows_for_sort(&pair[0], &pair[1], &plan.sort_keys)
                == std::cmp::Ordering::Greater
            {
                input_sorted = false;
                break;
            }
        }
        if !input_sorted {
            filtered.sort_by(|a, b| compare_simple_rows_for_sort(a, b, &plan.sort_keys));
        }
    }

    let mut out = Vec::with_capacity(filtered.len());
    for row in filtered {
        let mut source = row.values;
        let mut values = Vec::with_capacity(plan.projection.len());
        if plan.projection_unique {
            for projection in &plan.projection {
                let Some(value) = source.get_mut(projection.source_idx) else {
                    return Err(DbError::Internal(format!(
                        "row column index {} out of bounds",
                        projection.source_idx
                    )));
                };
                values.push(std::mem::replace(value, Value::Null));
            }
        } else {
            for projection in &plan.projection {
                let Some(value) = source.get(projection.source_idx) else {
                    return Err(DbError::Internal(format!(
                        "row column index {} out of bounds",
                        projection.source_idx
                    )));
                };
                values.push(value.clone());
            }
        }
        out.push(Row::new(values));
    }
    crate::session::st_add_extra(4, crate::session::st_elapsed_pub(sc_proj));
    Ok((plan.output_schema.clone(), out))
}

fn compare_simple_rows_for_sort(a: &Row, b: &Row, keys: &[SimpleSortKey]) -> std::cmp::Ordering {
    for key in keys {
        let ordering = compare_values_for_sort(
            &a.values[key.source_idx],
            &b.values[key.source_idx],
            key.desc,
            key.nulls_first,
        );
        if ordering != std::cmp::Ordering::Equal {
            return ordering;
        }
    }
    std::cmp::Ordering::Equal
}
