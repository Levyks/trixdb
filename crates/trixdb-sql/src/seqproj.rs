//! Async final-projection evaluation for sequence-carrying queries (Q2.2).
//! The synchronous pipeline produces pre-projection rows; this module
//! performs per-row allocation at the statement boundary — outside scalar
//! evaluation — then materializes references to literals and evaluates the
//! projection. Allocation commits independently of the user transaction, so
//! rollback never returns values to a sequence, and session CURRVAL state is
//! keyed by sequence id so a dropped/recreated sequence cannot alias it.

use std::collections::HashMap;

use trixdb_core::{DbError, Row};
use trixdb_storage::Storage;

use crate::catalog::next_sequence_value_committed;
use crate::expr::{materialize_sequence_refs, nextval_sequences_in_order};
use crate::planner::DeferredProjection;

/// Session CURRVAL state keyed by sequence catalog id. Keys by id rather than
/// name so values can never leak across a drop/recreate that reuses the name.
pub type SequenceCurrval = HashMap<u32, i64>;

/// Evaluate a deferred final projection over drained pipeline rows.
///
/// For each row, in first-use order across the projection expressions, every
/// distinct NEXTVAL sequence allocates exactly one value; duplicate
/// references in the same row share it. CURRVAL reads row-local allocations
/// first, then session state. Row-local values are discarded before the next
/// row, so a row that fails mid-projection cannot leak half-materialized
/// state into its successor — though allocated values stay consumed, exactly
/// like Oracle.
pub fn evaluate_deferred_projection(
    storage: &Storage,
    catalog: &crate::catalog::CatalogState,
    deferred: &DeferredProjection,
    rows: Vec<Row>,
    currval: &mut SequenceCurrval,
) -> Result<Vec<Row>, DbError> {
    let demands = nextval_sequences_in_order(&deferred.exprs);
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let mut row_values: HashMap<u32, i64> = HashMap::new();
        for (sequence_id, schema, name) in &demands {
            let id = sequence_id
                .ok_or_else(|| DbError::Internal("unresolved sequence demand".into()))?;
            let sequence = catalog
                .sequence(schema, name)
                .ok_or_else(|| DbError::TableNotFound(format!("sequence {schema}.{name}")))?;
            if sequence.id != id {
                // Dropped and recreated under the same name: the planned
                // reference is stale and must not allocate through the new
                // object.
                return Err(DbError::TableNotFound(format!(
                    "sequence {schema}.{name} was recreated since the statement was planned"
                )));
            }
            let value = next_sequence_value_committed(storage, &sequence)?;
            row_values.insert(id, value);
            currval.insert(id, value);
        }
        let mut values = Vec::with_capacity(deferred.exprs.len());
        for expr in &deferred.exprs {
            let materialized = materialize_sequence_refs(expr, &row_values, currval)?;
            values.push(materialized.eval(&row, None)?);
        }
        out.push(Row::new(values));
    }
    Ok(out)
}

/// Allocate and materialize sequence references in DML value expressions for
/// one row. `exprs` are bound value expressions (INSERT values, UPDATE
/// assignments or default expressions); the returned expressions have every
/// reference replaced by literals ready for synchronous evaluation. When no
/// expression references a sequence the original tree is returned unchanged
/// and nothing is allocated.
pub fn allocate_for_row_exprs(
    storage: &Storage,
    catalog: &crate::catalog::CatalogState,
    exprs: &[crate::expr::BoundExpr],
    currval: &mut SequenceCurrval,
) -> Result<Vec<crate::expr::BoundExpr>, DbError> {
    if !exprs.iter().any(crate::expr::contains_sequence_ref) {
        return Ok(exprs.to_vec());
    }
    let demands = nextval_sequences_in_order(exprs);
    let mut row_values: HashMap<u32, i64> = HashMap::new();
    for (sequence_id, schema, name) in &demands {
        let id =
            sequence_id.ok_or_else(|| DbError::Internal("unresolved sequence demand".into()))?;
        let sequence = catalog
            .sequence(schema, name)
            .ok_or_else(|| DbError::TableNotFound(format!("sequence {schema}.{name}")))?;
        if sequence.id != id {
            return Err(DbError::TableNotFound(format!(
                "sequence {schema}.{name} was recreated since the statement was planned"
            )));
        }
        let value = next_sequence_value_committed(storage, &sequence)?;
        row_values.insert(id, value);
        currval.insert(id, value);
    }
    exprs
        .iter()
        .map(|expr| materialize_sequence_refs(expr, &row_values, currval))
        .collect()
}

/// Resolve sequence identities in DML value expressions. Same contract as the
/// planner's resolution: ids are captured once; allocation revalidates.
pub fn resolve_dml_sequence_refs(
    exprs: Vec<crate::expr::BoundExpr>,
    catalog: &crate::catalog::CatalogState,
) -> Result<Vec<crate::expr::BoundExpr>, DbError> {
    fn resolve(
        expr: crate::expr::BoundExpr,
        catalog: &crate::catalog::CatalogState,
    ) -> Result<crate::expr::BoundExpr, DbError> {
        use crate::expr::BoundExpr;
        match expr {
            BoundExpr::SequenceRef {
                sequence_id: None,
                schema,
                name,
                op,
            } => {
                let (schema, name) = catalog.resolve_object_name(&schema, &name);
                let sequence = catalog
                    .sequence(&schema, &name)
                    .ok_or_else(|| DbError::TableNotFound(format!("sequence {schema}.{name}")))?;
                Ok(BoundExpr::SequenceRef {
                    sequence_id: Some(sequence.id),
                    schema,
                    name,
                    op,
                })
            }
            other => crate::planner::map_bound_children_pub(other, |child| resolve(child, catalog)),
        }
    }
    exprs
        .into_iter()
        .map(|expr| resolve(expr, catalog))
        .collect()
}

/// Convenience: no rows means no allocation — EXPLAIN, prepare and empty
/// results consume nothing by construction.
pub fn row_count_would_allocate(rows: &[Row], exprs: &[crate::expr::BoundExpr]) -> bool {
    !rows.is_empty() && exprs.iter().any(crate::expr::contains_sequence_ref)
}
