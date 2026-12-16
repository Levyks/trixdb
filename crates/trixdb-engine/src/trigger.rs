//! Row and statement triggers.
//!
//! The DML executors ask a [`TriggerDriver`] to run a trigger body; the
//! driver belongs to the profile/session layer, which can execute the nested
//! statements a body issues inside the triggering statement's transaction.
//! A failing trigger fails the triggering statement, whose own changes the
//! engine then undoes.
//!
//! Trigger discovery reads the statement's catalog cut (G17.D). Headers are
//! compiled once per definition object by the [`TriggerCompiler`] profile
//! service supplied by the frontend composition root, so ordinary DML never
//! re-parses stored trigger definitions and a replaced trigger is seen at
//! once. The engine knows only the parser-independent trigger metadata.

use std::collections::HashMap;
use std::sync::Arc;

use trixdb_compiler_port::{
    CompiledTrigger, TriggerCompiler, TriggerEvent, TriggerHeader, TriggerTiming,
};
use trixdb_core::{DbError, Fault, FaultContext, Phase, Value};
use trixdb_storage::Transaction;

use crate::catalog::{CatalogState, ProgramUnitDef, ProgramUnitKind, TableDef};
use crate::dml::{DmlTableTriggers, DmlTriggerHost};
use trixdb_rowstore::values::coerce_column;

/// Compile and cache a stored trigger definition once per catalog object.
pub fn compiled(
    unit: &ProgramUnitDef,
    compiler: &dyn TriggerCompiler,
) -> Result<Arc<CompiledTrigger>, DbError> {
    unit.compiled
        .get_or_try_init::<CompiledTrigger, _>(|| {
            compiler
                .compile_trigger(unit)
                .map_err(|fault| fault.condition)
        })
}

/// The parser-independent header of a stored trigger, compiled once per
/// catalog definition (G13.B). Replacing or dropping the trigger discards it
/// with the definition.
pub fn header(
    unit: &ProgramUnitDef,
    compiler: &dyn TriggerCompiler,
) -> Result<Arc<CompiledTrigger>, DbError> {
    compiled(unit, compiler)
}

/// Runs one compiled trigger body against row images given as
/// `(COLUMN, value)` pairs and returns the `NEW` image the body left behind.
pub trait TriggerDriver {
    /// `unit` is the persisted trigger definition: its body always runs with
    /// that schema's rights under its captured creation context.
    fn run(
        &self,
        txn: &mut Transaction,
        unit: &ProgramUnitDef,
        trigger: &CompiledTrigger,
        event: TriggerEvent,
        old: Option<Vec<(String, Value)>>,
        new: Option<Vec<(String, Value)>>,
    ) -> Result<Option<Vec<(String, Value)>>, DbError>;

    /// Make values the firing statement allocated visible to `CURRVAL` in the
    /// bodies run from now on.
    fn observe_sequences(&self, allocated: HashMap<u32, i64>);
}

type Triggers = Vec<(Arc<CompiledTrigger>, Arc<ProgramUnitDef>)>;

/// The triggers of one catalog cut by the table they are declared on, so a
/// write looks up its own table instead of walking every stored unit.
struct TriggerIndex {
    by_table: HashMap<String, HashMap<String, Arc<Triggers>>>,
    /// Trigger units whose header does not compile. Their table is unknown, so
    /// every write reports them.
    unparsed: Vec<Arc<ProgramUnitDef>>,
}

impl TriggerIndex {
    fn build(catalog: &CatalogState, compiler: &dyn TriggerCompiler) -> Self {
        let mut by_table: HashMap<String, HashMap<String, Triggers>> = HashMap::new();
        let mut unparsed = Vec::new();
        for unit in catalog
            .program_units()
            .filter(|unit| unit.kind == ProgramUnitKind::Trigger)
        {
            let Ok(compiled) = compiled(unit, compiler) else {
                unparsed.push(Arc::clone(unit));
                continue;
            };
            let header = &compiled.header;
            let (schema, name) = match header.table.as_slice() {
                [name] => (unit.creation.schema.clone(), name.clone()),
                [schema, name] => (schema.clone(), name.clone()),
                _ => continue,
            };
            by_table
                .entry(schema)
                .or_default()
                .entry(name)
                .or_default()
                .push((compiled, Arc::clone(unit)));
        }
        Self {
            by_table: by_table
                .into_iter()
                .map(|(schema, tables)| {
                    let tables = tables
                        .into_iter()
                        .map(|(name, list)| (name, Arc::new(list)))
                        .collect();
                    (schema, tables)
                })
                .collect(),
            unparsed,
        }
    }

    fn of(catalog: &CatalogState, compiler: &dyn TriggerCompiler) -> Arc<Self> {
        // The compiled header/body cache is keyed by the catalog definition
        // object, so rebuilding this index never recompiles stored triggers and
        // never returns a stale index after replacement.
        Arc::new(Self::build(catalog, compiler))
    }

    fn get(&self, schema: &str, table: &str) -> Option<&Arc<Triggers>> {
        self.by_table.get(schema)?.get(table)
    }
}

/// The triggers defined on one table and the driver that runs them.
pub struct TableTriggers<'a> {
    driver: &'a dyn TriggerDriver,
    /// Each trigger with the persisted definition that owns it.
    list: Arc<Triggers>,
}

