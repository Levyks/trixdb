//! Contracts between the engine and a procedural language: the host services a
//! running block or stored unit calls back into, and the entry points the
//! engine uses to run one.

use std::any::Any;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

use trixdb_catalog::{CatalogState, ProgramUnitKind};
use trixdb_core::{ColumnMeta, DbError, Row, Value};

use crate::cursor::HostCursor;
use crate::diagnostics::Condition;
use crate::plsql::PlsqlOutBind;
use crate::statement::Statement;
use crate::trigger::{CompiledTrigger, TriggerEvent};

/// A cursor over rows already read, for a host without streaming cursors.
#[derive(Debug)]
pub struct MaterializedCursor {
    schema: Vec<ColumnMeta>,
    rows: VecDeque<Row>,
}

impl MaterializedCursor {
    pub fn new(schema: Vec<ColumnMeta>, rows: Vec<Row>) -> Self {
        Self {
            schema,
            rows: rows.into(),
        }
    }
}

impl HostCursor for MaterializedCursor {
    fn schema(&self) -> &[ColumnMeta] {
        &self.schema
    }

    fn next_row(&mut self) -> Result<Option<Row>, DbError> {
        Ok(self.rows.pop_front())
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}

/// Who owns a stored program unit and whose rights it runs with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitIdentity {
    /// The schema that owns the unit.
    pub owner: String,
    /// The unit's name: the procedure or function, or the package.
    pub name: String,
    /// Persisted creation language/schema/settings (G13.A/B).
    pub creation: trixdb_catalog::CreationContext,
    /// Persisted rights policy (`AUTHID`); triggers are always definer rights.
    pub rights: trixdb_catalog::RightsPolicy,
    /// Principal id of the owner at creation; zero when it had none.
    pub owner_id: u64,
}

impl UnitIdentity {
    /// `AUTHID CURRENT_USER`: the unit runs with its caller's rights instead
    /// of its owner's.
    pub fn invoker_rights(&self) -> bool {
        self.rights == trixdb_catalog::RightsPolicy::CurrentUser
    }
}

/// Source a call name resolves to.
#[derive(Debug, Clone)]
pub enum StoredCode {
    /// The `CREATE` text of a standalone procedure or function.
    Sub {
        source: String,
        unit: UnitIdentity,
        /// The catalog record, which keeps the compiled form.
        definition: Arc<trixdb_catalog::ProgramUnitDef>,
    },
    /// The `CREATE PACKAGE BODY` text of the package the call names a member
    /// of, with the qualifier a sibling call is prefixed by.
    Package {
        qualifier: String,
        source: String,
        unit: UnitIdentity,
        definition: Arc<trixdb_catalog::ProgramUnitDef>,
        /// The package specification that supplies package-level declarations.
        spec_definition: Option<Arc<trixdb_catalog::ProgramUnitDef>>,
        /// Per-session package state identity: changes when either half is
        /// replaced so old state cannot be reused.
        state_key: String,
    },
}

/// Per-session package-level variable state. Keyed by package identity and
/// definition versions so replacing or dropping a package resets its state.
#[derive(Debug, Default)]
pub struct PackageState {
    globals: Mutex<BTreeMap<String, BTreeMap<String, Value>>>,
}

impl PackageState {
    pub fn get(&self, key: &str) -> Option<Vec<(String, Value)>> {
        let globals = self.globals.lock().unwrap_or_else(|e| e.into_inner());
        globals.get(key).map(|vars| {
            vars.iter()
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect()
        })
    }

    pub fn set(&self, key: &str, values: Vec<(String, Value)>) {
        let mut globals = self.globals.lock().unwrap_or_else(|e| e.into_inner());
        let entry = globals.entry(key.to_string()).or_default();
        entry.clear();
        entry.extend(values);
    }

