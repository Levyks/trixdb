//! Row and statement triggers.
//!
//! The DML executors ask a [`TriggerDriver`] to run a trigger body; the
//! driver belongs to the session layer, which can execute the nested
//! statements a body issues inside the triggering statement's transaction.
//! A failing trigger fails the triggering statement, whose own changes the
//! engine then undoes.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use trixdb_core::{DbError, Value};
use trixdb_storage::Transaction;

use crate::catalog::{CatalogState, ProgramUnitDef, ProgramUnitKind, TableDef};
use crate::plsql::{TriggerEvent, TriggerHeader, TriggerTiming};
use crate::values::coerce_column;

/// Session-owned compiled trigger header cache keyed by the persisted
/// definition revision and dependency fingerprint (G13.B). Replacing a unit
/// or changing a referenced object yields a new key; there is no
/// process-global cache.
#[derive(Default)]
pub(crate) struct TriggerHeaderCache {
    entries: Mutex<HashMap<(String, String, u64, u64), Arc<TriggerHeader>>>,
}

impl TriggerHeaderCache {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn clear(&self) {
        self.entries
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clear();
    }

    pub(crate) fn header(&self, unit: &ProgramUnitDef) -> Result<Arc<TriggerHeader>, DbError> {
        let key = (
            unit.schema.clone(),
            unit.name.clone(),
            unit.version,
            unit.definition().dependency_fingerprint(),
        );
        if let Some(cached) = self
            .entries
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&key)
            .cloned()
        {
            return Ok(cached);
        }
        let parsed = Arc::new(crate::plsql::parse_trigger(&unit.source)?);
        self.entries
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(key, Arc::clone(&parsed));
        Ok(parsed)
    }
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

    /// Resolve the trigger header through session/catalog-owned compiled
    /// state keyed by definition version and dependency fingerprint.
    fn cached_trigger_header(
        &self,
        unit: &ProgramUnitDef,
    ) -> Result<Arc<TriggerHeader>, DbError> {
        Ok(Arc::new(crate::plsql::parse_trigger(&unit.source)?))
    }
}

/// The triggers defined on one table and the driver that runs them.
pub(crate) struct TableTriggers<'a> {
    driver: &'a dyn TriggerDriver,
    /// Each trigger with the persisted definition that owns it.
    list: Vec<(Arc<TriggerHeader>, Arc<ProgramUnitDef>)>,
}

impl<'a> TableTriggers<'a> {
    /// The triggers on `table`, or `None` when it has none.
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
            let header = driver.cached_trigger_header(unit)?;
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

/// The trigger definitions attached to `schema.table`.
pub(crate) fn triggers_on(
    catalog: &CatalogState,
    schema: &str,
    table: &str,
) -> Vec<Arc<crate::catalog::ProgramUnitDef>> {
    catalog
        .program_units()
        .filter(|unit| unit.kind == ProgramUnitKind::Trigger)
        .filter(|unit| {
            crate::plsql::parse_trigger(&unit.source).is_ok_and(|header| {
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

/// Does the catalog define any trigger? The DML paths that do not fire
/// triggers refuse, or step aside, when it does.
pub(crate) fn any_triggers(catalog: &CatalogState) -> bool {
    catalog
        .program_units()
        .any(|unit| unit.kind == ProgramUnitKind::Trigger)
}
