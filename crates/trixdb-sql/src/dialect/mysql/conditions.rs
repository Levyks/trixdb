//! MySQL conditions: a value of any type stands for its truth.

use std::ops::ControlFlow;

use trixdb_syntax::ast::{
    BinaryOperator, Expr, MySqlExpr, Select, Statement, UnaryOperator, Value,
};
use trixdb_syntax::visit::{VisitMut, VisitorMut};

/// Have every value that stands as a condition tested for truth: MySQL takes
/// any value there, the engine only numbers and truth values.
pub fn mark(tree: &mut impl VisitMut) {
    let _ = tree.visit_mut(&mut Conditions);
}

struct Conditions;

impl VisitorMut for Conditions {
    fn pre_visit_statement(&mut self, statement: &mut Statement) -> ControlFlow<()> {
        match statement {
            Statement::Update(update) => {
                joined(&mut update.tables);
                joined(&mut update.from);
                update.selection.iter_mut().for_each(condition);
            }
            Statement::Delete(delete) => {
                joined(&mut delete.from);
                delete.using.iter_mut().for_each(|using| joined(using));
                delete.selection.iter_mut().for_each(condition);
            }
            _ => {}
        }
        ControlFlow::Continue(())
    }

    fn post_visit_select(&mut self, select: &mut Select) -> ControlFlow<()> {
        select.selection.iter_mut().for_each(condition);
        select.having.iter_mut().for_each(condition);
        joined(&mut select.from);
        ControlFlow::Continue(())
    }
}

fn joined(from: &mut [trixdb_syntax::ast::TableWithJoins]) {
    use trixdb_syntax::ast::{JoinConstraint, TableFactor};
    for table in from {
        if let TableFactor::NestedJoin {
            table_with_joins, ..
        } = &mut table.relation
        {
            joined(std::slice::from_mut(table_with_joins));
        }
        for join in &mut table.joins {
            if let TableFactor::NestedJoin {
                table_with_joins, ..
            } = &mut join.relation
            {
                joined(std::slice::from_mut(table_with_joins));
            }
            if let Some(JoinConstraint::On(on)) = join.join_operator.constraint_mut() {
                condition(on);
            }
        }
    }
}

fn condition(expr: &mut Expr) {
    match expr {
        Expr::Nested(inner) => condition(inner),
        Expr::BinaryOp {
            left,
            op: BinaryOperator::And | BinaryOperator::Or,
            right,
        } => {
            condition(left);
            condition(right);
        }
        // Already a truth value.
        Expr::BinaryOp { op, .. } if op.is_comparison() || *op == BinaryOperator::Xor => {}
        Expr::UnaryOp {
            op: UnaryOperator::Not,
            ..
        }
        | Expr::IsNull(_)
        | Expr::IsNotNull(_)
        | Expr::IsTrue(_)
        | Expr::IsNotTrue(_)
        | Expr::IsFalse(_)
        | Expr::IsNotFalse(_)
        | Expr::IsUnknown(_)
        | Expr::IsNotUnknown(_)
        | Expr::Between { .. }
        | Expr::InList { .. }
        | Expr::InSubquery { .. }
        | Expr::Like { .. }
        | Expr::RLike { .. }
        | Expr::Exists { .. }
        | Expr::Quantified { .. }
        | Expr::MySql(_)
            if !is_value(expr) => {}
        other => {
            let value = std::mem::replace(other, Expr::Value(Value::Null));
            *other = Expr::MySql(Box::new(MySqlExpr::Truth(value)));
        }
    }
}

/// Whether a MySQL form is a value, not a truth value already.
fn is_value(expr: &Expr) -> bool {
    matches!(expr, Expr::MySql(form) if !matches!(**form, MySqlExpr::Truth(_)))
}
