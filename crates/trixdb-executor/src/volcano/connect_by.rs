//! Hierarchical START WITH / CONNECT BY execution operator.

use trixdb_core::{ColumnMeta, DbError, Row, Value};

use super::{
    Executor, OperatorLimits, RowBuf, VolcanoExpr, compare_keys_for_sort, estimate_row_bytes,
    sort_domain,
};
use trixdb_ir::spec::{HierarchyExtras, HierarchyPath, WindowOrderKey};

pub struct ConnectByExec<E: VolcanoExpr> {
    input: Option<Box<dyn Executor>>,
    schema: Vec<ColumnMeta>,
    condition: E,
    start_with: Option<E>,
    nocycle: bool,
    /// Oracle activates loop detection only when the connect condition
    /// references PRIOR — verified against Oracle XE 11: the row-generator
    /// idiom `CONNECT BY LEVEL <= n` over DUAL traverses the same row as its
    /// own descendant indefinitely without ORA-01436, while the same shape
    /// with any PRIOR reference (even `PRIOR 1 = 1`) errors immediately.
    detect_loops: bool,
    scan_width: usize,
    /// Base rows, materialized once on the first pull. Random access is
    /// inherent to the algorithm — descendants of each parent are found by
    /// scanning the base relation — so this is irreducible operator memory
    /// and stays workspace-charged.
    base: Option<Vec<Row>>,
    /// Root base-row indices in scan order, with `next_root` the cursor.
    roots: Vec<usize>,
    next_root: usize,
    /// The traversal stack IS the ancestor path of the node most recently
    /// emitted: each frame is one not-yet-exhausted ancestor. Depth-first
    /// pre-order emerges from descending on first child discovery and
    /// resuming the parent scan when a frame exhausts.
    stack: Vec<ConnectByFrame>,
    initialized: bool,
    limits: OperatorLimits,
    siblings: Vec<WindowOrderKey<E>>,
    paths: Vec<HierarchyPath<E>>,
    wants_leaf: bool,
}

/// One not-yet-exhausted ancestor in the incremental traversal. `scan_pos`
/// resumes the base-row scan for the next child exactly where the previous
/// descent interrupted it — children are discovered lazily instead of
/// pre-collected, so memory per level is this fixed-size frame regardless
/// of fan-out.
struct ConnectByFrame {
    node: usize,
    level: i64,
    scan_pos: usize,
    /// The path columns of this node, which its children extend.
    path_values: Vec<Value>,
}

impl<E: VolcanoExpr> ConnectByExec::<E> {
    pub fn new(
        input: Box<dyn Executor>,
        condition: E,
        start_with: Option<E>,
        nocycle: bool,
        detect_loops: bool,
        scan_width: usize,
    ) -> Self {
        Self {
            input: Some(input),
            schema: Vec::new(),
            condition,
            start_with,
            nocycle,
            detect_loops,
            scan_width,
            base: None,
            roots: Vec::new(),
            next_root: 0,
            stack: Vec::new(),
            initialized: false,
            limits: OperatorLimits::default(),
            siblings: Vec::new(),
            paths: Vec::new(),
            wants_leaf: false,
        }
    }

    pub fn with_extras(mut self, extras: HierarchyExtras<E>, schema: Vec<ColumnMeta>) -> Self {
        self.siblings = extras.siblings;
        self.paths = extras.paths;
        self.wants_leaf = extras.wants_leaf;
        self.schema = schema;
        self
    }

    pub fn with_limits(mut self, limits: OperatorLimits) -> Self {
        self.limits = limits;
        self
    }

