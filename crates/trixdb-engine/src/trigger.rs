//! Row and statement triggers.
//!
//! The DML executors ask a [`TriggerDriver`] to run a trigger body; the
//! driver belongs to the profile/session layer, which can execute the nested
//! statements a body issues inside the triggering statement's transaction.
//! A failing trigger fails the triggering statement, whose own changes the
//! engine then undoes.
//!
//! Trigger discovery reads the statement's catalog cut through the catalog's
//! generation-scoped unit index. Headers are compiled once per definition when
//! that index is built; bodies are compiled lazily per definition the first
//! time the matching trigger fires (or at CREATE), never on unrelated writes
//! and never during body execution.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use trixdb_compiler_port::{
    CompiledTrigger, RowFire, TriggerCompiler, TriggerEvent, TriggerHeader, TriggerPhase,
    TriggerTiming,
};
use trixdb_core::{DbError, Fault, Value};
use trixdb_storage::Transaction;

use crate::catalog::{CatalogState, ProgramUnitDef, ProgramUnitKind, TableDef};
use crate::dml::{DmlTableTriggers, DmlTriggerHost};
use trixdb_rowstore::values::coerce_column;

#[cfg(feature = "test-support")]
pub mod stats {
    use std::cell::Cell;

    thread_local! {
        static INDEX_BUILDS: Cell<u64> = const { Cell::new(0) };
        static HEADER_COMPILES: Cell<u64> = const { Cell::new(0) };
        static BODY_COMPILES: Cell<u64> = const { Cell::new(0) };
    }

    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct TriggerStats {
        pub index_builds: u64,
        pub header_compiles: u64,
        pub body_compiles: u64,
    }

    pub fn reset() {
        INDEX_BUILDS.with(|cell| cell.set(0));
        HEADER_COMPILES.with(|cell| cell.set(0));
        BODY_COMPILES.with(|cell| cell.set(0));
    }

    pub fn snapshot() -> TriggerStats {
        TriggerStats {
            index_builds: INDEX_BUILDS.with(Cell::get),
            header_compiles: HEADER_COMPILES.with(Cell::get),
            body_compiles: BODY_COMPILES.with(Cell::get),
        }
    }

    pub(super) fn index_built() {
        INDEX_BUILDS.with(|cell| cell.set(cell.get().saturating_add(1)));
    }

    pub(super) fn header_compiled() {
        HEADER_COMPILES.with(|cell| cell.set(cell.get().saturating_add(1)));
    }

    pub(super) fn body_compiled() {
        BODY_COMPILES.with(|cell| cell.set(cell.get().saturating_add(1)));
    }
}

/// Cached header and lazy body compilation for one trigger definition.
pub struct TriggerRuntime {
    header: Arc<TriggerHeader>,
    body: OnceLock<Result<Arc<CompiledTrigger>, Fault>>,
}

impl TriggerRuntime {
    fn new(header: TriggerHeader) -> Self {
        Self {
            header: Arc::new(header),
            body: OnceLock::new(),
        }
    }
}

fn runtime(
    unit: &ProgramUnitDef,
    compiler: &dyn TriggerCompiler,
) -> Result<Arc<TriggerRuntime>, DbError> {
    unit.compiled.get_or_try_init::<TriggerRuntime, _>(|| {
        #[cfg(feature = "test-support")]
        stats::header_compiled();
        compiler
            .compile_header(unit)
            .map(TriggerRuntime::new)
            .map_err(|fault| fault.condition)
    })
}

/// Compile and cache the parser-independent header of a stored trigger.
pub fn header(
    unit: &ProgramUnitDef,
    compiler: &dyn TriggerCompiler,
) -> Result<Arc<TriggerHeader>, DbError> {
    Ok(Arc::clone(&runtime(unit, compiler)?.header))
}

/// Compile and cache the body of a stored trigger on first use. `columns` are
/// the target's columns, which give row pseudocolumn reads their domains.
#[allow(clippy::result_large_err)]
pub fn body(
    unit: &ProgramUnitDef,
    compiler: &dyn TriggerCompiler,
    columns: Option<&[trixdb_catalog::ColumnDef]>,
) -> Result<Arc<CompiledTrigger>, DbError> {
    let runtime = runtime(unit, compiler)?;
    let cached = runtime.header.clone();
    let compiled = runtime.body.get_or_init(|| {
        #[cfg(feature = "test-support")]
        stats::body_compiled();
        compiler.compile_body(unit, &cached, columns).map(Arc::new)
    });
    match compiled {
        Ok(trigger) => Ok(Arc::clone(trigger)),
        Err(fault) => Err(fault.condition.clone()),
    }
}

