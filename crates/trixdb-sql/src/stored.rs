//! Stored code of both languages behind one interface. A unit is compiled and
//! run by the language it was created in; each interpreter reaches the other
//! only through here.

use std::any::Any;
use std::sync::Arc;

use trixdb_catalog::{CatalogState, ProgramUnitDef, ProgramUnitKind};
use trixdb_compiler_port::procedure::{ProceduralHost, RowImage, StoredCode, UnitIdentity};
use trixdb_compiler_port::{
    CompiledTrigger, Effects, PlsqlOutBind, ProceduralRuntime, Statement, StatementAction,
    StatementClass, TriggerCompiler, TriggerHeader, TriggerRun, VarValue,
};
use trixdb_core::{DataType, DbError, Dialect, Fault, FaultContext, Phase, SqlModes, Value};
use crate::dialect::mysql::statement::MysqlStatement;
use crate::dialect::mysql::stored::program::Program;
use crate::dialect::mysql::stored::run::{Machine, Routines};
use crate::dialect::mysql::stored::{
    self as mysql, CompiledRoutine, Definition, Header, StatementCompiler,
};
use crate::dialect::oracle::plsql;

use crate::parser::ParsedStatement;

fn prepare_fault(condition: DbError) -> Fault {
    Fault::new(condition, FaultContext::in_phase(Phase::Prepare))
}

/// The SQL inside MySQL stored code, compiled like any other statement.
pub(crate) struct BodySql(pub SqlModes);

impl StatementCompiler for BodySql {
    fn modes(&self) -> SqlModes {
        self.0
    }

    fn text(&self, sql: &str) -> Result<Arc<Statement>, DbError> {
        crate::statement::parse(
            sql,
            trixdb_core::Language {
                dialect: Dialect::MySql,
                release: trixdb_core::Release::default(),
                modes: self.0,
            },
        )
    }

    fn tree(&self, parsed: MysqlStatement, source: &str) -> Result<Arc<Statement>, DbError> {
        crate::statement::from_parsed(ParsedStatement::of_mysql(parsed, Arc::from(source)))
    }

    fn validate_system_variable(&self, name: &str) -> Result<(), DbError> {
        let bare = name
            .trim_start_matches("@@")
            .split_once('.')
            .map_or(name.trim_start_matches("@@"), |(_, bare)| bare)
            .to_lowercase();
        if trixdb_engine::variables::find(&bare).is_some() {
            Ok(())
        } else {
            Err(DbError::UnknownSystemVariable(bare))
        }
    }
}

/// The statement of the stored language `sql` is, if it is one.
pub(crate) fn client_statement(sql: &str, modes: SqlModes) -> Result<Option<Statement>, DbError> {
    let Some(program) = mysql::client_statement(sql, &BodySql(modes))? else {
        return Ok(None);
    };
    let call = matches!(program.body.as_slice(), [mysql::program::Stmt::Call(_)]);
    let arity = mysql::lex::lex(sql, modes)?
        .iter()
        .filter(|lexeme| matches!(lexeme.token, sqlparser::tokenizer::Token::Placeholder(_)))
        .count();
    Ok(Some(Statement {
        source: Arc::from(sql),
        layout: trixdb_compiler_port::BindLayout {
            arity,
            occurrences: Vec::new(),
            declared: Vec::new(),
            value_typed: false,
        },
        class: StatementClass {
            effects: Effects::code(),
            ..StatementClass::default()
        },
        family: if call { "CALL" } else { "this" },
        preparable: call,
        action: StatementAction::Program(Arc::new(program)),
    }))
}

/// The definition a MySQL unit's text holds.
pub(crate) fn definition(unit: &ProgramUnitDef) -> Result<Definition, DbError> {
    mysql::definition(&unit.source, unit.creation.mysql.modes)?
        .ok_or_else(|| DbError::Internal("stored text is not a definition".into()))
}

fn compile(unit: &ProgramUnitDef) -> Result<Arc<CompiledRoutine>, DbError> {
    unit.compiled.get_or_try_init(|| {
        let qualified = format!(
            "{}.{}",
            unit.schema.to_lowercase(),
            unit.name.to_lowercase()
        );
        mysql::compile(
            &definition(unit)?,
            &qualified,
            &BodySql(unit.creation.mysql.modes),
            None,
        )
    })
}

