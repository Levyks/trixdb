//! Async final-projection evaluation for sequence-carrying queries (Q2.2).
//! The synchronous pipeline produces pre-projection rows; this module
//! performs per-row allocation at the statement boundary — outside scalar
//! evaluation — then materializes references to literals and evaluates the
//! projection. Allocation commits independently of the user transaction, so
//! rollback never returns values to a sequence, and session CURRVAL state is
//! keyed by sequence id so a dropped/recreated sequence cannot alias it.

use std::collections::HashMap;

use trixdb_catalog::TableDef;
use trixdb_core::{ColumnMeta, DbError, Dialect, Row, Value};
use trixdb_storage::Storage;

use crate::DeferredProjection;
use trixdb_catalog::next_sequence_value_committed;
use trixdb_ir::expr::{ExprKind, materialize_sequence_refs, nextval_sequences_in_order};

/// Which stored columns of the rows a statement inserts its caller wants back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyColumns {
    /// The identity or `AUTO_INCREMENT` column, if the table has one.
    Identity,
    /// Columns by name, in the case the catalog keeps or any other.
    Named(Vec<String>),
    /// Columns by position in the table, from one.
    Positions(Vec<u32>),
}

/// The requested columns of every row that was inserted, as stored: after
/// defaults, sequences and `BEFORE` triggers.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct InsertedKeys {
    pub columns: Vec<ColumnMeta>,
    pub rows: Vec<Vec<Value>>,
}

/// Collects [`InsertedKeys`] for one target table.
struct KeyCollector {
    request: KeyColumns,
    /// The table the statement inserts into and the positions wanted from it,
    /// known from its first row.
    source: Option<(u32, Vec<usize>)>,
    keys: InsertedKeys,
}

impl KeyCollector {
    fn collect(
        &mut self,
        table: &TableDef,
        identity: Option<usize>,
        row: &[Value],
    ) -> Result<(), DbError> {
        if self.source.is_none() {
            let positions = resolve_keys(&self.request, table, identity)?;
            self.keys.columns = positions
                .iter()
                .map(|position| {
                    let column = &table.columns[*position];
                    // Oracle reports the catalog's name, MySQL the written one.
                    let name = match table.creation.dialect {
                        Dialect::Oracle => column.name.as_str(),
                        Dialect::MySql => column.display_spelling(),
                    };
                    ColumnMeta::new(name, column.data_type.clone(), column.nullable)
                })
                .collect();
            self.source = Some((table.id, positions));
        }
        let Some((id, positions)) = &self.source else {
            return Ok(());
        };
        // A multi-table insert has one key shape: that of its first target.
        if *id == table.id && !positions.is_empty() {
            self.keys
                .rows
                .push(positions.iter().map(|at| row[*at].clone()).collect());
        }
        Ok(())
    }
}

fn resolve_keys(
    request: &KeyColumns,
    table: &TableDef,
    identity: Option<usize>,
) -> Result<Vec<usize>, DbError> {
    let visible = |at: &usize| !table.columns[*at].hidden;
    match request {
        KeyColumns::Identity => Ok(identity.into_iter().collect()),
        KeyColumns::Named(names) => names
            .iter()
            .map(|name| {
                let find = |same: &dyn Fn(&str) -> bool| {
                    (0..table.columns.len())
                        .filter(visible)
                        .find(|at| same(&table.columns[*at].name))
                };
                find(&|column| column == name)
                    .or_else(|| find(&|column| column.eq_ignore_ascii_case(name)))
                    .ok_or_else(|| DbError::ColumnNotFound(name.clone()))
            })
            .collect(),
        KeyColumns::Positions(positions) => {
            let columns: Vec<usize> = (0..table.columns.len()).filter(visible).collect();
            positions
                .iter()
                .map(|position| {
                    usize::try_from(*position)
                        .ok()
                        .and_then(|at| columns.get(at.checked_sub(1)?).copied())
                        .ok_or_else(|| DbError::ColumnNotFound(position.to_string()))
                })
                .collect()
        }
    }
}

