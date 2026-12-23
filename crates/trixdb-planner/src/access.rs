//! Access decisions for one base table: which keys a predicate selects, which
//! predicates that selection enforces exactly, and which walks yield a
//! requested order. Nothing here reads a row or encodes a key.

use std::collections::BTreeSet;

use trixdb_catalog::{IndexDef, TableDef};
use trixdb_core::{DataType, Row, Value};
use trixdb_ir::access::{AccessPath, KeyBound, PrimaryRange, ProbeShape};
use trixdb_ir::expr::{BoundExpr, ExprKind, ExprList, ExprRef, ScalarFunc};
use trixdb_ir::{BinaryOp, CompareOp};

/// The column comparisons of a predicate's conjuncts. `V` is what a key is
/// taken from: a canonical key value when the predicate is bound, or the index
/// of the operand that will supply it when it is compiled.
///
/// Linear-scan small vectors, not hash maps: predicates carry zero to three
/// column comparisons, where a scan beats hashing and allocates once.
#[derive(Debug, Clone)]
struct Comparisons<V> {
    equalities: Vec<(usize, V)>,
    ranges: Vec<(usize, Vec<(CompareOp, V)>)>,
    /// `column IN (...)` conjuncts whose every item is a key operand.
    lists: Vec<(usize, Vec<V>)>,
}

impl<V> Default for Comparisons<V> {
    fn default() -> Self {
        Self {
            equalities: Vec::new(),
            ranges: Vec::new(),
            lists: Vec::new(),
        }
    }
}

impl<V: Clone> Comparisons<V> {
    fn record(&mut self, column: usize, value: V, op: CompareOp) {
        if op == CompareOp::Eq {
            match self.equalities.iter_mut().find(|(c, _)| *c == column) {
                Some(slot) => slot.1 = value.clone(),
                None => self.equalities.push((column, value.clone())),
            }
        }
        match self.ranges.iter_mut().find(|(c, _)| *c == column) {
            Some(slot) => slot.1.push((op, value)),
            None => self.ranges.push((column, vec![(op, value)])),
        }
    }

    fn equality(&self, column: usize) -> Option<&V> {
        self.equalities
            .iter()
            .find(|(c, _)| *c == column)
            .map(|(_, value)| value)
    }

    fn list(&self, column: usize) -> Option<&[V]> {
        self.lists
            .iter()
            .find(|(c, _)| *c == column)
            .map(|(_, items)| items.as_slice())
    }

    fn ranges(&self, column: usize) -> &[(CompareOp, V)] {
        self.ranges
            .iter()
            .find(|(c, _)| *c == column)
            .map_or(&[], |(_, ranges)| ranges.as_slice())
    }
}

/// The key of a literal comparison operand, when it is exactly one.
fn literal_key(table: &TableDef, column: usize, value: &Value) -> Option<Value> {
    table
        .columns
        .get(column)
        .and_then(|definition| definition.probe_key(value))
        .filter(|value| !value.is_null())
}

/// The comparisons of a predicate whose values are known.
fn literal_comparisons(predicate: Option<&BoundExpr>, table: &TableDef) -> Comparisons<Value> {
    let mut out = Comparisons::default();
    if let Some(predicate) = predicate {
        visit_comparisons(predicate.as_ref(), &mut |column, _, operand, op| {
            // Filled UUID boundaries can include MySQL typing wrappers.
            // Failed conversions remain in the residual predicate.
            let evaluated;
            let value = match operand.node() {
                ExprKind::Literal(value) => value,
                // Calendar folding retains the SQL result type in a cast.
                // Only a literal child is safe to evaluate as a key here.
                ExprKind::Cast {
                    expr,
                    data_type: DataType::Date | DataType::Timestamp { .. },
                } if matches!(expr.node(), ExprKind::Literal(Value::Timestamp(_))) => {
                    let Ok(value) = operand.eval(&Row::new(Vec::new())) else {
                        return;
                    };
                    evaluated = value;
                    &evaluated
                }
                // A filled fixed-calendar call is constant for this execution.
                // Failed conversions stay in the residual predicate so an
                // empty join or a short circuit does not raise early.
                ExprKind::Scalar {
                    func:
                        ScalarFunc::Oracle(
                            trixdb_ir::expr::OracleFunc::ToDate
                            | trixdb_ir::expr::OracleFunc::ToTimestamp,
                        ),
                    args,
                } if trixdb_ir::expr::fixed_oracle_calendar_args(args)
                    && args.iter().all(|arg| match arg.node() {
                        ExprKind::Literal(_) => true,
                        ExprKind::Cast {
                            expr,
                            data_type: DataType::Varchar { max_len: None },
                        } => matches!(expr.node(), ExprKind::Literal(Value::Varchar(_))),
                        _ => false,
                    }) =>
                {
                    let Ok(value) = operand.eval(&Row::new(Vec::new())) else {
                        return;
                    };
                    evaluated = value;
                    &evaluated
                }
                _ if operand.data_type() == DataType::Uuid && is_key_operand(operand) => {
                    let Ok(value) = operand.eval(&Row::new(Vec::new())) else {
                        return;
                    };
                    evaluated = value;
                    &evaluated
                }
                _ => return,
            };
            if let Some(key) = literal_key(table, column, value) {
                out.record(column, key, op);
            }
        });
        visit_lists(predicate.as_ref(), &mut |column, _, items| {
            let mut keys = Vec::with_capacity(items.len());
            for item in items {
                let ExprKind::Literal(value) = item.node() else {
                    return;
                };
                match literal_key(table, column, value) {
                    Some(key) => keys.push(key),
                    // NULL equals nothing; any other value that is no key
                    // leaves the list to the filter.
                    None if value.is_null() => {}
                    None => return,
                }
            }
            out.lists.push((column, keys));
        });
    }
    out
}