/// Runs one compiled trigger body against row images given as
/// `(COLUMN, value)` pairs and returns the `NEW` image the body left behind.
pub trait TriggerDriver {
    /// `unit` is the persisted trigger definition: its body always runs with
    /// that schema's rights under its captured creation context.
    #[allow(clippy::too_many_arguments)]
    fn run(
        &self,
        txn: &mut Transaction,
        unit: &ProgramUnitDef,
        trigger: &CompiledTrigger,
        event: TriggerEvent,
        phase: TriggerPhase,
        old: Option<Vec<(String, Value)>>,
        new: Option<Vec<(String, Value)>>,
    ) -> Result<Option<Vec<(String, Value)>>, DbError>;

    /// The environment of the firing MySQL statement.
    fn mysql(&self) -> Option<&trixdb_ir::mysql::Env>;

    /// Make values the firing statement allocated visible to `CURRVAL` in the
    /// bodies run from now on.
    fn observe_sequences(&self, allocated: HashMap<u32, i64>);
}

type Triggers = Vec<(Arc<TriggerHeader>, Arc<ProgramUnitDef>)>;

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
        #[cfg(feature = "test-support")]
        stats::index_built();
        let mut by_table: HashMap<String, HashMap<String, Triggers>> = HashMap::new();
        let mut unparsed = Vec::new();
        for unit in catalog
            .program_units()
            .filter(|unit| unit.kind == ProgramUnitKind::Trigger && !unit.attributes.disabled)
        {
            let Ok(header) = header(unit, compiler) else {
                unparsed.push(Arc::clone(unit));
                continue;
            };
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
                .push((header, Arc::clone(unit)));
        }
        Self {
            by_table: by_table
                .into_iter()
                .map(|(schema, tables)| {
                    let tables = tables
                        .into_iter()
                        .map(|(name, mut list): (String, Triggers)| {
                            list.sort_by_key(|(header, _)| header.order);
                            (name, Arc::new(list))
                        })
                        .collect();
                    (schema, tables)
                })
                .collect(),
            unparsed,
        }
    }

    fn of(catalog: &CatalogState, compiler: &dyn TriggerCompiler) -> Arc<Self> {
        // Generation scoped: the catalog cut caches the index in its unit_index
        // slot; a replacement or schema change publishes a new cut.
        catalog.unit_index(|catalog| Self::build(catalog, compiler))
    }

    fn get(&self, schema: &str, table: &str) -> Option<&Arc<Triggers>> {
        self.by_table.get(schema)?.get(table)
    }
}

/// The triggers defined on one table and the driver that runs them.
pub struct TableTriggers<'a> {
    driver: &'a dyn TriggerDriver,
    compiler: &'a dyn TriggerCompiler,
    /// Each trigger with the persisted definition that owns it.
    list: Arc<Triggers>,
}

impl<'a> TableTriggers<'a> {
    /// The triggers on `table`, or `None` when it has none or the caller has
    /// no driver to run them.
    pub fn for_table(
        driver: Option<&'a dyn TriggerDriver>,
        compiler: &'a dyn TriggerCompiler,
        catalog: &CatalogState,
        table: &TableDef,
    ) -> Result<Option<Self>, DbError> {
        let Some(driver) = driver else {
            return Ok(None);
        };
        let index = TriggerIndex::of(catalog, compiler);
        if let Some(unit) = index.unparsed.first() {
            header(unit, compiler)?;
        }
        Ok(index.get(&table.schema, &table.name).map(|list| Self {
            driver,
            list: Arc::clone(list),
            compiler,
        }))
    }

    pub fn mysql(&self) -> Option<&trixdb_ir::mysql::Env> {
        self.driver.mysql()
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
        let phase = match timing {
            TriggerTiming::Before => TriggerPhase::BeforeStatement,
            TriggerTiming::After => TriggerPhase::AfterStatement,
            TriggerTiming::InsteadOf => return Ok(()),
        };
        for (header, unit) in self.list.iter() {
            if header.fires(phase) && Self::matches(header, table, event, changed) {
                let trigger = body(unit, self.compiler, Some(&table.columns))?;
                self.driver
                    .run(txn, unit, &trigger, event, phase, None, None)?;
            }
        }
        Ok(())
    }

