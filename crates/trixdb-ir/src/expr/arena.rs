//! The expression arena: one owned expression is a postorder node vector with
//! the root last. Every subtree is a contiguous slice, so borrowing a child
//! ([`ExprRef`]) and matching a node ([`ExprRef::node`]) allocate nothing, and
//! appending one arena to another rewrites no node.

use std::sync::Arc;

use trixdb_core::{DataType, DbError, Value};

use super::fold::{fold_node, stored_spelling, typed_bind};
use super::{AggregateSpec, ScalarFunc, SequenceOp, SubqueryHandle};
use crate::mysql::Env;
use crate::{BinaryOp, Quantified, UnaryOp};

/// An owned bound expression. Copies share the nodes, so handing a compiled
/// expression to the operators of an execution copies none of them.
#[derive(Clone)]
pub struct BoundExpr {
    nodes: Arc<Vec<ExprNode>>,
    /// What MySQL calls in it read of the statement being executed. Not part
    /// of what the expression is.
    env: Option<Arc<Env>>,
}

impl PartialEq for BoundExpr {
    fn eq(&self, other: &Self) -> bool {
        self.nodes == other.nodes
    }
}

/// A borrowed subtree of a [`BoundExpr`].
#[derive(Clone, Copy)]
pub struct ExprRef<'a>(&'a [ExprNode], Option<&'a Arc<Env>>);

#[derive(Clone, PartialEq)]
struct ExprNode {
    op: Op,
    /// Node count of the subtree ending at this node.
    size: u32,
}

/// A stored node. A child is the distance back from its parent to its root.
#[derive(Clone, PartialEq)]
enum Op {
    Literal(Value),
    BindSlot {
        index: usize,
        data_type: DataType,
    },
    Outer {
        index: usize,
        data_type: DataType,
        nullable: bool,
    },
    RuntimeSlot {
        slot: crate::RuntimeSlot,
        data_type: DataType,
    },
    SequenceRef {
        sequence_id: Option<u32>,
        schema: String,
        name: String,
        op: SequenceOp,
    },
    Column {
        index: usize,
        data_type: DataType,
        declared: String,
    },
    ScalarSubquery {
        slot: usize,
        data_type: DataType,
    },
    ScalarSubqueryEval {
        slot: usize,
        data_type: DataType,
        evaluator: SubqueryHandle,
    },
    InSubquery {
        expr: u32,
        list: u32,
        test: Quantified,
        negated: bool,
    },
    Unary {
        op: UnaryOp,
        expr: u32,
    },
    Binary {
        left: u32,
        op: BinaryOp,
        right: u32,
    },
    IsNull {
        expr: u32,
        negated: bool,
    },
    IsBool {
        expr: u32,
        value: bool,
        negated: bool,
    },
    Between {
        expr: u32,
        negated: bool,
        low: u32,
        high: u32,
    },
    InList {
        expr: u32,
        list: Box<[u32]>,
        negated: bool,
    },
    Like {
        expr: u32,
        negated: bool,
        pattern: u32,
        case_insensitive: bool,
        escape_char: Option<char>,
    },
    Scalar {
        func: ScalarFunc,
        args: Box<[u32]>,
    },
    Cast {
        expr: u32,
        data_type: DataType,
    },
    Case {
        operand: Option<u32>,
        conditions: Box<[(u32, u32)]>,
        else_result: Option<u32>,
    },
    Aggregate(Box<AggregateSpec>),
    AggregateRef(usize),
}

/// The values one execution puts in the slots of a compiled expression.
pub trait SlotValues {
    /// The bind at `index`. `declared` is the type of the slot, which is the
    /// unsized text type when the caller declared none.
    fn bind(&mut self, index: usize, declared: &DataType) -> Result<BoundExpr, DbError>;

    /// The bind at `index` as [`Self::bind`] fills it in: its value alone
    /// when that is a plain literal, which then needs no expression of its
    /// own.
    fn bind_filled(&mut self, index: usize, declared: &DataType) -> Result<Filled, DbError> {
        self.bind(index, declared).map(Filled::Expr)
    }

    /// A column of the enclosing block's row.
    fn outer(&mut self, index: usize) -> Result<Value, DbError>;

    /// A session value, as captured for the statement.
    fn runtime(&mut self, slot: &crate::RuntimeSlot) -> Result<Value, DbError>;
}

/// A filled bind slot.
pub enum Filled {
    /// A plain literal of this value.
    Value(Value),
    Expr(BoundExpr),
}

/// A bind under the type its slot carries. Only a declared slot has one.
pub fn bind_literal(value: Value, slot: &DataType) -> BoundExpr {
    let declared = (*slot != (DataType::Varchar { max_len: None })).then_some(slot);
    typed_bind(value, declared)
}

