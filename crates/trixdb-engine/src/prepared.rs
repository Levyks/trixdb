//! Prepared statement handles, their validity and the binds they admit.

use std::sync::Arc;

use trixdb_catalog::CatalogState;
pub use trixdb_compiler_port::BindLayout;
use trixdb_compiler_port::{BindLabel, Command, Program, Source, Statement, StatementAction};
use trixdb_core::domain::{IntervalSpec, ZonePolicy};
use trixdb_core::{DataType, DbError, Domain, OwnedBind, StaleReason, Value};
use trixdb_ir::{BindKey, ObjectKind, ObjectVersion};

use crate::cursor::QueryCursor;
use crate::engine::{Engine, EngineInnerToken};
use crate::execution::{Call, compile_input, is_valid, stale_error};
use crate::result::{
    BindKind, BoundParam, ContextFingerprint, Description, Execution, Outcome, ParameterMeta,
    ResultColumn, StatementKind,
};
use crate::session::Session;

/// The immutable state clones of one handle share.
pub struct PreparedInner {
    pub(crate) statement: Arc<Statement>,
    pub(crate) program: Arc<Program>,
    engine: Arc<EngineInnerToken>,
    description: Description,
}

/// A prepared statement handle. Cheap to clone; clones share the compiled
/// program. Independent of any text cache eviction.
#[derive(Clone)]
pub struct Prepared {
    pub(crate) inner: Arc<PreparedInner>,
}

impl Prepared {
    fn new(engine: &Engine, statement: Arc<Statement>, program: Arc<Program>) -> Self {
        let description = describe(&statement, &program);
        Self {
            inner: Arc::new(PreparedInner {
                statement,
                program,
                engine: Arc::clone(&engine.inner),
                description,
            }),
        }
    }

    pub fn describe(&self) -> &Description {
        &self.inner.description
    }

    /// The statement as written.
    pub fn sql(&self) -> &str {
        &self.inner.statement.source
    }

    /// Estimated heap bytes this handle keeps alive, for registries that bound
    /// what one connection may retain. Every input is fixed at prepare, so a
    /// handle always costs the same.
    pub fn retained_bytes(&self) -> usize {
        let inner = &self.inner;
        let columns: usize = inner
            .description
            .columns
            .iter()
            .map(|column| column.meta.name.len() + 128)
            .sum();
        inner
            .statement
            .retained_bytes()
            .saturating_add(inner.program.retained_bytes)
            .saturating_add(columns)
            .saturating_add(inner.description.parameters.len() * 64)
            .saturating_add(512)
    }

    /// The lexical bind layout this handle was compiled against. Validation and
    /// metadata both derive from this one layout.
    pub fn bind_layout(&self) -> &BindLayout {
        &self.inner.statement.layout
    }

    /// Validate an argument count against the handle's bind layout.
    pub fn validate_arguments(&self, supplied: usize) -> Result<(), DbError> {
        self.inner.description.validate_arity(supplied)
    }

    /// Refuse a handle belonging to another engine or compiled under a
    /// different binding context.
    fn check_identity(&self, engine: &Engine, bind: &BindKey) -> Result<(), DbError> {
        if !Arc::ptr_eq(&self.inner.engine, &engine.inner)
            || self.inner.program.validity.engine_id != engine.inner.engine_id
        {
            return Err(DbError::WrongEngine(
                "prepared statement belongs to a different engine; forked template children and other databases must prepare their own handles".into(),
            ));
        }
        if !self.inner.program.validity.bind.same_context(bind) {
            return Err(DbError::StaleStatement(StaleReason::ContextChanged));
        }
        Ok(())
    }
}

impl std::fmt::Debug for Prepared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Prepared")
            .field("sql", &self.sql())
            .field("validity", &self.inner.program.validity)
            .field("description", &self.inner.description)
            .finish()
    }
}

