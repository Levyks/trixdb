//! Row and statement triggers.
//!
//! The DML executors ask a [`TriggerDriver`] to run a trigger body; the
//! driver belongs to the session layer, which can execute the nested
//! statements a body issues inside the triggering statement's transaction.
//! A failing trigger fails the triggering statement, whose own changes the
//! engine then undoes.
//!
//! Trigger discovery reads the statement's catalog cut (G17.D). Each header is
//! parsed once per definition object ([`header`]), so ordinary DML does not
//! re-parse stored program units and a replaced trigger is seen at once.

use std::sync::Arc;

use trixdb_core::{DbError, Value};
use trixdb_storage::Transaction;

use crate::catalog::{CatalogState, ProgramUnitDef, ProgramUnitKind, TableDef};
use crate::plsql::{TriggerEvent, TriggerHeader, TriggerTiming};
use crate::values::coerce_column;

/// The parsed header of a stored trigger, compiled once per catalog
/// definition: replacing or dropping the trigger discards it with the
/// definition (G13.B).
pub(crate) fn header(unit: &ProgramUnitDef) -> Result<Arc<TriggerHeader>, DbError> {
    unit.compiled
        .get_or_try_init(|| crate::plsql::parse_trigger(&unit.source))
}

/// Runs one trigger body against row images given as `(COLUMN, value)` pairs
/// and returns the `NEW` image the body left behind.
pub(crate) trait TriggerDriver {
    /// `unit` is the persisted trigger definition: its body always runs with
    /// that schema's rights under its captured creation context.
    fn run(
        &self,
        txn: &mut Transaction,
        unit: &ProgramUnitDef,
        header: &TriggerHeader,
        event: TriggerEvent,
        old: Option<Vec<(String, Value)>>,
        new: Option<Vec<(String, Value)>>,
    ) -> Result<Option<Vec<(String, Value)>>, DbError>;
}

/// The triggers defined on one table and the driver that runs them.
pub(crate) struct TableTriggers<'a> {
    driver: &'a dyn TriggerDriver,
    /// Each trigger with the persisted definition that owns it.
    list: Vec<(Arc<TriggerHeader>, Arc<ProgramUnitDef>)>,
}

impl<'a> TableTriggers<'a> {
    /// The triggers on `table`, or `None` when it has none or the caller has
    /// no driver to run them.
    pub(crate) fn for_table(
        driver: Option<&'a dyn TriggerDriver>,
        catalog: &CatalogState,
        table: &TableDef,
    ) -> Result<Option<Self>, DbError> {
        let Some(driver) = driver else {
            return Ok(None);
        };
        let mut list = Vec::new();
        for unit in catalog
            .program_units()
            .filter(|unit| unit.kind == ProgramUnitKind::Trigger)
        {
            let header = header(unit)?;
            let (schema, name) = match header.table.as_slice() {
                [name] => (unit.creation.schema.as_str(), name.as_str()),
                [schema, name] => (schema.as_str(), name.as_str()),
                _ => continue,
            };
            if schema == table.schema && name == table.name {
                list.push((header, Arc::clone(unit)));
            }
        }
        Ok((!list.is_empty()).then_some(Self { driver, list }))
    }

    fn matches(
        header: &TriggerHeader,
        table: &TableDef,
        event: TriggerEvent,
        changed: &[usize],
    ) -> bool {
        header.events.iter().any(|(e, columns)| {
            *e == event
                && (columns.is_empty()
                    || event != TriggerEvent::Update
                    || changed
                        .iter()
                        .any(|index| columns.iter().any(|c| *c == table.columns[*index].name)))
        })
    }

    /// Fire the statement-level triggers of `timing`.
    pub(crate) fn statement(
        &self,
        txn: &mut Transaction,
        table: &TableDef,
        timing: TriggerTiming,
        event: TriggerEvent,
        changed: &[usize],
    ) -> Result<(), DbError> {
        for (header, unit) in &self.list {
            if !header.for_each_row
                && header.timing == timing
                && Self::matches(header, table, event, changed)
            {
                self.driver.run(txn, unit, header, event, None, None)?;
            }
        }
        Ok(())
    }

    /// Fire the row triggers of `timing`. `new` may be rewritten by `BEFORE`
    /// triggers; `old` and `new` are the full physical rows.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn row(
        &self,
        txn: &mut Transaction,
        table: &TableDef,
        timing: TriggerTiming,
        event: TriggerEvent,
        changed: &[usize],
        old: Option<&[Value]>,
        mut new: Option<&mut Vec<Value>>,
    ) -> Result<(), DbError> {
        for (header, unit) in &self.list {
            if !header.for_each_row
                || header.timing != timing
                || !Self::matches(header, table, event, changed)
            {
                continue;
            }
            let image = |values: &[Value]| -> Vec<(String, Value)> {
                table
                    .columns
                    .iter()
                    .zip(values)
                    .filter(|(column, _)| !column.hidden)
                    .map(|(column, value)| (column.name.to_uppercase(), value.clone()))
                    .collect()
            };
            let old_image = old.map(image);
            let new_image = new.as_deref().map(|values| image(values));
            let result = self
                .driver
                .run(txn, unit, header, event, old_image, new_image)?;
            // Only a BEFORE trigger's edits to NEW reach the row.
            if timing == TriggerTiming::Before
                && let (Some(result), Some(values)) = (result, new.as_deref_mut())
            {
                for (name, value) in result {
                    if let Some(index) = table
                        .columns
                        .iter()
                        .position(|column| !column.hidden && column.name.to_uppercase() == name)
                    {
                        values[index] = coerce_column(value, &table.columns[index])?;
                    }
                }
            }
        }
        Ok(())
    }
}

/// Trigger definitions attached to `schema.table` for DDL dependency cleanup.
pub(crate) fn triggers_on(
    catalog: &CatalogState,
    schema: &str,
    table: &str,
) -> Vec<Arc<ProgramUnitDef>> {
    catalog
        .program_units()
        .filter(|unit| unit.kind == ProgramUnitKind::Trigger)
        .filter(|unit| {
            header(unit).is_ok_and(|header| {
                let (s, t) = match header.table.as_slice() {
                    [t] => (unit.creation.schema.as_str(), t.as_str()),
                    [s, t] => (s.as_str(), t.as_str()),
                    _ => return false,
                };
                s == schema && t == table
            })
        })
        .cloned()
        .collect()
}

/// Whether a write to `schema.table` has to take the trigger-aware row path: a
/// trigger targets it, or one does not parse (that path reports the error).
pub(crate) fn may_fire_on(catalog: &CatalogState, schema: &str, table: &str) -> bool {
    catalog
        .program_units()
        .filter(|unit| unit.kind == ProgramUnitKind::Trigger)
        .any(|unit| {
            header(unit).map_or(true, |header| match header.table.as_slice() {
                [t] => unit.creation.schema == schema && t == table,
                [s, t] => s == schema && t == table,
                _ => false,
            })
        })
}

/// Whether the cut holds any trigger at all.
pub(crate) fn any_triggers(catalog: &CatalogState) -> bool {
    catalog
        .program_units()
        .any(|unit| unit.kind == ProgramUnitKind::Trigger)
}
