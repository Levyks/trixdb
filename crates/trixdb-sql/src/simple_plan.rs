//! Conservative cached execution plans for simple single-table SELECTs.
//!
//! This is deliberately not a general prepared-plan cache. It handles the
//! dominant embedded OLTP shape—direct column projection over one base table
//! with ANDed column/bind comparisons—and falls back to the ordinary binder
//! and planner for every other query. Cached plans are keyed by catalog
//! generation, so DDL and interval-partition publication force recompilation.

use std::collections::VecDeque;
use std::sync::Arc;

use sqlparser::ast::{
    BinaryOperator, Expr, GroupByExpr, LimitClause, OrderByKind, Query, Select, SelectFlavor,
    SelectItem, SetExpr, TableFactor, Value as AstValue,
};
use trixdb_core::domain::{CollationId, Comparison, ComparisonDomain};
use trixdb_core::{ColumnMeta, DataType, DbError, Row, Value};
use trixdb_ir::{
    BinaryOp, CompareOp, ExprId, ExprNode, ExprOp, ExprProps, OutputSlot, Plan, PlanProperties,
    Program, Rel, RelId, SlotId,
};
use trixdb_storage::{FrozenReadView, KvSnapshot, Transaction, key_codec};

use crate::catalog::TableDef;
use crate::config::SessionConfig;
use crate::controls::PlanInstrumentation;
use crate::executor::{Executor, RowBuf, compare_values_for_sort};
use crate::expr::{BoundExpr, Scope};
use crate::ident::normalize_ident;
use crate::planner::{object_name_parts, resolve_schema_name};
use crate::rowstore::{RawEvalResult, scan_table_rows_projected};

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