fn describe(statement: &Statement, program: &Program) -> Description {
    let mut parameters: Vec<ParameterMeta> = (0..statement.layout.arity)
        .map(|position| ParameterMeta {
            position,
            data_type: program
                .parameter_types
                .get(position)
                .and_then(Clone::clone)
                .or_else(|| statement.layout.declared_type(position).cloned()),
            kind: BindKind::Positional,
            occurrences: 0,
        })
        .collect();
    for occurrence in &statement.layout.occurrences {
        let Some(parameter) = parameters.get_mut(occurrence.slot as usize) else {
            continue;
        };
        parameter.occurrences += 1;
        // The first occurrence names the slot.
        if parameter.occurrences == 1 {
            parameter.kind = match &occurrence.label {
                BindLabel::Numbered(position) => BindKind::Numbered {
                    position: *position,
                },
                BindLabel::Named { spelling, quoted } => BindKind::Named {
                    name: spelling.clone(),
                    quoted: *quoted,
                },
                BindLabel::Anonymous => BindKind::Positional,
            };
        }
    }
    Description {
        parameters,
        columns: program
            .output
            .iter()
            .cloned()
            .map(|meta| ResultColumn { meta })
            .collect(),
        kind: match &program.command {
            Command::Query(_) => StatementKind::Query,
            Command::Mutation(_) if statement.class.returning => StatementKind::MutationReturning,
            Command::Mutation(_) => StatementKind::Mutation,
            _ => StatementKind::Command,
        },
    }
}

/// Statement reference accepting either raw SQL text or a [`Prepared`] handle.
#[derive(Debug, Clone, Copy)]
pub enum StatementRef<'a> {
    Sql(&'a str),
    Prepared(&'a Prepared),
}

impl<'a> From<&'a str> for StatementRef<'a> {
    fn from(sql: &'a str) -> Self {
        Self::Sql(sql)
    }
}

impl<'a> From<&'a String> for StatementRef<'a> {
    fn from(sql: &'a String) -> Self {
        Self::Sql(sql.as_str())
    }
}

impl<'a> From<&'a Prepared> for StatementRef<'a> {
    fn from(prepared: &'a Prepared) -> Self {
        Self::Prepared(prepared)
    }
}

/// Validate an exact bind vector against a statement arity, including the
/// engine's finite-FLOAT bind domain: a value that is not finite takes part in
/// no comparison and may reach neither storage nor keys.
pub fn validate_bind_arguments(arity: usize, binds: &[Value]) -> Result<(), DbError> {
    if binds.len() != arity {
        return Err(DbError::TypeMismatch(format!(
            "statement requires exactly {arity} bind values, but {} were supplied",
            binds.len()
        )));
    }
    if binds
        .iter()
        .any(|value| matches!(value, Value::Float64(v) if !v.is_finite()))
    {
        return Err(DbError::TypeMismatch(
            "non-finite FLOAT bind values are not supported".to_string(),
        ));
    }
    Ok(())
}

/// Whether one recorded dependency still matches the execution's pinned cut.
pub fn object_version_matches(object: &ObjectVersion, catalog: &CatalogState) -> bool {
    let (schema, name) = (&object.schema, &object.name);
    let Some(id) = object.object_id else {
        // The name resolved to nothing and still has to.
        return match object.kind {
            ObjectKind::Table => {
                catalog.table(schema, name).is_none()
                    && catalog.view(schema, name).is_none()
                    && catalog.sequence(schema, name).is_none()
                    && catalog.synonym(schema, name).is_none()
            }
            ObjectKind::View => catalog.view(schema, name).is_none(),
            ObjectKind::Sequence => catalog.sequence(schema, name).is_none(),
            ObjectKind::Synonym => catalog.synonym(schema, name).is_none(),
            ObjectKind::ProgramUnit => !catalog
                .program_units()
                .any(|unit| unit.schema == *schema && unit.name == *name),
        };
    };
    let present = match object.kind {
        ObjectKind::Table => catalog
            .table(schema, name)
            .is_some_and(|table| table.id == id),
        ObjectKind::View => catalog.view(schema, name).is_some_and(|view| view.id == id),
        ObjectKind::Sequence => catalog
            .sequence(schema, name)
            .is_some_and(|sequence| sequence.id == id),
        ObjectKind::Synonym => catalog.synonym(schema, name).is_some(),
        ObjectKind::ProgramUnit => catalog
            .program_units()
            .any(|unit| unit.schema == *schema && unit.name == *name),
    };
    present && (object.definition_version == 0 || object.definition_version == catalog.generation())
}

