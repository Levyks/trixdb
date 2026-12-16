//! Conservative cached execution plans for simple single-table SELECTs.
//!
//! This is deliberately not a general prepared-plan cache. It handles the
//! dominant embedded OLTP shape—direct column projection over one base table
//! with ANDed column/bind comparisons—and falls back to the ordinary binder
//! and planner for every other query. Cached plans are keyed by catalog
//! generation, so DDL and interval-partition publication force recompilation.

use std::sync::Arc;

use sqlparser::ast::{
    BinaryOperator, Expr, GroupByExpr, LimitClause, OrderByKind, Query, Select, SelectFlavor,
    SelectItem, SetExpr, TableFactor, Value as AstValue,
};
use trixdb_core::domain::{CollationId, Comparison, ComparisonDomain};
use trixdb_core::{ColumnMeta, DataType, DbError, Domain, Row, Value};
use trixdb_ir::{
    BinaryOp, CompareOp, ExprId, ExprNode, ExprOp, ExprProps, OutputSlot, Plan, PlanProperties,
    Program, RangeProgram, Rel, RelId, SlotId,
};
use trixdb_executor::{IndexWalk, RangeBinding};
use trixdb_planner::{IndexRangeChoice, RangeConjunct, RangeOrder, choose_index_range};
use trixdb_storage::{FrozenReadView, KvSnapshot, Transaction, key_codec};

use crate::catalog::TableDef;
use crate::config::LanguageState;
use crate::controls::PlanInstrumentation;
use trixdb_executor::operators::{Executor, compare_values_for_sort};
use trixdb_ir::expr::BoundExpr;
use trixdb_ir::Scope;
use crate::ident::normalize_ident;
use crate::planner::{object_name_parts, resolve_schema_name};
use trixdb_executor::{RawEvalResult, partitions_for_scan, scan_table_rows};
use trixdb_planner::access::{choose_access, exactly_enforced, partition_bounds};

const MAX_MATERIALIZED_SIMPLE_LIMIT: usize = 1024;

pub(crate) enum FastSimpleOutput {
    Rows(Vec<ColumnMeta>, Vec<Row>),
    Stream(Box<dyn Executor>, Vec<ColumnMeta>),
}