/// Whether [`bind_literal`] makes `value` a plain literal for `slot`, with
/// no conversion: the filled expression then evaluates to `value` itself.
pub fn bind_is_plain(value: &Value, slot: &DataType) -> bool {
    *slot == (DataType::Varchar { max_len: None }) || super::eval::literal_type(value) == *slot
}

/// Finish the operator that ends `out`, whose subtree starts at `start` and
/// holds a value that was not there when it was compiled.
fn settle(out: &mut Vec<ExprNode>, start: usize, env: Option<&Arc<Env>>) {
    let root = out.len() - 1;
    let mut edits: Vec<(usize, Value)> = Vec::new();
    {
        let expr = ExprRef(&out[start..], env);
        // The root position in `out` of the child at `offset`.
        let literal_at = |offset: u32| {
            let at = root - offset as usize;
            match &out[at].op {
                Op::Literal(value) => Some((at, value)),
                _ => None,
            }
        };
        let mut respell = |side: u32, literal: u32| {
            if let Some((at, value)) = literal_at(literal)
                && let Some(stored) = stored_spelling(expr.child(side), value)
            {
                edits.push((at, stored));
            }
        };
        match &out[root].op {
            Op::Binary {
                left,
                op:
                    BinaryOp::Eq
                    | BinaryOp::NotEq
                    | BinaryOp::Lt
                    | BinaryOp::LtEq
                    | BinaryOp::Gt
                    | BinaryOp::GtEq,
                right,
            } => {
                respell(*left, *right);
                respell(*right, *left);
            }
            Op::InList { expr, list, .. } => {
                for item in list {
                    respell(*expr, *item);
                }
            }
            _ => {}
        }
    }
    for (at, value) in edits {
        out[at].op = Op::Literal(value);
    }
    if let Some(folded) = fold_node(ExprRef(&out[start..], env)) {
        out.truncate(start);
        out.extend(folded.into_nodes());
    }
}

impl Op {
    fn is_slot(&self) -> bool {
        matches!(
            self,
            Self::BindSlot { .. } | Self::Outer { .. } | Self::RuntimeSlot { .. }
        )
    }

    /// Visit the child offsets in evaluation order.
    /// The child offsets in the order [`Self::for_each_child`] visits them.
    fn each_child(&self, mut f: impl FnMut(u32)) {
        match self {
            Self::Literal(_)
            | Self::BindSlot { .. }
            | Self::Outer { .. }
            | Self::RuntimeSlot { .. }
            | Self::SequenceRef { .. }
            | Self::Column { .. }
            | Self::ScalarSubquery { .. }
            | Self::ScalarSubqueryEval { .. }
            | Self::Aggregate(_)
            | Self::AggregateRef(_) => {}
            Self::Unary { expr, .. }
            | Self::IsNull { expr, .. }
            | Self::IsBool { expr, .. }
            | Self::Cast { expr, .. } => f(*expr),
            Self::InSubquery { expr, list, .. } => {
                f(*expr);
                f(*list);
            }
            Self::Binary { left, right, .. } => {
                f(*left);
                f(*right);
            }
            Self::Between {
                expr, low, high, ..
            } => {
                f(*expr);
                f(*low);
                f(*high);
            }
            Self::InList { expr, list, .. } => {
                f(*expr);
                list.iter().copied().for_each(f);
            }
            Self::Like { expr, pattern, .. } => {
                f(*expr);
                f(*pattern);
            }
            Self::Scalar { args, .. } => args.iter().copied().for_each(f),
            Self::Case {
                operand,
                conditions,
                else_result,
            } => {
                if let Some(operand) = operand {
                    f(*operand);
                }
                for (condition, result) in conditions.iter() {
                    f(*condition);
                    f(*result);
                }
                if let Some(else_result) = else_result {
                    f(*else_result);
                }
            }
        }
    }

    fn for_each_child(&mut self, mut f: impl FnMut(&mut u32)) {
        match self {
            Self::Literal(_)
            | Self::BindSlot { .. }
            | Self::Outer { .. }
            | Self::RuntimeSlot { .. }
            | Self::SequenceRef { .. }
            | Self::Column { .. }
            | Self::ScalarSubquery { .. }
            | Self::ScalarSubqueryEval { .. }
            | Self::Aggregate(_)
            | Self::AggregateRef(_) => {}
            Self::Unary { expr, .. }
            | Self::IsNull { expr, .. }
            | Self::IsBool { expr, .. }
            | Self::Cast { expr, .. } => f(expr),
            Self::InSubquery { expr, list, .. } => {
                f(expr);
                f(list);
            }
            Self::Binary { left, right, .. } => {
                f(left);
                f(right);
            }
            Self::Between {
                expr, low, high, ..
            } => {
                f(expr);
                f(low);
                f(high);
            }
            Self::InList { expr, list, .. } => {
                f(expr);
                list.iter_mut().for_each(f);
            }
            Self::Like { expr, pattern, .. } => {
                f(expr);
                f(pattern);
            }
            Self::Scalar { args, .. } => args.iter_mut().for_each(f),
            Self::Case {
                operand,
                conditions,
                else_result,
            } => {
                if let Some(operand) = operand {
                    f(operand);
                }
                for (condition, result) in conditions.iter_mut() {
                    f(condition);
                    f(result);
                }
                if let Some(else_result) = else_result {
                    f(else_result);
                }
            }
        }
    }
}