impl SimpleReadView<'_> {
    #[inline]
    fn get_with(
        self,
        partition: trixdb_core::PartitionId,
        key: &[u8],
        f: &mut dyn FnMut(&[u8]) -> Result<(), DbError>,
    ) -> Result<bool, DbError> {
        match self {
            Self::Txn(txn) => txn.get_with(partition, key, f),
            Self::Snapshot(snap) => snap.get_with(partition, key, f),
        }
    }

    #[inline]
    fn scan_visit(
        self,
        partition: trixdb_core::PartitionId,
        start: &[u8],
        end: &[u8],
        visitor: &mut trixdb_storage::Visitor<'_>,
    ) -> Result<(), DbError> {
        match self {
            Self::Txn(txn) => txn.scan_visit(partition, start, end, visitor),
            Self::Snapshot(snap) => snap.visit(partition, start, end, visitor),
        }
    }

    #[inline]
    fn scan_visit_reverse(
        self,
        partition: trixdb_core::PartitionId,
        start: &[u8],
        end: &[u8],
        visitor: &mut trixdb_storage::Visitor<'_>,
    ) -> Result<(), DbError> {
        match self {
            Self::Txn(txn) => txn.scan_visit_reverse(partition, start, end, visitor),
            Self::Snapshot(snap) => snap.visit_reverse(partition, start, end, visitor),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct SimpleSelectPlan {
    pub(crate) catalog_generation: u64,
    /// True when the predicate equality-constrains every column of a unique
    /// key, capping the result at one row regardless of bind values. The
    /// materializing fast path may only fire then (E4) unless a small constant
    /// `row_limit` is proven with an ordered index scan; unbounded scans
    /// stream through [`SimpleIndexExec`] or the generic pipeline.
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

#[derive(Debug, Clone)]
struct DirectIndexRangeSpec {
    index_id: u32,
    col_type: DataType,
    col_declared: String,
    col_desc: bool,
    col_nullable: bool,
    col_strictly_constrained: bool,
    index_col_types_desc: Vec<(DataType, bool)>,
    eq_op: Option<SimpleOperand>,
    lower: Option<(SimpleOperand, bool)>,
    upper: Option<(SimpleOperand, bool)>,
    reverse: bool,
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
        keys: Vec<(DataType, String, SimpleOperand)>,
    },
    UniqueIndex {
        index_id: u32,
        keys: Vec<(DataType, String, bool, SimpleOperand)>,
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
        if comparison.op != CompareOp::Eq {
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
    engine_id: u64,
) -> Option<SimpleSelectPlan> {
    compile_simple_select_internal(query, catalog, config, layout, None, false, engine_id)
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
    config: &SessionConfig,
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
    config: &SessionConfig,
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
            domain: trixdb_core::Domain::from_data_type_and_declared(
                &column.data_type,
                &column.declared,
            ),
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

fn operand_has_outer(op: &SimpleOperand) -> bool {
    matches!(op, SimpleOperand::OuterCol { .. })
}

fn build_direct_index_range_spec(
    table: &TableDef,
    predicate: &[SimpleComparison],
    sort_keys: &[SimpleSortKey],
    row_limit: Option<usize>,
) -> Option<DirectIndexRangeSpec> {
    if sort_keys.len() > 1 {
        return None;
    }
    let try_index = |index: &crate::catalog::IndexDef, allow_unbounded_sort: bool| -> Option<DirectIndexRangeSpec> {
        let first = index.columns.first()?;
        let col_idx = first.column_idx;
        let col_nullable = table.columns[col_idx].nullable;

        let mut eq_match: Option<(usize, SimpleOperand)> = None;
        let mut lower_match: Option<(usize, SimpleOperand, bool)> = None;
        let mut upper_match: Option<(usize, SimpleOperand, bool)> = None;
        let mut any_strict_cmp = false;

        for (pred_idx, cmp) in predicate.iter().enumerate() {
            match (&cmp.left, &cmp.right) {
                (SimpleOperand::Column { index: c, .. }, other)
                    if *c == col_idx && !operand_has_outer(other) =>
                {
                    match cmp.op {
                        CompareOp::Eq => {
                            any_strict_cmp = true;
                            if eq_match.is_none() {
                                eq_match = Some((pred_idx, other.clone()));
                            }
                        }
                        CompareOp::Gt => {
                            any_strict_cmp = true;
                            if lower_match.is_none() {
                                lower_match = Some((pred_idx, other.clone(), false));
                            }
                        }
                        CompareOp::GtEq => {
                            any_strict_cmp = true;
                            if lower_match.is_none() {
                                lower_match = Some((pred_idx, other.clone(), true));
                            }
                        }
                        CompareOp::Lt => {
                            any_strict_cmp = true;
                            if upper_match.is_none() {
                                upper_match = Some((pred_idx, other.clone(), false));
                            }
                        }
                        CompareOp::LtEq => {
                            any_strict_cmp = true;
                            if upper_match.is_none() {
                                upper_match = Some((pred_idx, other.clone(), true));
                            }
                        }
                        _ => {}
                    }
                }
                (other, SimpleOperand::Column { index: c, .. })
                    if *c == col_idx && !operand_has_outer(other) =>
                {
                    match cmp.op {
                        CompareOp::Eq => {
                            any_strict_cmp = true;
                            if eq_match.is_none() {
                                eq_match = Some((pred_idx, other.clone()));
                            }
                        }
                        CompareOp::Lt => {
                            any_strict_cmp = true;
                            if lower_match.is_none() {
                                lower_match = Some((pred_idx, other.clone(), false));
                            }
                        }
                        CompareOp::LtEq => {
                            any_strict_cmp = true;
                            if lower_match.is_none() {
                                lower_match = Some((pred_idx, other.clone(), true));
                            }
                        }
                        CompareOp::Gt => {
                            any_strict_cmp = true;
                            if upper_match.is_none() {
                                upper_match = Some((pred_idx, other.clone(), false));
                            }
                        }
                        CompareOp::GtEq => {
                            any_strict_cmp = true;
                            if upper_match.is_none() {
                                upper_match = Some((pred_idx, other.clone(), true));
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }

        if first.desc && eq_match.is_none() {
            return None;
        }
        let has_range = lower_match.is_some() || upper_match.is_some();
        if eq_match.is_none() && !has_range && !allow_unbounded_sort {
            return None;
        }

        let reverse = match sort_keys.first() {
            None => false,
            Some(sk) => {
                if sk.source_idx != col_idx {
                    return None;
                }
                if eq_match.is_some() {
                    false
                } else {
                    let rev = sk.desc;
                    let nulls_first_in_walk = !rev;
                    if col_nullable && !any_strict_cmp && nulls_first_in_walk != sk.nulls_first {
                        return None;
                    }
                    rev
                }
            }
        };

        let mut covered = [None, None];
        let (eq_op, lower, upper) = if let Some((idx, op)) = eq_match {
            covered[0] = Some(idx);
            (Some(op), None, None)
        } else {
            let lo = lower_match.map(|(idx, op, inc)| {
                covered[0] = Some(idx);
                (op, inc)
            });
            let hi = upper_match.map(|(idx, op, inc)| {
                covered[1] = Some(idx);
                (op, inc)
            });
            (None, lo, hi)
        };
        let residual_indices = (0..predicate.len())
            .filter(|idx| covered[0] != Some(*idx) && covered[1] != Some(*idx))
            .collect();
        let index_col_types_desc = index
            .columns
            .iter()
            .map(|c| (table.columns[c.column_idx].data_type.clone(), c.desc))
            .collect();

        Some(DirectIndexRangeSpec {
            index_id: index.id,
            col_type: table.columns[col_idx].data_type.clone(),
            col_declared: table.columns[col_idx].declared.clone(),
            col_desc: first.desc,
            col_nullable,
            col_strictly_constrained: any_strict_cmp,
            index_col_types_desc,
            eq_op,
            lower,
            upper,
            reverse,
            residual_indices,
        })
    };

    // Pass 1: prefer indexes with an equality predicate on column 0.
    for index in table.physical_indexes() {
        if let Some(spec) = try_index(index, false)
            && spec.eq_op.is_some()
        {
            return Some(spec);
        }
    }
    // Pass 2: range predicate on column 0.
    for index in table.physical_indexes() {
        if let Some(spec) = try_index(index, false) {
            return Some(spec);
        }
    }
    // Pass 3: open-ended ORDER BY matching leading index column with explicit LIMIT.
    if row_limit.is_some() && sort_keys.len() == 1 {
        for index in table.physical_indexes() {
            if let Some(spec) = try_index(index, true) {
                return Some(spec);
            }
        }
    }
    None
}

fn build_direct_point_spec(
    table: &TableDef,
    predicate: &[SimpleComparison],
) -> Option<DirectPointSpec> {
    let find_eq = |col_idx: usize| -> Option<(usize, SimpleOperand)> {
        predicate.iter().enumerate().find_map(|(pred_idx, cmp)| {
            if cmp.op != CompareOp::Eq {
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
                keys.push((
                    table.columns[pk_col].data_type.clone(),
                    table.columns[pk_col].declared.clone(),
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
                    table.columns[col.column_idx].declared.clone(),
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
            declared: table.columns[index].declared.clone(),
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
        SimpleOperand::Column {
            index,
            data_type,
            declared,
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
    config: &SessionConfig,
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
    config: &SessionConfig,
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
    let partition_list = crate::rowstore::partitions_for_scan_controlled(
        txn,
        catalog,
        &plan.table,
        predicate.as_ref(),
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

fn align_declared<'a>(
    data_type: &DataType,
    declared: &str,
    value: std::borrow::Cow<'a, Value>,
) -> std::borrow::Cow<'a, Value> {
    use std::borrow::Cow;
    if declared.is_empty() || value.as_ref().is_null() {
        return value;
    }
    let Ok(domain) = trixdb_core::Domain::from_data_type_and_declared(data_type, declared)
    else {
        return value;
    };
    match domain.normalize_input("", value.as_ref().clone()) {
        Ok(next) => Cow::Owned(next),
        Err(_) => value,
    }
}

fn eval_simple_comparison_on_row(
    cmp: &SimpleComparison,
    row_vals: &[Value],
    binds: &[Value],
    config: &SessionConfig,
) -> Result<bool, DbError> {
    let mut left = eval_simple_operand_value(&cmp.left, Some(row_vals), binds, config)?;
    let mut right = eval_simple_operand_value(&cmp.right, Some(row_vals), binds, config)?;
    let mut domain = None;
    match (&cmp.left, &cmp.right) {
        (SimpleOperand::Column { data_type, declared, .. }, _) => {
            right = align_declared(data_type, declared, right);
            domain = Some(trixdb_core::Domain::from_data_type_and_declared(
                data_type, declared,
            )?);
        }
        (_, SimpleOperand::Column { data_type, declared, .. }) => {
            left = align_declared(data_type, declared, left);
            domain = Some(trixdb_core::Domain::from_data_type_and_declared(
                data_type, declared,
            )?);
        }
        _ => {}
    }
    let ordering = match &domain {
        Some(domain) => {
            crate::expr::compare_sql_values_in_domain(domain, &left, &right)?
        }
        None => crate::expr::compare_sql_values(&left, &right)?,
    };
    let Some(ord) = ordering else {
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
    config: &SessionConfig,
) -> Result<RawEvalResult, DbError> {
    use key_codec::RawCol;
    let (col_idx, col_ty, declared, raw_op, other) = match (&cmp.left, &cmp.right) {
        (SimpleOperand::Column { index, data_type, declared }, other) => {
            (*index, data_type, declared.as_str(), cmp.op, other)
        }
        (other, SimpleOperand::Column { index, data_type, declared }) => {
            (*index, data_type, declared.as_str(), cmp.op.flip(), other)
        }
        _ => return Ok(RawEvalResult::Fallback),
    };
    if matches!(other, SimpleOperand::Column { .. } | SimpleOperand::OuterCol { .. }) {
        return Ok(RawEvalResult::Fallback);
    }
    if let Ok(domain) =
        trixdb_core::Domain::from_data_type_and_declared(col_ty, declared)
        && matches!(
            domain,
            trixdb_core::Domain::Text {
                collation: trixdb_core::domain::CollationId::Utf8mb4GeneralCi,
                ..
            }
        )
    {
        // Case-insensitive collation ordering is not raw byte ordering; use
        // the resolved-domain residual/decoded comparison.
        return Ok(RawEvalResult::Fallback);
    }
    let rhs = align_declared(
        col_ty,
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
    config: &SessionConfig,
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

enum IndexRangeBuild {
    Empty,
    Fallback,
    Range { start: Vec<u8>, end: Vec<u8> },
}

fn build_index_range_bounds(
    plan: &SimpleSelectPlan,
    spec: &DirectIndexRangeSpec,
    binds: &[Value],
    config: &SessionConfig,
) -> Result<IndexRangeBuild, DbError> {
    let mut base = key_codec::index_prefix(plan.table.id, spec.index_id);
    let mut start = Vec::with_capacity(base.len() + 24);
    start.extend_from_slice(&base);

    let convert_bound = |op: &SimpleOperand| -> Result<Option<Option<Value>>, DbError> {
        let raw = eval_simple_operand_value(op, None, binds, config)?;
        if raw.is_null() {
            return Ok(None); // SQL NULL comparison is empty
        }
        let Some(canon) = crate::rowstore::convert_probe_declared(&raw, &spec.col_type, &spec.col_declared) else {
            return Ok(Some(None)); // cannot represent as exact key bound -> fallback
        };
        Ok(Some(Some(canon)))
    };

    if let Some(eq_op) = &spec.eq_op {
        match convert_bound(eq_op)? {
            None => return Ok(IndexRangeBuild::Empty),
            Some(None) => return Ok(IndexRangeBuild::Fallback),
            Some(Some(val)) => {
                key_codec::encode_key_component_into(&val, spec.col_desc, &mut start);
                let mut end = Vec::with_capacity(start.len());
                if !key_codec::prefix_successor_into(&start, &mut end) {
                    return Ok(IndexRangeBuild::Fallback);
                }
                return Ok(IndexRangeBuild::Range { start, end });
            }
        }
    }

    if let Some((lo_op, inclusive)) = &spec.lower {
        match convert_bound(lo_op)? {
            None => return Ok(IndexRangeBuild::Empty),
            Some(None) => return Ok(IndexRangeBuild::Fallback),
            Some(Some(val)) => {
                key_codec::encode_key_component_into(&val, spec.col_desc, &mut start);
                if !*inclusive {
                    let mut succ = Vec::with_capacity(start.len());
                    if !key_codec::prefix_successor_into(&start, &mut succ) {
                        base.clear();
                        key_codec::row_prefix_into(plan.table.id, &mut base);
                        return Ok(IndexRangeBuild::Empty);
                    }
                    start = succ;
                }
            }
        }
    } else if !spec.col_desc && (!spec.col_nullable || spec.col_strictly_constrained) {
        // Skip leading SQL NULL (0x00) entries when non-null lower range is guaranteed.
        start.push(key_codec::KEY_TAG_NON_NULL);
    }

    let end = if let Some((hi_op, inclusive)) = &spec.upper {
        match convert_bound(hi_op)? {
            None => return Ok(IndexRangeBuild::Empty),
            Some(None) => return Ok(IndexRangeBuild::Fallback),
            Some(Some(val)) => {
                let mut upper_prefix = Vec::with_capacity(base.len() + 16);
                upper_prefix.extend_from_slice(&base);
                key_codec::encode_key_component_into(&val, spec.col_desc, &mut upper_prefix);
                if *inclusive {
                    let mut succ = Vec::with_capacity(upper_prefix.len());
                    if !key_codec::prefix_successor_into(&upper_prefix, &mut succ) {
                        key_codec::row_prefix_end(plan.table.id)
                    } else {
                        succ
                    }
                } else {
                    upper_prefix
                }
            }
        }
    } else {
        let mut succ = Vec::with_capacity(base.len());
        if !key_codec::prefix_successor_into(&base, &mut succ) {
            return Ok(IndexRangeBuild::Fallback);
        }
        succ
    };

    if start >= end {
        return Ok(IndexRangeBuild::Empty);
    }
    Ok(IndexRangeBuild::Range { start, end })
}

struct SimpleIndexExec {
    view: Arc<FrozenReadView>,
    plan: Arc<SimpleSelectPlan>,
    config: SessionConfig,
    binds: Vec<Value>,
    instr: Option<Arc<PlanInstrumentation>>,
    cancel: trixdb_core::cancel::Cancel,
    start: Vec<u8>,
    end: Vec<u8>,
    resume: Vec<u8>,
    reverse: bool,
    done: bool,
    chunk_limit: usize,
    queue: VecDeque<Row>,
    row_prefix: [u8; 5],
    row_key_scratch: Vec<u8>,
    row_vals_scratch: Vec<Value>,
    examined: u64,
}

impl SimpleIndexExec {
    const INIT_CHUNK: usize = 64;
    const MAX_CHUNK: usize = 4096;

    #[allow(clippy::too_many_arguments)]
    fn new(
        view: Arc<FrozenReadView>,
        plan: Arc<SimpleSelectPlan>,
        config: SessionConfig,
        binds: Vec<Value>,
        instr: Option<Arc<PlanInstrumentation>>,
        cancel: trixdb_core::cancel::Cancel,
        start: Vec<u8>,
        end: Vec<u8>,
        reverse: bool,
    ) -> Self {
        let tb = plan.table.id.to_be_bytes();
        let row_prefix = [tb[0], tb[1], tb[2], tb[3], key_codec::KIND_ROW];
        let resume = if reverse { end.clone() } else { start.clone() };
        let col_count = plan.table.columns.len();
        Self {
            view,
            plan,
            config,
            binds,
            instr,
            cancel,
            start,
            end,
            resume,
            reverse,
            done: false,
            chunk_limit: Self::INIT_CHUNK,
            queue: VecDeque::with_capacity(Self::INIT_CHUNK),
            row_prefix,
            row_key_scratch: Vec::with_capacity(32),
            row_vals_scratch: Vec::with_capacity(col_count),
            examined: 0,
        }
    }

    fn refill(&mut self) -> Result<(), DbError> {
        let Some(spec) = self.plan.direct_index_range.as_ref() else {
            self.done = true;
            return Ok(());
        };
        let (cur_start, cur_end) = if self.reverse {
            (self.start.as_slice(), self.resume.as_slice())
        } else {
            (self.resume.as_slice(), self.end.as_slice())
        };
        if cur_start >= cur_end {
            self.done = true;
            return Ok(());
        }
        let target_rows = self.chunk_limit;
        self.chunk_limit = (target_rows * 4).min(Self::MAX_CHUNK);
        if let Some(instr) = &self.instr {
            instr.stats.count(&instr.stats.index_scans, 1);
            instr.stats.count(&instr.stats.scan_visit_calls, 1);
        }

        let plan = &self.plan;
        let binds = &self.binds;
        let config = &self.config;
        let instr = self.instr.as_deref();
        let cancel = &self.cancel;
        let view = &self.view;
        let queue = &mut self.queue;
        let row_prefix = self.row_prefix;
        let row_key_scratch = &mut self.row_key_scratch;
        let row_vals_scratch = &mut self.row_vals_scratch;
        let examined = &mut self.examined;

        let mut last_index_key = Vec::new();
        let mut hit_chunk_limit = false;
        let mut walk_err: Option<DbError> = None;

        let mut visitor = |k: &[u8], _v: &[u8]| -> Result<trixdb_storage::Visit, DbError> {
            *examined += 1;
            if examined.is_multiple_of(256) {
                cancel.check()?;
            }
            last_index_key.clear();
            last_index_key.extend_from_slice(k);

            let outcome: Result<(), DbError> = (|| {
                let suffix = crate::keyutil::index_key_pk_suffix_slice(
                    k,
                    plan.table.id,
                    spec.index_id,
                    &spec.index_col_types_desc,
                )?;
                row_key_scratch.clear();
                row_key_scratch.extend_from_slice(&row_prefix);
                row_key_scratch.extend_from_slice(suffix);

                let mut accepted = false;
                let mut inner_err: Option<DbError> = None;
                let found = trixdb_executor::read_row_bytes_with(
                    trixdb_executor::PointRead::Frozen(view.as_ref()),
                    0,
                    row_key_scratch,
                    cancel,
                    &mut |bytes| {
                    match eval_residual_and_decode(
                        bytes,
                        plan,
                        &spec.residual_indices,
                        binds,
                        config,
                        instr,
                        row_vals_scratch,
                    ) {
                        Ok(ok) => accepted = ok,
                        Err(e) => inner_err = Some(e),
                    }
                    Ok(())
                    },
                )?;
                if let Some(e) = inner_err {
                    return Err(e);
                }
                if found && accepted {
                    queue.push_back(project_row_vals(plan, row_vals_scratch)?);
                }
                Ok(())
            })();

            if let Err(e) = outcome {
                walk_err = Some(e);
                return Ok(trixdb_storage::Visit::Stop);
            }
            if queue.len() >= target_rows {
                hit_chunk_limit = true;
                return Ok(trixdb_storage::Visit::Stop);
            }
            Ok(trixdb_storage::Visit::Continue)
        };

        if self.reverse {
            view.scan_visit_reverse(0, cur_start, cur_end, &mut visitor)?;
        } else {
            view.scan_visit(0, cur_start, cur_end, &mut visitor)?;
        }
        if let Some(e) = walk_err {
            return Err(e);
        }
        if !hit_chunk_limit {
            self.done = true;
        } else {
            if !self.reverse {
                last_index_key.push(0);
            }
            self.resume = last_index_key;
        }
        Ok(())
    }
}

impl Executor for SimpleIndexExec {
    fn schema(&self) -> &[ColumnMeta] {
        &self.plan.output_schema
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        loop {
            if let Some(row) = self.queue.pop_front() {
                *out.values_mut() = row.values;
                return Ok(true);
            }
            if self.done {
                return Ok(false);
            }
            self.cancel.check()?;
            self.refill()?;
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
    config: &SessionConfig,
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
    config: &SessionConfig,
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
    config: &SessionConfig,
    binds: &[Value],
    instr: Option<&Arc<PlanInstrumentation>>,
    cancel: &trixdb_core::cancel::Cancel,
) -> Result<Option<FastSimpleOutput>, DbError> {
    let instr_ref = instr.map(|i| i.as_ref());
    let (start, end) = match build_index_range_bounds(plan, spec, binds, config)? {
        IndexRangeBuild::Empty => {
            return Ok(Some(FastSimpleOutput::Rows(
                plan.output_schema.clone(),
                Vec::new(),
            )));
        }
        IndexRangeBuild::Fallback => return Ok(None),
        IndexRangeBuild::Range { start, end } => (start, end),
    };

    if let Some(limit) = plan.row_limit
        && limit <= MAX_MATERIALIZED_SIMPLE_LIMIT
    {
        if let Some(instr) = instr_ref {
            instr.stats.count(&instr.stats.index_scans, 1);
            instr.stats.count(&instr.stats.scan_visit_calls, 1);
        }
        let tb = plan.table.id.to_be_bytes();
        let row_prefix = [tb[0], tb[1], tb[2], tb[3], key_codec::KIND_ROW];
        let mut row_key_scratch = Vec::with_capacity(32);
        let mut row_vals_scratch = Vec::with_capacity(plan.table.columns.len());
        let mut rows = Vec::with_capacity(limit.min(32));
        let mut examined = 0u64;
        let mut walk_err: Option<DbError> = None;

        let mut visitor = |k: &[u8], _v: &[u8]| -> Result<trixdb_storage::Visit, DbError> {
            examined += 1;
            if examined.is_multiple_of(256)
                && let Err(e) = cancel.check()
            {
                walk_err = Some(e);
                return Ok(trixdb_storage::Visit::Stop);
            }
            let outcome: Result<(), DbError> = (|| {
                let suffix = crate::keyutil::index_key_pk_suffix_slice(
                    k,
                    plan.table.id,
                    spec.index_id,
                    &spec.index_col_types_desc,
                )?;
                row_key_scratch.clear();
                row_key_scratch.extend_from_slice(&row_prefix);
                row_key_scratch.extend_from_slice(suffix);

                let mut accepted = false;
                let mut inner_err: Option<DbError> = None;
                let found = trixdb_executor::read_row_bytes_with(
                    point_read(view),
                    0,
                    &row_key_scratch,
                    cancel,
                    &mut |bytes| {
                    match eval_residual_and_decode(
                        bytes,
                        plan,
                        &spec.residual_indices,
                        binds,
                        config,
                        instr_ref,
                        &mut row_vals_scratch,
                    ) {
                        Ok(ok) => accepted = ok,
                        Err(e) => inner_err = Some(e),
                    }
                    Ok(())
                    },
                )?;
                if let Some(e) = inner_err {
                    return Err(e);
                }
                if found && accepted {
                    rows.push(project_row_vals(plan, &mut row_vals_scratch)?);
                }
                Ok(())
            })();
            if let Err(e) = outcome {
                walk_err = Some(e);
                return Ok(trixdb_storage::Visit::Stop);
            }
            if rows.len() >= limit {
                return Ok(trixdb_storage::Visit::Stop);
            }
            Ok(trixdb_storage::Visit::Continue)
        };

        if spec.reverse {
            view.scan_visit_reverse(0, &start, &end, &mut visitor)?;
        } else {
            view.scan_visit(0, &start, &end, &mut visitor)?;
        }
        if let Some(e) = walk_err {
            return Err(e);
        }
        return Ok(Some(FastSimpleOutput::Rows(plan.output_schema.clone(), rows)));
    }

    // Unbounded result count (or huge LIMIT): stream lazily via Executor so
    // cancellation, memory budget, and O(batch) first fetch hold (E4).
    if plan.row_limit.is_some() {
        return Ok(None);
    }
    let frozen = make_frozen();
    let exec = SimpleIndexExec::new(
        frozen,
        Arc::clone(plan),
        config.clone(),
        binds.to_vec(),
        instr.cloned(),
        cancel.clone(),
        start,
        end,
        spec.reverse,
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
    config: &SessionConfig,
    binds: &[Value],
    instr: Option<&PlanInstrumentation>,
    cancel: &trixdb_core::cancel::Cancel,
) -> Result<Option<DirectQueryRows>, DbError> {
    let params: Vec<Value> = match &direct.target {
        DirectPointTarget::PrimaryKey { keys } => {
            let mut pk_vals = Vec::with_capacity(keys.len());
            for (dt, declared, op) in keys {
                let raw = eval_simple_operand_value(op, None, binds, config)?;
                if raw.is_null() {
                    return Ok(Some((plan.output_schema.clone(), Vec::new())));
                }
                let Some(canon) = crate::rowstore::convert_probe_declared(&raw, dt, declared) else {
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
            for (dt, declared, _is_desc, op) in keys {
                let raw = eval_simple_operand_value(op, None, binds, config)?;
                if raw.is_null() {
                    return Ok(Some((plan.output_schema.clone(), Vec::new())));
                }
                let Some(canon) = crate::rowstore::convert_probe_declared(&raw, dt, declared) else {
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
