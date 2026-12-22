//! The interpreter of compiled stored code. It owns variables, cursors,
//! handlers and the diagnostics area of one run; every SQL statement and
//! expression goes back to the host, which runs it like any other statement.

use std::sync::Arc;

use trixdb_compiler_port::diagnostics::{Condition, ConditionLevel};
use trixdb_compiler_port::procedure::{HostOutcome, ProceduralHost, RowImage, StoredCode};
use trixdb_core::{DbError, Dialect, FaultContext, RaisedCondition, Value};

use super::program::*;
use super::{CompiledRoutine, raise};

/// The languages this interpreter calls into but does not run.
pub trait Routines {
    /// The compiled form of a MySQL routine, built on first use.
    fn compiled(&self, code: &StoredCode) -> Result<Arc<CompiledRoutine>, DbError>;

    /// Call a procedure written in another language. Returns what each argument
    /// holds afterwards, `None` for one it cannot change.
    fn call_foreign(
        &self,
        host: &mut dyn ProceduralHost,
        code: &StoredCode,
        name: &str,
        arguments: Vec<Value>,
    ) -> Result<Vec<Option<Value>>, DbError>;
}

/// What a statement leaves behind when it did not fail.
enum Flow {
    Next,
    Leave(usize),
    Iterate(usize),
    /// An `EXIT` handler of this block ran.
    Exit(usize),
    Return(Value),
}

/// A failure, and whether the handlers around it were already asked.
enum Stop {
    Raised(DbError),
    Unhandled(DbError),
}

impl From<DbError> for Stop {
    fn from(error: DbError) -> Self {
        Self::Raised(error)
    }
}

impl Stop {
    fn into_error(self) -> DbError {
        match self {
            Self::Raised(error) | Self::Unhandled(error) => error,
        }
    }
}

type Run = Result<Flow, Stop>;

/// Variables and rows one program runs on.
struct Frame<'p> {
    program: &'p Program,
    values: Vec<Value>,
    cursors: Vec<Option<Box<dyn trixdb_compiler_port::HostCursor>>>,
    old: Option<RowImage>,
    new: Option<RowImage>,
    binds: Vec<Value>,
    /// The handlers in reach, outermost block first.
    handlers: Vec<(usize, &'p [Handler])>,
    /// The conditions of the handlers running now, innermost last.
    caught: Vec<Vec<Condition>>,
}

impl<'p> Frame<'p> {
    fn new(program: &'p Program) -> Self {
        Self {
            program,
            values: vec![Value::Null; program.locals.len()],
            cursors: program.cursors.iter().map(|_| None).collect(),
            old: None,
            new: None,
            binds: Vec::new(),
            handlers: Vec::new(),
            caught: Vec::new(),
        }
    }
}

fn column<'r>(
    row: &'r mut Option<RowImage>,
    name: &str,
    which: &str,
) -> Result<&'r mut Value, DbError> {
    row.as_mut()
        .and_then(|row| row.iter_mut().find(|(column, _)| column == name))
        .map(|(_, value)| value)
        .ok_or_else(|| raise::no_column(&name.to_lowercase(), which))
}

/// Number and state of a condition as a client sees them.
pub fn code_and_state(error: &DbError) -> (u16, String) {
    let diagnostic =
        crate::dialect::mysql::diagnose(error, &FaultContext::default(), &Default::default());
    (
        u16::try_from(diagnostic.code).unwrap_or(u16::MAX),
        diagnostic.state.unwrap_or_default().into_owned(),
    )
}

fn message(error: &DbError) -> String {
    crate::dialect::mysql::diagnose(error, &FaultContext::default(), &Default::default()).text
}

/// Failures no handler may hide: the statement was cancelled, or the session
/// cannot go on.
fn is_fatal(error: &DbError) -> bool {
    matches!(
        error,
        DbError::Cancelled
            | DbError::CommitOutcomeUnknown { .. }
            | DbError::RecoveryRequired(_)
            | DbError::SessionInvalidated { .. }
            | DbError::SessionPoisoned
            | DbError::Internal(_)
            | DbError::ResourceExceeded(_)
    )
}