/// Session CURRVAL state keyed by sequence catalog id. Keys by id rather than
/// name so values can never leak across a drop/recreate that reuses the name.
#[derive(Default)]
pub struct SequenceCurrval {
    values: HashMap<u32, i64>,
    /// First `AUTO_INCREMENT` or identity value the current statement
    /// generated for a row it stored.
    pub generated_id: Option<u64>,
    /// Last value the current statement stored in an `AUTO_INCREMENT` column
    /// because the caller supplied it.
    pub supplied_id: Option<u64>,
    /// The identity column of the row being prepared, when its value was
    /// generated. The row may still be skipped or changed by a trigger.
    generated_column: Option<usize>,
    keys: Option<KeyCollector>,
    /// `auto_increment_increment` and `auto_increment_offset` of the session,
    /// when they are not both one.
    pub series: Option<(i64, i64)>,
    /// Warnings the current statement or batch raised.
    pub warnings: u32,
    /// Values allocated since triggers last saw them.
    fresh: HashMap<u32, i64>,
}

impl SequenceCurrval {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a value `NEXTVAL` just allocated.
    fn allocated(&mut self, sequence: u32, value: i64) {
        self.values.insert(sequence, value);
        self.fresh.insert(sequence, value);
    }

    /// A new row is being prepared; nothing is generated for it yet.
    pub fn begin_row(&mut self) {
        self.generated_column = None;
    }

    /// The identity value in `column` of the current row was generated.
    pub fn generated(&mut self, column: usize) {
        self.generated_column = Some(column);
    }

    /// The identity column the current row got a generated value in.
    pub fn generated_column(&self) -> Option<usize> {
        self.generated_column
    }

    /// The current row was stored as `row`: report its keys. `identity` is the
    /// table's identity column, `auto` whether it is an `AUTO_INCREMENT` one.
    pub fn stored(
        &mut self,
        table: &TableDef,
        identity: Option<usize>,
        auto: bool,
        row: &[Value],
    ) -> Result<(), DbError> {
        if let Some(column) = self.generated_column.take() {
            if self.generated_id.is_none() {
                self.generated_id = unsigned_key(&row[column]);
            }
        } else if let Some(column) = identity.filter(|_| auto) {
            self.supplied_id = unsigned_key(&row[column]);
        }
        match &mut self.keys {
            Some(keys) => keys.collect(table, identity, row),
            None => Ok(()),
        }
    }

    /// Start reporting the keys of inserted rows; returns what was reported
    /// to an enclosing caller, for [`Self::finish_keys`].
    pub fn begin_keys(&mut self, request: Option<KeyColumns>) -> KeyScope {
        KeyScope(std::mem::replace(
            &mut self.keys,
            request.map(|request| KeyCollector {
                request,
                source: None,
                keys: InsertedKeys::default(),
            }),
        ))
    }

    pub fn finish_keys(&mut self, outer: KeyScope) -> InsertedKeys {
        std::mem::replace(&mut self.keys, outer.0)
            .map(|collector| collector.keys)
            .unwrap_or_default()
    }

    /// How many rows of keys have been reported.
    pub fn key_mark(&self) -> usize {
        self.keys.as_ref().map_or(0, |keys| keys.keys.rows.len())
    }

    /// Forget the ids of work that was undone since `mark`.
    pub fn rewind_keys(&mut self, mark: usize) {
        self.generated_id = None;
        self.supplied_id = None;
        self.generated_column = None;
        if let Some(keys) = &mut self.keys {
            keys.keys.rows.truncate(mark);
        }
    }

    pub fn take_fresh(&mut self) -> HashMap<u32, i64> {
        std::mem::take(&mut self.fresh)
    }
}

/// The key reporting an inner one replaced.
pub struct KeyScope(Option<KeyCollector>);