/// Bounds on the next primary-key column after a join's equality prefix.
/// Each bound is a necessary conjunct of the scan predicate. Remaining
/// predicates stay with the caller, including conflicting bounds.
pub fn primary_suffix_bounds(
    table: &TableDef,
    predicate: Option<&BoundExpr>,
    prefix_len: usize,
) -> (Option<KeyBound>, Option<KeyBound>) {
    let Some(&column) = table.primary_key.get(prefix_len) else {
        return (None, None);
    };
    let comparisons = literal_comparisons(predicate, table);
    let (mut lower, mut upper) = (None, None);
    for (op, value) in comparisons.ranges(column) {
        let bound = |inclusive| {
            Some(KeyBound {
                value: value.clone(),
                inclusive,
            })
        };
        match op {
            CompareOp::Eq => {
                lower = bound(true);
                upper = bound(true);
            }
            CompareOp::Gt if lower.is_none() => lower = bound(false),
            CompareOp::GtEq if lower.is_none() => lower = bound(true),
            CompareOp::Lt if upper.is_none() => upper = bound(false),
            CompareOp::LtEq if upper.is_none() => upper = bound(true),
            _ => {}
        }
    }
    (lower, upper)
}

/// Call `record` with `(column, column expression, items)` for every
/// `column IN (items)` conjunct of `expr` whose items are all key operands.
fn visit_lists<'a>(
    expr: ExprRef<'a>,
    record: &mut dyn FnMut(usize, ExprRef<'a>, Vec<ExprRef<'a>>),
) {
    match expr.node() {
        ExprKind::Binary {
            left,
            op: BinaryOp::And,
            right,
        } => {
            visit_lists(left, record);
            visit_lists(right, record);
        }
        ExprKind::InList {
            expr: column,
            list,
            negated: false,
        } => {
            if let ExprKind::Column { index, .. } = column.node() {
                let items: Vec<_> = (0..list.len()).map(|at| list.at(at)).collect();
                if !items.is_empty() && items.iter().all(|item| is_key_operand(*item)) {
                    record(*index, column, items);
                }
            }
        }
        _ => {}
    }
}

/// Whether `expr` has one value per execution that lowering can know only as a
/// literal once the execution's parameters are filled in.
fn is_key_operand(expr: ExprRef<'_>) -> bool {
    match expr.node() {
        ExprKind::Literal(_)
        | ExprKind::BindSlot { .. }
        | ExprKind::Outer { .. }
        | ExprKind::RuntimeSlot { .. } => true,
        ExprKind::Unary { expr, .. } | ExprKind::Cast { expr, .. } => is_key_operand(expr),
        ExprKind::Scalar {
            func:
                ScalarFunc::Oracle(
                    trixdb_ir::expr::OracleFunc::ToDate | trixdb_ir::expr::OracleFunc::ToTimestamp,
                ),
            args,
        } => trixdb_ir::expr::fixed_oracle_calendar_args(args) && is_key_operand(args.at(0)),
        ExprKind::Scalar {
            func: trixdb_ir::expr::ScalarFunc::UuidV7Min | trixdb_ir::expr::ScalarFunc::UuidV7Max,
            args,
        } => args.iter().all(is_key_operand),
        ExprKind::Scalar {
            func: ScalarFunc::MySql(call),
            args,
        } if matches!(
            call.func,
            trixdb_ir::mysql::Func::Typed | trixdb_ir::mysql::Func::SystemVariable
        ) && args.len() == 1 =>
        {
            is_key_operand(args.at(0))
        }
        ExprKind::Scalar { .. } => expr.typed_bind().is_some(),
        ExprKind::Binary { left, op, right } => {
            op.comparison().is_none()
                && !matches!(op, BinaryOp::And | BinaryOp::Or)
                && is_key_operand(left)
                && is_key_operand(right)
        }
        _ => false,
    }
}