impl Description {
    /// Validate explicit bind metadata against the parameter layout and the
    /// inferred column domains; positional, numbered and named slots all use
    /// one description.
    pub fn validate(&self, params: &[BoundParam]) -> Result<(), DbError> {
        self.validate_arity(params.len())?;
        for (index, (meta, param)) in self.parameters.iter().zip(params).enumerate() {
            if let Some(domain) = &param.null_domain {
                if !param.value.is_null() {
                    return Err(DbError::TypeMismatch(format!(
                        "bind slot {index} carries a NULL domain but the value is not NULL"
                    )));
                }
                if let Some(expected) = &meta.data_type
                    && !Domain::from_data_type(expected)?.accepts_null_from(domain)
                {
                    return Err(DbError::TypeMismatch(format!(
                        "typed NULL {domain:?} is not valid for parameter {index} ({expected:?})"
                    )));
                }
            }
            if matches!(param.value, Value::Float64(value) if !value.is_finite()) {
                return Err(DbError::TypeMismatch(
                    "non-finite FLOAT bind values are not supported".into(),
                ));
            }
            let Some(given) = &param.data_type else {
                continue;
            };
            if !matches_declared_type(&param.value, given) {
                return Err(DbError::TypeMismatch(format!(
                    "bind slot {index} value {:?} does not match declared bind type {given:?}",
                    param.value
                )));
            }
            if let Some(expected) = &meta.data_type {
                // ENUM, JSON and UUID accept text parameters.
                let textual = given.is_text()
                    && matches!(
                        expected,
                        DataType::Enum { .. } | DataType::Json | DataType::Uuid
                    );
                // A number and character data convert implicitly, as both
                // vendors convert them: the compiled statement applies the
                // conversion its dialect makes.
                let converts = (given.is_numeric() && expected.is_text())
                    || (given.is_text() && expected.is_numeric())
                    || (matches!(given, DataType::Timestamp { .. })
                        && matches!(expected, DataType::DateOnly));
                if !textual
                    && !converts
                    && !Domain::from_data_type(expected)?
                        .accepts_null_from(&Domain::from_data_type(given)?)
                {
                    return Err(DbError::TypeMismatch(format!(
                        "bind type {given:?} is not valid for parameter {index} ({expected:?})"
                    )));
                }
            }
        }
        Ok(())
    }

    /// Validate explicit binds and produce the cells execution receives.
    pub fn admit(&self, params: &[BoundParam]) -> Result<Vec<Value>, DbError> {
        self.validate(params)?;
        params.iter().map(declared_value).collect()
    }
}

/// Validate explicit bind metadata against a description.
pub fn validate_bound_params(
    description: &Description,
    params: &[BoundParam],
) -> Result<(), DbError> {
    description.validate(params)
}

/// The type each parameter declares, by slot.
fn declared_types(params: &[BoundParam]) -> Vec<Option<DataType>> {
    params
        .iter()
        .map(|param| {
            param
                .data_type
                .clone()
                .or_else(|| param.null_domain.as_ref().map(domain_data_type))
        })
        .collect()
}

/// Whether `params` declare exactly `declared`, compared without building
/// the list [`declared_types`] makes.
fn declares(params: &[BoundParam], declared: &[Option<DataType>]) -> bool {
    params.len() == declared.len()
        && params.iter().zip(declared).all(|(param, expected)| {
            match (&param.data_type, &param.null_domain) {
                (Some(data_type), _) => expected.as_ref() == Some(data_type),
                (None, Some(domain)) => expected.as_ref() == Some(&domain_data_type(domain)),
                (None, None) => expected.is_none(),
            }
        })
}

/// The wire type that carries a typed NULL of `domain`.
fn domain_data_type(domain: &Domain) -> DataType {
    match domain {
        Domain::Signed { .. } | Domain::Year { .. } => DataType::Int64,
        Domain::Unsigned { bits } => DataType::Unsigned { bits: *bits },
        Domain::Decimal { precision, scale } => DataType::Decimal {
            precision: *precision,
            scale: scale.and_then(|scale| scale.try_into().ok()),
        },
        Domain::BinaryFloat { .. } => DataType::Float64,
        Domain::Text { limit, .. } => DataType::Varchar { max_len: *limit },
        Domain::Binary { .. } => DataType::Bytes,
        Domain::CalendarDate => DataType::DateOnly,
        Domain::DateTime { precision, zone } => match zone {
            ZonePolicy::StoredOffset => DataType::TimestampTz {
                precision: *precision,
            },
            ZonePolicy::Instant => DataType::TimestampLtz {
                precision: *precision,
            },
            _ => DataType::Timestamp {
                precision: *precision,
            },
        },
        Domain::Time { precision } => DataType::Time {
            precision: *precision,
        },
        Domain::Bit { bits } => DataType::Bit { bits: *bits },
        Domain::Set(members) => DataType::Set {
            members: members.clone(),
        },
        Domain::Geometry => DataType::Geometry {
            shape: trixdb_core::GeometryShape::Any,
            srid: None,
        },
        Domain::Enum(members) => DataType::Enum {
            members: members.clone(),
        },
        Domain::Json => DataType::Json,
        Domain::Uuid => DataType::Uuid,
        Domain::Bool => DataType::Bool,
        Domain::Interval(IntervalSpec::YearToMonth { year_precision }) => DataType::IntervalYm {
            precision: *year_precision,
        },
        Domain::Interval(IntervalSpec::DayToSecond {
            day_precision,
            frac_precision,
        }) => DataType::IntervalDs {
            day_precision: *day_precision,
            fraction_precision: *frac_precision,
        },
    }
}

