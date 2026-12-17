//! The stored-language services of the SQL frontend: compiling triggers and
//! running blocks, both through the Oracle PL/SQL interpreter.
//!
//! Headers and bodies are compiled separately: the catalog's trigger index
//! needs headers only, and a body is compiled once, when its trigger first
//! fires. Running one never parses the stored text again.

use std::sync::Arc;

use trixdb_catalog::ProgramUnitDef;
use trixdb_compiler_port::procedure::{ProceduralHost, RowImage};
use trixdb_compiler_port::{
    CompiledTrigger, PlsqlOutBind, ProceduralRuntime, TriggerCompiler, TriggerHeader, TriggerRun,
};
use trixdb_core::{DbError, Fault, FaultContext, Phase, Value};
use trixdb_dialect_oracle::plsql;

fn prepare_fault(condition: DbError) -> Fault {
    Fault::new(condition, FaultContext::in_phase(Phase::Prepare))
}

pub(crate) struct SqlTriggerCompiler;

impl TriggerCompiler for SqlTriggerCompiler {
    fn compile_header(&self, unit: &ProgramUnitDef) -> Result<TriggerHeader, Fault> {
        let mut header = plsql::parse_trigger(&unit.source).map_err(prepare_fault)?;
        for (_, columns) in &mut header.events {
            for column in columns {
                *column = column.to_uppercase();
            }
        }
        Ok(header)
    }

    fn compile_body(
        &self,
        _unit: &ProgramUnitDef,
        header: &TriggerHeader,
    ) -> Result<CompiledTrigger, Fault> {
        Ok(CompiledTrigger {
            header: header.clone(),
            program: Arc::new(plsql::compile_trigger(header).map_err(prepare_fault)?),
        })
    }
}

pub(crate) struct SqlProcedures;

impl ProceduralRuntime for SqlProcedures {
    fn run_block(
        &self,
        host: &mut dyn ProceduralHost,
        sql: &str,
        binds: &[Value],
    ) -> Result<Vec<PlsqlOutBind>, DbError> {
        plsql::execute_block_with_host(host, sql, binds)
    }

    fn run_trigger(
        &self,
        host: &mut dyn ProceduralHost,
        run: TriggerRun<'_>,
    ) -> Result<Option<RowImage>, DbError> {
        let compiled = run
            .trigger
            .program
            .downcast_ref::<plsql::CompiledTrigger>()
            .ok_or_else(|| DbError::Internal("trigger program is not a PL/SQL body".into()))?;
        let definition = format!("{}.{}", run.owner, run.name);
        plsql::run_compiled_trigger(
            host,
            compiled,
            run.event,
            run.old,
            run.new,
            (&definition, run.source),
        )
        .map_err(|error| plsql::with_definition_cause(error, run.owner, run.name))
    }
}