/// What the MySQL interpreter asks of the rest of the frontend.
pub(crate) struct MysqlRoutines;

impl Routines for MysqlRoutines {
    fn compiled(&self, code: &StoredCode) -> Result<Arc<CompiledRoutine>, DbError> {
        let (StoredCode::Sub { definition, .. } | StoredCode::Package { definition, .. }) = code;
        compile(definition)
    }

    /// A PL/SQL procedure runs as the block that calls it. Every argument is
    /// bound, so an `OUT` parameter shows as a changed bind.
    fn call_foreign(
        &self,
        host: &mut dyn ProceduralHost,
        _code: &StoredCode,
        name: &str,
        arguments: Vec<Value>,
    ) -> Result<Vec<Option<Value>>, DbError> {
        let binds = (1..=arguments.len())
            .map(|at| format!(":{at}"))
            .collect::<Vec<_>>()
            .join(", ");
        let list = if arguments.is_empty() {
            String::new()
        } else {
            format!("({binds})")
        };
        let returned = host.run_foreign_block(&format!("BEGIN {name}{list}; END;"), &arguments)?;
        let mut written = vec![None; arguments.len()];
        for PlsqlOutBind { label, value } in returned {
            if let Some(slot) = label
                .trim_start_matches(':')
                .parse::<usize>()
                .ok()
                .and_then(|at| at.checked_sub(1))
                && let Some(place) = written.get_mut(slot)
            {
                *place = Some(match value {
                    VarValue::Null => Value::Null,
                    VarValue::Scalar(value) => value,
                    VarValue::Cursor(_) => {
                        return Err(DbError::Unsupported(
                            "a cursor parameter in a MySQL CALL".into(),
                        ));
                    }
                });
            }
        }
        Ok(written)
    }
}

/// The stored function `name` denotes, of either language. Both give a
/// function precedence over a procedure of the same name in an expression.
pub(crate) fn resolve_function(
    catalog: &CatalogState,
    schema: &str,
    name: &str,
) -> Option<StoredCode> {
    let parts: Vec<&str> = name.split('.').collect();
    let (owner, object) = match parts.as_slice() {
        [object] => (schema, *object),
        [owner, object] => (*owner, *object),
        _ => return trixdb_compiler_port::procedure::resolve_callable(catalog, schema, name),
    };
    match catalog.program_unit(owner, ProgramUnitKind::Function, object) {
        Some(unit) if unit.creation.dialect == Dialect::MySql => Some(StoredCode::Sub {
            source: unit.source.clone(),
            unit: UnitIdentity {
                owner: unit.schema.clone(),
                name: unit.name.clone(),
                creation: unit.creation.clone(),
                rights: unit.rights,
                owner_id: unit.owner_id,
            },
            definition: unit,
        }),
        _ => trixdb_compiler_port::procedure::resolve_callable(catalog, schema, name),
    }
}

/// The declared result type of a MySQL function; `None` for code of the other
/// language.
pub(crate) fn mysql_return_type(code: &StoredCode) -> Option<Result<DataType, DbError>> {
    if code.unit().creation.dialect != Dialect::MySql {
        return None;
    }
    Some(MysqlRoutines.compiled(code).and_then(|routine| {
        routine
            .program
            .returns
            .as_ref()
            .map(|returns| returns.data_type.clone())
            .ok_or_else(|| DbError::Internal("a procedure has no result type".into()))
    }))
}

/// Call the stored function `name` with its argument values.
pub(crate) fn call_function(
    host: &mut dyn ProceduralHost,
    code: Option<StoredCode>,
    name: &str,
    arguments: Vec<Value>,
) -> Result<Value, DbError> {
    match code {
        Some(code) if code.unit().creation.dialect == Dialect::MySql => {
            Machine::new(host, &MysqlRoutines).function(&code, arguments)
        }
        _ => plsql::call_function_with_host(host, name, arguments),
    }
}

/// Whether a stored unit of either language compiles.
pub(crate) fn unit_compiles(unit: &Arc<ProgramUnitDef>) -> bool {
    if unit.creation.dialect == Dialect::MySql {
        return compile(unit).is_ok();
    }
    match unit.kind {
        ProgramUnitKind::Procedure | ProgramUnitKind::Function => {
            plsql::compile_subprogram(unit).is_ok()
        }
        ProgramUnitKind::PackageBody => plsql::compile_package_body(unit).is_ok(),
        ProgramUnitKind::PackageSpec
        | ProgramUnitKind::Trigger
        | ProgramUnitKind::Event
        | ProgramUnitKind::Type => true,
    }
}