/// Call `record` with `(column, column expression, operand, op)` for every
/// `column <op> operand` conjunct of `expr`, with the column on the left.
fn visit_comparisons<'a>(
    expr: ExprRef<'a>,
    record: &mut dyn FnMut(usize, ExprRef<'a>, ExprRef<'a>, CompareOp),
) {
    match expr.node() {
        ExprKind::Binary {
            left,
            op: BinaryOp::And,
            right,
        } => {
            visit_comparisons(left, record);
            visit_comparisons(right, record);
        }
        ExprKind::Binary { left, op, right } => {
            let Some(op) = comparison(op) else { return };
            match (left.node(), right.node()) {
                (ExprKind::Column { index, .. }, _) if is_key_operand(right) => {
                    record(*index, left, right, op);
                }
                (_, ExprKind::Column { index, .. }) if is_key_operand(left) => {
                    record(*index, right, left, op.flip());
                }
                _ => {}
            }
        }
        ExprKind::Between {
            expr,
            negated: false,
            low,
            high,
        } => {
            if let ExprKind::Column { index, .. } = expr.node()
                && is_key_operand(low)
                && is_key_operand(high)
            {
                record(*index, expr, low, CompareOp::GtEq);
                record(*index, expr, high, CompareOp::LtEq);
            }
        }
        _ => {}
    }
}

/// The key-selecting comparison of `op`; `<>` selects no range.
fn comparison(op: &BinaryOp) -> Option<CompareOp> {
    op.comparison().filter(|op| *op != CompareOp::NotEq)
}

/// The access path of a scan filtered by `predicate`: point lookup beats
/// primary-key range beats secondary index beats every row. `force_base` is
/// the control that disables key access.
pub fn choose_access(
    table: &TableDef,
    predicate: Option<&BoundExpr>,
    force_base: bool,
) -> AccessPath {
    if force_base {
        return AccessPath::Full;
    }
    select_path(table, &literal_comparisons(predicate, table))
}

fn select_path<V: Clone + PartialEq>(
    table: &TableDef,
    comparisons: &Comparisons<V>,
) -> AccessPath<V> {
    if let Some(path) = point_key(table, comparisons)
        .map(AccessPath::Point)
        .or_else(|| point_list(table, comparisons))
        .or_else(|| primary_ranges(table, comparisons))
    {
        return path;
    }
    let primary = primary_range(table, comparisons);
    let secondary = index_range(table, comparisons);
    match (primary, secondary) {
        (
            Some(AccessPath::PrimaryRange {
                prefix: primary, ..
            }),
            Some(secondary @ AccessPath::IndexRange { .. }),
        ) => {
            let AccessPath::IndexRange { prefix, .. } = &secondary else {
                unreachable!()
            };
            // A longer equality prefix narrows the walk before range bounds
            // are applied. Prefer base rows when prefixes tie, avoiding a
            // secondary-to-primary lookup for every matching entry.
            if prefix.len() > primary.len() {
                Some(secondary)
            } else {
                primary_range(table, comparisons)
            }
        }
        (primary, secondary) => primary.or(secondary),
    }
    .unwrap_or(AccessPath::Full)
}

/// One key a compiled access takes from the execution's parameters.
#[derive(Debug, Clone)]
pub struct KeyOperand {
    pub column: usize,
    /// The column expression the operand is compared with.
    pub side: BoundExpr,
    pub operand: BoundExpr,
}