/// How well a handler's condition list fits: a number before a state before a
/// class.
fn fit(handler: &Handler, code: u16, state: &str) -> Option<u8> {
    handler
        .conditions
        .iter()
        .filter_map(|condition| match condition {
            ConditionValue::Code(wanted) => (*wanted == code).then_some(0),
            ConditionValue::State(wanted) => (wanted == state).then_some(1),
            ConditionValue::Warning => state.starts_with("01").then_some(2),
            ConditionValue::NotFound => state.starts_with("02").then_some(2),
            ConditionValue::Exception => {
                (!state.starts_with("01") && !state.starts_with("02")).then_some(2)
            }
        })
        .min()
}

fn integer(value: &Value) -> Option<i64> {
    match value {
        Value::Int64(value) => Some(*value),
        Value::Bool(value) => Some(i64::from(*value)),
        Value::Null => None,
        other => trixdb_ir::value::coerce_value(other.clone(), &trixdb_core::DataType::Int64)
            .ok()
            .and_then(|value| match value {
                Value::Int64(value) => Some(value),
                _ => None,
            }),
    }
}

fn text(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::Varchar(text) => Some(text.clone()),
        other => {
            match trixdb_ir::value::coerce_value(
                other.clone(),
                &trixdb_core::DataType::Varchar { max_len: None },
            ) {
                Ok(Value::Varchar(text)) => Some(text),
                _ => None,
            }
        }
    }
}

pub struct Machine<'h> {
    host: &'h mut dyn ProceduralHost,
    routines: &'h dyn Routines,
    /// The conditions of the last statement that has any.
    area: Vec<Condition>,
}

impl<'h> Machine<'h> {
    pub fn new(host: &'h mut dyn ProceduralHost, routines: &'h dyn Routines) -> Self {
        Self {
            area: host.conditions(),
            host,
            routines,
        }
    }

    /// Run one statement the client sent. Returns the binds it wrote to.
    pub fn client(
        mut self,
        program: &Program,
        binds: &[Value],
    ) -> Result<Vec<(usize, Value)>, DbError> {
        let mut frame = Frame::new(program);
        frame.binds = binds.to_vec();
        let ran = self.statements(&mut frame, &program.body);
        if !program
            .body
            .iter()
            .all(|stmt| matches!(stmt, Stmt::GetDiagnostics { .. }))
            || ran.is_err()
        {
            self.host.set_conditions(std::mem::take(&mut self.area));
        }
        ran.map_err(Stop::into_error)?;
        Ok(frame
            .binds
            .into_iter()
            .enumerate()
            .filter(|(slot, value)| binds.get(*slot) != Some(value))
            .collect())
    }

    /// Run a trigger body and return the `NEW` row it leaves.
    pub fn trigger(
        mut self,
        program: &Program,
        old: Option<RowImage>,
        new: Option<RowImage>,
    ) -> Result<Option<RowImage>, DbError> {
        let mut frame = Frame::new(program);
        frame.old = old;
        frame.new = new;
        self.statements(&mut frame, &program.body)
            .map_err(Stop::into_error)?;
        Ok(frame.new)
    }

    /// Run an event body.
    pub fn event(mut self, program: &Program) -> Result<(), DbError> {
        let mut frame = Frame::new(program);
        self.statements(&mut frame, &program.body)
            .map(|_| ())
            .map_err(Stop::into_error)
    }

    /// Call a function with its argument values.
    pub fn function(mut self, code: &StoredCode, arguments: Vec<Value>) -> Result<Value, DbError> {
        let routine = self.routines.compiled(code)?;
        let program = &routine.program;
        let name = routine.display_name(code);
        if arguments.len() != program.parameters.len() {
            return Err(raise::argument_count(
                "FUNCTION",
                &name,
                &program.parameters.len().to_string(),
                &arguments.len().to_string(),
            ));
        }
        let unit = code.unit().clone();
        let mut frame = Frame::new(program);
        for (parameter, value) in program.parameters.iter().zip(arguments) {
            self.store_local(&mut frame, parameter.slot, value)?;
        }
        self.host.enter_routine(&unit)?;
        let ran = self.statements(&mut frame, &program.body);
        let returns = program
            .returns
            .as_ref()
            .ok_or_else(|| DbError::Internal("a function without a return type".into()));
        let result = match ran {
            Ok(Flow::Return(value)) => {
                returns.and_then(|returns| self.host.store_value(value, returns))
            }
            Ok(_) => Err(raise::ended_without_return(&routine.name)),
            Err(stop) => Err(stop.into_error()),
        };
        self.host.leave_routine();
        result
    }

