//! Pure AST and exact-type helpers shared by the SQL frontends and planner.

use sqlparser::ast::Expr;
use trixdb_core::DataType;

/// Whether an AST expression contains a subquery anywhere.
pub fn expr_has_subquery_syntax(expr: &Expr) -> bool {
    use sqlparser::ast::Expr as E;
    match expr {
        E::Exists { .. } | E::InSubquery { .. } | E::Subquery(_) => true,
        E::Nested(inner) => expr_has_subquery_syntax(inner),
        E::UnaryOp { expr, .. } => expr_has_subquery_syntax(expr),
        E::BinaryOp { left, right, .. } => {
            expr_has_subquery_syntax(left) || expr_has_subquery_syntax(right)
        }
        E::IsNull(expr) | E::IsNotNull(expr) => expr_has_subquery_syntax(expr),
        E::Between {
            expr, low, high, ..
        } => {
            expr_has_subquery_syntax(expr)
                || expr_has_subquery_syntax(low)
                || expr_has_subquery_syntax(high)
        }
        E::InList { expr, list, .. } => {
            expr_has_subquery_syntax(expr) || list.iter().any(expr_has_subquery_syntax)
        }
        E::Function(func) => match &func.args {
            sqlparser::ast::FunctionArguments::List(list) => {
                list.args.iter().any(|arg| match arg {
                    sqlparser::ast::FunctionArg::Unnamed(
                        sqlparser::ast::FunctionArgExpr::Expr(e),
                    ) => expr_has_subquery_syntax(e),
                    sqlparser::ast::FunctionArg::Named {
                        arg: sqlparser::ast::FunctionArgExpr::Expr(e),
                        ..
                    } => expr_has_subquery_syntax(e),
                    _ => false,
                })
            }
            _ => false,
        },
        E::Case {
            operand,
            conditions,
            else_result,
            ..
        } => {
            operand.as_deref().is_some_and(expr_has_subquery_syntax)
                || conditions.iter().any(|when| {
                    expr_has_subquery_syntax(&when.condition)
                        || expr_has_subquery_syntax(&when.result)
                })
                || else_result.as_deref().is_some_and(expr_has_subquery_syntax)
        }
        _ => false,
    }
}

/// Whether two scalar types can be compared by exact key lookup without
/// narrowing or coercion.
pub fn lookup_types_exactly_compatible(left: &DataType, right: &DataType) -> bool {
    let exact_numeric = |ty: &DataType| matches!(ty, DataType::Int64) || ty.is_decimal();
    if exact_numeric(left) && exact_numeric(right) {
        return true;
    }
    matches!(
        (left, right),
        (DataType::Float64, DataType::Float64)
            | (
                DataType::Varchar { .. } | DataType::Text(_),
                DataType::Varchar { .. } | DataType::Text(_)
            )
            | (DataType::Float32, DataType::Float32)
            | (DataType::Timestamp { .. }, DataType::Timestamp { .. })
            | (DataType::Date, DataType::Date)
            | (DataType::Timestamp { .. }, DataType::Date)
            | (DataType::Date, DataType::Timestamp { .. })
            | (
                DataType::Bytes | DataType::Blob | DataType::Raw { .. },
                DataType::Bytes | DataType::Blob | DataType::Raw { .. }
            )
            | (DataType::Bool, DataType::Bool)
    )
}
