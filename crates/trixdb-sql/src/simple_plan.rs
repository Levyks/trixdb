//! Conservative cached execution plans for simple single-table SELECTs.
//!
//! This is deliberately not a general prepared-plan cache. It handles the
//! dominant embedded OLTP shape—direct column projection over one base table
//! with ANDed column/bind comparisons—and falls back to the ordinary binder
//! and planner for every other query. Cached plans are keyed by catalog
//! generation, so DDL and interval-partition publication force recompilation.

use std::collections::HashMap;
use std::sync::Arc;

use sqlparser::ast::{
    BinaryOperator, Expr, GroupByExpr, OrderByKind, Query, Select, SelectFlavor, SelectItem,
    SetExpr, TableFactor, Value as AstValue,
};
use trixdb_core::{ColumnMeta, DataType, DbError, Row, Value};
use trixdb_storage::Transaction;

use crate::catalog::{Catalog, TableDef};
use crate::config::SessionConfig;
use crate::executor::compare_values_for_sort;
use crate::expr::BoundExpr;
use crate::ident::normalize_ident;
use crate::planner::{object_name_parts, resolve_schema_name};
use crate::rowstore::scan_table_rows_projected;

#[derive(Debug, Clone)]
pub(crate) struct SimpleSelectPlan {
    pub(crate) catalog_generation: u64,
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
    nulls_first: Option<bool>,
}

#[derive(Debug, Clone)]
enum SimpleOperand {
    Column { index: usize, data_type: DataType },
    Bind { index: usize, text: String },
}

/// Compile `query` into the conservative simple-select shape, or return `None`
/// so the caller uses the fully general planner. Compilation deliberately
/// rejects ambiguous constructs rather than duplicating all binder behavior.
pub(crate) fn compile_simple_select(
    query: &Query,
    catalog: &Catalog,
    config: &SessionConfig,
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

    let mut bind_positions = SimpleBindPositions::default();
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
            let left = simple_operand(left, &table, &qualifier, config, &mut bind_positions)?;
            let right = simple_operand(right, &table, &qualifier, config, &mut bind_positions)?;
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
            sort_keys.push(SimpleSortKey {
                source_idx,
                desc: order.options.asc == Some(false),
                nulls_first: order.options.nulls_first,
            });
        }
    }

    Some(SimpleSelectPlan {
        catalog_generation,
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

#[derive(Default)]
struct SimpleBindPositions {
    next_positional: usize,
    named_positions: HashMap<String, usize>,
}

impl SimpleBindPositions {
    /// Mirror `Binder::bind_value_for_placeholder`'s positional assignment
    /// without needing a value. Oracle-style `:1` remains an explicit numeric
    /// position; `$name`/`:name` are assigned in first-use order and repeated
    /// names reuse their slot.
    fn placeholder_index(&mut self, text: &str) -> Option<usize> {
        if text == "?" {
            let index = self.next_positional;
            self.next_positional += 1;
            return Some(index);
        }
        if let Some(number) = text.strip_prefix(':').and_then(|v| v.parse::<usize>().ok()) {
            return (number != 0).then_some(number - 1);
        }
        if text.starts_with(':') || text.starts_with('$') {
            if let Some(index) = self.named_positions.get(text) {
                return Some(*index);
            }
            let index = self.next_positional;
            self.next_positional += 1;
            self.named_positions.insert(text.to_string(), index);
            return Some(index);
        }
        None
    }
}

fn simple_operand(
    expr: &Expr,
    table: &TableDef,
    qualifier: &str,
    config: &SessionConfig,
    bind_positions: &mut SimpleBindPositions,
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
    let AstValue::Placeholder(text) = &value.value else {
        return None;
    };
    let index = bind_positions.placeholder_index(text)?;
    Some(SimpleOperand::Bind {
        index,
        text: text.clone(),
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
    catalog: &Catalog,
    config: &SessionConfig,
    binds: &[Value],
    instr: Option<&crate::controls::PlanInstrumentation>,
) -> Result<(Vec<ColumnMeta>, Vec<Row>), DbError> {
    if plan.catalog_generation != catalog.generation() {
        return Err(DbError::Internal(
            "stale simple SELECT plan reached execution".into(),
        ));
    }
    let predicate = instantiate_predicate(plan, binds, config)?;
    let partition_list = crate::rowstore::partitions_for_scan_controlled(
        txn,
        catalog,
        &plan.table,
        predicate.as_ref(),
        instr,
    )?;
    let rows = scan_table_rows_projected(
        txn,
        &plan.table,
        &partition_list,
        predicate.as_ref(),
        Some(&plan.needed_columns),
        instr,
    )?;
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
    for located in rows {
        let row = Row::new(located.values);
        if let Some(predicate) = &residual
            && predicate.eval(&row, None)?.truthy() != Some(true)
        {
            continue;
        }
        filtered.push(row);
    }
    if !plan.sort_keys.is_empty() {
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
