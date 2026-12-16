//! MySQL grammar beyond sqlparser: the `MOD` keyword respelling and the
//! precedence repair of JSON arrows. Nothing here runs for another frontend.

use sqlparser::ast::{BinaryOperator, Expr, Statement, Value};
use sqlparser::dialect::MySqlDialect;
use sqlparser::parser::Parser;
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

const LEFT: &str = "__TRIXDB_LEFT";
const RIGHT: &str = "__TRIXDB_RIGHT";

/// `<=>`, `XOR` and `DIV`, spelled with the operators the engine evaluates.
/// The operands are placed into the tree of a fixed template; nothing of the
/// statement is formatted back to text.
pub fn lower_operator(
    left: &Expr,
    op: &BinaryOperator,
    right: &Expr,
) -> Option<Result<Expr, DbError>> {
    let template = match op {
        BinaryOperator::Spaceship => {
            "CASE WHEN (__TRIXDB_LEFT) IS NULL AND (__TRIXDB_RIGHT) IS NULL THEN 1 \
             WHEN (__TRIXDB_LEFT) IS NULL OR (__TRIXDB_RIGHT) IS NULL THEN 0 \
             WHEN (__TRIXDB_LEFT) = (__TRIXDB_RIGHT) THEN 1 ELSE 0 END"
        }
        BinaryOperator::Xor => {
            "CASE WHEN (__TRIXDB_LEFT) IS NULL OR (__TRIXDB_RIGHT) IS NULL THEN NULL \
             WHEN ((__TRIXDB_LEFT) <> 0) = ((__TRIXDB_RIGHT) <> 0) THEN 0 ELSE 1 END"
        }
        BinaryOperator::MyIntegerDivide => {
            "CAST(TRUNCATE((__TRIXDB_LEFT) / (__TRIXDB_RIGHT), 0) AS SIGNED)"
        }
        _ => return None,
    };
    let parsed = Parser::new(&MySqlDialect {})
        .try_with_sql(template)
        .and_then(|mut parser| parser.parse_expr());
    Some(match parsed {
        Ok(mut expr) => {
            let _: std::ops::ControlFlow<()> =
                sqlparser::ast::visit_expressions_mut(&mut expr, |node| {
                    if let Expr::Identifier(ident) = node {
                        if ident.value == LEFT {
                            *node = left.clone();
                        } else if ident.value == RIGHT {
                            *node = right.clone();
                        }
                    }
                    std::ops::ControlFlow::Continue(())
                });
            Ok(expr)
        }
        Err(error) => Err(DbError::Internal(error.to_string())),
    })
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

    #[test]
    fn extended_operators_lower_without_respelling_their_operands() {
        let column = Expr::Identifier(sqlparser::ast::Ident::new("__TRIXDB_RIGHT_side"));
        let one = Expr::value(Value::Number("1".into(), false));
        for op in [
            BinaryOperator::Spaceship,
            BinaryOperator::Xor,
            BinaryOperator::MyIntegerDivide,
        ] {
            let lowered = lower_operator(&column, &op, &one).unwrap().unwrap();
            assert!(
                lowered.to_string().contains("__TRIXDB_RIGHT_side"),
                "{lowered}"
            );
            assert!(!lowered.to_string().contains("__TRIXDB_LEFT"), "{lowered}");
        }
        assert!(lower_operator(&column, &BinaryOperator::Plus, &one).is_none());
    }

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
