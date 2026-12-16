//! Row and statement triggers.
//!
//! The DML executors ask a [`TriggerDriver`] to run a trigger body; the
//! driver belongs to the session layer, which can execute the nested
//! statements a body issues inside the triggering statement's transaction.
//! A failing trigger fails the triggering statement, whose own changes the
//! engine then undoes.
//!
//! Trigger discovery is a versioned, target-specific dependency (G17.D):
//! [`TriggerIndex`] caches parsed headers per `(schema, table)` for one
//! committed catalog generation, so ordinary DML on a table without triggers
//! does not re-parse every stored program unit.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use trixdb_core::{DbError, Value};
use trixdb_storage::Transaction;

use crate::catalog::{CatalogState, ProgramUnitDef, ProgramUnitKind, TableDef};
use crate::plsql::{TriggerEvent, TriggerHeader, TriggerTiming};
use crate::values::coerce_column;

/// Runs one trigger body against row images given as `(COLUMN, value)` pairs
/// and returns the `NEW` image the body left behind.
pub(crate) trait TriggerDriver {
    /// `owner` is the schema that owns the trigger: its body always runs with
    /// that schema's rights.
    fn run(
        &self,
        txn: &mut Transaction,
        owner: &str,
        header: &TriggerHeader,
        event: TriggerEvent,
        old: Option<Vec<(String, Value)>>,
        new: Option<Vec<(String, Value)>>,
    ) -> Result<Option<Vec<(String, Value)>>, DbError>;
}

/// Parse one trigger header without process-global mutable cache state (G05, CONTRACT).
fn parse_header(source: &str) -> Result<Arc<TriggerHeader>, DbError> {
    Ok(Arc::new(crate::plsql::parse_trigger(source)?))
}

#[derive(Clone)]
pub(crate) struct TriggerEntry {
    pub(crate) header: Arc<TriggerHeader>,
    pub(crate) owner: String,
}

type TriggersByTable = BTreeMap<(String, String), Arc<Vec<TriggerEntry>>>;

#[derive(Default)]
struct TriggerCache {
    generation: Option<u64>,
    tables: Arc<TriggersByTable>,
}

/// Engine-owned cache of trigger headers keyed by the committed catalog
/// generation. A new generation rebuilds the index once; DML on a target
/// table reads one map entry instead of scanning all program units.
#[derive(Default)]
pub(crate) struct TriggerIndex {
    cache: RwLock<TriggerCache>,
}

impl TriggerIndex {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn index_for(&self, catalog: &CatalogState) -> Result<Arc<TriggersByTable>, DbError> {
        let generation = catalog.generation();
        {
            let cache = self.cache.read().unwrap_or_else(|e| e.into_inner());
            if cache.generation == Some(generation) {
                return Ok(Arc::clone(&cache.tables));
            }
        }
        let mut tables: BTreeMap<(String, String), Vec<TriggerEntry>> = BTreeMap::new();
        for unit in catalog
            .program_units()
            .filter(|unit| unit.kind == ProgramUnitKind::Trigger)
        {
            let header = parse_header(&unit.source)?;
            let (schema, name) = match header.table.as_slice() {
                [name] => (unit.schema.clone(), name.clone()),
                [schema, name] => (schema.clone(), name.clone()),
                _ => continue,
            };
            tables.entry((schema, name)).or_default().push(TriggerEntry {
                header,
                owner: unit.schema.clone(),
            });
        }
        let tables: Arc<TriggersByTable> = Arc::new(
            tables
                .into_iter()
                .map(|(key, value)| (key, Arc::new(value)))
                .collect(),
        );
        let mut cache = self.cache.write().unwrap_or_else(|e| e.into_inner());
        cache.generation = Some(generation);
        cache.tables = Arc::clone(&tables);
        Ok(tables)
    }

    pub(crate) fn for_table(
        &self,
        catalog: &CatalogState,
        schema: &str,
        name: &str,
    ) -> Result<Option<Arc<Vec<TriggerEntry>>>, DbError> {
        let tables = self.index_for(catalog)?;
        Ok(tables
            .get(&(schema.to_string(), name.to_string()))
            .cloned())
    }
}

/// The triggers defined on one table and the driver that runs them.
pub(crate) struct TableTriggers<'a> {
    driver: &'a dyn TriggerDriver,
    /// Each trigger with the schema that owns it.
    list: Arc<Vec<TriggerEntry>>,
}

impl<'a> TableTriggers<'a> {
    /// The triggers on `table`, or `None` when it has none or the caller has
    /// no driver to run them.
    pub(crate) fn for_table(
        driver: Option<&'a dyn TriggerDriver>,
        catalog: &CatalogState,
        table: &TableDef,
        index: &TriggerIndex,
    ) -> Result<Option<Self>, DbError> {
        let Some(driver) = driver else {
            return Ok(None);
        };
        Ok(index
            .for_table(catalog, &table.schema, &table.name)?
            .map(|list| Self { driver, list }))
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
        for entry in self.list.iter() {
            if !entry.header.for_each_row
                && entry.header.timing == timing
                && Self::matches(&entry.header, table, event, changed)
            {
                self.driver
                    .run(txn, &entry.owner, &entry.header, event, None, None)?;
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
        for entry in self.list.iter() {
            if !entry.header.for_each_row
                || entry.header.timing != timing
                || !Self::matches(&entry.header, table, event, changed)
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
            let result = self.driver.run(
                txn,
                &entry.owner,
                &entry.header,
                event,
                old_image,
                new_image,
            )?;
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
            parse_header(&unit.source).is_ok_and(|header| {
                let (s, t) = match header.table.as_slice() {
                    [t] => (unit.schema.as_str(), t.as_str()),
                    [s, t] => (s.as_str(), t.as_str()),
                    _ => return false,
                };
                s == schema && t == table
            })
        })
        .cloned()
        .collect()
}