/// A matched node. Every field is a reference, as matching a borrowed
/// expression tree would bind it.
#[derive(Debug, Clone, Copy)]
pub enum ExprKind<'a> {
    Literal(&'a Value),
    /// Placeholder of a compiled query program; lowering fills in the
    /// execution's bind value before an operator owns the expression.
    BindSlot {
        index: &'a usize,
        data_type: &'a DataType,
    },
    /// Correlation: column `index` of the row of the enclosing query block.
    /// Only a compiled subquery program holds it; opening the program for
    /// one outer row fills in the value before an operator owns the
    /// expression.
    Outer {
        index: &'a usize,
        data_type: &'a DataType,
        nullable: &'a bool,
    },
    /// Dynamic session value slot resolved per execution from [`crate::RuntimeSlotFrame`]
    /// (G05.C, D10). Never folded into compiled literals, so prepared handles
    /// shared across sessions never inherit creator session state.
    RuntimeSlot {
        slot: &'a crate::RuntimeSlot,
        data_type: &'a DataType,
    },
    /// Unresolved-at-eval sequence pseudocolumn reference. Binding produces
    /// these only in legal positions; the execution pipeline resolves the
    /// catalog identity and materializes per-row values into literals before
    /// synchronous evaluation (Q2.2). Evaluating one directly is an internal
    /// error.
    SequenceRef {
        /// Catalog identity filled in by resolution; `None` until then.
        sequence_id: &'a Option<u32>,
        schema: &'a String,
        name: &'a String,
        op: &'a SequenceOp,
    },
    Column {
        index: &'a usize,
        data_type: &'a DataType,
        /// MySQL declaration captured from the binder scope. Empty when the
        /// column has no declaration domain beyond [`DataType`].
        declared: &'a String,
    },
    /// Scalar subquery placeholder. Binding captures the subquery AST into
    /// the binder's side table and emits this marker; the planner probe-plans
    /// the capture, rewrites every marker into an ordinary column reference
    /// against the subquery-eval operator's appended values, and only then
    /// is the expression evaluable. Evaluating one directly is an internal
    /// error — exactly like SequenceRef.
    ScalarSubquery {
        slot: &'a usize,
        data_type: &'a DataType,
    },
    /// Demand-driven scalar subquery reference: self-contained expression
    /// node produced by the planner's rewrite pass. Carrying the shared
    /// evaluator inside the expression makes evaluation lazy by construction
    /// — the subquery runs exactly when a consuming expression demands the
    /// value, so CASE/COALESCE branches that are never selected never run
    /// their subquery (Oracle-verified short-circuit semantics). The
    /// appended-column machinery does not exist for these.
    ScalarSubqueryEval {
        slot: &'a usize,
        data_type: &'a DataType,
        evaluator: &'a SubqueryHandle,
    },
    /// `expr IN (subquery)` or `expr op ANY|ALL (subquery)`. `list` is the subquery marker, rewritten to a
    /// [`ExprKind::ScalarSubqueryEval`] whose capture collects every row.
    InSubquery {
        expr: ExprRef<'a>,
        list: ExprRef<'a>,
        test: &'a Quantified,
        negated: &'a bool,
    },
    Unary {
        op: &'a UnaryOp,
        expr: ExprRef<'a>,
    },
    Binary {
        left: ExprRef<'a>,
        op: &'a BinaryOp,
        right: ExprRef<'a>,
    },
    IsNull {
        expr: ExprRef<'a>,
        negated: &'a bool,
    },
    IsBool {
        expr: ExprRef<'a>,
        value: &'a bool,
        negated: &'a bool,
    },
    Between {
        expr: ExprRef<'a>,
        negated: &'a bool,
        low: ExprRef<'a>,
        high: ExprRef<'a>,
    },
    InList {
        expr: ExprRef<'a>,
        list: ExprList<'a>,
        negated: &'a bool,
    },
    Like {
        expr: ExprRef<'a>,
        negated: &'a bool,
        pattern: ExprRef<'a>,
        case_insensitive: &'a bool,
        escape_char: &'a Option<char>,
    },
    Scalar {
        func: &'a ScalarFunc,
        args: ExprList<'a>,
    },
    Cast {
        expr: ExprRef<'a>,
        data_type: &'a DataType,
    },
    Case {
        operand: Option<ExprRef<'a>>,
        conditions: Arms<'a>,
        else_result: Option<ExprRef<'a>>,
    },
    Aggregate(&'a AggregateSpec),
    AggregateRef(&'a usize),
}

/// The variable-length children of a node.
#[derive(Clone, Copy)]
pub struct ExprList<'a> {
    nodes: &'a [ExprNode],
    offsets: &'a [u32],
    env: Option<&'a Arc<Env>>,
}

impl<'a> ExprList<'a> {
    /// An argument list with no expressions.
    pub const EMPTY: ExprList<'static> = ExprList {
        nodes: &[],
        offsets: &[],
        env: None,
    };

    /// The environment MySQL calls among the expressions are evaluated in.
    pub fn env(self) -> Option<&'a Arc<Env>> {
        self.env
    }

    pub fn len(self) -> usize {
        self.offsets.len()
    }

    pub fn is_empty(self) -> bool {
        self.offsets.is_empty()
    }

    /// The expression at `index`, which must be in bounds.
    pub fn at(self, index: usize) -> ExprRef<'a> {
        ExprRef(self.nodes, self.env).child(self.offsets[index])
    }

    pub fn get(self, index: usize) -> Option<ExprRef<'a>> {
        self.offsets
            .get(index)
            .map(|offset| ExprRef(self.nodes, self.env).child(*offset))
    }

    pub fn first(self) -> Option<ExprRef<'a>> {
        self.get(0)
    }

    pub fn last(self) -> Option<ExprRef<'a>> {
        self.len().checked_sub(1).map(|index| self.at(index))
    }

    /// The expressions in `range`.
    pub fn range(self, range: impl std::slice::SliceIndex<[u32], Output = [u32]>) -> Self {
        Self {
            nodes: self.nodes,
            offsets: &self.offsets[range],
            env: self.env,
        }
    }

    pub fn iter(self) -> ExprIter<'a> {
        ExprIter {
            nodes: self.nodes,
            offsets: self.offsets.iter(),
            env: self.env,
        }
    }

    pub fn to_vec(self) -> Vec<BoundExpr> {
        self.iter().map(ExprRef::to_expr).collect()
    }
}