/// The cell for one bind under its declared type. Spelling is normalized as
/// for an assignment (ENUM, UUID); a value the declared width, scale or
/// temporal precision cannot hold exactly is refused, never rounded.
fn declared_value(param: &BoundParam) -> Result<Value, DbError> {
    let Some(data_type) = &param.data_type else {
        return Ok(param.value.clone());
    };
    if !matches_declared_type(&param.value, data_type) {
        return Err(DbError::TypeMismatch(format!(
            "bind value {:?} does not match declared bind type {data_type:?}",
            param.value
        )));
    }
    let value = Domain::from_data_type(data_type)?.normalize_input("bind", param.value.clone())?;
    // Microseconds per representable step.
    let step = |precision: u8| 10_i64.pow(6 - u32::from(precision.min(6)));
    let exact = match (data_type, &value) {
        (DataType::Date, Value::Timestamp(micros)) => micros % step(0) == 0,
        (DataType::DateOnly, Value::Timestamp(micros)) => micros % 86_400_000_000 == 0,
        (
            DataType::Timestamp { precision } | DataType::TimestampLtz { precision },
            Value::Timestamp(micros),
        )
        | (
            DataType::TimestampTz { precision },
            Value::TimestampTz {
                utc_micros: micros, ..
            },
        )
        | (DataType::Time { precision }, Value::Time(micros)) => micros % step(*precision) == 0,
        (
            DataType::IntervalDs {
                fraction_precision, ..
            },
            Value::IntervalDs(micros),
        ) => micros % step(*fraction_precision) == 0,
        _ => true,
    };
    if !exact {
        return Err(DbError::TypeMismatch(format!(
            "bind value {value:?} has more precision than its declared type {data_type:?}"
        )));
    }
    Ok(value)
}

fn matches_declared_type(value: &Value, data_type: &DataType) -> bool {
    matches!(
        (value, data_type),
        (Value::Null, _)
            | (Value::Bool(_), DataType::Bool)
            | (
                Value::Int64(_),
                DataType::Int64
                    | DataType::Unsigned { .. }
                    | DataType::Decimal { .. }
                    | DataType::BinaryDecimal { .. }
            )
            | (
                Value::Decimal(_),
                DataType::Decimal { .. }
                    | DataType::BinaryDecimal { .. }
                    | DataType::Unsigned { .. }
            )
            | (Value::Float64(_), DataType::Float64 | DataType::Float32)
            | (
                Value::Varchar(_),
                DataType::Varchar { .. }
                    | DataType::Text(_)
                    | DataType::RowId { .. }
                    | DataType::Json
                    | DataType::Uuid
                    | DataType::Enum { .. }
            )
            | (Value::Uuid(_), DataType::Uuid)
            | (
                Value::Bytes(_),
                DataType::Bytes
                    | DataType::Blob
                    | DataType::Raw { .. }
                    | DataType::LongRaw
                    | DataType::Uuid
            )
            | (
                Value::Timestamp(_),
                DataType::Date
                    | DataType::DateOnly
                    | DataType::Timestamp { .. }
                    | DataType::TimestampLtz { .. }
            )
            | (Value::TimestampTz { .. }, DataType::TimestampTz { .. })
            | (Value::Time(_), DataType::Time { .. })
            | (Value::IntervalYm(_), DataType::IntervalYm { .. })
            | (Value::IntervalDs(_), DataType::IntervalDs { .. })
    )
}

