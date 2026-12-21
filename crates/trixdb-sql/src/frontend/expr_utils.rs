//! Pure AST and exact-type helpers shared by the SQL frontends and planner.

use trixdb_syntax::visit;
use trixdb_syntax::ast::Expr;
use trixdb_core::DataType;

/// Whether an AST expression contains a subquery anywhere.
pub fn expr_has_subquery_syntax(expr: &Expr) -> bool {
    visit::visit_expressions(expr, |expr| match expr {
        Expr::Exists { .. } | Expr::InSubquery { .. } | Expr::Subquery(_) => {
            std::ops::ControlFlow::Break(())
        }
        _ => std::ops::ControlFlow::Continue(()),
    })
    .is_break()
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
        (DataType::Collated { collation: left, .. }, DataType::Collated { collation: right, .. }) if left == right
    ) || matches!(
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