impl<'a> IntoIterator for ExprList<'a> {
    type Item = ExprRef<'a>;
    type IntoIter = ExprIter<'a>;

    fn into_iter(self) -> ExprIter<'a> {
        self.iter()
    }
}

#[derive(Clone)]
pub struct ExprIter<'a> {
    nodes: &'a [ExprNode],
    offsets: std::slice::Iter<'a, u32>,
    env: Option<&'a Arc<Env>>,
}

impl<'a> Iterator for ExprIter<'a> {
    type Item = ExprRef<'a>;

    fn next(&mut self) -> Option<ExprRef<'a>> {
        self.offsets
            .next()
            .map(|offset| ExprRef(self.nodes, self.env).child(*offset))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.offsets.size_hint()
    }
}

impl DoubleEndedIterator for ExprIter<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.offsets
            .next_back()
            .map(|offset| ExprRef(self.nodes, self.env).child(*offset))
    }
}

impl ExactSizeIterator for ExprIter<'_> {}

impl std::fmt::Debug for ExprList<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

/// The `WHEN ... THEN` pairs of a CASE.
#[derive(Clone, Copy)]
pub struct Arms<'a> {
    nodes: &'a [ExprNode],
    offsets: &'a [(u32, u32)],
    env: Option<&'a Arc<Env>>,
}

impl<'a> Arms<'a> {
    pub fn len(self) -> usize {
        self.offsets.len()
    }

    pub fn is_empty(self) -> bool {
        self.offsets.is_empty()
    }

    pub fn iter(
        self,
    ) -> impl DoubleEndedIterator<Item = (ExprRef<'a>, ExprRef<'a>)> + ExactSizeIterator + Clone
    {
        let parent = ExprRef(self.nodes, self.env);
        self.offsets
            .iter()
            .map(move |(condition, result)| (parent.child(*condition), parent.child(*result)))
    }
}

impl<'a> IntoIterator for Arms<'a> {
    type Item = (ExprRef<'a>, ExprRef<'a>);
    type IntoIter = Box<dyn Iterator<Item = Self::Item> + 'a>;

    /// Allocates; evaluation uses [`Arms::iter`].
    fn into_iter(self) -> Self::IntoIter {
        Box::new(self.iter())
    }
}