/// The access decision of one scan, made once from the shape of its
/// predicate. Binding supplies key values; it does not analyze the predicate
/// again. A value that is not a key of its column (NULL, or inexact) fails the
/// guard, and that execution must decide from the filled predicate with
/// [`choose_access`].
#[derive(Debug, Clone)]
pub struct AccessTemplate {
    pub path: AccessPath<usize>,
    pub operands: Vec<KeyOperand>,
    /// Comparisons on direct partitioning key columns: `(column, op, operand)`.
    partition: Vec<(usize, CompareOp, usize)>,
    /// Whether the path enforces the whole predicate when the guard holds.
    pub exact: bool,
    comparisons: Comparisons<usize>,
}

/// An [`AccessTemplate`] with the keys of one execution.
#[derive(Debug, Clone)]
pub struct BoundAccess {
    pub path: AccessPath,
    pub partition_bounds: Vec<(usize, CompareOp, Value)>,
    keys: Vec<Value>,
}

impl BoundAccess {
    /// A path of the same template, such as its ordered walk, with these keys.
    pub fn keyed(&self, path: &AccessPath<usize>) -> AccessPath {
        path.map(&mut |operand: &usize| self.keys[*operand].clone())
    }
}

impl AccessTemplate {
    /// `force_base` disables key access and exactness.
    pub fn compile(table: &TableDef, predicate: Option<&BoundExpr>, force_base: bool) -> Self {
        let _span = trixdb_core::stage::enter(trixdb_core::stage::Stage::Optimization);
        let mut operands = Vec::new();
        let mut comparisons = Comparisons::default();
        if let Some(predicate) = predicate {
            visit_comparisons(predicate.as_ref(), &mut |column, side, operand, op| {
                // A literal that is no key now never becomes one.
                if let ExprKind::Literal(value) = operand.node()
                    && literal_key(table, column, value).is_none()
                {
                    return;
                }
                comparisons.record(column, operands.len(), op);
                operands.push(KeyOperand {
                    column,
                    side: side.to_expr(),
                    operand: operand.to_expr(),
                });
            });
            visit_lists(predicate.as_ref(), &mut |column, side, items| {
                // A literal item that is no key now never becomes one; a NULL
                // one never matches.
                if items.iter().any(|item| {
                    matches!(item.node(), ExprKind::Literal(value)
                        if !value.is_null() && literal_key(table, column, value).is_none())
                }) {
                    return;
                }
                let mut slots = Vec::with_capacity(items.len());
                for item in items {
                    if matches!(item.node(), ExprKind::Literal(value) if value.is_null()) {
                        continue;
                    }
                    slots.push(operands.len());
                    operands.push(KeyOperand {
                        column,
                        side: side.to_expr(),
                        operand: item.to_expr(),
                    });
                }
                comparisons.lists.push((column, slots));
            });
        }
        let path = if force_base {
            AccessPath::Full
        } else {
            select_path(table, &comparisons)
        };
        let partition = table.partition.as_ref().map_or_else(Vec::new, |partition| {
            partition
                .direct_key_columns()
                .into_iter()
                .flat_map(|column| {
                    comparisons
                        .ranges(column)
                        .iter()
                        .map(move |(op, operand)| (column, *op, *operand))
                })
                .collect()
        });
        let exact = predicate
            .is_some_and(|predicate| enforced(predicate, table, force_base, &is_exact_operand));
        Self {
            path,
            operands,
            partition,
            exact,
            comparisons,
        }
    }

    /// Bind the keys of one execution; `value` yields an operand's value.
    /// `None` means the guard failed.
    pub fn bind<E>(
        &self,
        table: &TableDef,
        mut value: impl FnMut(&KeyOperand) -> Result<Option<Value>, E>,
    ) -> Result<Option<BoundAccess>, E> {
        let mut keys = Vec::with_capacity(self.operands.len());
        for operand in &self.operands {
            let Some(key) =
                value(operand)?.and_then(|value| literal_key(table, operand.column, &value))
            else {
                return Ok(None);
            };
            keys.push(key);
        }
        let partition_bounds = self
            .partition
            .iter()
            .map(|(column, op, operand)| (*column, *op, keys[*operand].clone()))
            .collect();
        Ok(Some(BoundAccess {
            path: self.path.map(&mut |operand: &usize| keys[*operand].clone()),
            partition_bounds,
            keys,
        }))
    }

    /// The walk of this access that yields rows in `keys` order, if a key or
    /// index order provides it.
    pub fn ordered(
        &self,
        table: &TableDef,
        keys: &[ScanOrderKey],
        limited: bool,
    ) -> Option<OrderedAccess<usize>> {
        order_walk(table, &self.path, keys, &self.comparisons, limited)
    }
}