#[derive(Clone, Copy)]
enum SimpleReadView<'a> {
    Txn(&'a Transaction),
    Snapshot(&'a dyn KvSnapshot),
}

#[derive(Debug, Clone)]
pub(crate) struct SimpleSelectPlan {
    pub(crate) catalog_generation: u64,
    /// True when the predicate equality-constrains every column of a unique
    /// key, capping the result at one row regardless of bind values. The
    /// materializing fast path may only fire then (E4) unless a small constant
    /// `row_limit` is proven with an ordered index scan; unbounded scans
    /// stream through [`trixdb_executor::IndexRangeExec`] or the generic pipeline.
    pub(crate) uniquely_bounded: bool,
    pub(crate) row_limit: Option<usize>,
    table: Arc<TableDef>,
    projection: Vec<SimpleProjection>,
    is_count_star: bool,
    projection_unique: bool,
    predicate: Vec<SimpleComparison>,
    sort_keys: Vec<SimpleSortKey>,
    needed_columns: Vec<bool>,
    proj_needed_columns: Vec<bool>,
    output_schema: Vec<ColumnMeta>,
    direct_point: Option<DirectPointSpec>,
    /// Compiled immutable program for `direct_point` (PkGet/UniqueGet guarded
    /// by non-null key checks). Compiled once with the plan and shared by
    /// every execution; execution supplies only bind values and read view.
    direct_program: Option<Arc<Program>>,
    direct_index_range: Option<DirectIndexRangeSpec>,
}

/// Compiled index access: the typed range program plus the SQL operands that
/// feed its bounds. Built once with the plan; executions only supply values.
#[derive(Debug, Clone)]
struct DirectIndexRangeSpec {
    range: RangeProgram,
    /// A bound `ExprId(n)` in `range` takes the value of `probes[n]`.
    probes: Vec<SimpleOperand>,
    residual_indices: Vec<usize>,
}

impl SimpleSelectPlan {
    /// True when this plan has a direct execution path (either point lookup
    /// or index-ordered range scan).
    pub(crate) fn has_direct_path(&self) -> bool {
        self.direct_point.is_some() || self.direct_index_range.is_some()
    }

    /// Column type of each bind slot this plan compares, when a comparison
    /// proves it. Used to check a typed NULL against the prepared parameter.
    pub(crate) fn bind_data_types(&self, arity: usize) -> Vec<Option<DataType>> {
        let mut types = vec![None; arity];
        let mut record = |ty: &DataType, op: &SimpleOperand| {
            if let SimpleOperand::Bind { index, .. } = op
                && let Some(slot) = types.get_mut(*index)
                && slot.is_none()
            {
                *slot = Some(ty.clone());
            }
        };
        for cmp in &self.predicate {
            match (&cmp.left, &cmp.right) {
                (SimpleOperand::Column { data_type, .. }, other)
                | (other, SimpleOperand::Column { data_type, .. }) => record(data_type, other),
                _ => {}
            }
        }
        types
    }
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
        keys: Vec<(DataType, Domain, SimpleOperand)>,
    },
    UniqueIndex {
        index_id: u32,
        keys: Vec<(DataType, Domain, bool, SimpleOperand)>,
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
    op: CompareOp,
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
    Column {
        index: usize,
        data_type: DataType,
        /// MySQL declaration (`year`, `float`, `tinyint`, …). Empty when the
        /// column has only its canonical [`DataType`].
        declared: String,
        /// The column's resolved domain, copied once at plan compile time.
        domain: Domain,
    },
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
        // `a = b` between two columns bounds neither; outer-row columns are
        // constants of one evaluation.
        let (column, other) = match (&comparison.left, &comparison.right) {
            (SimpleOperand::Column { index, .. }, other)
            | (other, SimpleOperand::Column { index, .. }) => (*index, other),
            _ => continue,
        };
        if comparison.op == CompareOp::Eq && !matches!(other, SimpleOperand::Column { .. }) {
            equality_columns.insert(column);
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
    config: &LanguageState,
    layout: &crate::params::BindLayout,
    engine_id: u64,
) -> Option<SimpleSelectPlan> {
    compile_simple_select_internal(query, catalog, config, layout, None, false, engine_id)
}

/// Compile a scalar or EXISTS subquery into a bind-and-outer-row reusable plan
/// when it matches the conservative single-table shape.
pub(crate) fn compile_simple_subquery(
    query: &Query,
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
    layout: &crate::params::BindLayout,
    outer_scope: &Scope,
) -> Option<SimpleSelectPlan> {
    compile_simple_select_internal(query, catalog, config, layout, Some(outer_scope), true, 0)
}

fn parse_constant_simple_limit(query: &Query) -> Option<Option<usize>> {
    fn lit_usize(expr: &Expr) -> Option<usize> {
        let Expr::Value(val) = expr else {
            return None;
        };
        let AstValue::Number(text, false) = &val.value else {
            return None;
        };
        text.parse::<usize>().ok()
    }
    if query.limit_clause.is_some() && query.fetch.is_some() {
        return None;
    }
    if let Some(limit_clause) = &query.limit_clause {
        let LimitClause::LimitOffset {
            limit: Some(limit_expr),
            offset: None,
            limit_by,
        } = limit_clause
        else {
            return None;
        };
        if !limit_by.is_empty() {
            return None;
        }
        return Some(Some(lit_usize(limit_expr)?));
    }
    if let Some(fetch) = &query.fetch {
        if fetch.with_ties || fetch.percent {
            return None;
        }
        let n = match &fetch.quantity {
            None => 1,
            Some(expr) => lit_usize(expr)?,
        };
        return Some(Some(n));
    }
    Some(None)
}

fn compile_simple_select_internal(
    query: &Query,
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
    layout: &crate::params::BindLayout,
    outer_scope: Option<&Scope>,
    allow_subquery_shapes: bool,
    engine_id: u64,
) -> Option<SimpleSelectPlan> {
    if query.with.is_some()
        || !query.locks.is_empty()
        || query.for_clause.is_some()
        || query.settings.is_some()
        || query.format_clause.is_some()
        || !query.pipe_operators.is_empty()
    {
        return None;
    }
    if allow_subquery_shapes && (query.limit_clause.is_some() || query.fetch.is_some()) {
        return None;
    }
    let row_limit = parse_constant_simple_limit(query)?;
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
    let mut proj_needed_columns = vec![false; table.columns.len()];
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
                proj_needed_columns[source_idx] = true;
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
            let op = match op {
                BinaryOperator::Eq => CompareOp::Eq,
                BinaryOperator::NotEq => CompareOp::NotEq,
                BinaryOperator::Gt => CompareOp::Gt,
                BinaryOperator::GtEq => CompareOp::GtEq,
                BinaryOperator::Lt => CompareOp::Lt,
                BinaryOperator::LtEq => CompareOp::LtEq,
                _ => return None,
            };
            let left = simple_operand(left, &table, &qualifier, config, layout, outer_scope)?;
            let right = simple_operand(right, &table, &qualifier, config, layout, outer_scope)?;
            for operand in [&left, &right] {
                if let SimpleOperand::Column { index, .. } = operand {
                    needed_columns[*index] = true;
                }
            }
            predicate.push(SimpleComparison {
                left,
                op,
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
    let direct_index_range = if !is_count_star
        && outer_scope.is_none()
        && table.partition.is_none()
        && direct_point.is_none()
    {
        build_direct_index_range_spec(&table, &predicate, &sort_keys, row_limit)
    } else {
        None
    };

    if row_limit.is_some() && !uniquely_bounded && direct_index_range.is_none() {
        return None;
    }

    let direct_program = direct_point.as_ref().and_then(|spec| {
        compile_direct_point_program(spec, table.as_ref(), catalog, config, engine_id)
    });

    Some(SimpleSelectPlan {
        catalog_generation,
        uniquely_bounded,
        row_limit,
        table,
        projection,
        is_count_star,
        projection_unique,
        predicate,
        sort_keys,
        needed_columns,
        proj_needed_columns,
        output_schema,
        direct_point,
        direct_program,
        direct_index_range,
    })
}

fn push_plan_expr(
    exprs: &mut Vec<ExprNode>,
    op: ExprOp,
    data_type: DataType,
    nullable: bool,
) -> ExprId {
    let id = ExprId(exprs.len() as u32);
    exprs.push(ExprNode {
        op,
        data_type,
        nullable,
        props: ExprProps::default(),
    });
    id
}

/// Compile the direct point access into one immutable physical program.
/// Key slots are `ExprOp::Bind(ordinal)`; execution supplies exactly the
/// canonicalized probe values as the per-call parameter slice, so no bind
/// value, cut or cursor is stored in the program.
fn compile_direct_point_program(
    spec: &DirectPointSpec,
    table: &TableDef,
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
    engine_id: u64,
) -> Option<Arc<Program>> {
    if table.partition.is_some() {
        return None;
    }
    let key_columns: Vec<usize> = match &spec.target {
        DirectPointTarget::PrimaryKey { keys } => {
            if keys.len() != table.primary_key.len() {
                return None;
            }
            table.primary_key.clone()
        }
        DirectPointTarget::UniqueIndex { index_id, keys } => {
            let index = table.indexes.iter().find(|index| {
                index.id == *index_id && index.unique && index.is_physical_secondary()
            })?;
            if keys.len() != index.columns.len() {
                return None;
            }
            index
                .columns
                .iter()
                .map(|column| column.column_idx)
                .collect()
        }
    };
    if key_columns.is_empty() {
        return None;
    }
    let mut exprs = Vec::new();
    let mut predicate: Option<ExprId> = None;
    for (ordinal, &column_index) in key_columns.iter().enumerate() {
        let column = &table.columns[column_index];
        let input = push_plan_expr(
            &mut exprs,
            ExprOp::Input(SlotId(column_index as u32)),
            column.data_type.clone(),
            column.nullable,
        );
        let probe = push_plan_expr(
            &mut exprs,
            ExprOp::Bind(ordinal),
            column.data_type.clone(),
            true,
        );
        let comparison = push_plan_expr(
            &mut exprs,
            ExprOp::Compare {
                op: CompareOp::Eq,
                cmp: Comparison {
                    domain: ComparisonDomain::ExactNumeric,
                    collation: CollationId::Binary,
                    nulls_first: false,
                },
                left: input,
                right: probe,
            },
            DataType::Bool,
            true,
        );
        predicate = Some(match predicate {
            None => comparison,
            Some(previous) => push_plan_expr(
                &mut exprs,
                ExprOp::Binary {
                    op: BinaryOp::And,
                    left: previous,
                    right: comparison,
                },
                DataType::Bool,
                true,
            ),
        });
    }
    let output_slots: Vec<SlotId> = (0..table.columns.len())
        .map(|index| SlotId(index as u32))
        .collect();
    let schema: Vec<OutputSlot> = table
        .columns
        .iter()
        .enumerate()
        .map(|(index, column)| OutputSlot {
            slot: SlotId(index as u32),
            name: column.name.clone(),
            data_type: column.data_type.clone(),
            domain: column.domain.clone(),
            nullable: column.nullable,
            hidden: false,
        })
        .collect();
    let plan = Plan {
        nodes: vec![Rel::Scan {
            table_id: table.id,
            output_slots,
            predicate,
        }]
        .into_boxed_slice(),
        exprs: exprs.into_boxed_slice(),
        root: RelId(0),
        schema: Arc::from(schema),
        properties: PlanProperties {
            read_only: true,
            ..PlanProperties::default()
        },
    };
    let validity = crate::program_exec::validity_for(engine_id, config, catalog);
    let optimized = trixdb_planner::optimize_plan(plan).ok()?;
    let program = trixdb_planner::lower_plan(
        &optimized,
        catalog,
        validity,
        &crate::controls::PlanControls::default(),
    )
    .ok()?;
    Some(Arc::new(program))
}

/// A `column <op> constant-or-bind` comparison with the column on the left.
fn column_probe(comparison: &SimpleComparison) -> Option<(usize, CompareOp, &SimpleOperand)> {
    let (column, op, probe) = match (&comparison.left, &comparison.right) {
        (SimpleOperand::Column { index, .. }, probe) => (*index, comparison.op, probe),
        (probe, SimpleOperand::Column { index, .. }) => (*index, comparison.op.flip(), probe),
        _ => return None,
    };
    match probe {
        SimpleOperand::Bind { .. } | SimpleOperand::Literal(_) => Some((column, op, probe)),
        SimpleOperand::Column { .. } | SimpleOperand::OuterCol { .. } => None,
    }
}

fn build_direct_index_range_spec(
    table: &TableDef,
    predicate: &[SimpleComparison],
    sort_keys: &[SimpleSortKey],
    row_limit: Option<usize>,
) -> Option<DirectIndexRangeSpec> {
    let order = match sort_keys {
        [] => None,
        [key] => Some(RangeOrder {
            column: key.source_idx,
            desc: key.desc,
            nulls_first: key.nulls_first,
        }),
        _ => return None,
    };
    // The planner addresses probes by conjunct ordinal until the chosen
    // bounds are renumbered into dense slots below.
    let conjuncts: Vec<RangeConjunct> = predicate
        .iter()
        .enumerate()
        .filter_map(|(ordinal, comparison)| {
            let (column, op, _) = column_probe(comparison)?;
            Some(RangeConjunct {
                ordinal,
                column,
                op,
                probe: ExprId(ordinal as u32),
            })
        })
        .collect();
    let IndexRangeChoice { mut range, covered } =
        choose_index_range(table, &conjuncts, order, row_limit.is_some())?;

    let mut probes = Vec::new();
    let mut slot = |expr: &mut ExprId| -> Option<()> {
        let (_, _, probe) = column_probe(predicate.get(expr.0 as usize)?)?;
        *expr = ExprId(probes.len() as u32);
        probes.push(probe.clone());
        Some(())
    };
    if let Some(eq) = range.eq.as_mut() {
        slot(eq)?;
    }
    if let Some(lower) = range.lower.as_mut() {
        slot(&mut lower.expr)?;
    }
    if let Some(upper) = range.upper.as_mut() {
        slot(&mut upper.expr)?;
    }
    let residual_indices = (0..predicate.len())
        .filter(|index| covered[0] != Some(*index) && covered[1] != Some(*index))
        .collect();
    Some(DirectIndexRangeSpec {
        range,
        probes,
        residual_indices,
    })
}

fn build_direct_point_spec(
    table: &TableDef,
    predicate: &[SimpleComparison],
) -> Option<DirectPointSpec> {
    let find_eq = |col_idx: usize| -> Option<(usize, SimpleOperand)> {
        predicate.iter().enumerate().find_map(|(pred_idx, cmp)| {
            let (column, op, probe) = column_probe(cmp)?;
            (column == col_idx && op == CompareOp::Eq).then(|| (pred_idx, probe.clone()))
        })
    };

    if !table.primary_key.is_empty() {
        let mut keys = Vec::with_capacity(table.primary_key.len());
        let mut covered = Vec::with_capacity(table.primary_key.len());
        let mut ok = true;
        for &pk_col in &table.primary_key {
            if let Some((pred_idx, op)) = find_eq(pk_col) {
                keys.push((
                    table.columns[pk_col].data_type.clone(),
                    table.columns[pk_col].domain.clone(),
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
                    table.columns[col.column_idx].domain.clone(),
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

fn inferred_simple_column_name(expr: &Expr, config: &LanguageState) -> Option<String> {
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
    config: &LanguageState,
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

fn match_count_star(item: &SelectItem, config: &LanguageState) -> Option<ColumnMeta> {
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

fn literal_from_ast(value: &sqlparser::ast::ValueWithSpan, config: &LanguageState) -> Option<Value> {
    match &value.value {
        AstValue::Number(text, _) => {
            if !text.contains(['.', 'e', 'E']) {
                if let Ok(v) = text.parse::<i64>() {
                    Some(Value::Int64(v))
                } else {
                    trixdb_core::numeric::parse_exact_decimal(text).ok().map(Value::Decimal)
                }
            } else {
                trixdb_core::numeric::parse_exact_decimal(text).ok().map(Value::Decimal)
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
    config: &LanguageState,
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
    config: &LanguageState,
    layout: &crate::params::BindLayout,
    outer_scope: Option<&Scope>,
) -> Option<SimpleOperand> {
    if let Some(index) = column_reference(expr, table, qualifier, config) {
        return Some(SimpleOperand::Column {
            index,
            data_type: table.columns[index].data_type.clone(),
            declared: table.columns[index].declared.clone(),
            domain: table.columns[index].domain.clone(),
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
    config: &LanguageState,
) -> Result<BoundExpr, DbError> {
    match operand {
        SimpleOperand::Column {
            index,
            data_type,
            declared,
            ..
        } => Ok(BoundExpr::Column {
            index: *index,
            data_type: data_type.clone(),
            declared: declared.clone(),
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
    config: &LanguageState,
) -> Result<Option<BoundExpr>, DbError> {
    let mut predicate = None;
    for comparison in &plan.predicate {
        let comparison = BoundExpr::Binary {
            left: Box::new(operand_bound(&comparison.left, binds, outer_row, config)?),
            op: comparison.op.into(),
            right: Box::new(operand_bound(&comparison.right, binds, outer_row, config)?),
        };
        predicate = Some(match predicate {
            None => comparison,
            Some(existing) => BoundExpr::Binary {
                left: Box::new(existing),
                op: BinaryOp::And,
                right: Box::new(comparison),
            },
        });
    }
    Ok(predicate)
}

/// Execute a cached simple plan against the caller's current MVCC transaction.
/// The access path is chosen from the instantiated bounds on every execution,
/// so changing bind values can choose point/range/index/full-scan access exactly
/// as the ordinary planner does.
pub(crate) fn execute_simple_select(
    plan: &SimpleSelectPlan,
    txn: &Transaction,
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
    binds: &[Value],
    instr: Option<&crate::controls::PlanInstrumentation>,
    cancel: &trixdb_core::cancel::Cancel,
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
    config: &LanguageState,
    binds: &[Value],
    outer_row: Option<&[Value]>,
    row_limit: Option<usize>,
    instr: Option<&crate::controls::PlanInstrumentation>,
    cancel: &trixdb_core::cancel::Cancel,
) -> Result<(Vec<ColumnMeta>, Vec<Row>), DbError> {
    if plan.catalog_generation != catalog.generation() {
        return Err(DbError::Internal(
            "stale simple SELECT plan reached execution".into(),
        ));
    }
    let effective_limit = match (plan.row_limit, row_limit) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    if effective_limit == Some(0) {
        return Ok((plan.output_schema.clone(), Vec::new()));
    }
    if let Some(direct) = &plan.direct_point
        && frozen_override.is_none()
        && !instr.is_some_and(|i| i.controls.force_base_scan)
        && let Some(fast) = try_execute_direct_point(
            plan,
            direct,
            SimpleReadView::Txn(txn),
            catalog,
            config,
            binds,
            instr,
            cancel,
        )?
    {
        return Ok(fast);
    }
    let predicate = instantiate_predicate(plan, binds, outer_row, config)?;
    let partition_list = partitions_for_scan(
        txn,
        catalog,
        &plan.table,
        &partition_bounds(&plan.table, predicate.as_ref()),
        instr,
    )?;
    let owned_frozen;
    let frozen = match frozen_override {
        Some(f) => f,
        None => {
            owned_frozen = trixdb_storage::FrozenReadView::capture(txn);
            &owned_frozen
        }
    };
    let force_base = instr.is_some_and(|instr| instr.controls.force_base_scan);
    let exact = predicate
        .as_ref()
        .is_some_and(|pred| exactly_enforced(pred, &plan.table, force_base));
    let all_false_needed;
    let needed = if plan.is_count_star && exact {
        all_false_needed = vec![false; plan.table.columns.len()];
        &all_false_needed
    } else {
        &plan.needed_columns
    };
    let rows = scan_table_rows(
        frozen,
        &plan.table,
        &partition_list,
        &choose_access(&plan.table, predicate.as_ref(), force_base),
        Some(needed),
        instr,
        cancel,
    )?;
    // The residual filter may only be skipped when the chosen access enforces
    // the predicate exactly.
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
                if predicate.eval(&row)?.truthy() == Some(true) {
                    matched += 1;
                }
            }
            matched
        } else {
            rows.len() as i64
        };
        return Ok((
            plan.output_schema.clone(),
            vec![Row::new(vec![Value::Int64(count)])],
        ));
    }

    let mut filtered = Vec::with_capacity(rows.len());
    let mut examined = 0u64;
    let mut charged = 0u64;
    let sorting = !plan.sort_keys.is_empty();
    let cap = if sorting { None } else { effective_limit };
    for located in rows {
        examined += 1;
        if examined.is_multiple_of(256) {
            cancel.check()?;
        }
        let row = Row::new(located.values);
        if let Some(predicate) = &residual
            && predicate.eval(&row)?.truthy() != Some(true)
        {
            continue;
        }
        // Rows that survive the filter and then sort are the blocking
        // workspace; charge them against the operator budget exactly as the
        // generic sort executor would.
        if sorting {
            charged += trixdb_executor::operators::estimate_row_bytes(&row);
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
        if let Some(limit) = effective_limit
            && filtered.len() > limit
        {
            filtered.truncate(limit);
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
    config: &LanguageState,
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

/// Rewrite a comparison operand the way assignment to the column would (two-
/// digit YEAR, `TRUE` against `TINYINT(1)`) for columns with a declaration.
fn align_declared<'a>(
    domain: &Domain,
    declared: &str,
    value: std::borrow::Cow<'a, Value>,
) -> std::borrow::Cow<'a, Value> {
    use std::borrow::Cow;
    if declared.is_empty() || value.as_ref().is_null() {
        return value;
    }
    match domain.normalize_input("", value.as_ref().clone()) {
        Ok(next) => Cow::Owned(next),
        Err(_) => value,
    }
}

fn eval_simple_comparison_on_row(
    cmp: &SimpleComparison,
    row_vals: &[Value],
    binds: &[Value],
    config: &LanguageState,
) -> Result<bool, DbError> {
    let mut left = eval_simple_operand_value(&cmp.left, Some(row_vals), binds, config)?;
    let mut right = eval_simple_operand_value(&cmp.right, Some(row_vals), binds, config)?;
    match (&cmp.left, &cmp.right) {
        (SimpleOperand::Column { domain, declared, .. }, _) => {
            right = align_declared(domain, declared, right);
        }
        (_, SimpleOperand::Column { domain, declared, .. }) => {
            left = align_declared(domain, declared, left);
        }
        _ => {}
    }
    let Some(ord) = trixdb_ir::expr::compare_sql_values(&left, &right)? else {
        return Ok(false);
    };
    Ok(cmp.op.holds(ord))
}

type DirectQueryRows = (Vec<ColumnMeta>, Vec<Row>);

#[inline]
fn eval_simple_cmp_raw(
    raw: &key_codec::RawV2Row<'_>,
    cmp: &SimpleComparison,
    binds: &[Value],
    config: &LanguageState,
) -> Result<RawEvalResult, DbError> {
    use key_codec::RawCol;
    let (col_idx, col_ty, domain, declared, raw_op, other) = match (&cmp.left, &cmp.right) {
        (SimpleOperand::Column { index, data_type, declared, domain }, other) => {
            (*index, data_type, domain, declared.as_str(), cmp.op, other)
        }
        (other, SimpleOperand::Column { index, data_type, declared, domain }) => {
            (*index, data_type, domain, declared.as_str(), cmp.op.flip(), other)
        }
        _ => return Ok(RawEvalResult::Fallback),
    };
    if matches!(other, SimpleOperand::Column { .. } | SimpleOperand::OuterCol { .. }) {
        return Ok(RawEvalResult::Fallback);
    }
    let rhs = align_declared(
        domain,
        declared,
        eval_simple_operand_value(other, None, binds, config)?,
    );
    if rhs.is_null() {
        return Ok(RawEvalResult::Reject);
    }
    match (col_ty, rhs.as_ref()) {
        (DataType::Int64, Value::Int64(r)) => match raw.col_i64(col_idx)? {
            RawCol::Null => Ok(RawEvalResult::Reject),
            RawCol::Value(v) => Ok(if raw_op.holds(v.cmp(r)) {
                RawEvalResult::Accept
            } else {
                RawEvalResult::Reject
            }),
            RawCol::Fallback => Ok(RawEvalResult::Fallback),
        },
        (DataType::Timestamp { .. } | DataType::Date, Value::Timestamp(r)) => {
            match raw.col_timestamp(col_idx)? {
                RawCol::Null => Ok(RawEvalResult::Reject),
                RawCol::Value(v) => Ok(if raw_op.holds(v.cmp(r)) {
                    RawEvalResult::Accept
                } else {
                    RawEvalResult::Reject
                }),
                RawCol::Fallback => Ok(RawEvalResult::Fallback),
            }
        }
        (DataType::Varchar { .. }, Value::Varchar(r)) => match raw.col_str(col_idx)? {
            RawCol::Null => Ok(RawEvalResult::Reject),
            RawCol::Value(v) => Ok(if raw_op.holds(v.cmp(r.as_str())) {
                RawEvalResult::Accept
            } else {
                RawEvalResult::Reject
            }),
            RawCol::Fallback => Ok(RawEvalResult::Fallback),
        },
        (DataType::Bool, Value::Bool(r)) => match raw.col_bool(col_idx)? {
            RawCol::Null => Ok(RawEvalResult::Reject),
            RawCol::Value(v) => Ok(if raw_op.holds(v.cmp(r)) {
                RawEvalResult::Accept
            } else {
                RawEvalResult::Reject
            }),
            RawCol::Fallback => Ok(RawEvalResult::Fallback),
        },
        (DataType::Float64, Value::Float64(r)) if r.is_finite() => match raw.col_f64(col_idx)? {
            RawCol::Null => Ok(RawEvalResult::Reject),
            RawCol::Value(v) => Ok(match v.partial_cmp(r) {
                Some(ord) if raw_op.holds(ord) => RawEvalResult::Accept,
                Some(_) => RawEvalResult::Reject,
                None => RawEvalResult::Fallback,
            }),
            RawCol::Fallback => Ok(RawEvalResult::Fallback),
        },
        _ => Ok(RawEvalResult::Fallback),
    }
}

#[inline]
fn eval_residual_and_decode(
    bytes: &[u8],
    plan: &SimpleSelectPlan,
    residual_indices: &[usize],
    binds: &[Value],
    config: &LanguageState,
    instr: Option<&PlanInstrumentation>,
    row_vals: &mut Vec<Value>,
) -> Result<bool, DbError> {
    let full_decode = instr.is_some_and(|i| i.controls.full_decode);
    if !full_decode && let Some(raw_row) = key_codec::RawV2Row::parse(bytes)? {
        let mut fallback = false;
        for &pred_idx in residual_indices {
            match eval_simple_cmp_raw(&raw_row, &plan.predicate[pred_idx], binds, config)? {
                RawEvalResult::Reject => {
                    if let Some(instr) = instr {
                        instr.stats.count(&instr.stats.projected_row_decodes, 1);
                    }
                    return Ok(false);
                }
                RawEvalResult::Accept => {}
                RawEvalResult::Fallback => {
                    fallback = true;
                    break;
                }
            }
        }
        if !fallback {
            if let Some(instr) = instr {
                instr.stats.count(&instr.stats.projected_row_decodes, 1);
            }
            raw_row.decode_into(Some(plan.proj_needed_columns.as_slice()), row_vals)?;
            #[cfg(feature = "test-support")]
            if instr.is_some_and(|i| i.controls.poison_decode) {
                for (value, is_needed) in row_vals
                    .iter_mut()
                    .zip(plan.proj_needed_columns.iter().copied())
                {
                    if !is_needed {
                        *value = Value::Bytes(crate::rowstore::OMITTED_SLOT_POISON.to_vec());
                    }
                }
            }
            return Ok(true);
        }
    }

    let needed = if full_decode {
        None
    } else if residual_indices.is_empty() {
        Some(plan.proj_needed_columns.as_slice())
    } else {
        Some(plan.needed_columns.as_slice())
    };
    crate::rowstore::decode_scanned_row_into(bytes, needed, instr, row_vals)?;
    for &pred_idx in residual_indices {
        if !eval_simple_comparison_on_row(&plan.predicate[pred_idx], row_vals, binds, config)? {
            return Ok(false);
        }
    }
    Ok(true)
}

#[inline]
fn project_row_vals(plan: &SimpleSelectPlan, row_vals: &mut [Value]) -> Result<Row, DbError> {
    let mut out_vals = Vec::with_capacity(plan.projection.len());
    if plan.projection_unique {
        for proj in &plan.projection {
            match proj {
                SimpleProjection::Column { source_idx } => {
                    out_vals.push(std::mem::replace(&mut row_vals[*source_idx], Value::Null));
                }
                SimpleProjection::Literal(lit) => out_vals.push(lit.clone()),
                SimpleProjection::CountStar => {
                    return Err(DbError::Internal("unexpected COUNT(*) in row projection".into()));
                }
            }
        }
    } else {
        for proj in &plan.projection {
            match proj {
                SimpleProjection::Column { source_idx } => {
                    out_vals.push(row_vals[*source_idx].clone());
                }
                SimpleProjection::Literal(lit) => out_vals.push(lit.clone()),
                SimpleProjection::CountStar => {
                    return Err(DbError::Internal("unexpected COUNT(*) in row projection".into()));
                }
            }
        }
    }
    Ok(Row::new(out_vals))
}

/// SQL side of the index range operator: selective decode, typed residual
/// comparisons and projection of one base row.
struct SimpleRowDecoder<P, C> {
    plan: P,
    config: C,
    binds: Vec<Value>,
    instr: Option<Arc<PlanInstrumentation>>,
    row_vals: Vec<Value>,
}

impl<P, C> trixdb_executor::RowDecoder for SimpleRowDecoder<P, C>
where
    P: std::ops::Deref<Target = SimpleSelectPlan> + Send,
    C: std::borrow::Borrow<LanguageState> + Send,
{
    fn decode(&mut self, bytes: &[u8]) -> Result<Option<Row>, DbError> {
        let plan: &SimpleSelectPlan = &self.plan;
        let Some(spec) = plan.direct_index_range.as_ref() else {
            return Err(DbError::Internal(
                "index range decoder on a plan without a range".into(),
            ));
        };
        if !eval_residual_and_decode(
            bytes,
            plan,
            &spec.residual_indices,
            &self.binds,
            self.config.borrow(),
            self.instr.as_deref(),
            &mut self.row_vals,
        )? {
            return Ok(None);
        }
        project_row_vals(plan, &mut self.row_vals).map(Some)
    }

    fn batch_started(&mut self) {
        if let Some(instr) = &self.instr {
            instr.stats.count(&instr.stats.index_scans, 1);
            instr.stats.count(&instr.stats.scan_visit_calls, 1);
        }
    }
}

/// Fast execution path on a read-only `KvSnapshot` (used by autocommit single-statement SELECTs)
/// or any `SimpleSelectPlan` supporting direct point or index-range execution.
#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_fast_snapshot(
    plan: &Arc<SimpleSelectPlan>,
    snapshot: &Arc<dyn KvSnapshot>,
    snapshot_seq: u64,
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
    binds: &[Value],
    instr: Option<&Arc<PlanInstrumentation>>,
    cancel: &trixdb_core::cancel::Cancel,
) -> Result<Option<FastSimpleOutput>, DbError> {
    if plan.catalog_generation != catalog.generation() {
        return Ok(None);
    }
    let instr_ref = instr.map(|i| i.as_ref());
    if instr_ref.is_some_and(|i| i.controls.force_base_scan || i.controls.generic_only) {
        return Ok(None);
    }
    if plan.row_limit == Some(0) {
        return Ok(Some(FastSimpleOutput::Rows(
            plan.output_schema.clone(),
            Vec::new(),
        )));
    }
    if let Some(direct) = &plan.direct_point
        && let Some((schema, rows)) = try_execute_direct_point(
            plan,
            direct,
            SimpleReadView::Snapshot(snapshot.as_ref()),
            catalog,
            config,
            binds,
            instr_ref,
            cancel,
        )?
    {
        return Ok(Some(FastSimpleOutput::Rows(schema, rows)));
    }
    if let Some(spec) = &plan.direct_index_range {
        return try_execute_direct_index_range(
            plan,
            spec,
            SimpleReadView::Snapshot(snapshot.as_ref()),
            || Arc::new(FrozenReadView::from_snapshot(Arc::clone(snapshot), snapshot_seq)),
            config,
            binds,
            instr,
            cancel,
        );
    }
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_fast_txn(
    plan: &Arc<SimpleSelectPlan>,
    txn: &Transaction,
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
    binds: &[Value],
    instr: Option<&Arc<PlanInstrumentation>>,
    cancel: &trixdb_core::cancel::Cancel,
) -> Result<Option<FastSimpleOutput>, DbError> {
    if plan.catalog_generation != catalog.generation() {
        return Ok(None);
    }
    let instr_ref = instr.map(|i| i.as_ref());
    if instr_ref.is_some_and(|i| i.controls.force_base_scan || i.controls.generic_only) {
        return Ok(None);
    }
    if plan.row_limit == Some(0) {
        return Ok(Some(FastSimpleOutput::Rows(
            plan.output_schema.clone(),
            Vec::new(),
        )));
    }
    if let Some(direct) = &plan.direct_point
        && let Some((schema, rows)) = try_execute_direct_point(
            plan,
            direct,
            SimpleReadView::Txn(txn),
            catalog,
            config,
            binds,
            instr_ref,
            cancel,
        )?
    {
        return Ok(Some(FastSimpleOutput::Rows(schema, rows)));
    }
    if let Some(spec) = &plan.direct_index_range {
        return try_execute_direct_index_range(
            plan,
            spec,
            SimpleReadView::Txn(txn),
            || Arc::new(FrozenReadView::capture(txn)),
            config,
            binds,
            instr,
            cancel,
        );
    }
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
fn try_execute_direct_index_range(
    plan: &Arc<SimpleSelectPlan>,
    spec: &DirectIndexRangeSpec,
    view: SimpleReadView<'_>,
    make_frozen: impl FnOnce() -> Arc<FrozenReadView>,
    config: &LanguageState,
    binds: &[Value],
    instr: Option<&Arc<PlanInstrumentation>>,
    cancel: &trixdb_core::cancel::Cancel,
) -> Result<Option<FastSimpleOutput>, DbError> {
    let binding = IndexWalk::bind(&spec.range, &plan.table, &mut |slot| {
        let operand = spec.probes.get(slot.0 as usize).ok_or_else(|| {
            DbError::Internal(format!("index range bound {} has no operand", slot.0))
        })?;
        eval_simple_operand_value(operand, None, binds, config).map(|value| value.into_owned())
    })?;
    let mut walk = match binding {
        RangeBinding::Empty => {
            return Ok(Some(FastSimpleOutput::Rows(
                plan.output_schema.clone(),
                Vec::new(),
            )));
        }
        RangeBinding::Unrepresentable => {
            if let Some(instr) = instr {
                instr.stats.count(&instr.stats.program_fallbacks, 1);
            }
            return Ok(None);
        }
        RangeBinding::Walk(walk) => walk,
    };
    if let Some(instr) = instr {
        instr.stats.count(&instr.stats.program_executions, 1);
    }

    if let Some(limit) = plan.row_limit
        && limit <= MAX_MATERIALIZED_SIMPLE_LIMIT
    {
        let mut decoder = SimpleRowDecoder {
            plan: plan.as_ref(),
            config,
            binds: binds.to_vec(),
            instr: instr.cloned(),
            row_vals: Vec::with_capacity(plan.table.columns.len()),
        };
        let rows = trixdb_executor::collect_index_range(
            &mut walk,
            point_read(view),
            cancel,
            limit,
            &mut decoder,
        )?;
        return Ok(Some(FastSimpleOutput::Rows(plan.output_schema.clone(), rows)));
    }

    // Unbounded result count (or huge LIMIT): stream lazily via Executor so
    // cancellation, memory budget, and O(batch) first fetch hold (E4).
    if plan.row_limit.is_some() {
        return Ok(None);
    }
    let decoder = SimpleRowDecoder {
        plan: Arc::clone(plan),
        config: config.clone(),
        binds: binds.to_vec(),
        instr: instr.cloned(),
        row_vals: Vec::with_capacity(plan.table.columns.len()),
    };
    let exec = trixdb_executor::IndexRangeExec::new(
        make_frozen(),
        walk,
        decoder,
        plan.output_schema.clone(),
        cancel.clone(),
    );
    Ok(Some(FastSimpleOutput::Stream(
        Box::new(exec),
        plan.output_schema.clone(),
    )))
}

fn point_read<'a>(view: SimpleReadView<'a>) -> trixdb_executor::PointRead<'a> {
    match view {
        SimpleReadView::Txn(txn) => trixdb_executor::PointRead::Txn(txn),
        SimpleReadView::Snapshot(snapshot) => trixdb_executor::PointRead::Snapshot(snapshot),
    }
}

fn try_execute_direct_point(
    plan: &SimpleSelectPlan,
    direct: &DirectPointSpec,
    view: SimpleReadView<'_>,
    catalog: &crate::catalog::CatalogState,
    config: &LanguageState,
    binds: &[Value],
    instr: Option<&PlanInstrumentation>,
    cancel: &trixdb_core::cancel::Cancel,
) -> Result<Option<DirectQueryRows>, DbError> {
    let params: Vec<Value> = match &direct.target {
        DirectPointTarget::PrimaryKey { keys } => {
            let mut pk_vals = Vec::with_capacity(keys.len());
            for (dt, domain, op) in keys {
                let raw = eval_simple_operand_value(op, None, binds, config)?;
                if raw.is_null() {
                    return Ok(Some((plan.output_schema.clone(), Vec::new())));
                }
                let Some(canon) = trixdb_core::probe_domain_key(dt, domain, &raw) else {
                    return Ok(None);
                };
                pk_vals.push(canon);
            }
            if let Some(instr) = instr {
                instr.stats.count(&instr.stats.point_scans, 1);
            }
            pk_vals
        }
        DirectPointTarget::UniqueIndex { keys, .. } => {
            let mut key_vals = Vec::with_capacity(keys.len());
            for (dt, domain, _is_desc, op) in keys {
                let raw = eval_simple_operand_value(op, None, binds, config)?;
                if raw.is_null() {
                    return Ok(Some((plan.output_schema.clone(), Vec::new())));
                }
                let Some(canon) = trixdb_core::probe_domain_key(dt, domain, &raw) else {
                    return Ok(None);
                };
                key_vals.push(canon);
            }
            key_vals
        }
    };
    let Some(program) = &plan.direct_program else {
        // No compiled program means the generic planner must evaluate this
        // shape (for example a partitioned table or unsupported operand).
        if let Some(instr) = instr {
            instr
                .stats
                .count(&instr.stats.program_fallbacks, 1);
        }
        return Ok(None);
    };
    if let Some(instr) = instr {
        instr
            .stats
            .count(&instr.stats.program_executions, 1);
    }
    let slots = trixdb_ir::RuntimeSlotFrame::default();
    let mut execution = trixdb_executor::Execution::new(
        Arc::clone(program),
        &params,
        &slots,
        cancel.clone(),
        config.operator_budget_bytes,
    );
    let rows = trixdb_executor::execute_program(&mut execution, point_read(view), catalog)?;
    if let DirectPointTarget::UniqueIndex { .. } = &direct.target
        && let Some(instr) = instr
    {
        instr.stats.count(&instr.stats.index_scans, 1);
        instr.stats.count(&instr.stats.scan_visit_calls, 1);
    }
    let Some(found) = rows.into_iter().next() else {
        return Ok(Some((plan.output_schema.clone(), Vec::new())));
    };
    let mut row_vals = found.values;
    for &pred_idx in &direct.residual_indices {
        if !eval_simple_comparison_on_row(
            &plan.predicate[pred_idx],
            &row_vals,
            binds,
            config,
        )? {
            return Ok(Some((plan.output_schema.clone(), Vec::new())));
        }
    }
    let out_row = project_row_vals(plan, &mut row_vals)?;
    Ok(Some((plan.output_schema.clone(), vec![out_row])))
}