impl std::fmt::Debug for Arms<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl<'a> ExprRef<'a> {
    /// The parameter or literal under a MySQL typing wrapper, which evaluates
    /// to it unchanged: MySQL types each parameter as its literal would be,
    /// both when the value is inlined and when a plan compiled for one set of
    /// bind types leaves a slot.
    pub fn typed_bind(self) -> Option<ExprRef<'a>> {
        let ExprKind::Scalar {
            func: ScalarFunc::MySql(call),
            args,
        } = self.node()
        else {
            return None;
        };
        if !matches!(
            call.func,
            crate::mysql::Func::Typed | crate::mysql::Func::SystemVariable
        ) || args.len() != 1
        {
            return None;
        }
        let inner = args.at(0);
        matches!(
            inner.node(),
            ExprKind::BindSlot { .. } | ExprKind::Literal(_)
        )
        .then_some(inner)
    }

    fn child(self, offset: u32) -> ExprRef<'a> {
        let end = self.0.len() - offset as usize;
        ExprRef(&self.0[end - self.0[end - 1].size as usize..end], self.1)
    }

    /// Visit the children in order without copying them, stopping at the
    /// first error.
    pub fn try_for_each_child<E>(
        self,
        mut f: impl FnMut(ExprRef<'a>) -> Result<(), E>,
    ) -> Result<(), E> {
        let mut result = Ok(());
        self.0[self.0.len() - 1].op.each_child(|offset| {
            if result.is_ok() {
                result = f(self.child(offset));
            }
        });
        result
    }

    /// Copy this subtree into its own arena.
    pub fn to_expr(self) -> BoundExpr {
        BoundExpr {
            nodes: Arc::new(self.0.to_vec()),
            env: self.1.cloned(),
        }
    }

    /// The environment MySQL calls below this node are evaluated in.
    pub fn env(self) -> Option<&'a Arc<Env>> {
        self.1
    }

    /// A number that tells this node from every other one alive.
    pub fn address(self) -> usize {
        self.0.as_ptr_range().end as usize
    }

    /// The value of a column of `row` or of a literal, without taking the
    /// node apart; `None` for any other expression.
    #[inline]
    pub(crate) fn leaf(self, row: &'a trixdb_core::Row) -> Option<&'a Value> {
        match &self.0[self.0.len() - 1].op {
            Op::Column { index, .. } => row.values.get(*index),
            Op::Literal(value) => Some(value),
            _ => None,
        }
    }

    pub fn node(self) -> ExprKind<'a> {
        let list = |offsets: &'a [u32]| ExprList {
            nodes: self.0,
            offsets,
            env: self.1,
        };
        match &self.0[self.0.len() - 1].op {
            Op::Literal(value) => ExprKind::Literal(value),
            Op::BindSlot { index, data_type } => ExprKind::BindSlot { index, data_type },
            Op::Outer {
                index,
                data_type,
                nullable,
            } => ExprKind::Outer {
                index,
                data_type,
                nullable,
            },
            Op::RuntimeSlot { slot, data_type } => ExprKind::RuntimeSlot { slot, data_type },
            Op::SequenceRef {
                sequence_id,
                schema,
                name,
                op,
            } => ExprKind::SequenceRef {
                sequence_id,
                schema,
                name,
                op,
            },
            Op::Column {
                index,
                data_type,
                declared,
            } => ExprKind::Column {
                index,
                data_type,
                declared,
            },
            Op::ScalarSubquery { slot, data_type } => ExprKind::ScalarSubquery { slot, data_type },
            Op::ScalarSubqueryEval {
                slot,
                data_type,
                evaluator,
            } => ExprKind::ScalarSubqueryEval {
                slot,
                data_type,
                evaluator,
            },
            Op::InSubquery {
                expr,
                list,
                test,
                negated,
            } => ExprKind::InSubquery {
                expr: self.child(*expr),
                list: self.child(*list),
                test,
                negated,
            },
            Op::Unary { op, expr } => ExprKind::Unary {
                op,
                expr: self.child(*expr),
            },
            Op::Binary { left, op, right } => ExprKind::Binary {
                left: self.child(*left),
                op,
                right: self.child(*right),
            },
            Op::IsNull { expr, negated } => ExprKind::IsNull {
                expr: self.child(*expr),
                negated,
            },
            Op::IsBool {
                expr,
                value,
                negated,
            } => ExprKind::IsBool {
                expr: self.child(*expr),
                value,
                negated,
            },
            Op::Between {
                expr,
                negated,
                low,
                high,
            } => ExprKind::Between {
                expr: self.child(*expr),
                negated,
                low: self.child(*low),
                high: self.child(*high),
            },
            Op::InList {
                expr,
                list: items,
                negated,
            } => ExprKind::InList {
                expr: self.child(*expr),
                list: list(items),
                negated,
            },
            Op::Like {
                expr,
                negated,
                pattern,
                case_insensitive,
                escape_char,
            } => ExprKind::Like {
                expr: self.child(*expr),
                negated,
                pattern: self.child(*pattern),
                case_insensitive,
                escape_char,
            },
            Op::Scalar { func, args } => ExprKind::Scalar {
                func,
                args: list(args),
            },
            Op::Cast { expr, data_type } => ExprKind::Cast {
                expr: self.child(*expr),
                data_type,
            },
            Op::Case {
                operand,
                conditions,
                else_result,
            } => ExprKind::Case {
                operand: operand.map(|offset| self.child(offset)),
                conditions: Arms {
                    nodes: self.0,
                    offsets: conditions,
                    env: self.1,
                },
                else_result: else_result.map(|offset| self.child(offset)),
            },
            Op::Aggregate(spec) => ExprKind::Aggregate(spec),
            Op::AggregateRef(index) => ExprKind::AggregateRef(index),
        }
    }

    /// Rebuild this node with every direct child replaced by `f` of it, called
    /// in evaluation order. Aggregate inputs are not children here.
    pub fn try_rebuild(
        self,
        mut f: impl FnMut(ExprRef<'a>) -> Result<BoundExpr, DbError>,
    ) -> Result<BoundExpr, DbError> {
        let mut op = self.0[self.0.len() - 1].op.clone();
        let mut children = Vec::new();
        let mut error = None;
        op.for_each_child(|offset| {
            if error.is_none() {
                match f(self.child(*offset)) {
                    Ok(child) => children.push(child),
                    Err(e) => error = Some(e),
                }
            }
        });
        match error {
            Some(error) => Err(error),
            None => {
                let built = BoundExpr::assemble(op, children);
                Ok(if self.1.is_some() {
                    built.with_env(self.1.cloned())
                } else {
                    built
                })
            }
        }
    }
}