impl Session {
    pub fn prepare(&mut self, sql: &str) -> Result<Prepared, DbError> {
        self.prepare_declaring(sql, Vec::new())
    }

    /// Prepare with the bind types the caller will declare, given as sample
    /// parameters (their values are not read). The description then types every
    /// column computed from a bind, including a bind projected as it is, which
    /// has no type of its own.
    pub fn prepare_typed(&mut self, sql: &str, params: &[BoundParam]) -> Result<Prepared, DbError> {
        self.prepare_declaring(sql, declared_types(params))
    }

    fn prepare_declaring(
        &mut self,
        sql: &str,
        declared: Vec<Option<DataType>>,
    ) -> Result<Prepared, DbError> {
        self.core.begin_call();
        let compiler = Arc::clone(&self.engine.inner.compiler);
        let source = Source {
            text: sql,
            language: self.core.language.source_language(),
        };
        if compiler
            .procedural_entry(&source)
            .is_some_and(|entry| entry.callee.is_none())
        {
            return Err(DbError::Unsupported(
                "PL/SQL blocks are direct-only and cannot be prepared; execute them as text".into(),
            ));
        }
        let statement = self.parse_cached(sql)?;
        self.compile_handle(&statement, declared)
    }

    /// Check that `statement` compiles now and that the session may run it.
    pub(crate) fn describe_statement(&self, statement: &Arc<Statement>) -> Result<(), DbError> {
        self.compile_handle(statement, Vec::new()).map(|_| ())
    }

    /// Compile a handle for `statement` on the live catalog. Describing a
    /// statement reveals objects and columns, so it needs the privileges
    /// running it does, checked before anything is bound.
    fn compile_handle(
        &self,
        statement: &Arc<Statement>,
        declared: Vec<Option<DataType>>,
    ) -> Result<Prepared, DbError> {
        let source = match &statement.action {
            StatementAction::Compiled(source) if statement.preparable => Arc::clone(source),
            _ => {
                return Err(DbError::Unsupported(format!(
                    "{} statements are direct-only and cannot be prepared; execute them as text",
                    statement.family
                )));
            }
        };
        let typed = declared.iter().any(Option::is_some);
        let statement = if typed {
            Arc::new(statement.declaring(declared)?)
        } else {
            Arc::clone(statement)
        };
        let cut = self.live_cut();
        let rights = self.rights_on(&cut);
        let language = &self.core.language;
        let input = compile_input(
            &self.engine,
            &cut,
            language,
            &statement,
            &rights,
            &self.core.instrumentation,
        );
        if rights.rights.is_restricted() {
            rights.rights.check_plan(
                &rights.security,
                self.engine.inner.compiler.as_ref(),
                &source.access(&input)?,
            )?;
        }
        let bind = ContextFingerprint::from_config(language).to_bind_key();
        let known = if typed || self.core.instrumentation.controls.disable_cache {
            None
        } else {
            self.statements
                .borrow_mut()
                .program(&statement, |validity| {
                    is_valid(&self.engine, validity, &bind, &cut)
                })
        };
        let program = match known {
            Some(program) => program,
            None => {
                let program = Arc::new(source.compile(&input)?);
                let stats = &self.core.instrumentation.stats;
                stats.count(&stats.program_compiles, 1);
                if !typed {
                    self.statements
                        .borrow_mut()
                        .store_program(&statement, &program);
                }
                program
            }
        };
        Ok(Prepared::new(&self.engine, statement, program))
    }

    /// Execute a prepared handle with argument values. Engine identity, context
    /// and catalog generation are validated before any data access; a stale
    /// handle fails before any side effect and must be prepared and described
    /// again.
    pub fn execute_prepared(
        &mut self,
        stmt: &Prepared,
        args: &[Value],
    ) -> Result<Execution, DbError> {
        self.begin_request();
        self.start_diagnostics();
        let result = self.run_prepared(stmt, args);
        self.note_failure(&result);
        result
    }

    fn run_prepared(&mut self, stmt: &Prepared, args: &[Value]) -> Result<Execution, DbError> {
        self.txn_manager.repair_pending_statement()?;
        self.validate_handle(stmt)?;
        validate_bind_arguments(stmt.bind_layout().arity, args)?;
        let statement = &stmt.inner.statement;
        let output = self.run(&Call {
            statement,
            prepared: Some(&stmt.inner.program),
            binds: args,
            batch: None,
        })?;
        Ok(self.execution_of(statement, output))
    }