    /// One-time initialization: materialize the base relation and select
    /// roots. Output rows are never pre-materialized — traversal state is
    /// the frame stack alone, so a 4KiB-budgeted `LEVEL <= 1000` query
    /// emits its first row after examining exactly one base row.
    fn initialize(&mut self) -> Result<(), DbError> {
        let mut input = self.input.take().expect("initialize once");
        let mut rows: Vec<Row> = Vec::new();
        let mut examined = 0u64;
        while let Some(row) = input.next_row()? {
            examined += 1;
            self.limits.poll_cancel(examined)?;
            self.limits
                .charge_workspace(estimate_row_bytes(&row), "connect by")?;
            rows.push(row);
        }

        // Siblings are visited in scan order, so ordering the base orders
        // every sibling group, the roots included.
        if !self.siblings.is_empty() {
            let mut keyed = rows
                .into_iter()
                .map(|row| {
                    let keys = self
                        .siblings
                        .iter()
                        .map(|key| key.expr.eval_row(&row))
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok((keys, row))
                })
                .collect::<Result<Vec<_>, DbError>>()?;
            let domains: Vec<_> = self
                .siblings
                .iter()
                .map(|key| sort_domain(&key.expr.expr_type()))
                .collect();
            keyed.sort_by(|a, b| {
                self.siblings
                    .iter()
                    .zip(&domains)
                    .zip(a.0.iter().zip(&b.0))
                    .map(|((key, domain), (x, y))| {
                        compare_keys_for_sort(domain.as_ref(), x, y, key.desc, key.nulls_first)
                    })
                    .find(|ordering| ordering.is_ne())
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            rows = keyed.into_iter().map(|(_, row)| row).collect();
        }

        // Root selection: START WITH filters the base rows with ordinary
        // single-row semantics; without it every row is a root.
        let mut roots = Vec::new();
        for (index, row) in rows.iter().enumerate() {
            let is_root = match &self.start_with {
                Some(expr) => expr.eval_row(row)?.truthy() == Some(true),
                None => true,
            };
            if is_root {
                roots.push(index);
            }
        }
        self.base = Some(rows);
        self.roots = roots;
        Ok(())
    }

    /// Does the connect condition hold with `candidate` as the child and
    /// `parent` as the PRIOR side? The candidate's prospective level inside
    /// the condition is parent + 1 — what makes the row-generator idiom
    /// `CONNECT BY LEVEL <= n` terminate at exactly n rows.
    fn condition_holds(
        &mut self,
        candidate: usize,
        parent: usize,
        parent_level: i64,
    ) -> Result<bool, DbError> {
        let width = self.scan_width;
        let rows = self.base.as_ref().expect("initialized");
        let mut scratch: Vec<Value> = Vec::with_capacity(2 * (width + 1));
        scratch.extend_from_slice(&rows[candidate].values);
        scratch.push(Value::Int64(parent_level + 1));
        scratch.extend_from_slice(&rows[parent].values);
        scratch.push(Value::Int64(parent_level));
        debug_assert_eq!(scratch.len(), 2 * (width + 1));
        let scratch_row = Row::new(scratch);
        Ok(self.condition.eval_row(&scratch_row)?.truthy() == Some(true))
    }

    /// Whether `index`, just entered at `level`, has no child, and whether
    /// one of its children is already on its path.
    fn leaf_and_cycle(&mut self, index: usize, level: i64) -> Result<(bool, bool), DbError> {
        let (mut leaf, mut cycle) = (true, false);
        let base_len = self.base.as_ref().expect("initialized").len();
        for candidate in 0..base_len {
            self.limits.cancel.check()?;
            if self.condition_holds(candidate, index, level)? {
                if self.detect_loops && self.stack.iter().any(|frame| frame.node == candidate) {
                    cycle = true;
                } else {
                    leaf = false;
                }
            }
        }
        Ok((leaf, cycle))
    }

    /// Push the frame of `index` and build its output row.
    fn enter(&mut self, index: usize, level: i64) -> Result<Row, DbError> {
        // The traversal position of one ancestor, plus the path text it holds.
        const POSITION_BYTES: usize = 3 * std::mem::size_of::<usize>();
        self.limits
            .charge_workspace(POSITION_BYTES as u64, "connect by")?;
        let base = &self.base.as_ref().expect("initialized")[index];
        let parent = self.stack.last().map(|frame| &frame.path_values);
        let path_values = self
            .paths
            .iter()
            .enumerate()
            .map(|(at, path)| {
                Ok(match (path, parent) {
                    (HierarchyPath::<E>::Root(_), Some(parent)) => parent[at].clone(),
                    (HierarchyPath::<E>::Root(expr), None) => expr.eval_row(base)?,
                    (HierarchyPath::<E>::Path(expr, separator), parent) => {
                        let mut text = match parent {
                            Some(parent) => E::display(&parent[at]),
                            None => String::new(),
                        };
                        text.push_str(separator);
                        let value = expr.eval_row(base)?;
                        if !value.is_null() {
                            text.push_str(&E::display(&value));
                        }
                        Value::Varchar(text)
                    }
                })
            })
            .collect::<Result<Vec<_>, DbError>>()?;
        if !path_values.is_empty() {
            let path = Row::new(path_values.clone());
            self.limits
                .charge_workspace(estimate_row_bytes(&path), "connect by")?;
        }
        let mut emitted = base.clone();
        self.stack.push(ConnectByFrame {
            node: index,
            level,
            scan_pos: 0,
            path_values,
        });
        let (leaf, cycle) = if self.wants_leaf {
            let (leaf, cycle) = self.leaf_and_cycle(index, level)?;
            (
                Value::Int64(i64::from(leaf)),
                Value::Int64(i64::from(cycle)),
            )
        } else {
            (Value::Null, Value::Null)
        };
        emitted.values.extend([Value::Int64(level), leaf, cycle]);
        let frame = self.stack.last().expect("just pushed");
        emitted.values.extend(frame.path_values.iter().cloned());
        Ok(emitted)
    }

    /// Advance the depth-first pre-order traversal by one emitted row.
    ///
    /// Memory is bounded by the traversal state, not the output volume:
    /// the frame stack grows with depth (a fixed-size frame per ancestor,
    /// workspace-charged) while emitted rows are handed off and dropped.
    /// This is what allows `CONNECT BY LEVEL <= 1000 FETCH FIRST 1` to
    /// complete under a workspace budget far smaller than the total row
    /// volume — the eager implementation charged every output row into
    /// workspace before emitting the first, so even one-row consumers
    /// failed the budget.
    fn advance(&mut self) -> Result<Option<Row>, DbError> {
        loop {
            self.limits.cancel.check()?;
            if let Some(top) = self.stack.last() {
                let parent = top.node;
                let parent_level = top.level;
                let base_len = self.base.as_ref().expect("initialized").len();
                let mut found: Option<usize> = None;
                while self.stack.last().expect("top").scan_pos < base_len {
                    let candidate = self.stack.last_mut().expect("top").scan_pos;
                    self.stack.last_mut().expect("top").scan_pos += 1;
                    if self.condition_holds(candidate, parent, parent_level)? {
                        found = Some(candidate);
                        break;
                    }
                }
                match found {
                    Some(child) => {
                        // The frame stack is exactly the ancestor path of
                        // the child being entered — loop detection is path
                        // membership, Oracle's ROWID-equivalent semantics:
                        // a diamond (two disjoint paths) is not a loop and
                        // emits once per path.
                        let on_path = self.stack.iter().any(|frame| frame.node == child);
                        if self.detect_loops && on_path {
                            if self.nocycle {
                                continue;
                            }
                            return Err(DbError::ConnectByLoop);
                        }
                        return self.enter(child, parent_level + 1).map(Some);
                    }
                    None => {
                        // Frame exhausted: pop and resume the parent scan.
                        self.stack.pop();
                        continue;
                    }
                }
            }
            // Stack empty: enter the next root, or finish.
            if self.next_root < self.roots.len() {
                let root = self.roots[self.next_root];
                self.next_root += 1;
                return self.enter(root, 1).map(Some);
            }
            return Ok(None);
        }
    }
}

impl<E: VolcanoExpr> Executor for ConnectByExec::<E> {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        if !self.initialized {
            self.initialize()?;
            self.initialized = true;
        }
        match self.advance()? {
            Some(row) => {
                *out.values_mut() = row.values;
                Ok(true)
            }
            None => Ok(false),
        }
    }
}