/// Lists longer than this read every row instead: past it, per-key lookups
/// stop paying for themselves against one ordered walk.
const MAX_POINT_LIST: usize = 1024;

/// The keys of an `IN` list on a one-column primary key.
fn point_list<V: Clone>(table: &TableDef, comparisons: &Comparisons<V>) -> Option<AccessPath<V>> {
    let [column] = table.primary_key.as_slice() else {
        return None;
    };
    let items = comparisons.list(*column)?;
    (items.len() <= MAX_POINT_LIST).then(|| AccessPath::Points(items.to_vec()))
}

fn point_key<V: Clone>(table: &TableDef, comparisons: &Comparisons<V>) -> Option<Vec<V>> {
    if table.primary_key.is_empty() {
        return None;
    }
    table
        .primary_key
        .iter()
        .map(|column| comparisons.equality(*column).cloned())
        .collect()
}

/// Expand bounded IN lists only on leading key columns. The residual predicate
/// remains responsible for any additional constraints. Encoded ranges are
/// deduplicated by the executor after binding and collation normalization.
fn primary_ranges<V: Clone>(
    table: &TableDef,
    comparisons: &Comparisons<V>,
) -> Option<AccessPath<V>> {
    let mut prefixes: Vec<Vec<V>> = vec![Vec::new()];
    let mut used_list = false;
    let mut next = None;
    for &column in &table.primary_key {
        if let Some(value) = comparisons.equality(column) {
            for prefix in &mut prefixes {
                prefix.push(value.clone());
            }
        } else if let Some(items) = comparisons.list(column) {
            if items.is_empty() || prefixes.len().checked_mul(items.len())? > MAX_POINT_LIST {
                return None;
            }
            used_list = true;
            prefixes = prefixes
                .iter()
                .flat_map(|prefix| {
                    items.iter().map(move |item| {
                        let mut extended = prefix.clone();
                        extended.push(item.clone());
                        extended
                    })
                })
                .collect();
        } else {
            next = Some(column);
            break;
        }
    }
    if !used_list {
        return None;
    }
    let mut lower = None;
    let mut upper = None;
    if let Some(column) = next {
        for (op, value) in comparisons.ranges(column) {
            let bound = |inclusive| {
                Some(KeyBound {
                    value: value.clone(),
                    inclusive,
                })
            };
            match op {
                CompareOp::Eq => {
                    lower = bound(true);
                    upper = bound(true);
                }
                CompareOp::Gt => lower = bound(false),
                CompareOp::GtEq => lower = bound(true),
                CompareOp::Lt => upper = bound(false),
                CompareOp::LtEq => upper = bound(true),
                CompareOp::NotEq => {}
            }
        }
    }
    Some(AccessPath::PrimaryRanges(
        prefixes
            .into_iter()
            .map(|prefix| PrimaryRange {
                prefix,
                lower: lower.clone(),
                upper: upper.clone(),
            })
            .collect(),
    ))
}

fn primary_range<V: Clone>(
    table: &TableDef,
    comparisons: &Comparisons<V>,
) -> Option<AccessPath<V>> {
    let mut prefix = Vec::new();
    let mut open = None;
    for column in &table.primary_key {
        match comparisons.equality(*column) {
            Some(value) => prefix.push(value.clone()),
            None => {
                open = Some(*column);
                break;
            }
        }
    }
    let mut lower = None;
    let mut upper = None;
    for (op, value) in comparisons.ranges(open?) {
        let bound = |inclusive| {
            Some(KeyBound {
                value: value.clone(),
                inclusive,
            })
        };
        match op {
            CompareOp::Eq => {
                lower = bound(true);
                upper = bound(true);
            }
            CompareOp::Gt => lower = bound(false),
            CompareOp::GtEq => lower = bound(true),
            CompareOp::Lt => upper = bound(false),
            CompareOp::LtEq => upper = bound(true),
            CompareOp::NotEq => {}
        }
    }
    (!prefix.is_empty() || lower.is_some() || upper.is_some()).then_some(AccessPath::PrimaryRange {
        prefix,
        lower,
        upper,
    })
}

