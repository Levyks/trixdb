//! Properties of a logical node proven from the catalog, for rewrites that are
//! only safe with a proof.

use trixdb_core::DataType;
use trixdb_ir::expr::BoundExpr;

use crate::logical::{LogicalPlan, PlanPayload};

/// Sets of output positions whose values no two rows of `plan` share.
///
/// Only primary keys are used: they are the row key, so no constraint state
/// can admit a duplicate. Their types are limited to those where the key's
/// equality and SQL equality are the same relation; character keys compare
/// under a collation that a later operator may not share.
pub fn unique_keys<P: PlanPayload>(plan: &LogicalPlan<P>) -> Vec<Vec<usize>> {
    match plan {
        LogicalPlan::TableScan(scan) => {
            let table = &scan.table;
            let exact = |position: &usize| {
                table.columns.get(*position).is_some_and(|column| {
                    !column.nullable
                        && matches!(
                            column.data_type,
                            DataType::Int64
                                | DataType::Decimal { .. }
                                | DataType::Date
                                | DataType::Timestamp { .. }
                        )
                })
            };
            // A partitioned table holds its key once per partition.
            if table.partition.is_none()
                && !table.primary_key.is_empty()
                && table.primary_key.iter().all(exact)
            {
                vec![table.primary_key.clone()]
            } else {
                Vec::new()
            }
        }
        // Filtering keeps uniqueness, and a row number is appended at the end.
        LogicalPlan::Selection { input, .. } => unique_keys(input),
        LogicalPlan::Project { input, exprs, .. } => unique_keys(input)
            .into_iter()
            .filter_map(|key| {
                key.iter()
                    .map(|source| {
                        exprs.iter().position(|expr| {
                            matches!(expr, BoundExpr::Column { index, .. } if index == source)
                        })
                    })
                    .collect()
            })
            .collect(),
        LogicalPlan::Derived { query, .. } if query.deferred_projection.is_none() => {
            let width = query.output_schema.len();
            unique_keys(&query.body)
                .into_iter()
                .filter(|key| key.iter().all(|position| *position < width))
                .collect()
        }
        _ => Vec::new(),
    }
}
