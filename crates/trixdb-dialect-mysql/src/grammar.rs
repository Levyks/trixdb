//! MySQL grammar beyond sqlparser: the `MOD` keyword respelling and the
//! precedence repair of JSON arrows. Nothing here runs for another frontend.

use sqlparser::ast::{BinaryOperator, Expr, Statement, Value};
use trixdb_core::DbError;

use crate::headings::respell_mod;

/// Parse one MySQL statement. `parse_with` tokenizes and parses one text
/// variant and returns the bind layout alongside.
pub fn parse_statements<L>(
    sql: &str,
    parse_with: impl Fn(&str) -> Result<(Vec<Statement>, L), DbError>,
) -> Result<(Vec<Statement>, L), DbError> {
    let (mut statements, layout) = match parse_with(sql) {
        Ok(parsed) => parsed,
        // `a MOD b` is MySQL's spelling of `a % b`; sqlparser reads the
        // keyword as an alias. Same-width respelling keeps the error positions
        // and the bind layout.
        Err(first_error) => match respell_mod(sql) {
            Some(respelled) => parse_with(&respelled)?,
            None => return Err(first_error),
        },
    };
    if sql.contains("->") {
        let _: std::ops::ControlFlow<()> =
            sqlparser::ast::visit_expressions_mut(&mut statements, |expr| {
                regroup_json_arrow(expr);
                std::ops::ControlFlow::Continue(())
            });
    }
    Ok((statements, layout))
}

/// sqlparser reads `doc->>'$.a' = 1` as `doc->>('$.a' = 1)`, and `1 = doc->'$.a'`
/// as `(1 = doc)->'$.a'`. The arrow takes a column on its left and a path on
/// its right, so move whatever else it captured back outside.
fn regroup_json_arrow(expr: &mut Expr) {
    let Expr::BinaryOp { left, op, right } = expr else {
        return;
    };
    if !matches!(op, BinaryOperator::Arrow | BinaryOperator::LongArrow) {
        return;
    }
    let op = op.clone();
    if leftmost(right).is_some() {
        let mut outer = std::mem::replace(right.as_mut(), Expr::value(Value::Null));
        let slot = leftmost(&mut outer).expect("checked above");
        let path = std::mem::replace(slot, Expr::value(Value::Null));
        *slot = Expr::BinaryOp {
            left: left.clone(),
            op,
            right: Box::new(path),
        };
        *expr = outer;
        // The new arrow may still hold a comparison on its left.
        if let Some(inner) = leftmost(expr) {
            regroup_json_arrow(inner);
        }
    } else if matches!(left.as_ref(), Expr::BinaryOp { .. }) {
        let path = right.clone();
        let mut outer = std::mem::replace(left.as_mut(), Expr::value(Value::Null));
        let mut slot = &mut outer;
        while let Expr::BinaryOp { right, .. } = slot {
            slot = right;
        }
        let column = std::mem::replace(slot, Expr::value(Value::Null));
        *slot = Expr::BinaryOp {
            left: Box::new(column),
            op,
            right: path,
        };
        *expr = outer;
    }
}

/// The leftmost operand of a predicate or arithmetic expression, if `expr` is
/// one.
fn leftmost(expr: &mut Expr) -> Option<&mut Expr> {
    let inner = match expr {
        Expr::BinaryOp { left, .. } => left,
        Expr::Like { expr, .. }
        | Expr::InList { expr, .. }
        | Expr::InSubquery { expr, .. }
        | Expr::Between { expr, .. }
        | Expr::IsNull(expr)
        | Expr::IsNotNull(expr) => expr,
        _ => return None,
    };
    if is_operator(inner) {
        leftmost(inner)
    } else {
        Some(inner)
    }
}

fn is_operator(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::BinaryOp { .. }
            | Expr::Like { .. }
            | Expr::InList { .. }
            | Expr::InSubquery { .. }
            | Expr::Between { .. }
            | Expr::IsNull(_)
            | Expr::IsNotNull(_)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlparser::dialect::MySqlDialect;
    use sqlparser::parser::Parser;

    fn parse(sql: &str) -> Result<(Vec<Statement>, ()), DbError> {
        Parser::parse_sql(&MySqlDialect {}, sql)
            .map(|statements| (statements, ()))
            .map_err(|error| DbError::Syntax(error.to_string()))
    }

    #[test]
    fn mod_keyword_is_respelled_on_retry() {
        let (statements, ()) = parse_statements("SELECT 7 MOD 3", parse).unwrap();
        assert!(statements[0].to_string().contains('%'), "{}", statements[0]);
    }
}