    pub fn clear(&self) {
        self.globals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

impl PartialEq for PackageState {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl StoredCode {
    /// The program unit the code belongs to.
    pub fn unit(&self) -> &UnitIdentity {
        match self {
            Self::Sub { unit, .. } | Self::Package { unit, .. } => unit,
        }
    }
}

/// Buffered line output for Oracle's `DBMS_OUTPUT` package.
///
/// Buffering starts enabled by default (unlimited capacity unless
/// `enable(Some(limit))` is called) so blocks calling
/// `DBMS_OUTPUT.PUT_LINE(...)` without a prior `DBMS_OUTPUT.ENABLE` work
/// out of the box, while `DBMS_OUTPUT.DISABLE` clears and disables it.
#[derive(Debug, Clone)]
pub struct OutputBuffer {
    enabled: bool,
    max_bytes: Option<usize>,
    lines: VecDeque<String>,
    current_line: String,
    total_bytes: usize,
}

impl Default for OutputBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl OutputBuffer {
    pub fn new() -> Self {
        Self {
            enabled: true,
            max_bytes: None,
            lines: VecDeque::new(),
            current_line: String::new(),
            total_bytes: 0,
        }
    }

    pub fn enable(&mut self, buffer_size: Option<usize>) {
        self.enabled = true;
        self.max_bytes = buffer_size;
    }

    pub fn disable(&mut self) {
        self.enabled = false;
        self.clear();
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty() && self.current_line.is_empty()
    }

    pub fn clear(&mut self) {
        self.lines.clear();
        self.current_line.clear();
        self.total_bytes = 0;
    }

    pub fn put(&mut self, text: &str) {
        let _ = self.try_put(text);
    }

    pub fn new_line(&mut self) {
        let _ = self.try_new_line();
    }

    /// Append what a nested execution wrote, under this buffer's limits.
    pub fn absorb(&mut self, nested: OutputBuffer) {
        for line in &nested.lines {
            self.put_line(line);
        }
        if !nested.current_line.is_empty() {
            self.put(&nested.current_line);
        }
    }

    pub fn put_line(&mut self, text: &str) {
        let _ = self.try_put_line(text);
    }

    pub fn try_put(&mut self, text: &str) -> Result<(), DbError> {
        if !self.enabled {
            return Ok(());
        }
        self.check_capacity(text.len())?;
        self.current_line.push_str(text);
        self.total_bytes += text.len();
        Ok(())
    }

    pub fn try_new_line(&mut self) -> Result<(), DbError> {
        if !self.enabled {
            return Ok(());
        }
        let line = std::mem::take(&mut self.current_line);
        self.lines.push_back(line);
        Ok(())
    }

    pub fn try_put_line(&mut self, text: &str) -> Result<(), DbError> {
        if !self.enabled {
            return Ok(());
        }
        self.try_put(text)?;
        self.try_new_line()
    }

    fn check_capacity(&self, add_bytes: usize) -> Result<(), DbError> {
        if let Some(limit) = self.max_bytes
            && self.total_bytes + add_bytes > limit
        {
            return Err(DbError::OutputBufferOverflow { limit });
        }
        Ok(())
    }

    /// Pop one line in `DBMS_OUTPUT.GET_LINE` style: `(Some(line), 0)`
    /// when a line is available, or `(None, 1)` when empty.
    pub fn get_line(&mut self) -> (Option<String>, i32) {
        match self.lines.pop_front() {
            Some(line) => {
                self.total_bytes = self.total_bytes.saturating_sub(line.len());
                (Some(line), 0)
            }
            None => (None, 1),
        }
    }

    /// Pop up to `max_lines` buffered lines in `DBMS_OUTPUT.GET_LINES`
    /// style.
    pub fn get_lines(&mut self, max_lines: usize) -> Vec<String> {
        let count = max_lines.min(self.lines.len());
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            if let Some(line) = self.lines.pop_front() {
                self.total_bytes = self.total_bytes.saturating_sub(line.len());
                out.push(line);
            }
        }
        out
    }

    /// Snapshot of currently buffered complete lines without draining.
    pub fn lines(&self) -> Vec<String> {
        self.lines.iter().cloned().collect()
    }
}

/// What a statement of stored code produced.
pub enum HostOutcome {
    Rows(Box<dyn HostCursor>),
    /// Anything else; counts and warnings are the session's.
    Done,
}

fn not_in_this_host<T>(what: &str) -> Result<T, DbError> {
    Err(DbError::Unsupported(format!(
        "{what} is not supported where this code runs"
    )))
}

/// Host execution bridge required by a [`ProceduralRuntime`].
pub trait ProceduralHost {
    /// Run a statement that was compiled with the code it stands in. Its
    /// counts, generated key and warnings become the session's.
    fn run(
        &mut self,
        _statement: &Arc<Statement>,
        _binds: &[Value],
    ) -> Result<HostOutcome, DbError> {
        not_in_this_host("this statement")
    }

    /// The one value a compiled expression query returns. The counts of the
    /// last statement stay as they are.
    fn evaluate(&mut self, _query: &Arc<Statement>, _binds: &[Value]) -> Result<Value, DbError> {
        not_in_this_host("this expression")
    }

    /// Add a result set to what the client receives.
    fn send_rows(&mut self, _schema: Vec<ColumnMeta>, _rows: Vec<Row>) -> Result<(), DbError> {
        not_in_this_host("a result set")
    }

    /// `value` as an assignment to `column` stores it.
    fn store_value(
        &mut self,
        value: Value,
        _column: &trixdb_catalog::ColumnDef,
    ) -> Result<Value, DbError> {
        Ok(value)
    }

    /// The user variable `name`, without its sign.
    fn user_variable(&mut self, _name: &str) -> Value {
        Value::Null
    }

    fn set_user_variable(&mut self, _name: &str, _value: Value) -> Result<(), DbError> {
        not_in_this_host("SET")
    }

    /// Assign a user variable with the type its source names (an OUT
    /// parameter's declared type, a local's declaration).
    fn set_user_variable_typed(
        &mut self,
        name: &str,
        value: Value,
        _ty: trixdb_ir::mysql::Ty,
    ) -> Result<(), DbError> {
        self.set_user_variable(name, value)
    }

    fn system_variable(&mut self, name: &str) -> Result<Value, DbError> {
        Err(DbError::UnknownSystemVariable(name.to_string()))
    }

    /// Assign `[@@][scope.]name`.
    fn set_system_variable(&mut self, _name: &str, _value: Value) -> Result<(), DbError> {
        not_in_this_host("SET")
    }

    /// What the last statement reported.
    fn conditions(&self) -> Vec<Condition> {
        Vec::new()
    }

    fn set_conditions(&mut self, _conditions: Vec<Condition>) {}

    fn row_count(&self) -> i64 {
        -1
    }

    fn set_row_count(&mut self, _rows: i64) {}

    /// Keep `text` as the prepared statement `name`.
    fn prepare_statement(&mut self, _name: &str, _text: &str) -> Result<(), DbError> {
        not_in_this_host("PREPARE")
    }

    fn execute_prepared(&mut self, _name: &str, _binds: &[Value]) -> Result<HostOutcome, DbError> {
        not_in_this_host("EXECUTE")
    }

    fn deallocate_prepared(&mut self, _name: &str) -> Result<(), DbError> {
        not_in_this_host("DEALLOCATE PREPARE")
    }

    /// How many calls of `unit` are running inside the current statement.
    fn routine_depth(&self, _unit: &UnitIdentity) -> usize {
        0
    }

    /// Run a block of another stored language as one unit of work.
    fn run_foreign_block(
        &mut self,
        _block: &str,
        _binds: &[Value],
    ) -> Result<Vec<PlsqlOutBind>, DbError> {
        not_in_this_host("this call")
    }

    fn query_rows(
        &mut self,
        sql: &str,
        binds: &[Value],
    ) -> Result<(Vec<ColumnMeta>, Vec<Row>), DbError>;

    fn execute_sql(&mut self, sql: &str, binds: &[Value]) -> Result<u64, DbError>;

    /// Run DML that has a `RETURNING` clause and return one row per row
    /// written, as stored after triggers.
    fn execute_returning(&mut self, _sql: &str, _binds: &[Value]) -> Result<Vec<Row>, DbError> {
        Err(DbError::Unsupported("RETURNING ... INTO".into()))
    }

    /// The buffer `DBMS_OUTPUT` writes to.
    fn output(&mut self) -> &mut OutputBuffer;

    /// Whether the language this host runs statements in numbers its
    /// placeholders (`:n`); otherwise each `?` reads the next value.
    fn numbered_binds(&self) -> bool;

    /// Called before every statement so a client break stops the block.
    fn check_cancel(&mut self) -> Result<(), DbError> {
        Ok(())
    }

    /// `DBMS_STATS.GATHER_TABLE_STATS`.
    fn gather_table_stats(&mut self, _schema: &str, _table: &str) -> Result<(), DbError> {
        Err(DbError::Unsupported("statistics gathering".into()))
    }

    fn schema_name(&self) -> &str;

    /// Make `package` the package bare function names in SQL resolve
    /// against; returns the previous one.
    fn enter_package(&mut self, _package: Option<String>) -> Option<String> {
        None
    }

    /// The `CREATE` text of the stored procedure or function `name` names,
    /// or `None` when there is none.
    fn stored_subprogram(&mut self, _name: &str) -> Result<Option<StoredCode>, DbError> {
        Ok(None)
    }

    /// A stored subprogram of `unit` is about to run. The host checks that
    /// the running rights may execute it and switches to the rights it
    /// runs with (its owner's, or the caller's under `AUTHID
    /// CURRENT_USER`). Every successful call is paired with one
    /// [`ProceduralHost::leave_routine`].
    fn enter_routine(&mut self, _unit: &UnitIdentity) -> Result<(), DbError> {
        Ok(())
    }

    /// The subprogram entered last has finished, however it ended.
    fn leave_routine(&mut self) {}

    /// The unhandled failure left this stored definition, innermost first.
    fn note_origin(&mut self, _frame: trixdb_core::DefinitionFrame) {}

    /// A handler caught the failure: the frames noted for it are stale.
    fn clear_origin(&mut self) {}

    /// The qualified table name and defining query of a materialized view.
    fn materialized_view(&mut self, _name: &str) -> Result<(String, String), DbError> {
        Err(DbError::Unsupported("materialized views".into()))
    }

    /// Open a cursor for `OPEN <rc> FOR <query>`. Defaults to materializing
    /// via [`ProceduralHost::query_rows`] and wrapping in a
    /// [`MaterializedCursor`]; real sessions may override to return a
    /// streaming cursor.
    fn open_cursor(&mut self, sql: &str, binds: &[Value]) -> Result<Box<dyn HostCursor>, DbError> {
        let (schema, rows) = self.query_rows(sql, binds)?;
        Ok(Box::new(MaterializedCursor::new(schema, rows)))
    }

    /// The session's package-level variable state, when the host keeps one
    /// across statements. `None` uses runtime-local package state.
    fn package_state(&self) -> Option<Arc<PackageState>> {
        None
    }

    /// Persistent scalar variables of a compound trigger's declaration frame
    /// for one firing statement. `None` starts a fresh frame.
    fn trigger_frame(&mut self, _key: &str) -> Option<Vec<(String, Value)>> {
        None
    }

    /// Save the scalar variables of a compound trigger frame after one timing
    /// point, so later timing points of the same statement share them.
    fn store_trigger_frame(&mut self, _key: &str, _values: Vec<(String, Value)>) {}
}

/// What the call name `name` refers to, resolved the way Oracle does: a
/// standalone unit, else a package member (`PACKAGE.MEMBER` in the current
/// schema, or `SCHEMA.PACKAGE.MEMBER`).
pub fn resolve_callable(
    catalog: &CatalogState,
    current_schema: &str,
    name: &str,
) -> Option<StoredCode> {
    let identity = |unit: &trixdb_catalog::ProgramUnitDef| UnitIdentity {
        owner: unit.schema.clone(),
        name: unit.name.clone(),
        creation: unit.creation.clone(),
        rights: unit.rights,
        owner_id: unit.owner_id,
    };
    let standalone = |schema: &str, object: &str| {
        [ProgramUnitKind::Procedure, ProgramUnitKind::Function]
            .into_iter()
            .find_map(|kind| catalog.program_unit(schema, kind, object))
            .map(|unit| StoredCode::Sub {
                source: unit.source.clone(),
                unit: identity(&unit),
                definition: unit,
            })
    };
    let package = |schema: &str, package: &str, qualifier: String| {
        catalog
            .program_unit(schema, ProgramUnitKind::PackageBody, package)
            .map(|body| {
                // AUTHID sits on the package specification.
                let spec = catalog.program_unit(schema, ProgramUnitKind::PackageSpec, package);
                let mut unit = identity(&body);
                if let Some(spec) = &spec {
                    unit.rights = spec.rights;
                }
                let state_key = format!(
                    "{schema}.{package}:{}:{}",
                    spec.as_ref().map_or(0, |s| s.definition_version),
                    body.definition_version
                );
                StoredCode::Package {
                    qualifier,
                    source: body.source.clone(),
                    unit,
                    definition: body,
                    spec_definition: spec,
                    state_key,
                }
            })
    };
    let parts: Vec<&str> = name.split('.').collect();
    match parts.as_slice() {
        [object] => standalone(current_schema, object),
        [first, second] => standalone(first, second)
            .or_else(|| package(current_schema, first, (*first).to_string())),
        [schema, pkg, _] => package(schema, pkg, format!("{schema}.{pkg}")),
        _ => None,
    }
}

/// Row image handed to and returned from a row trigger: upper-case column names
/// with their values.
pub type RowImage = Vec<(String, Value)>;

/// One run of a compiled trigger body.
pub struct TriggerRun<'a> {
    pub trigger: &'a CompiledTrigger,
    pub event: TriggerEvent,
    pub phase: crate::trigger::TriggerPhase,
    pub old: Option<RowImage>,
    pub new: Option<RowImage>,
    /// Owner, name and stored text of the definition, for failure origins.
    pub owner: &'a str,
    pub name: &'a str,
    pub source: &'a str,
}

/// The interpreter of a stored language. It holds no session: everything it
/// reads or changes goes through the host.
pub trait ProceduralRuntime: Send + Sync {
    fn run_block(
        &self,
        host: &mut dyn ProceduralHost,
        sql: &str,
        binds: &[Value],
    ) -> Result<Vec<PlsqlOutBind>, DbError>;

    /// Run a statement of the stored language itself, compiled by the same
    /// frontend. Returns the binds it assigned, by slot.
    fn run_program(
        &self,
        host: &mut dyn ProceduralHost,
        program: &(dyn Any + Send + Sync),
        binds: &[Value],
    ) -> Result<Vec<(usize, Value)>, DbError>;

    /// Call a stored function with its argument values.
    fn run_function(
        &self,
        host: &mut dyn ProceduralHost,
        code: &StoredCode,
        name: &str,
        arguments: Vec<Value>,
    ) -> Result<Value, DbError>;

    /// Run the body of a scheduled event.
    fn run_event(
        &self,
        host: &mut dyn ProceduralHost,
        unit: &Arc<trixdb_catalog::ProgramUnitDef>,
    ) -> Result<(), DbError>;

    /// Run a trigger body and return the `NEW` image it left behind.
    fn run_trigger(
        &self,
        host: &mut dyn ProceduralHost,
        run: TriggerRun<'_>,
    ) -> Result<Option<RowImage>, DbError>;
}
