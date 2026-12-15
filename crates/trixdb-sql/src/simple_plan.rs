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
use crate::expr::{BoundExpr, Scope};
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
    is_count_star: bool,
    projection_unique: bool,
    predicate: Vec<SimpleComparison>,
    sort_keys: Vec<SimpleSortKey>,
    needed_columns: Vec<bool>,
    output_schema: Vec<ColumnMeta>,
    direct_point: Option<DirectPointSpec>,
}

#[derive(Debug, Clone)]
struct DirectPointSpec {
    target: DirectPointTarget,
    /// Indices into `SimpleSelectPlan::predicate` that still need in-memory
    /// checking after decoding the single row.
    residual_indices: Vec<usize>,
}

#[derive(Debug, Clone)]
enum DirectPointTarget {
    PrimaryKey {
        keys: Vec<(DataType, SimpleOperand)>,
    },
    UniqueIndex {
        index_id: u32,
        keys: Vec<(DataType, bool, SimpleOperand)>,
    },
}

#[derive(Debug, Clone)]
enum SimpleProjection {
    Column { source_idx: usize },
    Literal(Value),
    CountStar,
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
    OuterCol { index: usize },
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
    compile_simple_select_internal(query, catalog, config, layout, None, false)
}

/// Compile a scalar or EXISTS subquery into a bind-and-outer-row reusable plan
/// when it matches the conservative single-table shape.
pub(crate) fn compile_simple_subquery(
    query: &Query,
    catalog: &crate::catalog::CatalogState,
    config: &SessionConfig,
    layout: &crate::params::BindLayout,
    outer_scope: &Scope,
) -> Option<SimpleSelectPlan> {
    compile_simple_select_internal(query, catalog, config, layout, Some(outer_scope), true)
}

fn compile_simple_select_internal(
    query: &Query,
    catalog: &crate::catalog::CatalogState,
    config: &SessionConfig,
    layout: &crate::params::BindLayout,
    outer_scope: Option<&Scope>,
    allow_subquery_shapes: bool,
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
    let (object_schema, object) = catalog.resolve_object_name(&schema, &table_name);
    let table = catalog.table(&object_schema, &object)?;
    if catalog_generation != catalog.generation() {
        return None;
    }
    let qualifier = alias
        .as_ref()
        .map(|alias| normalize_ident(&alias.name, config.dialect))
        .unwrap_or_else(|| table_name.clone());

    let mut projection = Vec::new();
    let mut output_schema = Vec::new();
    let mut needed_columns = vec![false; table.columns.len()];
    let mut is_count_star = false;
    if allow_subquery_shapes
        && select.projection.len() == 1
        && let Some(count_meta) = match_count_star(&select.projection[0], config)
    {
        is_count_star = true;
        projection.push(SimpleProjection::CountStar);
        output_schema.push(count_meta);
    }
    if !is_count_star {
        for item in &select.projection {
            let (expr, output_name) = match item {
                SelectItem::UnnamedExpr(expr) => (
                    expr,
                    inferred_simple_column_name(expr, config).unwrap_or_else(|| "COL".to_string()),
                ),
                SelectItem::ExprWithAlias { expr, alias } => {
                    (expr, normalize_ident(alias, config.dialect))
                }
                _ => return None,
            };
            if let Some(source_idx) = column_reference(expr, &table, &qualifier, config) {
                if matches!(item, SelectItem::UnnamedExpr(_))
                    && inferred_simple_column_name(expr, config).is_none()
                {
                    return None;
                }
                // Read in the session zone by the full planner.
                if config.time_zone_minutes != 0
                    && matches!(
                        table.columns[source_idx].data_type,
                        DataType::TimestampLtz { .. }
                    )
                {
                    return None;
                }
                needed_columns[source_idx] = true;
                projection.push(SimpleProjection::Column { source_idx });
                output_schema.push(ColumnMeta::new(
                    output_name,
                    table.columns[source_idx].data_type.clone(),
                    true,
                ));
            } else if allow_subquery_shapes
                && let Expr::Value(val) = expr
                && let Some(lit) = literal_from_ast(val, config)
            {
                let dt = literal_data_type(&lit);
                projection.push(SimpleProjection::Literal(lit));
                output_schema.push(ColumnMeta::new(output_name, dt, true));
            } else {
                return None;
            }
        }
    }
    if projection.is_empty() {
        return None;
    }
    if is_count_star && query.order_by.is_some() {
        return None;
    }
    let mut seen_cols = std::collections::BTreeSet::new();
    let mut projection_unique = true;
    for proj in &projection {
        if let SimpleProjection::Column { source_idx } = proj
            && !seen_cols.insert(*source_idx)
        {
            projection_unique = false;
            break;
        }
    }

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
            let left = simple_operand(left, &table, &qualifier, config, layout, outer_scope)?;
            let right = simple_operand(right, &table, &qualifier, config, layout, outer_scope)?;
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
                    [output_index] => match projection[*output_index] {
                        SimpleProjection::Column { source_idx } => source_idx,
                        _ => return None,
                    },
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
    let direct_point = if !is_count_star
        && outer_scope.is_none()
        && sort_keys.is_empty()
        && table.partition.is_none()
        && !predicate.is_empty()
    {
        build_direct_point_spec(&table, &predicate)
    } else {
        None
    };

    Some(SimpleSelectPlan {
        catalog_generation,
        uniquely_bounded,
        table,
        projection,
        is_count_star,
        projection_unique,
        predicate,
        sort_keys,
        needed_columns,
        output_schema,
        direct_point,
    })
}

