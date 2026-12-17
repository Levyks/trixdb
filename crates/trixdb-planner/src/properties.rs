//! Properties of a logical node proven from the catalog, for rewrites that are
//! only safe with a proof.

use trixdb_core::DataType;
use trixdb_ir::expr::ExprKind;

use crate::logical::{LogicalPlan, PlanPayload};

/// Types where key equality and SQL equality are the same relation; character
/// keys compare under a collation that a later operator may not share.
fn compares_exactly(data_type: &DataType) -> bool {
    matches!(
        data_type,
        DataType::Int64 | DataType::Decimal { .. } | DataType::Date | DataType::Timestamp { .. }
    )
}

/// Sets of output positions whose values no two rows of `plan` share. An empty
/// set means `plan` yields at most one row.
///
/// Of the catalog's constraints only primary keys are used: they are the row
/// key, so no constraint state can admit a duplicate. Grouping and `DISTINCT`
/// make their own keys.
pub fn unique_keys<P: PlanPayload>(plan: &LogicalPlan<P>) -> Vec<Vec<usize>> {
    match plan {
        LogicalPlan::TableScan(scan) => {
            let table = &scan.table;
            let exact = |position: &usize| {
                table
                    .columns
                    .get(*position)
                    .is_some_and(|column| !column.nullable && compares_exactly(&column.data_type))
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
                            matches!(expr.node(), ExprKind::Column { index, .. } if index == source)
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
        // One row per group, so the grouping expressions are a key wherever the
        // output repeats all of them. Without grouping there is one row.
        LogicalPlan::Aggregate {
            group_exprs,
            grouping_sets,
            output_exprs,
            ..
        } if grouping_sets.is_none() => group_exprs
            .iter()
            .map(|group| {
                // Only a column is read back: any other expression is computed
                // again over the group's representative row.
                (matches!(group.node(), ExprKind::Column { .. })
                    && compares_exactly(&group.data_type()))
                .then(|| output_exprs.iter().position(|output| output == group))
                .flatten()
            })
            .collect::<Option<Vec<_>>>()
            .into_iter()
            .collect(),
        LogicalPlan::Distinct {
            input,
            width,
            output_schema,
        } => {
            let mut keys = unique_keys(input);
            keys.push((0..width.unwrap_or(output_schema.len())).collect());
            keys
        }
        _ => Vec::new(),
    }
}