    /// Execute a prepared handle with owned binds. A NULL keeps the domain the
    /// caller supplied and is checked against the handle's parameter metadata
    /// before any side effect. The value stored for the cell is still
    /// [`Value::Null`].
    pub fn execute_prepared_typed(
        &mut self,
        stmt: &Prepared,
        args: &[OwnedBind],
    ) -> Result<Execution, DbError> {
        let params: Vec<BoundParam> = args
            .iter()
            .cloned()
            .map(BoundParam::from_owned_bind)
            .collect();
        self.execute_prepared_bound(stmt, &params)
    }

    /// Execute a prepared handle with explicit bind metadata. Typed NULL
    /// domains and declared bind types are validated against the parameter
    /// description, and each value must be exactly representable in its
    /// declared type, before the ordinary prepared path runs.
    pub fn execute_prepared_bound(
        &mut self,
        stmt: &Prepared,
        params: &[BoundParam],
    ) -> Result<Execution, DbError> {
        let values = stmt.describe().admit(params)?;
        let projects = matches!(
            stmt.describe().kind,
            StatementKind::Query | StatementKind::MutationReturning
        );
        // A projecting statement must have been bound under exactly the types
        // the caller declares: an open projected bind otherwise reports its
        // placeholder type instead of the declared result type.
        if projects && has_bind_metadata(params) && !declares(params, &stmt.bind_layout().declared)
        {
            self.begin_request();
            self.txn_manager.repair_pending_statement()?;
            self.validate_handle(stmt)?;
            // Specializations are session-local and share the bounded typed SQL cache.
            // Validate both the original handle and the cached program before reuse.
            if let Some(typed) = self.typed_handle(stmt.sql(), params) {
                match self.validate_handle(&typed) {
                    Ok(()) => return self.execute_prepared(&typed, &values),
                    Err(DbError::StaleStatement(_)) => self.forget_typed_handle(stmt.sql(), params),
                    Err(error) => return Err(error),
                }
            }
            let typed = self.compile_handle(&stmt.inner.statement, declared_types(params))?;
            self.keep_typed_handle(stmt.sql(), declared_types(params), &typed);
            return self.execute_prepared(&typed, &values);
        }
        self.execute_prepared(stmt, &values)
    }

    /// Execute a prepared row query and return its cursor directly. A mutation
    /// or command handle is refused before any effect.
    pub fn query_prepared_bound(
        &mut self,
        stmt: &Prepared,
        params: &[BoundParam],
    ) -> Result<QueryCursor, DbError> {
        if !matches!(stmt.describe().kind, StatementKind::Query) {
            return Err(DbError::Unsupported(format!(
                "query() requires a row-producing query; {:?} statements must use execute()",
                stmt.describe().kind
            )));
        }
        match self.execute_prepared_bound(stmt, params)?.outcome {
            Outcome::Rows(cursor) => Ok(cursor),
            _ => Err(DbError::Internal("a query produced no rows".into())),
        }
    }

    /// Execute a [`StatementRef`] with explicit bind metadata. Prepared handles
    /// retain full typed validation; raw SQL with typed metadata is validated
    /// through a prepared description when the statement is preparable.
    pub fn execute_statement_ref(
        &mut self,
        statement: StatementRef<'_>,
        params: &[BoundParam],
    ) -> Result<Execution, DbError> {
        let sql = match statement {
            StatementRef::Prepared(stmt) => return self.execute_prepared_bound(stmt, params),
            StatementRef::Sql(sql) => sql,
        };
        if has_bind_metadata(params) {
            if let Some(prepared) = self.typed_handle(sql, params) {
                match self.execute_prepared_bound(&prepared, params) {
                    Err(DbError::StaleStatement(_)) => self.forget_typed_handle(sql, params),
                    executed => return executed,
                }
            }
            match self.prepare_typed(sql, params) {
                Ok(prepared) => {
                    self.keep_typed_handle(sql, declared_types(params), &prepared);
                    return self.execute_prepared_bound(&prepared, params);
                }
                // Direct-only statements have no description; their declared
                // types still apply to the values.
                Err(DbError::Unsupported(_)) => {}
                Err(error) => return Err(error),
            }
        }
        let values = params
            .iter()
            .map(declared_value)
            .collect::<Result<Vec<_>, _>>()?;
        self.execute(sql, &values)
    }