fn index_range<V: Clone + PartialEq>(
    table: &TableDef,
    comparisons: &Comparisons<V>,
) -> Option<AccessPath<V>> {
    let mut best: Option<(usize, usize, AccessPath<V>)> = None;
    for index in table.usable_indexes() {
        if index.columns.is_empty() {
            continue;
        }
        let mut prefix = Vec::new();
        for column in &index.columns {
            let Some(value) = comparisons.equality(column.column_idx) else {
                break;
            };
            prefix.push(value.clone());
        }
        let mut lower = None;
        let mut upper = None;
        if let Some(next) = index.columns.get(prefix.len()) {
            // Encoded descending components preserve equality, but their
            // range bounds would need reversed endpoints.
            if next.desc && prefix.is_empty() {
                continue;
            }
            if !next.desc {
                for (op, value) in comparisons.ranges(next.column_idx) {
                    let bound = |inclusive| KeyBound {
                        value: value.clone(),
                        inclusive,
                    };
                    match op {
                        CompareOp::Gt => {
                            lower.get_or_insert_with(|| bound(false));
                        }
                        CompareOp::GtEq => {
                            lower.get_or_insert_with(|| bound(true));
                        }
                        CompareOp::Lt => {
                            upper.get_or_insert_with(|| bound(false));
                        }
                        CompareOp::LtEq => {
                            upper.get_or_insert_with(|| bound(true));
                        }
                        CompareOp::Eq | CompareOp::NotEq => {}
                    }
                }
            }
        }
        if prefix.is_empty() && lower.is_none() && upper.is_none() {
            continue;
        }
        let score = (
            prefix.len(),
            usize::from(lower.is_some()) + usize::from(upper.is_some()),
        );
        if best
            .as_ref()
            .is_none_or(|(eq, bounds, _)| score > (*eq, *bounds))
        {
            best = Some((
                score.0,
                score.1,
                AccessPath::IndexRange {
                    index_id: index.id,
                    prefix,
                    lower,
                    upper,
                },
            ));
        }
    }
    best.map(|(_, _, path)| path)
}

/// Typed literal comparisons on direct partitioning key columns, for
/// partition pruning. Temporal extraction functions are evaluated by row
/// routing, not inferred from raw-column predicates here.
pub fn partition_bounds(
    table: &TableDef,
    predicate: Option<&BoundExpr>,
) -> Vec<(usize, CompareOp, Value)> {
    let Some(partition) = &table.partition else {
        return Vec::new();
    };
    let comparisons = literal_comparisons(predicate, table);
    partition
        .direct_key_columns()
        .into_iter()
        .flat_map(|column| {
            comparisons
                .ranges(column)
                .iter()
                .map(move |(op, value)| (column, *op, value.clone()))
        })
        .collect()
}

#[derive(Default)]
struct ExactStats {
    total: usize,
    equalities: usize,
    lower_bounds: usize,
    upper_bounds: usize,
    columns: BTreeSet<usize>,
}

impl ExactStats {
    fn record(&mut self, column: usize, op: CompareOp) {
        self.total += 1;
        self.columns.insert(column);
        match op {
            CompareOp::Eq => self.equalities += 1,
            CompareOp::Gt | CompareOp::GtEq => self.lower_bounds += 1,
            CompareOp::Lt | CompareOp::LtEq => self.upper_bounds += 1,
            CompareOp::NotEq => {}
        }
    }
}

