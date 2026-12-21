//! Oracle runs set operations without parentheses from left to right. The
//! parser follows the standard, where `INTERSECT` binds tighter.

use std::ops::ControlFlow;
use trixdb_frontend_support::walk;

use sqlparser::ast::{Query, SetExpr, SetOperator, SetQuantifier, Statement, Values, VisitorMut};

/// The statements with every chain of set operations grouped as written.
/// Parentheses are a query of their own and keep what they hold together.
pub fn as_written(mut statements: Vec<Statement>) -> Vec<Statement> {
    struct Regroup;
    impl VisitorMut for Regroup {
        type Break = ();

        fn pre_visit_query(&mut self, query: &mut Query) -> ControlFlow<()> {
            if holds_tighter_group(&query.body) {
                regroup(&mut query.body);
            }
            ControlFlow::Continue(())
        }
    }
    let _ = walk::visit_mut(&mut statements, &mut Regroup);
    statements
}

/// Whether the parser put an operation to the right of another. A chain of one
/// operator is left-deep, however long.
fn holds_tighter_group(mut body: &SetExpr) -> bool {
    while let SetExpr::SetOperation { left, right, .. } = body {
        if matches!(right.as_ref(), SetExpr::SetOperation { .. }) {
            return true;
        }
        body = left;
    }
    false
}

fn regroup(body: &mut SetExpr) {
    let nothing = || {
        SetExpr::Values(Values {
            explicit_row: false,
            value_keyword: false,
            rows: Vec::new(),
        })
    };
    enum Part {
        Operand(Box<SetExpr>),
        Operator(SetOperator, SetQuantifier),
    }
    let mut parts = Vec::new();
    // Read right to left, so the chain comes off the end of `parts` in order.
    let mut open = vec![Part::Operand(Box::new(std::mem::replace(body, nothing())))];
    while let Some(part) = open.pop() {
        let Part::Operand(operand) = part else {
            parts.push(part);
            continue;
        };
        match *operand {
            SetExpr::SetOperation {
                left,
                op,
                set_quantifier,
                right,
            } => {
                open.push(Part::Operand(left));
                open.push(Part::Operator(op, set_quantifier));
                open.push(Part::Operand(right));
            }
            operand => parts.push(Part::Operand(Box::new(operand))),
        }
    }
    let Some(Part::Operand(first)) = parts.pop() else {
        return;
    };
    let mut grouped = first;
    while let (Some(Part::Operator(op, set_quantifier)), Some(Part::Operand(right))) =
        (parts.pop(), parts.pop())
    {
        grouped = Box::new(SetExpr::SetOperation {
            left: grouped,
            op,
            set_quantifier,
            right,
        });
    }
    *body = *grouped;
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlparser::parser::Parser;

    fn grouped(sql: &str) -> String {
        fn show(body: &SetExpr) -> String {
            match body {
                SetExpr::SetOperation {
                    left, op, right, ..
                } => format!("({} {op} {})", show(left), show(right)),
                SetExpr::Query(query) => format!("[{}]", show(&query.body)),
                other => other.to_string().replace("SELECT ", ""),
            }
        }
        let parsed = Parser::parse_sql(&sqlparser::dialect::OracleDialect {}, sql).unwrap();
        let [Statement::Query(query)] = &as_written(parsed)[..] else {
            panic!("one query expected");
        };
        show(&query.body)
    }

    #[test]
    fn operations_run_in_the_order_written() {
        assert_eq!(
            grouped("SELECT 1 UNION SELECT 2 INTERSECT SELECT 3"),
            "((1 UNION 2) INTERSECT 3)"
        );
        assert_eq!(
            grouped("SELECT 1 INTERSECT SELECT 2 UNION SELECT 3 INTERSECT SELECT 4 MINUS SELECT 5"),
            "((((1 INTERSECT 2) UNION 3) INTERSECT 4) MINUS 5)"
        );
        assert_eq!(
            grouped("SELECT 1 UNION (SELECT 2 INTERSECT SELECT 3)"),
            "(1 UNION [(2 INTERSECT 3)])"
        );
    }
}