    /// Fire the row triggers of one change. `new` may be rewritten by `BEFORE`
    /// triggers; `old` and `new` are the full physical rows.
    pub fn row(
        &self,
        txn: &mut Transaction,
        table: &TableDef,
        fire: RowFire<'_>,
        old: Option<&[Value]>,
        mut new: Option<&mut Vec<Value>>,
    ) -> Result<(), DbError> {
        let before = fire.timing == TriggerTiming::Before;
        let phase = match fire.timing {
            TriggerTiming::Before => TriggerPhase::BeforeRow,
            TriggerTiming::After => TriggerPhase::AfterRow,
            TriggerTiming::InsteadOf => return Ok(()),
        };
        for (header, unit) in self.list.iter() {
            if !header.fires(phase)
                || (fire.cascaded && !header.rules.fires_on_cascade)
                || !Self::matches(header, table, fire.event, fire.changed)
            {
                continue;
            }
            let hidden = fire
                .generated
                .filter(|_| before && !header.rules.sees_generated_key);
            let image = |values: &[Value], hidden: Option<usize>| -> Vec<(String, Value)> {
                table
                    .columns
                    .iter()
                    .zip(values)
                    .enumerate()
                    .filter(|(_, (column, _))| !column.hidden)
                    .map(|(index, (column, value))| {
                        let value = if hidden == Some(index) {
                            Value::Int64(0)
                        } else {
                            value.clone()
                        };
                        (column.name.to_uppercase(), value)
                    })
                    .collect()
            };
            let old_image = old.map(|values| image(values, None));
            let new_image = new.as_deref().map(|values| image(values, hidden));
            let trigger = body(unit, self.compiler, Some(&table.columns))?;
            let result = self
                .driver
                .run(txn, unit, &trigger, fire.event, phase, old_image, new_image)?;
            // Only a BEFORE trigger's edits to NEW reach the row.
            if before && let (Some(result), Some(values)) = (result, new.as_deref_mut()) {
                for (name, value) in result {
                    if let Some(index) = table
                        .columns
                        .iter()
                        .position(|column| !column.hidden && column.name.to_uppercase() == name)
                        // The generated key stays unless the body chose another.
                        .filter(|index| {
                            hidden != Some(*index)
                                || !matches!(value, Value::Int64(0) | Value::Null)
                        })
                    {
                        values[index] = coerce_column(value, &table.columns[index], self.mysql())?;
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
    compiler: &'a dyn TriggerCompiler,
    catalog: &CatalogState,
    table: &TableDef,
) -> Result<Option<Box<dyn DmlTableTriggers + 'a>>, DbError> {
    Ok(
        TableTriggers::for_table(Some(driver), compiler, catalog, table)?
            .map(|triggers| Box::new(triggers) as Box<dyn DmlTableTriggers + 'a>),
    )
}

impl DmlTableTriggers for TableTriggers<'_> {
    fn mysql(&self) -> Option<&trixdb_ir::mysql::Env> {
        TableTriggers::mysql(self)
    }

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
        fire: RowFire<'_>,
        old: Option<&[Value]>,
        new: Option<&mut Vec<Value>>,
    ) -> Result<(), DbError> {
        TableTriggers::row(self, txn, table, fire, old, new)
    }
}

impl DmlTriggerHost for dyn TriggerDriver + '_ {
    fn table_triggers<'t>(
        &'t self,
        catalog: &CatalogState,
        table: &TableDef,
    ) -> Result<Option<Box<dyn DmlTableTriggers + 't>>, DbError> {
        struct NoCompiler;
        impl TriggerCompiler for NoCompiler {
            fn compile_header(&self, _unit: &ProgramUnitDef) -> Result<TriggerHeader, Fault> {
                Err(Fault::new(
                    DbError::Unsupported(
                        "trigger compilation requires a frontend profile service".into(),
                    ),
                    trixdb_core::FaultContext::in_phase(trixdb_core::Phase::Prepare),
                ))
            }
            fn compile_body(
                &self,
                _unit: &ProgramUnitDef,
                _header: &TriggerHeader,
                _columns: Option<&[trixdb_catalog::ColumnDef]>,
            ) -> Result<CompiledTrigger, Fault> {
                Err(Fault::new(
                    DbError::Unsupported(
                        "trigger compilation requires a frontend profile service".into(),
                    ),
                    trixdb_core::FaultContext::in_phase(trixdb_core::Phase::Prepare),
                ))
            }
        }
        table_triggers(self, &NoCompiler, catalog, table)
    }
}