fn mysql_trigger_header(unit: &ProgramUnitDef) -> Result<TriggerHeader, DbError> {
    let definition = definition(unit)?;
    let Header::Trigger {
        timing,
        event,
        table,
        ..
    } = &definition.header
    else {
        return Err(DbError::Internal("not a trigger".into()));
    };
    Ok(TriggerHeader {
        table: match &unit.attributes.table {
            Some((schema, table)) => vec![schema.clone(), table.clone()],
            None => table.iter().map(|part| part.to_uppercase()).collect(),
        },
        events: vec![(*event, Vec::new())],
        timing: *timing,
        for_each_row: true,
        compound: None,
        old_alias: "OLD".into(),
        new_alias: "NEW".into(),
        when: None,
        body: definition.body,
        order: unit.attributes.action_order,
        disabled: unit.attributes.disabled,
        rules: trixdb_compiler_port::TriggerRules {
            reads_own_table: true,
            fires_on_cascade: false,
            sees_generated_key: false,
        },
    })
}

pub(crate) struct SqlTriggerCompiler;

impl TriggerCompiler for SqlTriggerCompiler {
    fn compile_header(&self, unit: &ProgramUnitDef) -> Result<TriggerHeader, Fault> {
        if unit.creation.dialect == Dialect::MySql {
            return mysql_trigger_header(unit).map_err(prepare_fault);
        }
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
        unit: &ProgramUnitDef,
        header: &TriggerHeader,
        columns: Option<&[trixdb_catalog::ColumnDef]>,
    ) -> Result<CompiledTrigger, Fault> {
        let program: Arc<dyn Any + Send + Sync> = if unit.creation.dialect == Dialect::MySql {
            let compiled = definition(unit)
                .and_then(|definition| {
                    mysql::compile(
                        &definition,
                        &unit.name,
                        &BodySql(unit.creation.mysql.modes),
                        columns,
                    )
                })
                .map_err(prepare_fault)?;
            Arc::new(compiled)
        } else {
            Arc::new(plsql::compile_trigger(header).map_err(prepare_fault)?)
        };
        Ok(CompiledTrigger {
            header: header.clone(),
            program,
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

    fn run_program(
        &self,
        host: &mut dyn ProceduralHost,
        program: &(dyn Any + Send + Sync),
        binds: &[Value],
    ) -> Result<Vec<(usize, Value)>, DbError> {
        let program = program
            .downcast_ref::<Program>()
            .ok_or_else(|| DbError::Internal("a foreign stored program".into()))?;
        Machine::new(host, &MysqlRoutines).client(program, binds)
    }

    fn run_function(
        &self,
        host: &mut dyn ProceduralHost,
        code: &StoredCode,
        name: &str,
        arguments: Vec<Value>,
    ) -> Result<Value, DbError> {
        call_function(host, Some(code.clone()), name, arguments)
    }

    fn run_event(
        &self,
        host: &mut dyn ProceduralHost,
        unit: &Arc<ProgramUnitDef>,
    ) -> Result<(), DbError> {
        let routine = compile(unit)?;
        Machine::new(host, &MysqlRoutines).event(&routine.program)
    }

    /// Running a body never parses the stored text again.
    fn run_trigger(
        &self,
        host: &mut dyn ProceduralHost,
        run: TriggerRun<'_>,
    ) -> Result<Option<RowImage>, DbError> {
        let program = run.trigger.program.as_ref();
        if let Some(routine) = program.downcast_ref::<CompiledRoutine>() {
            return Machine::new(host, &MysqlRoutines).trigger(&routine.program, run.old, run.new);
        }
        let compiled = program
            .downcast_ref::<plsql::CompiledTrigger>()
            .ok_or_else(|| DbError::Internal("trigger program is not a PL/SQL body".into()))?;
        let definition = format!("{}.{}", run.owner, run.name);
        plsql::run_compiled_trigger(
            host,
            compiled,
            run.event,
            run.phase,
            run.old,
            run.new,
            (&definition, run.source),
        )
        .map_err(|error| plsql::with_definition_cause(error, run.owner, run.name))
    }
}