impl<'a> TableTriggers<'a> {
    /// The triggers on `table`, or `None` when it has none or the caller has
    /// no driver to run them.
    pub fn for_table(
        driver: Option<&'a dyn TriggerDriver>,
        compiler: &dyn TriggerCompiler,
        catalog: &CatalogState,
        table: &TableDef,
    ) -> Result<Option<Self>, DbError> {
        let Some(driver) = driver else {
            return Ok(None);
        };
        let index = TriggerIndex::of(catalog, compiler);
        if let Some(unit) = index.unparsed.first() {
            compiled(unit, compiler)?;
        }
        Ok(index.get(&table.schema, &table.name).map(|list| Self {
            driver,
            list: Arc::clone(list),
        }))
    }

    pub fn observe_sequences(&self, currval: &mut trixdb_executor::seqproj::SequenceCurrval) {
        let allocated = currval.take_fresh();
        if !allocated.is_empty() {
            self.driver.observe_sequences(allocated);
        }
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
    pub fn statement(
        &self,
        txn: &mut Transaction,
        table: &TableDef,
        timing: TriggerTiming,
        event: TriggerEvent,
        changed: &[usize],
    ) -> Result<(), DbError> {
        for (trigger, unit) in self.list.iter() {
            let header = &trigger.header;
            if !header.for_each_row
                && header.timing == timing
                && Self::matches(header, table, event, changed)
            {
                self.driver.run(txn, unit, trigger, event, None, None)?;
            }
        }
        Ok(())
    }

    /// Fire the row triggers of `timing`. `new` may be rewritten by `BEFORE`
    /// triggers; `old` and `new` are the full physical rows.
    #[allow(clippy::too_many_arguments)]
    pub fn row(
        &self,
        txn: &mut Transaction,
        table: &TableDef,
        timing: TriggerTiming,
        event: TriggerEvent,
        changed: &[usize],
        old: Option<&[Value]>,
        mut new: Option<&mut Vec<Value>>,
    ) -> Result<(), DbError> {
        for (trigger, unit) in self.list.iter() {
            let header = &trigger.header;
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
                .run(txn, unit, trigger, event, old_image, new_image)?;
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

/// Trigger definitions attached to `schema.table`.
pub fn triggers_on(
    catalog: &CatalogState,
    compiler: &dyn TriggerCompiler,
    schema: &str,
    table: &str,
) -> Vec<Arc<ProgramUnitDef>> {
    TriggerIndex::of(catalog, compiler)
        .get(schema, table)
        .map(|list| list.iter().map(|(_, unit)| Arc::clone(unit)).collect())
        .unwrap_or_default()
}

/// Whether a write to `schema.table` has to take the trigger-aware row path: a
/// trigger targets it, or one does not compile (that path reports the error).
pub fn may_fire_on(
    catalog: &CatalogState,
    compiler: &dyn TriggerCompiler,
    schema: &str,
    table: &str,
) -> bool {
    let index = TriggerIndex::of(catalog, compiler);
    !index.unparsed.is_empty() || index.get(schema, table).is_some()
}

/// Whether the cut holds any trigger at all.
pub fn any_triggers(catalog: &CatalogState, compiler: &dyn TriggerCompiler) -> bool {
    let index = TriggerIndex::of(catalog, compiler);
    !index.unparsed.is_empty() || !index.by_table.is_empty()
}

/// Wrap one table's triggers as the DML-owned trigger port.
pub fn table_triggers<'a>(
    driver: &'a dyn TriggerDriver,
    compiler: &dyn TriggerCompiler,
    catalog: &CatalogState,
    table: &TableDef,
) -> Result<Option<Box<dyn DmlTableTriggers + 'a>>, DbError> {
    Ok(
        TableTriggers::for_table(Some(driver), compiler, catalog, table)?
            .map(|triggers| Box::new(triggers) as Box<dyn DmlTableTriggers + 'a>),
    )
}

impl DmlTableTriggers for TableTriggers<'_> {
    fn observe_sequences(&self, currval: &mut trixdb_executor::seqproj::SequenceCurrval) {
        TableTriggers::observe_sequences(self, currval);
    }

    fn statement(
        &self,
        txn: &mut Transaction,
        table: &TableDef,
        timing: TriggerTiming,
        event: TriggerEvent,
        changed: &[usize],
    ) -> Result<(), DbError> {
        TableTriggers::statement(self, txn, table, timing, event, changed)
    }

    fn row(
        &self,
        txn: &mut Transaction,
        table: &TableDef,
        timing: TriggerTiming,
        event: TriggerEvent,
        changed: &[usize],
        old: Option<&[Value]>,
        new: Option<&mut Vec<Value>>,
    ) -> Result<(), DbError> {
        TableTriggers::row(self, txn, table, timing, event, changed, old, new)
    }
}

impl DmlTriggerHost for dyn TriggerDriver + '_ {
    fn table_triggers<'t>(
        &'t self,
        catalog: &CatalogState,
        table: &TableDef,
    ) -> Result<Option<Box<dyn DmlTableTriggers + 't>>, DbError> {
        // Direct driver hosts without an explicit compiler service use the
        // compiler-free metadata-only service, which reports an unsupported
        // trigger definition rather than re-parsing inside execution.
        struct NoCompiler;
        impl TriggerCompiler for NoCompiler {
            fn compile_trigger(
                &self,
                _unit: &ProgramUnitDef,
            ) -> Result<CompiledTrigger, Fault> {
                Err(Fault::new(
                    DbError::Unsupported(
                        "trigger compilation requires a frontend profile service".into(),
                    ),
                    FaultContext::in_phase(Phase::Prepare),
                ))
            }
        }
        table_triggers(self, &NoCompiler, catalog, table)
    }
}
