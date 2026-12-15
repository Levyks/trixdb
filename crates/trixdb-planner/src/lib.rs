//! Algebraic rewrites, property derivation, and lowering from `trixdb-ir::RelNode`
//! to reusable immutable `trixdb-ir::PhysicalProgram` (G15, G16).

use std::sync::Arc;

use trixdb_catalog::CatalogSnapshot;
use trixdb_core::diagnostic::{Condition, Fault, Phase};
use trixdb_ir::{
    BoundStatement, PhysicalOp, PhysicalProgram, PlanProperties, RelNode, Specialization,
};

/// Planner controls allowing tests to force generic execution.
#[derive(Debug, Clone, Copy, Default)]
pub struct PlannerControls {
    pub force_generic: bool,
}

/// Optimize a logical `RelNode` tree (predicate pushdown into TableScan).
pub fn optimize_logical(node: RelNode) -> RelNode {
    match node {
        RelNode::Filter { input, predicate } => match *input {
            RelNode::TableScan {
                table_id,
                projection,
                filter: None,
                schema,
            } => RelNode::TableScan {
                table_id,
                projection,
                filter: Some(predicate),
                schema,
            },
            other => RelNode::Filter {
                input: Box::new(optimize_logical(other)),
                predicate,
            },
        },
        RelNode::Project {
            input,
            exprs,
            schema,
        } => RelNode::Project {
            input: Box::new(optimize_logical(*input)),
            exprs,
            schema,
        },
        RelNode::Sort { input, order_by } => RelNode::Sort {
            input: Box::new(optimize_logical(*input)),
            order_by,
        },
        RelNode::Limit {
            input,
            offset,
            limit,
        } => RelNode::Limit {
            input: Box::new(optimize_logical(*input)),
            offset,
            limit,
        },
        other => other,
    }
}

/// Lower a logical `RelNode` into a reusable immutable `PhysicalOp`.
fn lower_rel(node: RelNode, catalog: &CatalogSnapshot, controls: PlannerControls) -> PhysicalOp {
    match node {
        RelNode::Empty { .. } => PhysicalOp::Values { rows: Vec::new() },
        RelNode::Values { rows, .. } => PhysicalOp::Values { rows },
        RelNode::TableScan {
            table_id,
            projection,
            filter,
            ..
        } => {
            if !controls.force_generic
                && filter.is_some()
                && let Some(table) = catalog.table(table_id)
                && let Some(idx) = table.indexes.first()
            {
                return PhysicalOp::IndexScan {
                    table_id,
                    index_id: idx.id,
                    low: None,
                    high: None,
                    projection,
                    residual: filter,
                };
            }
            PhysicalOp::SeqScan {
                table_id,
                projection,
                filter,
            }
        }
        RelNode::Filter { input, predicate } => PhysicalOp::Filter {
            input: Box::new(lower_rel(*input, catalog, controls)),
            predicate,
        },
        RelNode::Project { input, exprs, .. } => PhysicalOp::Project {
            input: Box::new(lower_rel(*input, catalog, controls)),
            exprs,
        },
        RelNode::Join {
            kind,
            left,
            right,
            on,
            ..
        } => PhysicalOp::NestedLoopJoin {
            kind,
            left: Box::new(lower_rel(*left, catalog, controls)),
            right: Box::new(lower_rel(*right, catalog, controls)),
            predicate: on,
        },
        RelNode::Aggregate {
            input,
            group_by,
            aggregates,
            ..
        } => PhysicalOp::HashAggregate {
            input: Box::new(lower_rel(*input, catalog, controls)),
            group_by,
            aggregates,
        },
        RelNode::Sort { input, order_by } => PhysicalOp::Sort {
            input: Box::new(lower_rel(*input, catalog, controls)),
            order_by,
        },
        RelNode::Limit {
            input,
            offset,
            limit,
        } => PhysicalOp::Limit {
            input: Box::new(lower_rel(*input, catalog, controls)),
            offset,
            limit,
        },
    }
}

/// Compile a [`BoundStatement::Query`] into a reusable immutable [`PhysicalProgram`].
pub fn compile_query(
    stmt: BoundStatement,
    catalog: &CatalogSnapshot,
    controls: PlannerControls,
) -> Result<PhysicalProgram, Fault> {
    match stmt {
        BoundStatement::Query { root, output } => {
            let optimized = optimize_logical(root);
            let physical = lower_rel(optimized, catalog, controls);
            Ok(PhysicalProgram {
                root: physical,
                output: Arc::from(output),
                properties: PlanProperties {
                    read_only: true,
                    ..PlanProperties::default()
                },
                specialization: Specialization::Generic,
            })
        }
        _ => Err(Fault::new(
            Condition::Internal {
                detail: "compile_query called on non-query BoundStatement".into(),
            },
            Phase::Plan,
        )),
    }
}