fn build_direct_point_spec(
    table: &TableDef,
    predicate: &[SimpleComparison],
) -> Option<DirectPointSpec> {
    let find_eq = |col_idx: usize| -> Option<(usize, SimpleOperand)> {
        predicate.iter().enumerate().find_map(|(pred_idx, cmp)| {
            if cmp.op != BinaryOperator::Eq {
                return None;
            }
            match (&cmp.left, &cmp.right) {
                (SimpleOperand::Column { index, .. }, other) if *index == col_idx => {
                    Some((pred_idx, other.clone()))
                }
                (other, SimpleOperand::Column { index, .. }) if *index == col_idx => {
                    Some((pred_idx, other.clone()))
                }
                _ => None,
            }
        })
    };

    if !table.primary_key.is_empty() {
        let mut keys = Vec::with_capacity(table.primary_key.len());
        let mut covered = Vec::with_capacity(table.primary_key.len());
        let mut ok = true;
        for &pk_col in &table.primary_key {
            if let Some((pred_idx, op)) = find_eq(pk_col) {
                keys.push((table.columns[pk_col].data_type.clone(), op));
                covered.push(pred_idx);
            } else {
                ok = false;
                break;
            }
        }
        if ok {
            let residual_indices = (0..predicate.len())
                .filter(|idx| !covered.contains(idx))
                .collect();
            return Some(DirectPointSpec {
                target: DirectPointTarget::PrimaryKey { keys },
                residual_indices,
            });
        }
    }

    for index in table.physical_indexes().filter(|idx| idx.unique) {
        let mut keys = Vec::with_capacity(index.columns.len());
        let mut covered = Vec::with_capacity(index.columns.len());
        let mut ok = true;
        for col in &index.columns {
            if let Some((pred_idx, op)) = find_eq(col.column_idx) {
                keys.push((
                    table.columns[col.column_idx].data_type.clone(),
                    col.desc,
                    op,
                ));
                covered.push(pred_idx);
            } else {
                ok = false;
                break;
            }
        }
        if ok {
            let residual_indices = (0..predicate.len())
                .filter(|idx| !covered.contains(idx))
                .collect();
            return Some(DirectPointSpec {
                target: DirectPointTarget::UniqueIndex {
                    index_id: index.id,
                    keys,
                },
                residual_indices,
            });
        }
    }

    None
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

fn match_count_star(item: &SelectItem, config: &SessionConfig) -> Option<ColumnMeta> {
    let (expr, output_name) = match item {
        SelectItem::UnnamedExpr(expr) => (expr, "COUNT(*)".to_string()),
        SelectItem::ExprWithAlias { expr, alias } => {
            (expr, normalize_ident(alias, config.dialect))
        }
        _ => return None,
    };
    let Expr::Function(func) = expr else {
        return None;
    };
    if func.filter.is_some() || func.over.is_some() || !func.within_group.is_empty() {
        return None;
    }
    let name = func.name.0.last()?.as_ident()?;
    if !name.value.eq_ignore_ascii_case("COUNT") {
        return None;
    }
    let sqlparser::ast::FunctionArguments::List(list) = &func.args else {
        return None;
    };
    if list.duplicate_treatment.is_some() || list.args.len() != 1 {
        return None;
    }
    match &list.args[0] {
        sqlparser::ast::FunctionArg::Unnamed(sqlparser::ast::FunctionArgExpr::Wildcard) => {
            Some(ColumnMeta::new(output_name, DataType::Int64, true))
        }
        _ => None,
    }
}

fn literal_from_ast(value: &sqlparser::ast::ValueWithSpan, config: &SessionConfig) -> Option<Value> {
    match &value.value {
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
        AstValue::Null => Some(Value::Null),
        AstValue::Boolean(b) => Some(Value::Bool(*b)),
        _ => None,
    }
}

fn literal_data_type(value: &Value) -> DataType {
    match value {
        Value::Null => DataType::Varchar { max_len: None },
        Value::Bool(_) => DataType::Bool,
        Value::Int64(_) => DataType::Int64,
        Value::Float64(_) => DataType::Float64,
        Value::Decimal(_) => DataType::Decimal {
            precision: None,
            scale: None,
        },
        Value::Varchar(_) => DataType::Varchar { max_len: None },
        Value::Timestamp(_) => DataType::timestamp(),
        Value::TimestampTz { .. } => DataType::TimestampTz { precision: 6 },
        Value::Time(_) => DataType::Time { precision: 6 },
        Value::IntervalYm(_) => DataType::IntervalYm { precision: 9 },
        Value::IntervalDs(_) => DataType::IntervalDs {
            day_precision: 9,
            fraction_precision: 6,
        },
        Value::Bytes(_) => DataType::Bytes,
    }
}

fn outer_column_reference(
    expr: &Expr,
    outer: &Scope,
    config: &SessionConfig,
) -> Option<usize> {
    let Expr::CompoundIdentifier(parts) = expr else {
        return None;
    };
    let normalized = parts
        .iter()
        .map(|part| normalize_ident(part, config.dialect))
        .collect::<Vec<_>>();
    let (qualifier, column) = match normalized.as_slice() {
        [qualifier, column] => (qualifier.as_str(), column.as_str()),
        [_, table_name, column] => (table_name.as_str(), column.as_str()),
        _ => return None,
    };
    outer.resolve(Some(qualifier), column).ok()
}

fn simple_operand(
    expr: &Expr,
    table: &TableDef,
    qualifier: &str,
    config: &SessionConfig,
    layout: &crate::params::BindLayout,
    outer_scope: Option<&Scope>,
) -> Option<SimpleOperand> {
    if let Some(index) = column_reference(expr, table, qualifier, config) {
        return Some(SimpleOperand::Column {
            index,
            data_type: table.columns[index].data_type.clone(),
        });
    }
    if let Expr::Value(value) = expr {
        // Literal operands compile as constants — the exact same conversions the
        // generic binder performs (D exactness: integer-or-decimal, never a
        // rounding parse; empty-string normalization per dialect).
        if let Some(lit) = literal_from_ast(value, config) {
            return Some(SimpleOperand::Literal(lit));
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
        return Some(SimpleOperand::Bind {
            index: occurrence.slot as usize,
            text: label,
        });
    }
    if let Some(outer) = outer_scope
        && let Some(index) = outer_column_reference(expr, outer, config)
    {
        return Some(SimpleOperand::OuterCol { index });
    }
    None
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
    outer_row: Option<&[Value]>,
    config: &SessionConfig,
) -> Result<BoundExpr, DbError> {
    match operand {
        SimpleOperand::Column { index, data_type } => Ok(BoundExpr::Column {
            index: *index,
            data_type: data_type.clone(),
        }),
        SimpleOperand::OuterCol { index } => {
            let value = outer_row
                .and_then(|values| values.get(*index))
                .cloned()
                .unwrap_or(Value::Null);
            let value = match value {
                Value::Varchar(s) if config.empty_string_as_null && s.is_empty() => Value::Null,
                other => other,
            };
            Ok(BoundExpr::Literal(value))
        }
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
    outer_row: Option<&[Value]>,
    config: &SessionConfig,
) -> Result<Option<BoundExpr>, DbError> {
    let mut predicate = None;
    for comparison in &plan.predicate {
        let comparison = BoundExpr::Binary {
            left: Box::new(operand_bound(&comparison.left, binds, outer_row, config)?),
            op: comparison.op.clone(),
            right: Box::new(operand_bound(&comparison.right, binds, outer_row, config)?),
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
    execute_simple_select_with_outer(
        plan,
        txn,
        None,
        catalog,
        config,
        binds,
        None,
        None,
        instr,
        cancel,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_simple_select_with_outer(
    plan: &SimpleSelectPlan,
    txn: &Transaction,
    frozen_override: Option<&trixdb_storage::FrozenReadView>,
    catalog: &crate::catalog::CatalogState,
    config: &SessionConfig,
    binds: &[Value],
    outer_row: Option<&[Value]>,
    row_limit: Option<usize>,
    instr: Option<&crate::controls::PlanInstrumentation>,
    cancel: &crate::cancel::Cancel,
) -> Result<(Vec<ColumnMeta>, Vec<Row>), DbError> {
    if plan.catalog_generation != catalog.generation() {
        return Err(DbError::Internal(
            "stale simple SELECT plan reached execution".into(),
        ));
    }
    if row_limit == Some(0) {
        return Ok((plan.output_schema.clone(), Vec::new()));
    }
    if let Some(direct) = &plan.direct_point
        && frozen_override.is_none()
        && !instr.is_some_and(|i| i.controls.force_base_scan)
        && let Some(fast) = try_execute_direct_point(plan, direct, txn, config, binds, instr)?
    {
        return Ok(fast);
    }
    let sc = crate::session::st_clock_pub();
    let predicate = instantiate_predicate(plan, binds, outer_row, config)?;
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
    let owned_frozen;
    let frozen = match frozen_override {
        Some(f) => f,
        None => {
            owned_frozen = trixdb_storage::FrozenReadView::capture(txn);
            &owned_frozen
        }
    };
    crate::session::st_add_extra(2, crate::session::st_elapsed_pub(sc));
    let sc = crate::session::st_clock_pub();
    let exact = predicate
        .as_ref()
        .is_some_and(|pred| crate::rowstore::scan_exactly_enforces(pred, &plan.table, instr));
    let all_false_needed;
    let needed = if plan.is_count_star && exact {
        all_false_needed = vec![false; plan.table.columns.len()];
        &all_false_needed
    } else {
        &plan.needed_columns
    };
    let rows = scan_table_rows_projected(
        frozen,
        &plan.table,
        &partition_list,
        predicate.as_ref(),
        Some(needed),
        instr,
        cancel,
    )?;
    crate::session::st_add_extra(3, crate::session::st_elapsed_pub(sc));
    let sc_proj = crate::session::st_clock_pub();
    // The residual filter may only be skipped when the scan actually
    // performed enforces the predicate exactly; `scan_exactly_enforces` is
    // the single decision point shared with the scan operator.
    let residual = if exact { None } else { predicate };

    if plan.is_count_star {
        let count = if let Some(predicate) = &residual {
            let mut matched = 0i64;
            let mut examined = 0u64;
            for located in rows {
                examined += 1;
                if examined.is_multiple_of(256) {
                    cancel.check()?;
                }
                let row = Row::new(located.values);
                if predicate.eval(&row, None)?.truthy() == Some(true) {
                    matched += 1;
                }
            }
            matched
        } else {
            rows.len() as i64
        };
        crate::session::st_add_extra(4, crate::session::st_elapsed_pub(sc_proj));
        return Ok((
            plan.output_schema.clone(),
            vec![Row::new(vec![Value::Int64(count)])],
        ));
    }

    let mut filtered = Vec::with_capacity(rows.len());
    let mut examined = 0u64;
    let mut charged = 0u64;
    let sorting = !plan.sort_keys.is_empty();
    let cap = if sorting { None } else { row_limit };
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
        if let Some(limit) = cap
            && filtered.len() >= limit
        {
            break;
        }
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
                match projection {
                    SimpleProjection::Column { source_idx } => {
                        let Some(value) = source.get_mut(*source_idx) else {
                            return Err(DbError::Internal(format!(
                                "row column index {} out of bounds",
                                source_idx
                            )));
                        };
                        values.push(std::mem::replace(value, Value::Null));
                    }
                    SimpleProjection::Literal(lit) => values.push(lit.clone()),
                    SimpleProjection::CountStar => unreachable!("handled above"),
                }
            }
        } else {
            for projection in &plan.projection {
                match projection {
                    SimpleProjection::Column { source_idx } => {
                        let Some(value) = source.get(*source_idx) else {
                            return Err(DbError::Internal(format!(
                                "row column index {} out of bounds",
                                source_idx
                            )));
                        };
                        values.push(value.clone());
                    }
                    SimpleProjection::Literal(lit) => values.push(lit.clone()),
                    SimpleProjection::CountStar => unreachable!("handled above"),
                }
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

fn eval_simple_operand_value<'a>(
    operand: &'a SimpleOperand,
    row_vals: Option<&'a [Value]>,
    binds: &'a [Value],
    config: &SessionConfig,
) -> Result<std::borrow::Cow<'a, Value>, DbError> {
    use std::borrow::Cow;
    match operand {
        SimpleOperand::Column { index, .. } => {
            let row = row_vals.ok_or_else(|| {
                DbError::Internal("column operand in point key lookup".into())
            })?;
            Ok(Cow::Borrowed(&row[*index]))
        }
        SimpleOperand::OuterCol { .. } => Err(DbError::Internal(
            "outer column operand in non-subquery direct lookup".into(),
        )),
        SimpleOperand::Literal(v) => Ok(Cow::Borrowed(v)),
        SimpleOperand::Bind { index, text } => {
            let Some(val) = binds.get(*index) else {
                return Err(DbError::TypeMismatch(format!(
                    "bind `{text}` requires value at index {index}, but only {} values were supplied",
                    binds.len()
                )));
            };
            match val {
                Value::Varchar(s) if config.empty_string_as_null && s.is_empty() => {
                    Ok(Cow::Owned(Value::Null))
                }
                other => Ok(Cow::Borrowed(other)),
            }
        }
    }
}

fn canonical_point_probe(ty: &DataType, val: &Value) -> Option<Value> {
    use trixdb_storage::key_codec;
    match (ty, val) {
        (_, Value::Null) => None,
        (DataType::Int64, Value::Int64(n)) => Some(Value::Int64(*n)),
        (DataType::Int64, Value::Decimal(d)) => d.to_i64().map(Value::Int64),
        (DataType::Decimal { .. } | DataType::Unsigned { .. }, Value::Int64(_)) => {
            key_codec::canonical_key_value(ty, val).ok()
        }
        (DataType::Decimal { .. } | DataType::Unsigned { .. }, Value::Decimal(_)) => {
            Some(val.clone())
        }
        (DataType::Varchar { .. } | DataType::Uuid | DataType::Enum { .. }, Value::Varchar(_)) => {
            Some(val.clone())
        }
        (DataType::Bool, Value::Bool(_)) => Some(val.clone()),
        (DataType::Float64, Value::Float64(f)) if f.is_finite() => Some(Value::Float64(*f)),
        (
            DataType::Timestamp { .. } | DataType::Date | DataType::DateOnly | DataType::TimestampLtz { .. },
            Value::Timestamp(_),
        ) => Some(val.clone()),
        (DataType::TimestampTz { .. }, Value::TimestampTz { .. }) => Some(val.clone()),
        (DataType::Time { .. }, Value::Time(_)) => Some(val.clone()),
        (DataType::IntervalYm { .. }, Value::IntervalYm(_)) => Some(val.clone()),
        (DataType::IntervalDs { .. }, Value::IntervalDs(_)) => Some(val.clone()),
        (DataType::Bytes, Value::Bytes(_)) => Some(val.clone()),
        _ => None,
    }
}

fn eval_simple_comparison_on_row(
    cmp: &SimpleComparison,
    row_vals: &[Value],
    binds: &[Value],
    config: &SessionConfig,
) -> Result<bool, DbError> {
    let left = eval_simple_operand_value(&cmp.left, Some(row_vals), binds, config)?;
    let right = eval_simple_operand_value(&cmp.right, Some(row_vals), binds, config)?;
    let Some(ord) = crate::expr::compare_sql_values(&left, &right)? else {
        return Ok(false);
    };
    Ok(match cmp.op {
        BinaryOperator::Eq => ord == std::cmp::Ordering::Equal,
        BinaryOperator::NotEq => ord != std::cmp::Ordering::Equal,
        BinaryOperator::Gt => ord == std::cmp::Ordering::Greater,
        BinaryOperator::GtEq => ord != std::cmp::Ordering::Less,
        BinaryOperator::Lt => ord == std::cmp::Ordering::Less,
        BinaryOperator::LtEq => ord != std::cmp::Ordering::Greater,
        _ => return Ok(false),
    })
}

type DirectQueryRows = (Vec<ColumnMeta>, Vec<Row>);

fn try_execute_direct_point(
    plan: &SimpleSelectPlan,
    direct: &DirectPointSpec,
    txn: &Transaction,
    config: &SessionConfig,
    binds: &[Value],
    instr: Option<&crate::controls::PlanInstrumentation>,
) -> Result<Option<DirectQueryRows>, DbError> {
    use trixdb_storage::key_codec;
    let row_key: Vec<u8> = match &direct.target {
        DirectPointTarget::PrimaryKey { keys } => {
            if let [(dt, op)] = keys.as_slice() {
                let raw = eval_simple_operand_value(op, None, binds, config)?;
                if raw.is_null() {
                    return Ok(Some((plan.output_schema.clone(), Vec::new())));
                }
                let Some(canon) = canonical_point_probe(dt, &raw) else {
                    return Ok(None);
                };
                key_codec::row_key(plan.table.id, std::slice::from_ref(&canon))
            } else {
                let mut pk_vals = Vec::with_capacity(keys.len());
                for (dt, op) in keys {
                    let raw = eval_simple_operand_value(op, None, binds, config)?;
                    if raw.is_null() {
                        return Ok(Some((plan.output_schema.clone(), Vec::new())));
                    }
                    let Some(canon) = canonical_point_probe(dt, &raw) else {
                        return Ok(None);
                    };
                    pk_vals.push(canon);
                }
                key_codec::row_key(plan.table.id, &pk_vals)
            }
        }
        DirectPointTarget::UniqueIndex { index_id, keys } => {
            let mut idx_vals = Vec::with_capacity(keys.len());
            let mut desc = Vec::with_capacity(keys.len());
            for (dt, is_desc, op) in keys {
                let raw = eval_simple_operand_value(op, None, binds, config)?;
                if raw.is_null() {
                    return Ok(Some((plan.output_schema.clone(), Vec::new())));
                }
                let Some(canon) = canonical_point_probe(dt, &raw) else {
                    return Ok(None);
                };
                idx_vals.push(canon);
                desc.push(*is_desc);
            }
            let mut start = key_codec::index_prefix(plan.table.id, *index_id);
            start.extend_from_slice(&key_codec::encode_composite_key(&idx_vals, &desc));
            let Some(end) = crate::catalog::prefix_successor(&start) else {
                return Ok(None);
            };
            let prefix_len = start.len();
            let mut found_row_key: Option<Vec<u8>> = None;
            let mut visitor = |k: &[u8], _v: &[u8]| -> Result<trixdb_storage::Visit, DbError> {
                if k.len() >= prefix_len {
                    let mut rk = key_codec::row_prefix(plan.table.id);
                    rk.extend_from_slice(&k[prefix_len..]);
                    found_row_key = Some(rk);
                }
                Ok(trixdb_storage::Visit::Stop)
            };
            txn.scan_visit(0, &start, &end, &mut visitor)?;
            let Some(rk) = found_row_key else {
                return Ok(Some((plan.output_schema.clone(), Vec::new())));
            };
            rk
        }
    };
    if let Some(instr) = instr {
        match &direct.target {
            DirectPointTarget::PrimaryKey { .. } => {
                instr.stats.count(&instr.stats.point_scans, 1);
            }
            DirectPointTarget::UniqueIndex { .. } => {
                instr.stats.count(&instr.stats.index_scans, 1);
                instr.stats.count(&instr.stats.scan_visit_calls, 1);
            }
        }
    }

    let Some(bytes) = txn.get(0, &row_key)? else {
        return Ok(Some((plan.output_schema.clone(), Vec::new())));
    };
    let needed = if instr.is_some_and(|i| i.controls.full_decode) {
        None
    } else {
        Some(plan.needed_columns.as_slice())
    };
    let mut row_vals = Vec::with_capacity(plan.table.columns.len());
    crate::rowstore::decode_scanned_row_into(&bytes, needed, instr, &mut row_vals)?;

    for &pred_idx in &direct.residual_indices {
        if !eval_simple_comparison_on_row(&plan.predicate[pred_idx], &row_vals, binds, config)? {
            return Ok(Some((plan.output_schema.clone(), Vec::new())));
        }
    }

    let mut out_vals = Vec::with_capacity(plan.projection.len());
    if plan.projection_unique {
        for proj in &plan.projection {
            match proj {
                SimpleProjection::Column { source_idx } => {
                    out_vals.push(std::mem::replace(&mut row_vals[*source_idx], Value::Null));
                }
                SimpleProjection::Literal(lit) => out_vals.push(lit.clone()),
                SimpleProjection::CountStar => return Ok(None),
            }
        }
    } else {
        for proj in &plan.projection {
            match proj {
                SimpleProjection::Column { source_idx } => {
                    out_vals.push(row_vals[*source_idx].clone());
                }
                SimpleProjection::Literal(lit) => out_vals.push(lit.clone()),
                SimpleProjection::CountStar => return Ok(None),
            }
        }
    }
    Ok(Some((plan.output_schema.clone(), vec![Row::new(out_vals)])))
}
