//! Frontend-owned trigger compilation service.
//!
//! Headers and bodies are compiled separately: the generation-scoped catalog
//! index compiles headers only; a matching trigger compiles its body once,
//! cached on the definition. Driver execution uses the already compiled body
//! and never parses the stored text again.

use std::sync::Arc;

use trixdb_catalog::ProgramUnitDef;
use trixdb_compiler_port::{
    CompiledTrigger, TriggerCompiler, TriggerEvent, TriggerHeader, TriggerTiming,
};
use trixdb_core::{DbError, Fault, FaultContext, Phase};
use trixdb_dialect_oracle::plsql as oracle;

/// Opaque profile artifact embedded in a [`CompiledTrigger`]: the header plus
/// the body block compiled once at creation/lazy load time.
pub(crate) struct OracleTriggerProgram {
    pub(crate) compiled: oracle::CompiledTrigger,
}

/// The stateless compiler service used by the composed SQL frontend.
pub(crate) struct SqlTriggerCompiler;

pub(crate) static SQL_TRIGGER_COMPILER: SqlTriggerCompiler = SqlTriggerCompiler;

impl TriggerCompiler for SqlTriggerCompiler {
    fn compile_header(&self, unit: &ProgramUnitDef) -> Result<TriggerHeader, Fault> {
        let header = oracle::parse_trigger(&unit.source)
            .map_err(|error| Fault::new(error, FaultContext::in_phase(Phase::Prepare)))?;
        Ok(port_header(&header))
    }

    fn compile_body(
        &self,
        unit: &ProgramUnitDef,
        _header: &TriggerHeader,
    ) -> Result<CompiledTrigger, Fault> {
        let header = oracle::parse_trigger(&unit.source)
            .map_err(|error| Fault::new(error, FaultContext::in_phase(Phase::Prepare)))?;
        let port = port_header(&header);
        let compiled = oracle::compile_trigger(&header)
            .map_err(|error| Fault::new(error, FaultContext::in_phase(Phase::Prepare)))?;
        Ok(CompiledTrigger {
            header: port,
            program: Arc::new(OracleTriggerProgram { compiled }),
        })
    }
}

fn port_header(header: &oracle::TriggerHeader) -> TriggerHeader {
    TriggerHeader {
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
        old_alias: header.old_alias.clone(),
        new_alias: header.new_alias.clone(),
        when: header.when.clone(),
        body: header.body.clone(),
    }
}

pub(crate) fn compiler() -> &'static dyn TriggerCompiler {
    &SQL_TRIGGER_COMPILER
}

pub(crate) fn dialect_compiled(trigger: &CompiledTrigger) -> Option<&oracle::CompiledTrigger> {
    trigger
        .program
        .downcast_ref::<OracleTriggerProgram>()
        .map(|program| &program.compiled)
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
        .compile_header(unit)
        .map_err(|fault| fault.condition)
}