/// Whether every conjunct of `expr` is a comparison with an exact key value.
fn collect_exact(
    expr: ExprRef<'_>,
    table: &TableDef,
    exact: &dyn Fn(&TableDef, usize, ExprRef<'_>) -> bool,
    stats: &mut ExactStats,
) -> bool {
    match expr.node() {
        ExprKind::Binary {
            left,
            op: BinaryOp::And,
            right,
        } => collect_exact(left, table, exact, stats) && collect_exact(right, table, exact, stats),
        ExprKind::Binary { left, op, right } => {
            let Some(op) = comparison(op) else {
                return false;
            };
            match (left.node(), right.node()) {
                (ExprKind::Column { index, .. }, _) if exact(table, *index, right) => {
                    stats.record(*index, op);
                    true
                }
                (_, ExprKind::Column { index, .. }) if exact(table, *index, left) => {
                    stats.record(*index, op.flip());
                    true
                }
                _ => false,
            }
        }
        ExprKind::Between {
            expr,
            negated: false,
            low,
            high,
        } => {
            let ExprKind::Column { index, .. } = expr.node() else {
                return false;
            };
            if !exact(table, *index, low) || !exact(table, *index, high) {
                return false;
            }
            stats.record(*index, CompareOp::GtEq);
            stats.record(*index, CompareOp::LtEq);
            true
        }
        _ => false,
    }
}

/// Conservative test for predicates whose key range is exactly the predicate,
/// so the residual filter may be omitted: one column with at most one lower
/// and one upper bound, or one equality. A forced base scan enforces nothing.
pub fn exactly_enforced(predicate: &BoundExpr, table: &TableDef, force_base: bool) -> bool {
    enforced(
        predicate,
        table,
        force_base,
        &|table, column, operand| matches!(operand.node(), ExprKind::Literal(value) if literal_key(table, column, value).is_some()),
    )
}

/// Whether an `IN` list alone reads exactly the rows it accepts: each item is
/// a key of the leading primary-key column, or NULL, which accepts no row.
fn list_enforced(
    table: &TableDef,
    column: usize,
    list: ExprList<'_>,
    exact: &dyn Fn(&TableDef, usize, ExprRef<'_>) -> bool,
) -> bool {
    let null = |item: ExprRef<'_>| matches!(item.node(), ExprKind::Literal(Value::Null));
    table.primary_key.first() == Some(&column)
        && list.len() <= MAX_POINT_LIST
        && list.iter().any(|item| !null(item))
        && list
            .iter()
            .all(|item| null(item) || exact(table, column, item))
}

/// What a compiled access may treat as an exact key: binding guards it.
fn is_exact_operand(table: &TableDef, column: usize, operand: ExprRef<'_>) -> bool {
    match operand.node() {
        ExprKind::Literal(value) => literal_key(table, column, value).is_some(),
        _ => is_key_operand(operand),
    }
}

fn enforced(
    predicate: &BoundExpr,
    table: &TableDef,
    force_base: bool,
    exact: &dyn Fn(&TableDef, usize, ExprRef<'_>) -> bool,
) -> bool {
    if let ExprKind::InList {
        expr,
        list,
        negated: false,
    } = predicate.node()
    {
        return !force_base
            && matches!(expr.node(), ExprKind::Column { index, .. }
                if list_enforced(table, *index, list, exact));
    }
    let mut stats = ExactStats::default();
    if force_base
        || !collect_exact(predicate.as_ref(), table, exact, &mut stats)
        || stats.total == 0
        || stats.columns.len() != 1
    {
        return false;
    }
    if stats.equalities > 0 {
        // Repeated equalities can contradict; the analysis keeps only one.
        if stats.total != 1 {
            return false;
        }
    } else if stats.lower_bounds > 1
        || stats.upper_bounds > 1
        || stats.total != stats.lower_bounds + stats.upper_bounds
    {
        return false;
    }
    let Some(&column) = stats.columns.iter().next() else {
        return false;
    };
    if table.primary_key.first() == Some(&column) {
        return true;
    }
    stats.total == 1
        && stats.equalities == 1
        && table.usable_indexes().any(|index| {
            index
                .columns
                .first()
                .is_some_and(|first| first.column_idx == column)
        })
}

/// Structural ordering proof: a single-column ascending index range pinned to
/// one value yields rows in ascending primary-key order. The primary key is
/// unique, so this is a uniqueness proof as well.
pub fn equality_key_ordering<V: PartialEq>(
    table: &TableDef,
    path: &AccessPath<V>,
) -> Option<Vec<usize>> {
    let AccessPath::IndexRange {
        index_id,
        prefix,
        lower: None,
        upper: None,
    } = path
    else {
        return None;
    };
    if prefix.len() != 1 {
        return None;
    }
    let index = table.usable_indexes().find(|index| index.id == *index_id)?;
    if index.columns.len() != 1 || index.columns[0].desc || table.primary_key.is_empty() {
        return None;
    }
    Some(table.primary_key.clone())
}

/// One ORDER BY term over a table column.
#[derive(Debug, Clone, Copy)]
pub struct ScanOrderKey {
    pub column: usize,
    pub desc: bool,
    pub nulls_first: bool,
}

/// Whether reading row keys forward (`false`) or backward (`true`) satisfies
/// `keys`, which must be a primary-key prefix in one direction.
fn primary_direction(table: &TableDef, keys: &[ScanOrderKey]) -> Option<bool> {
    if keys.len() > table.primary_key.len() {
        return None;
    }
    let reverse = keys.first()?.desc;
    keys.iter()
        .zip(&table.primary_key)
        .all(|(key, column)| key.column == *column && key.desc == reverse)
        .then_some(reverse)
}

/// Whether walking `index` forward or backward satisfies `keys`. Leading
/// index columns pinned by an equality are constants and may be skipped; past
/// the last index column, entries order by primary key ascending.
fn index_direction<V: Clone>(
    table: &TableDef,
    index: &IndexDef,
    keys: &[ScanOrderKey],
    comparisons: &Comparisons<V>,
) -> Option<bool> {
    let mut position = 0;
    while position < index.columns.len()
        && comparisons
            .equality(index.columns[position].column_idx)
            .is_some()
        && keys
            .first()
            .is_some_and(|key| key.column != index.columns[position].column_idx)
    {
        position += 1;
    }
    let mut pk = table.primary_key.iter();
    let mut reverse = None;
    for key in keys {
        let (column, stored_desc) = match index.columns.get(position) {
            Some(column) => (column.column_idx, column.desc),
            None => (*pk.next()?, false),
        };
        position += 1;
        if column != key.column {
            return None;
        }
        let direction = key.desc != stored_desc;
        if *reverse.get_or_insert(direction) != direction {
            return None;
        }
        // NULL encodes below every value, and a descending column inverts the
        // bytes, so the scan meets NULLs first exactly when this holds.
        let definition = table.columns.get(column)?;
        let never_null = !definition.nullable
            || comparisons.equality(column).is_some()
            || !comparisons.ranges(column).is_empty();
        if !never_null && key.nulls_first != (stored_desc == direction) {
            return None;
        }
    }
    reverse
}

/// A walk that yields rows in a requested order.
#[derive(Debug, Clone)]
pub struct OrderedAccess<V = Value> {
    pub path: AccessPath<V>,
    pub reverse: bool,
}

/// The walk of `path` that yields rows in `keys` order, if a key or index
/// order provides it. `limited` says the consumer stops early, which is what
/// makes walking a whole index (one row probe per entry) cheaper than scanning
/// and sorting.
fn order_walk<V: Clone>(
    table: &TableDef,
    path: &AccessPath<V>,
    keys: &[ScanOrderKey],
    comparisons: &Comparisons<V>,
    limited: bool,
) -> Option<OrderedAccess<V>> {
    if keys.is_empty() {
        return None;
    }
    let keep = |reverse| {
        Some(OrderedAccess {
            path: path.clone(),
            reverse,
        })
    };
    match path {
        AccessPath::Point(_) => keep(false),
        AccessPath::PrimaryRange { .. } | AccessPath::PrimaryRanges(_) | AccessPath::Points(_) => {
            keep(primary_direction(table, keys)?)
        }
        AccessPath::Full => {
            if let Some(reverse) = primary_direction(table, keys) {
                return keep(reverse);
            }
            if !limited {
                return None;
            }
            table.usable_indexes().find_map(|index| {
                let reverse = index_direction(table, index, keys, comparisons)?;
                Some(OrderedAccess {
                    path: AccessPath::IndexRange {
                        index_id: index.id,
                        prefix: Vec::new(),
                        lower: None,
                        upper: None,
                    },
                    reverse,
                })
            })
        }
        AccessPath::IndexRange { index_id, .. } => {
            let index = table.usable_indexes().find(|index| index.id == *index_id)?;
            keep(index_direction(table, index, keys, comparisons)?)
        }
    }
}

/// The ways to probe `table` with equalities on `key_columns`, in the order
/// [`choose_access`] would prefer them.
pub fn probe_shapes(table: &TableDef, key_columns: &[usize]) -> Vec<ProbeShape> {
    let position = |column: usize| key_columns.iter().position(|key| *key == column);
    let mut shapes = Vec::new();
    let prefix: Vec<usize> = table
        .primary_key
        .iter()
        .map_while(|column| position(*column))
        .collect();
    if !prefix.is_empty() {
        if prefix.len() == table.primary_key.len() {
            shapes.push(ProbeShape::Point {
                positions: prefix.clone(),
            });
        }
        shapes.push(ProbeShape::PrimaryPrefix { positions: prefix });
    }
    for index in table.usable_indexes() {
        if let Some(position) = index
            .columns
            .first()
            .and_then(|column| position(column.column_idx))
        {
            shapes.push(ProbeShape::IndexEq {
                index_id: index.id,
                position,
            });
        }
    }
    shapes
}