    // --- values --------------------------------------------------------------

    fn read(&mut self, frame: &Frame<'_>, read: &Read) -> Result<Value, DbError> {
        let row = |row: &Option<RowImage>, name: &str, which: &str| {
            row.as_ref()
                .and_then(|row| row.iter().find(|(column, _)| column == name))
                .map(|(_, value)| value.clone())
                .ok_or_else(|| raise::no_column(&name.to_lowercase(), which))
        };
        match read {
            Read::Local(slot) => Ok(frame.values[*slot].clone()),
            Read::Old(name) => row(&frame.old, name, "OLD"),
            Read::New(name) => row(&frame.new, name, "NEW"),
            Read::Bind(slot) => frame
                .binds
                .get(*slot)
                .cloned()
                .ok_or_else(|| raise::wrong_arguments("EXECUTE")),
        }
    }

    fn inputs(&mut self, frame: &Frame<'_>, sql: &Sql) -> Result<Vec<Value>, DbError> {
        sql.reads
            .iter()
            .map(|read| self.read(frame, read))
            .collect()
    }

    fn eval(&mut self, frame: &Frame<'_>, expr: &Expr) -> Result<Value, DbError> {
        match expr {
            Expr::Literal(value) => Ok(value.clone()),
            Expr::Read(read) => self.read(frame, read),
            Expr::Query(sql) => {
                let inputs = self.inputs(frame, sql)?;
                self.host.evaluate(&sql.statement, &inputs)
            }
        }
    }

    fn holds(&mut self, frame: &Frame<'_>, expr: &Expr) -> Result<bool, DbError> {
        Ok(self.eval(frame, expr)?.truthy() == Some(true))
    }

    fn store_local(
        &mut self,
        frame: &mut Frame<'_>,
        slot: usize,
        value: Value,
    ) -> Result<(), DbError> {
        frame.values[slot] = match &frame.program.locals[slot] {
            Some(local) => self.host.store_value(value, local)?,
            None => value,
        };
        Ok(())
    }

    fn store(
        &mut self,
        frame: &mut Frame<'_>,
        target: &Target,
        value: Value,
    ) -> Result<(), DbError> {
        self.store_typed(frame, target, value, None)
    }

    fn store_typed(
        &mut self,
        frame: &mut Frame<'_>,
        target: &Target,
        value: Value,
        ty: Option<trixdb_ir::mysql::Ty>,
    ) -> Result<(), DbError> {
        match target {
            Target::Local(slot) => self.store_local(frame, *slot, value),
            Target::New(name) => {
                *column(&mut frame.new, name, "NEW")? = value;
                Ok(())
            }
            Target::User(name) => match ty {
                Some(ty) => self.host.set_user_variable_typed(name, value, ty),
                None => self.host.set_user_variable(name, value),
            },
            Target::System(name) => self.host.set_system_variable(name, value),
            Target::Bind(slot) => {
                if let Some(bind) = frame.binds.get_mut(*slot) {
                    *bind = value;
                }
                Ok(())
            }
        }
    }

    /// The declared type an expression names, when it has one before
    /// evaluation (a parameter or local variable).
    fn expression_type(&self, frame: &Frame<'_>, expr: &Expr) -> Option<trixdb_ir::mysql::Ty> {
        let declared = match expr {
            Expr::Read(Read::Local(slot)) => {
                frame.program.locals.get(*slot).and_then(Option::as_ref)?
            }
            _ => return None,
        };
        Some(trixdb_ir::mysql::Ty::of_column(
            &declared.data_type,
            &declared.declared,
        ))
    }

    // --- control flow --------------------------------------------------------