impl<'a> From<&'a BoundExpr> for ExprRef<'a> {
    fn from(expr: &'a BoundExpr) -> Self {
        expr.as_ref()
    }
}

impl<'a> From<&'a Box<BoundExpr>> for ExprRef<'a> {
    fn from(expr: &'a Box<BoundExpr>) -> Self {
        BoundExpr::as_ref(expr)
    }
}

impl From<ExprRef<'_>> for BoundExpr {
    fn from(expr: ExprRef<'_>) -> Self {
        expr.to_expr()
    }
}

impl From<Box<BoundExpr>> for BoundExpr {
    fn from(expr: Box<BoundExpr>) -> Self {
        *expr
    }
}

impl PartialEq for ExprRef<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl std::fmt::Debug for ExprRef<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.node().fmt(f)
    }
}

impl std::fmt::Debug for BoundExpr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.as_ref().node().fmt(f)
    }
}

impl BoundExpr {
    /// Join the children's arenas and append the parent. `op` arrives with
    /// unset child offsets, one per child in evaluation order.
    fn assemble(mut op: Op, children: impl IntoIterator<Item = BoundExpr>) -> Self {
        let mut children = children.into_iter();
        let Some(first) = children.next() else {
            return Self::leaf(op);
        };
        let mut env = first.env.clone();
        let mut nodes = first.into_nodes();
        let mut roots = vec![nodes.len() - 1];
        for child in children {
            env = env.or_else(|| child.env.clone());
            nodes.append(&mut child.into_nodes());
            roots.push(nodes.len() - 1);
        }
        let at = nodes.len();
        let mut roots = roots.into_iter();
        op.for_each_child(|offset| {
            *offset = roots.next().map_or(0, |root| {
                u32::try_from(at - root).expect("expression too large")
            });
        });
        let size = u32::try_from(at + 1).expect("expression too large");
        nodes.push(ExprNode { op, size });
        Self {
            nodes: Arc::new(nodes),
            env,
        }
    }

    fn into_nodes(self) -> Vec<ExprNode> {
        Arc::try_unwrap(self.nodes).unwrap_or_else(|shared| shared.as_ref().clone())
    }

    fn leaf(op: Op) -> Self {
        Self {
            nodes: Arc::new(vec![ExprNode { op, size: 1 }]),
            env: None,
        }
    }

    /// The bind an expression that is only a bind slot reads, and the type
    /// it declares.
    pub fn lone_bind_slot(&self) -> Option<(usize, &DataType)> {
        match self.nodes.as_slice() {
            [
                ExprNode {
                    op: Op::BindSlot { index, data_type },
                    ..
                },
            ] => Some((*index, data_type)),
            _ => None,
        }
    }

    /// Whether the expression reads a value only an execution supplies.
    pub fn has_slots(&self) -> bool {
        self.nodes.iter().any(|node| node.op.is_slot())
    }

