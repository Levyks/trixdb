//! Frontend-owned trigger compilation service.
//!
//! Creation-time header and body compilation lives here, not in engine
//! trigger execution: the engine caches the parser-independent header and
//! invokes the opaque compiled profile program through this service's driver.

use std::sync::Arc;

use trixdb_catalog::ProgramUnitDef;
use trixdb_compiler_port::{
    CompiledTrigger, TriggerCompiler, TriggerEvent, TriggerHeader, TriggerTiming,
};
use trixdb_core::{DbError, Fault, FaultContext, Phase};
use trixdb_dialect_oracle::plsql as oracle;

/// Opaque profile artifact embedded in a [`CompiledTrigger`]: the header plus
/// the body block compiled once at creation time.
pub(crate) struct OracleTriggerProgram {
    pub(crate) compiled: oracle::CompiledTrigger,
}

/// The stateless compiler service used by the composed SQL frontend.
pub(crate) struct SqlTriggerCompiler;

pub(crate) static SQL_TRIGGER_COMPILER: SqlTriggerCompiler = SqlTriggerCompiler;

impl TriggerCompiler for SqlTriggerCompiler {
    fn compile_trigger(&self, unit: &ProgramUnitDef) -> Result<CompiledTrigger, Fault> {
        let header = oracle::parse_trigger(&unit.source)
            .map_err(|error| Fault::new(error, FaultContext::in_phase(Phase::Prepare)))?;
        let port_header = TriggerHeader {
            table: header.table.clone(),
            events: header
                .events
                .iter()
                .map(|(event, columns)| {
                    (
                        port_event(*event),
                        columns.iter().map(|c| c.to_uppercase()).collect(),
                    )
                })
                .collect(),
            timing: port_timing(header.timing),
            for_each_row: header.for_each_row,
        };
        let compiled = oracle::compile_trigger(&header)
            .map_err(|error| Fault::new(error, FaultContext::in_phase(Phase::Prepare)))?;
        Ok(CompiledTrigger {
            header: port_header,
            program: Arc::new(OracleTriggerProgram { compiled }),
        })
    }
}

pub(crate) fn compiler() -> &'static dyn TriggerCompiler {
    &SQL_TRIGGER_COMPILER
}

pub(crate) fn dialect_compiled(
    trigger: &CompiledTrigger,
) -> Option<&oracle::CompiledTrigger> {
    trigger
        .program
        .downcast_ref::<OracleTriggerProgram>()
        .map(|program| &program.compiled)
}

pub(crate) fn dialect_header(trigger: &CompiledTrigger) -> Option<&oracle::TriggerHeader> {
    dialect_compiled(trigger).map(oracle::CompiledTrigger::header)
}

pub(crate) fn port_event(event: oracle::TriggerEvent) -> TriggerEvent {
    match event {
        oracle::TriggerEvent::Insert => TriggerEvent::Insert,
        oracle::TriggerEvent::Update => TriggerEvent::Update,
        oracle::TriggerEvent::Delete => TriggerEvent::Delete,
    }
}

pub(crate) fn dialect_event(event: TriggerEvent) -> oracle::TriggerEvent {
    match event {
        TriggerEvent::Insert => oracle::TriggerEvent::Insert,
        TriggerEvent::Update => oracle::TriggerEvent::Update,
        TriggerEvent::Delete => oracle::TriggerEvent::Delete,
    }
}

pub(crate) fn port_timing(timing: oracle::TriggerTiming) -> TriggerTiming {
    match timing {
        oracle::TriggerTiming::Before => TriggerTiming::Before,
        oracle::TriggerTiming::After => TriggerTiming::After,
        oracle::TriggerTiming::InsteadOf => TriggerTiming::InsteadOf,
    }
}

#[allow(dead_code)]
pub(crate) fn compile_trigger_header(unit: &ProgramUnitDef) -> Result<TriggerHeader, DbError> {
    SQL_TRIGGER_COMPILER
        .compile_trigger(unit)
        .map(|trigger| trigger.header)
        .map_err(|fault| fault.condition)
}