    fn statements<'p>(&mut self, frame: &mut Frame<'p>, body: &'p [Stmt]) -> Run {
        for stmt in body {
            match self.statement(frame, stmt)? {
                Flow::Next => {}
                flow => return Ok(flow),
            }
        }
        Ok(Flow::Next)
    }

    fn statement<'p>(&mut self, frame: &mut Frame<'p>, stmt: &'p Stmt) -> Run {
        self.host.check_cancel().map_err(Stop::Unhandled)?;
        match self.run(frame, stmt) {
            Err(Stop::Raised(error)) => self.raised(frame, error),
            ran => ran,
        }
    }

    /// Find the handler of a failure and run it. Without one the failure leaves
    /// the program.
    fn raised(&mut self, frame: &mut Frame<'_>, error: DbError) -> Run {
        if is_fatal(&error) {
            return Err(Stop::Unhandled(error));
        }
        let (code, state) = code_and_state(&error);
        // RESIGNAL with a condition of its own leaves the earlier ones.
        let known = self.area.last().is_some_and(|last| {
            last.level == ConditionLevel::Error
                && code_and_state(&last.error) == (code, state.clone())
                && message(&last.error) == message(&error)
        });
        if !known {
            self.area = vec![Condition {
                level: ConditionLevel::Error,
                error: error.clone(),
            }];
        }
        match self.handle(frame, code, &state)? {
            Some(flow) => Ok(flow),
            None => Err(Stop::Unhandled(error)),
        }
    }

    /// Run the handler in reach that fits best, if there is one.
    fn handle(
        &mut self,
        frame: &mut Frame<'_>,
        code: u16,
        state: &str,
    ) -> Result<Option<Flow>, Stop> {
        let found =
            frame
                .handlers
                .iter()
                .enumerate()
                .rev()
                .find_map(|(depth, (block, handlers))| {
                    handlers
                        .iter()
                        .filter_map(|handler| Some((fit(handler, code, state)?, handler)))
                        .min_by_key(|(fit, _)| *fit)
                        .map(|(_, handler)| (depth, *block, handler))
                });
        let Some((depth, block, handler)) = found else {
            return Ok(None);
        };
        // Handlers of the same block do not see what a handler body raises.
        let inner = frame.handlers.split_off(depth);
        frame.caught.push(self.area.clone());
        let ran = self.statements(frame, &handler.body);
        frame.caught.pop();
        frame.handlers.extend(inner);
        match ran? {
            Flow::Next => {
                self.area.clear();
                Ok(Some(if handler.exits {
                    Flow::Exit(block)
                } else {
                    Flow::Next
                }))
            }
            flow => Ok(Some(flow)),
        }
    }

    /// Give the warnings of a finished statement to a handler. Of several the
    /// last one that has a handler counts.
    fn warned(&mut self, frame: &mut Frame<'_>) -> Run {
        if self.area.is_empty() || frame.handlers.is_empty() {
            return Ok(Flow::Next);
        }
        let found = self.area.iter().rev().find_map(|condition| {
            let (code, state) = code_and_state(&condition.error);
            frame
                .handlers
                .iter()
                .any(|(_, handlers)| {
                    handlers
                        .iter()
                        .any(|handler| fit(handler, code, &state).is_some())
                })
                .then_some((code, state))
        });
        match found {
            Some((code, state)) => Ok(self.handle(frame, code, &state)?.unwrap_or(Flow::Next)),
            None => Ok(Flow::Next),
        }
    }

    fn block<'p>(&mut self, frame: &mut Frame<'p>, block: &'p Block) -> Run {
        // A failing default is raised before the block's handlers exist.
        for (slot, default) in &block.locals {
            let value = match default {
                Some(default) => self.eval(frame, default)?,
                None => Value::Null,
            };
            if value.is_null() {
                frame.values[*slot] = value;
            } else {
                self.store_local(frame, *slot, value)?;
            }
        }
        frame.handlers.push((block.id, &block.handlers));
        let depth = frame.handlers.len();
        let ran = self.statements(frame, &block.body);
        frame.handlers.truncate(depth - 1);
        for cursor in &block.cursors {
            frame.cursors[*cursor] = None;
        }
        match ran? {
            Flow::Leave(id) | Flow::Exit(id) if id == block.id => Ok(Flow::Next),
            flow => Ok(flow),
        }
    }

    /// One turn of a loop body; `Some` ends the loop.
    fn turn<'p>(
        &mut self,
        frame: &mut Frame<'p>,
        id: usize,
        body: &'p [Stmt],
    ) -> Result<Option<Flow>, Stop> {
        Ok(match self.statements(frame, body)? {
            Flow::Next => None,
            Flow::Iterate(target) if target == id => None,
            Flow::Leave(target) if target == id => Some(Flow::Next),
            flow => Some(flow),
        })
    }

    fn run<'p>(&mut self, frame: &mut Frame<'p>, stmt: &'p Stmt) -> Run {
        match stmt {
            Stmt::Block(block) => return self.block(frame, block),
            Stmt::If { arms, otherwise } => {
                for (condition, body) in arms {
                    if self.holds(frame, condition)? {
                        return self.statements(frame, body);
                    }
                }
                return self.statements(frame, otherwise);
            }
            Stmt::Case {
                operand,
                arms,
                otherwise,
            } => {
                if let Some((slot, operand)) = operand {
                    frame.values[*slot] = self.eval(frame, operand)?;
                }
                for (condition, body) in arms {
                    if self.holds(frame, condition)? {
                        return self.statements(frame, body);
                    }
                }
                return match otherwise {
                    Some(body) => self.statements(frame, body),
                    None => Err(raise::case_not_found().into()),
                };
            }
            Stmt::Loop { id, body } => loop {
                self.host.check_cancel().map_err(Stop::Unhandled)?;
                if let Some(flow) = self.turn(frame, *id, body)? {
                    return Ok(flow);
                }
            },
            Stmt::While {
                id,
                condition,
                body,
            } => {
                while self.holds(frame, condition)? {
                    self.host.check_cancel().map_err(Stop::Unhandled)?;
                    if let Some(flow) = self.turn(frame, *id, body)? {
                        return Ok(flow);
                    }
                }
            }
            Stmt::Repeat { id, body, until } => loop {
                self.host.check_cancel().map_err(Stop::Unhandled)?;
                if let Some(flow) = self.turn(frame, *id, body)? {
                    return Ok(flow);
                }
                if self.holds(frame, until)? {
                    return Ok(Flow::Next);
                }
            },
            Stmt::Leave(id) => return Ok(Flow::Leave(*id)),
            Stmt::Iterate(id) => return Ok(Flow::Iterate(*id)),
            Stmt::Return(value) => return Ok(Flow::Return(self.eval(frame, value)?)),
            Stmt::Sql(sql) => {
                let inputs = self.inputs(frame, sql)?;
                let outcome = self.host.run(&sql.statement, &inputs)?;
                self.finish(outcome)?;
                return self.warned(frame);
            }
            Stmt::SelectInto { query, targets } => {
                self.select_into(frame, query, targets)?;
                return self.warned(frame);
            }
            Stmt::Set(assignments) => {
                for (target, value) in assignments {
                    let ty = self.expression_type(frame, value);
                    let value = self.eval(frame, value)?;
                    self.store_typed(frame, target, value, ty)?;
                }
            }
            Stmt::Open(slot) => {
                if frame.cursors[*slot].is_some() {
                    return Err(raise::cursor_already_open().into());
                }
                let query = &frame.program.cursors[*slot].1;
                let inputs = self.inputs(frame, query)?;
                let HostOutcome::Rows(cursor) = self.host.run(&query.statement, &inputs)? else {
                    return Err(raise::cursor_not_select().into());
                };
                frame.cursors[*slot] = Some(cursor);
            }
            Stmt::Fetch { cursor, targets } => {
                let Some(open) = frame.cursors[*cursor].as_mut() else {
                    return Err(raise::cursor_not_open().into());
                };
                let width = open.schema().len();
                let row = open.next_row()?;
                if width != targets.len() {
                    return Err(raise::fetch_arity().into());
                }
                let Some(row) = row else {
                    return Err(raise::no_data().into());
                };
                for (slot, value) in targets.iter().zip(row.values) {
                    self.store_local(frame, *slot, value)?;
                }
            }
            Stmt::Close(slot) => {
                if frame.cursors[*slot].take().is_none() {
                    return Err(raise::cursor_not_open().into());
                }
            }
            Stmt::Call(call) => {
                self.call(frame, call)?;
                return self.warned(frame);
            }
            Stmt::Signal(signal) => return self.signal(frame, signal),
            Stmt::Resignal(signal) => return self.resignal(frame, signal),
            Stmt::GetDiagnostics { stacked, what } => self.diagnostics(frame, *stacked, what)?,
            Stmt::Prepare { name, text } => {
                let text = match text {
                    DynamicText::Literal(text) => Some(text.clone()),
                    DynamicText::User(name) => {
                        let value = self.host.user_variable(name);
                        self::text(&value)
                    }
                };
                // A NULL variable reads as the word.
                self.host
                    .prepare_statement(name, text.as_deref().unwrap_or("NULL"))?;
            }
            Stmt::Execute { name, using } => {
                let values: Vec<Value> = using
                    .iter()
                    .map(|name| self.host.user_variable(name))
                    .collect();
                let outcome = self.host.execute_prepared(name, &values)?;
                self.finish(outcome)?;
                return self.warned(frame);
            }
            Stmt::Deallocate(name) => self.host.deallocate_prepared(name)?,
        }
        Ok(Flow::Next)
    }

    /// Send the rows of a finished statement to the client and take over its
    /// warnings.
    fn finish(&mut self, outcome: HostOutcome) -> Result<(), DbError> {
        if let HostOutcome::Rows(mut cursor) = outcome {
            let schema = cursor.schema().to_vec();
            let mut rows = Vec::new();
            while let Some(row) = cursor.next_row()? {
                rows.push(row);
            }
            self.host.send_rows(schema, rows)?;
        }
        self.area = self.host.conditions();
        Ok(())
    }

    fn select_into(
        &mut self,
        frame: &mut Frame<'_>,
        query: &Sql,
        targets: &[Target],
    ) -> Result<(), DbError> {
        let inputs = self.inputs(frame, query)?;
        let HostOutcome::Rows(mut cursor) = self.host.run(&query.statement, &inputs)? else {
            return Err(DbError::Internal("SELECT INTO without rows".into()));
        };
        self.area = self.host.conditions();
        if cursor.schema().len() != targets.len() {
            return Err(raise::select_arity());
        }
        let Some(first) = cursor.next_row()? else {
            self.area.push(Condition {
                level: ConditionLevel::Warning,
                error: raise::no_data(),
            });
            self.host.set_row_count(0);
            return Ok(());
        };
        for (target, value) in targets.iter().zip(first.values) {
            self.store(frame, target, value)?;
        }
        if cursor.next_row()?.is_some() {
            return Err(raise::too_many_rows());
        }
        self.host.set_row_count(1);
        Ok(())
    }

    // --- calls ---------------------------------------------------------------

    fn call(&mut self, frame: &mut Frame<'_>, call: &Call) -> Result<(), DbError> {
        let name = call
            .name
            .iter()
            .map(|part| part.to_uppercase())
            .collect::<Vec<_>>()
            .join(".");
        let Some(code) = self.host.stored_subprogram(&name)? else {
            let shown = match call.name.as_slice() {
                [schema, name] => format!("{schema}.{name}"),
                parts => format!(
                    "{}.{}",
                    self.host.schema_name().to_lowercase(),
                    parts.join(".")
                ),
            };
            return Err(raise::does_not_exist("PROCEDURE", &shown));
        };
        if code.unit().creation.dialect != Dialect::MySql {
            let arguments = call
                .arguments
                .iter()
                .map(|(value, _)| self.eval(frame, value))
                .collect::<Result<_, _>>()?;
            let written = self
                .routines
                .call_foreign(&mut *self.host, &code, &name, arguments)?;
            for ((_, target), value) in call.arguments.iter().zip(written) {
                if let (Some(target), Some(value)) = (target, value) {
                    self.store(frame, target, value)?;
                }
            }
            return Ok(());
        }
        let routine = self.routines.compiled(&code)?;
        let program = &routine.program;
        let display = routine.display_name(&code);
        if program.returns.is_some() {
            return Err(raise::does_not_exist("PROCEDURE", &display));
        }
        if program.parameters.len() != call.arguments.len() {
            return Err(raise::argument_count(
                "PROCEDURE",
                &display,
                &program.parameters.len().to_string(),
                &call.arguments.len().to_string(),
            ));
        }
        let depth = self.host.routine_depth(code.unit());
        if depth > 0 {
            let limit = self
                .host
                .system_variable("MAX_SP_RECURSION_DEPTH")
                .ok()
                .and_then(|limit| integer(&limit))
                .unwrap_or(0);
            if i64::try_from(depth).unwrap_or(i64::MAX) > limit {
                return Err(raise::recursion_limit(&limit.to_string(), &routine.name));
            }
        }
        for (at, (parameter, (_, target))) in
            program.parameters.iter().zip(&call.arguments).enumerate()
        {
            if parameter.mode != Mode::In && target.is_none() {
                return Err(raise::not_assignable(&(at + 1).to_string(), &display));
            }
        }
        let mut callee = Frame::new(program);
        for (parameter, (value, _)) in program.parameters.iter().zip(&call.arguments) {
            if parameter.mode != Mode::Out {
                let value = self.eval(frame, value)?;
                self.store_local(&mut callee, parameter.slot, value)?;
            }
        }
        let unit = code.unit().clone();
        self.host.enter_routine(&unit)?;
        let ran = self.statements(&mut callee, &program.body);
        self.host.leave_routine();
        ran.map_err(Stop::into_error)?;
        for (parameter, (_, target)) in program.parameters.iter().zip(&call.arguments) {
            if parameter.mode != Mode::In
                && let Some(target) = target
            {
                let value = callee.values[parameter.slot].clone();
                let ty = program.locals[parameter.slot].as_ref().map(|local| {
                    trixdb_ir::mysql::Ty::of_column(&local.data_type, &local.declared)
                });
                self.store_typed(frame, target, value, ty)?;
            }
        }
        Ok(())
    }

    // --- conditions ----------------------------------------------------------

    /// Set the items of `SIGNAL ... SET` on a condition.
    fn set_items(
        &mut self,
        frame: &Frame<'_>,
        condition: &mut RaisedCondition,
        items: &[(&'static str, Expr)],
    ) -> Result<(), DbError> {
        for (item, value) in items {
            let value = self.eval(frame, value)?;
            let wrong = |shown: &str| raise::bad_signal_value(item, shown);
            if value.is_null() {
                return Err(wrong("NULL"));
            }
            let shown = text(&value).unwrap_or_default();
            match *item {
                "MYSQL_ERRNO" => {
                    condition.code = integer(&value)
                        .and_then(|code| u16::try_from(code).ok())
                        .filter(|code| *code != 0)
                        .map(u32::from)
                        .ok_or_else(|| wrong(&shown))?;
                }
                "MESSAGE_TEXT" => condition.message = shown.chars().take(128).collect(),
                _ => {
                    condition.items.retain(|(known, _)| known != item);
                    condition
                        .items
                        .push((item, shown.chars().take(64).collect()));
                }
            }
        }
        Ok(())
    }

    fn raise_condition(
        &mut self,
        frame: &mut Frame<'_>,
        raised: RaisedCondition,
        keep: bool,
    ) -> Run {
        let warning = raised.state.starts_with("01");
        let (code, state) = (raised.code as u16, raised.state.clone());
        let error = DbError::Raised(Box::new(raised));
        if !keep {
            self.area.clear();
        }
        self.area.push(Condition {
            level: if warning {
                ConditionLevel::Warning
            } else {
                ConditionLevel::Error
            },
            error: error.clone(),
        });
        if warning {
            return Ok(self.handle(frame, code, &state)?.unwrap_or(Flow::Next));
        }
        Err(Stop::Raised(error))
    }

    fn signal(&mut self, frame: &mut Frame<'_>, signal: &Signal) -> Run {
        let Some(ConditionValue::State(state)) = &signal.condition else {
            return Err(DbError::Internal("SIGNAL without a state".into()).into());
        };
        let mut raised = new_condition(state);
        self.set_items(frame, &mut raised, &signal.items)?;
        self.raise_condition(frame, raised, false)
    }

    fn resignal(&mut self, frame: &mut Frame<'_>, signal: &Signal) -> Run {
        let Some(caught) = frame.caught.last().cloned() else {
            return Err(raise::resignal_without_handler().into());
        };
        if let Some(ConditionValue::State(state)) = &signal.condition {
            let mut raised = new_condition(state);
            self.set_items(frame, &mut raised, &signal.items)?;
            self.area = caught;
            return self.raise_condition(frame, raised, true);
        }
        let Some(last) = caught.last() else {
            return Err(raise::resignal_without_handler().into());
        };
        let error = if signal.items.is_empty() {
            last.error.clone()
        } else {
            let (code, state) = code_and_state(&last.error);
            let mut raised = match &last.error {
                DbError::Raised(raised) => (**raised).clone(),
                error => RaisedCondition {
                    code: u32::from(code),
                    state,
                    message: message(error),
                    items: Vec::new(),
                },
            };
            self.set_items(frame, &mut raised, &signal.items)?;
            DbError::Raised(Box::new(raised))
        };
        let level = last.level;
        self.area = caught;
        if let Some(last) = self.area.last_mut() {
            last.error = error.clone();
        }
        if level == ConditionLevel::Error {
            Err(Stop::Raised(error))
        } else {
            let (code, state) = code_and_state(&error);
            Ok(self.handle(frame, code, &state)?.unwrap_or(Flow::Next))
        }
    }

    fn diagnostics(
        &mut self,
        frame: &mut Frame<'_>,
        stacked: bool,
        what: &Diagnostics,
    ) -> Result<(), DbError> {
        let area = if stacked {
            frame
                .caught
                .last()
                .cloned()
                .ok_or_else(raise::stacked_outside_handler)?
        } else {
            self.area.clone()
        };
        match what {
            Diagnostics::Statement(items) => {
                for (target, item) in items {
                    let value = match item {
                        StatementItem::Number => i64::try_from(area.len()).unwrap_or(i64::MAX),
                        StatementItem::RowCount => self.host.row_count(),
                    };
                    self.store(frame, target, Value::Int64(value))?;
                }
            }
            Diagnostics::Condition { number, items } => {
                let number = integer(&self.eval(frame, number)?).unwrap_or(0);
                let Some(condition) = usize::try_from(number)
                    .ok()
                    .and_then(|number| number.checked_sub(1))
                    .and_then(|at| area.get(at))
                else {
                    // The bad number is reported beside what the area holds.
                    self.area.push(Condition {
                        level: ConditionLevel::Error,
                        error: raise::invalid_condition_number(),
                    });
                    self.host.set_conditions(self.area.clone());
                    return Ok(());
                };
                for (target, item) in items {
                    let value = condition_item(&condition.error, item);
                    self.store(frame, target, value)?;
                }
            }
        }
        Ok(())
    }
}

/// A condition raised by `SIGNAL SQLSTATE state` before its items are set.
fn new_condition(state: &str) -> RaisedCondition {
    let (code, message) = match &state[..2] {
        "01" => (1642, "Unhandled user-defined warning condition"),
        "02" => (1643, "Unhandled user-defined not found condition"),
        _ => (1644, "Unhandled user-defined exception condition"),
    };
    RaisedCondition {
        code,
        state: state.to_string(),
        message: message.to_string(),
        items: Vec::new(),
    }
}

/// States the SQL standard defines have its class as origin.
fn origin(state: &str) -> &'static str {
    match state.as_bytes().first() {
        Some(b'0'..=b'4' | b'A'..=b'H') => "ISO 9075",
        _ => "MySQL",
    }
}

fn condition_item(error: &DbError, item: &str) -> Value {
    if let DbError::Raised(raised) = error
        && let Some((_, value)) = raised.items.iter().find(|(known, _)| *known == item)
    {
        return Value::Varchar(value.clone());
    }
    let (code, state) = code_and_state(error);
    match item {
        "MYSQL_ERRNO" => Value::Int64(i64::from(code)),
        "RETURNED_SQLSTATE" => Value::Varchar(state),
        "MESSAGE_TEXT" => Value::Varchar(message(error)),
        "CLASS_ORIGIN" => Value::Varchar(origin(&state).into()),
        "SUBCLASS_ORIGIN" => Value::Varchar(
            if state.ends_with("000") {
                "ISO 9075"
            } else {
                origin(&state)
            }
            .into(),
        ),
        _ => Value::Varchar(String::new()),
    }
}