    /// Whether evaluation depends on the statement's environment: a MySQL call
    /// does, and a comparison whose values turn out to be of unlike types.
    pub fn needs_env(&self) -> bool {
        self.nodes.iter().any(|node| {
            matches!(
                node.op,
                Op::Scalar {
                    func: ScalarFunc::MySql(_),
                    ..
                } | Op::Binary { .. }
                    | Op::Between { .. }
                    | Op::InList { .. }
                    | Op::InSubquery { .. }
                    | Op::Case { .. }
                    | Op::Aggregate(_)
            )
        })
    }

    /// The same expression evaluated in `env`.
    pub fn with_env(mut self, env: Option<Arc<Env>>) -> Self {
        self.env = env;
        self
    }

    /// The expression with every slot replaced by its value for one execution.
    ///
    /// One pass over the arena writes each node once, whatever the shape of the
    /// tree. Only operators above a slot are revisited: their literals take the
    /// stored spelling of what they are compared with, and they fold when the
    /// values made them constant. Anything else was folded when it was compiled
    /// and is copied as it is. An expression without slots is shared.
    pub fn fill_slots(&self, values: &mut impl SlotValues) -> Result<Self, DbError> {
        if !self.has_slots() {
            return Ok(self.clone());
        }
        let nodes = self.nodes.as_slice();
        // A lone slot, such as an inserted parameter, is its filled value.
        if let [node] = nodes {
            let mut filled = match &node.op {
                Op::BindSlot { index, data_type } => values.bind(*index, data_type)?,
                Op::Outer { index, .. } => Self::literal(values.outer(*index)?),
                Op::RuntimeSlot { slot, .. } => Self::literal(values.runtime(slot)?),
                _ => unreachable!("an expression with slots of one node is a slot"),
            };
            if filled.env.is_none() {
                filled.env = self.env.clone();
            }
            return Ok(filled);
        }
        #[cfg(feature = "test-support")]
        super::work::filled(nodes.len());
        let mut out: Vec<ExprNode> = Vec::with_capacity(nodes.len() + 4);
        // By old position: where the subtree rooted there starts and ends in
        // `out`, and whether a slot was filled in it.
        let mut placed: Vec<(u32, u32, bool)> = Vec::with_capacity(nodes.len());
        for (at, node) in nodes.iter().enumerate() {
            // A filled value is one literal node, pushed as it is.
            let filled = match &node.op {
                Op::BindSlot { index, data_type } => Some(values.bind_filled(*index, data_type)?),
                Op::Outer { index, .. } => Some(Filled::Value(values.outer(*index)?)),
                Op::RuntimeSlot { slot, .. } => Some(Filled::Value(values.runtime(slot)?)),
                _ => None,
            };
            if let Some(filled) = filled {
                let start = out.len();
                match filled {
                    Filled::Value(value) => out.push(ExprNode {
                        op: Op::Literal(value),
                        size: 1,
                    }),
                    Filled::Expr(expr) => out.extend(expr.into_nodes()),
                }
                placed.push((start as u32, out.len() as u32 - 1, true));
                continue;
            }
            // The first leaf of a subtree is also where the subtree starts.
            let first = at + 1 - node.size as usize;
            let start = if first == at {
                out.len() as u32
            } else {
                placed[first].0
            };
            let root = out.len() as u32;
            let mut op = node.op.clone();
            let mut changed = false;
            op.for_each_child(|offset| {
                let (_, child, filled) = placed[at - *offset as usize];
                changed |= filled;
                *offset = root - child;
            });
            out.push(ExprNode {
                op,
                size: root - start + 1,
            });
            if changed {
                settle(&mut out, start as usize, self.env.as_ref());
            }
            placed.push((start, out.len() as u32 - 1, changed));
        }
        Ok(Self {
            nodes: Arc::new(out),
            env: self.env.clone(),
        })
    }