/// A key as the wire protocols report it. `BIGINT UNSIGNED` keys above the
/// signed range are decimals; a negative key has no unsigned form.
fn unsigned_key(value: &Value) -> Option<u64> {
    match value {
        Value::Int64(id) => u64::try_from(*id).ok(),
        Value::Decimal(id) => id.to_i128().and_then(|id| u64::try_from(id).ok()),
        _ => None,
    }
}

impl std::ops::Deref for SequenceCurrval {
    type Target = HashMap<u32, i64>;
    fn deref(&self) -> &Self::Target {
        &self.values
    }
}

impl std::ops::DerefMut for SequenceCurrval {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.values
    }
}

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
    catalog: &trixdb_catalog::CatalogState,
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
            currval.allocated(id, value);
        }
        let mut values = Vec::with_capacity(deferred.exprs.len());
        for expr in &deferred.exprs {
            let materialized = materialize_sequence_refs(expr, &row_values, currval)?;
            values.push(materialized.eval(&row)?);
        }
        out.push(Row::new(values));
    }
    Ok(out)
}

/// Allocate and materialize sequence references in DML value expressions for
/// one row. `exprs` are bound value expressions (INSERT values, UPDATE
/// assignments or default expressions); the returned expressions have every
/// reference replaced by literals ready for synchronous evaluation. When no
/// expression references a sequence the originals are returned.
pub fn allocate_for_row_exprs<'e>(
    storage: &Storage,
    catalog: &trixdb_catalog::CatalogState,
    exprs: &'e [trixdb_ir::expr::BoundExpr],
    currval: &mut SequenceCurrval,
) -> Result<std::borrow::Cow<'e, [trixdb_ir::expr::BoundExpr]>, DbError> {
    if !exprs.iter().any(trixdb_ir::expr::contains_sequence_ref) {
        return Ok(exprs.into());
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
        currval.allocated(id, value);
    }
    exprs
        .iter()
        .map(|expr| materialize_sequence_refs(expr, &row_values, currval))
        .collect::<Result<Vec<_>, _>>()
        .map(Into::into)
}

/// Resolve sequence identities in DML value expressions. Same contract as the
/// planner's resolution: ids are captured once; allocation revalidates.
pub fn resolve_dml_sequence_refs(
    exprs: Vec<trixdb_ir::expr::BoundExpr>,
    catalog: &trixdb_catalog::CatalogState,
) -> Result<Vec<trixdb_ir::expr::BoundExpr>, DbError> {
    fn resolve(
        expr: trixdb_ir::expr::BoundExpr,
        catalog: &trixdb_catalog::CatalogState,
    ) -> Result<trixdb_ir::expr::BoundExpr, DbError> {
        use trixdb_ir::expr::BoundExpr;
        match expr.node() {
            ExprKind::SequenceRef {
                sequence_id: None,
                schema,
                name,
                op,
            } => {
                let (schema, name) = catalog.resolve_object_name(schema, name);
                let sequence = catalog
                    .sequence(&schema, &name)
                    .ok_or_else(|| DbError::TableNotFound(format!("sequence {schema}.{name}")))?;
                Ok(BoundExpr::sequence_ref(
                    Some(sequence.id),
                    schema,
                    name,
                    *op,
                ))
            }
            _ => trixdb_ir::expr::map_bound_children(&expr, |child| {
                resolve(child.to_expr(), catalog)
            }),
        }
    }
    exprs
        .into_iter()
        .map(|expr| resolve(expr, catalog))
        .collect()
}

/// Convenience: no rows means no allocation — EXPLAIN, prepare and empty
/// results consume nothing by construction.
pub fn row_count_would_allocate(rows: &[Row], exprs: &[trixdb_ir::expr::BoundExpr]) -> bool {
    !rows.is_empty() && exprs.iter().any(trixdb_ir::expr::contains_sequence_ref)
}