    /// Execute a [`StatementRef`] as a row-only query with explicit bind
    /// metadata.
    pub fn query_statement_ref(
        &mut self,
        statement: StatementRef<'_>,
        params: &[BoundParam],
    ) -> Result<QueryCursor, DbError> {
        match statement {
            StatementRef::Prepared(stmt) => self.query_prepared_bound(stmt, params),
            StatementRef::Sql(sql) if has_bind_metadata(params) => {
                let prepared = match self.typed_handle(sql, params) {
                    Some(prepared) => match self.validate_handle(&prepared) {
                        Ok(()) => prepared,
                        Err(DbError::StaleStatement(_)) => {
                            self.forget_typed_handle(sql, params);
                            let prepared = self.prepare_typed(sql, params)?;
                            self.keep_typed_handle(sql, declared_types(params), &prepared);
                            prepared
                        }
                        Err(error) => return Err(error),
                    },
                    None => {
                        let prepared = self.prepare_typed(sql, params)?;
                        self.keep_typed_handle(sql, declared_types(params), &prepared);
                        prepared
                    }
                };
                self.query_prepared_bound(&prepared, params)
            }
            StatementRef::Sql(sql) => {
                let values: Vec<Value> = params.iter().map(|param| param.value.clone()).collect();
                self.query(sql, &values)
            }
        }
    }

    /// The checks every prepared execution shares, single or batched: the
    /// handle belongs to this engine, was compiled under this session's context
    /// and matches the cut the next statement sees. A failing handle fails
    /// before any side effect.
    pub fn validate_handle(&self, stmt: &Prepared) -> Result<(), DbError> {
        self.validate_handle_identity(stmt)?;
        self.validate_handle_generation(stmt)
    }

    /// Whose handle it is: this engine, compiled under this session context.
    pub(crate) fn validate_handle_identity(&self, stmt: &Prepared) -> Result<(), DbError> {
        let bind = self.bind_key();
        stmt.check_identity(&self.engine, &bind)
            .inspect_err(|_| self.count_validation_failure())
    }

    /// Whether every object the handle resolved is still what it was on the cut
    /// the transaction (or the next statement's refresh) pins.
    pub(crate) fn validate_handle_generation(&self, stmt: &Prepared) -> Result<(), DbError> {
        let refreshes = self.txn_manager.txn.is_some()
            && self.txn_manager.batch_scope.is_none()
            && self
                .core
                .effective_isolation(&self.txn_manager)
                .writes_current_rows();
        let cut = if refreshes {
            self.live_cut()
        } else {
            self.current_cut()
        };
        let bind = self.bind_key();
        let validity = &stmt.inner.program.validity;
        if is_valid(&self.engine, validity, &bind, &cut) {
            return Ok(());
        }
        self.count_validation_failure();
        Err(stale_error(validity, &bind, &cut))
    }

    fn count_validation_failure(&self) {
        let stats = &self.core.instrumentation.stats;
        stats.count(&stats.program_validation_failures, 1);
    }
}

impl Session {
    /// The handle compiled earlier for `sql` with these bind types.
    fn typed_handle(&self, sql: &str, params: &[BoundParam]) -> Option<Prepared> {
        if self.core.instrumentation.controls.disable_cache {
            return None;
        }
        self.statements
            .borrow_mut()
            .typed(sql, |types| declares(params, types))
    }

    /// Keep a handle for `sql`: queries and data changes only, whose text
    /// carries no credentials and whose handle stays valid until the catalog
    /// or the session's settings change.
    fn keep_typed_handle(&self, sql: &str, declared: Vec<Option<DataType>>, prepared: &Prepared) {
        if self.core.instrumentation.controls.disable_cache
            || matches!(prepared.describe().kind, StatementKind::Command)
        {
            return;
        }
        debug_assert_eq!(sql, prepared.sql());
        self.statements.borrow_mut().store_typed(prepared, declared);
    }

    fn forget_typed_handle(&self, sql: &str, params: &[BoundParam]) {
        self.statements
            .borrow_mut()
            .forget_typed(sql, |types| declares(params, types));
    }
}

fn has_bind_metadata(params: &[BoundParam]) -> bool {
    params
        .iter()
        .any(|param| param.null_domain.is_some() || param.data_type.is_some())
}
