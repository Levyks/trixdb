//! Parser-free typed relational IR shared across `trixdb-sql` (G08, G15, G16).
//!
//! Enforced acyclic boundary: depends ONLY on `trixdb-core` and `serde`.
//! Zero `sqlparser`, zero `trixdb-storage`, zero async runtime, zero session refs.
//!
//! Everything defined here is used by production code. Operators are closed
//! enums: the single parser-to-IR conversion lives in expression binding, which
//! rejects any operator the engine cannot evaluate.

use serde::{Deserialize, Serialize};

/// Binary operators the engine evaluates. Comparisons and boolean connectives
/// are included; anything else is rejected when the expression is bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BinaryOp {
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    And,
    Or,
    Plus,
    Minus,
    Multiply,
    Divide,
    Modulo,
    /// `||` (Oracle concatenation).
    StringConcat,
}

impl BinaryOp {
    /// The comparison this operator performs, when it is one.
    pub fn comparison(self) -> Option<CompareOp> {
        Some(match self {
            Self::Eq => CompareOp::Eq,
            Self::NotEq => CompareOp::NotEq,
            Self::Lt => CompareOp::Lt,
            Self::LtEq => CompareOp::LtEq,
            Self::Gt => CompareOp::Gt,
            Self::GtEq => CompareOp::GtEq,
            _ => return None,
        })
    }

    pub fn is_comparison(self) -> bool {
        self.comparison().is_some()
    }

    /// SQL spelling, for diagnostics.
    pub fn symbol(self) -> &'static str {
        match self {
            Self::Eq => "=",
            Self::NotEq => "<>",
            Self::Lt => "<",
            Self::LtEq => "<=",
            Self::Gt => ">",
            Self::GtEq => ">=",
            Self::And => "AND",
            Self::Or => "OR",
            Self::Plus => "+",
            Self::Minus => "-",
            Self::Multiply => "*",
            Self::Divide => "/",
            Self::Modulo => "%",
            Self::StringConcat => "||",
        }
    }
}

impl From<CompareOp> for BinaryOp {
    fn from(op: CompareOp) -> Self {
        match op {
            CompareOp::Eq => Self::Eq,
            CompareOp::NotEq => Self::NotEq,
            CompareOp::Lt => Self::Lt,
            CompareOp::LtEq => Self::LtEq,
            CompareOp::Gt => Self::Gt,
            CompareOp::GtEq => Self::GtEq,
        }
    }
}

/// Unary operators the engine evaluates (`!` is bound as `Not`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum UnaryOp {
    Plus,
    Minus,
    Not,
}

/// The six SQL comparison operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CompareOp {
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
}

impl CompareOp {
    /// The operator with its operands swapped: `a < b` is `b > a`.
    pub fn flip(self) -> Self {
        match self {
            Self::Eq => Self::Eq,
            Self::NotEq => Self::NotEq,
            Self::Lt => Self::Gt,
            Self::LtEq => Self::GtEq,
            Self::Gt => Self::Lt,
            Self::GtEq => Self::LtEq,
        }
    }

    /// Whether `left <op> right` holds given `left.cmp(right)`.
    pub fn holds(self, ordering: std::cmp::Ordering) -> bool {
        use std::cmp::Ordering;
        match self {
            Self::Eq => ordering == Ordering::Equal,
            Self::NotEq => ordering != Ordering::Equal,
            Self::Lt => ordering == Ordering::Less,
            Self::LtEq => ordering != Ordering::Greater,
            Self::Gt => ordering == Ordering::Greater,
            Self::GtEq => ordering != Ordering::Less,
        }
    }
}

/// Where NULLs sort relative to non-NULL values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NullPlacement {
    First,
    Last,
}

/// One resolved ORDER BY key: the sort key `K` (a bound expression in the
/// planner and executor), its direction, and the NULL placement resolved once
/// at plan time: explicit NULLS FIRST/LAST wins, otherwise the session dialect
/// default applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SortSpec<K> {
    pub expr: K,
    pub desc: bool,
    pub nulls_first: bool,
}