    #[allow(clippy::should_implement_trait)]
    pub fn as_ref(&self) -> ExprRef<'_> {
        ExprRef(&self.nodes, self.env.as_ref())
    }

    pub fn node(&self) -> ExprKind<'_> {
        self.as_ref().node()
    }

    /// The value of a literal expression, for rewriting it in place.
    pub fn literal_mut(&mut self) -> Option<&mut Value> {
        match Arc::make_mut(&mut self.nodes)
            .last_mut()
            .map(|node| &mut node.op)
        {
            Some(Op::Literal(value)) => Some(value),
            _ => None,
        }
    }

    /// The declared type of a bind placeholder, for retyping it in place.
    pub fn bind_slot_type_mut(&mut self) -> Option<&mut DataType> {
        match Arc::make_mut(&mut self.nodes)
            .last_mut()
            .map(|node| &mut node.op)
        {
            Some(Op::BindSlot { data_type, .. }) => Some(data_type),
            _ => None,
        }
    }

    pub fn literal(value: Value) -> Self {
        Self::leaf(Op::Literal(value))
    }

    pub fn bind_slot(index: usize, data_type: DataType) -> Self {
        Self::leaf(Op::BindSlot { index, data_type })
    }

    pub fn outer(index: usize, data_type: DataType, nullable: bool) -> Self {
        Self::leaf(Op::Outer {
            index,
            data_type,
            nullable,
        })
    }

    pub fn runtime_slot(slot: crate::RuntimeSlot, data_type: DataType) -> Self {
        Self::leaf(Op::RuntimeSlot { slot, data_type })
    }

    pub fn sequence_ref(
        sequence_id: Option<u32>,
        schema: String,
        name: String,
        op: SequenceOp,
    ) -> Self {
        Self::leaf(Op::SequenceRef {
            sequence_id,
            schema,
            name,
            op,
        })
    }

    pub fn column(index: usize, data_type: DataType, declared: String) -> Self {
        Self::leaf(Op::Column {
            index,
            data_type,
            declared,
        })
    }

    pub fn scalar_subquery(slot: usize, data_type: DataType) -> Self {
        Self::leaf(Op::ScalarSubquery { slot, data_type })
    }

    pub fn scalar_subquery_eval(
        slot: usize,
        data_type: DataType,
        evaluator: SubqueryHandle,
    ) -> Self {
        Self::leaf(Op::ScalarSubqueryEval {
            slot,
            data_type,
            evaluator,
        })
    }

    pub fn in_subquery(
        expr: impl Into<Self>,
        list: impl Into<Self>,
        test: Quantified,
        negated: bool,
    ) -> Self {
        let op = Op::InSubquery {
            expr: 0,
            list: 0,
            test,
            negated,
        };
        Self::assemble(op, [expr.into(), list.into()])
    }

    pub fn unary(op: UnaryOp, expr: impl Into<Self>) -> Self {
        Self::assemble(Op::Unary { op, expr: 0 }, [expr.into()])
    }

    pub fn binary(left: impl Into<Self>, op: BinaryOp, right: impl Into<Self>) -> Self {
        let op = Op::Binary {
            left: 0,
            op,
            right: 0,
        };
        Self::assemble(op, [left.into(), right.into()])
    }

    pub fn is_null(expr: impl Into<Self>, negated: bool) -> Self {
        Self::assemble(Op::IsNull { expr: 0, negated }, [expr.into()])
    }

    pub fn is_bool(expr: impl Into<Self>, value: bool, negated: bool) -> Self {
        let op = Op::IsBool {
            expr: 0,
            value,
            negated,
        };
        Self::assemble(op, [expr.into()])
    }

    pub fn between(
        expr: impl Into<Self>,
        negated: bool,
        low: impl Into<Self>,
        high: impl Into<Self>,
    ) -> Self {
        let op = Op::Between {
            expr: 0,
            negated,
            low: 0,
            high: 0,
        };
        Self::assemble(op, [expr.into(), low.into(), high.into()])
    }

    pub fn in_list(expr: impl Into<Self>, list: Vec<Self>, negated: bool) -> Self {
        let op = Op::InList {
            expr: 0,
            list: vec![0; list.len()].into(),
            negated,
        };
        Self::assemble(op, std::iter::once(expr.into()).chain(list))
    }

    pub fn like(
        expr: impl Into<Self>,
        negated: bool,
        pattern: impl Into<Self>,
        case_insensitive: bool,
        escape_char: Option<char>,
    ) -> Self {
        let op = Op::Like {
            expr: 0,
            negated,
            pattern: 0,
            case_insensitive,
            escape_char,
        };
        Self::assemble(op, [expr.into(), pattern.into()])
    }

    pub fn scalar(func: ScalarFunc, args: Vec<Self>) -> Self {
        let op = Op::Scalar {
            func,
            args: vec![0; args.len()].into(),
        };
        Self::assemble(op, args)
    }

    pub fn cast(expr: impl Into<Self>, data_type: DataType) -> Self {
        Self::assemble(Op::Cast { expr: 0, data_type }, [expr.into()])
    }

    pub fn case(
        operand: Option<Box<Self>>,
        conditions: Vec<(Self, Self)>,
        else_result: Option<Box<Self>>,
    ) -> Self {
        let op = Op::Case {
            operand: operand.is_some().then_some(0),
            conditions: vec![(0, 0); conditions.len()].into(),
            else_result: else_result.is_some().then_some(0),
        };
        let children = operand
            .map(|expr| *expr)
            .into_iter()
            .chain(conditions.into_iter().flat_map(|(c, r)| [c, r]))
            .chain(else_result.map(|expr| *expr));
        Self::assemble(op, children)
    }

    pub fn aggregate(spec: AggregateSpec) -> Self {
        Self::leaf(Op::Aggregate(Box::new(spec)))
    }

    pub fn aggregate_ref(index: usize) -> Self {
        Self::leaf(Op::AggregateRef(index))
    }
}
