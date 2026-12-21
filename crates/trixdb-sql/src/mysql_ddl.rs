//! Lowering of the MySQL definition statements the shared tree has no node for.

use std::sync::Arc;

use trixdb_catalog::{
    EventSchedule, EventTimes, ProgramUnitDef, ProgramUnitKind, RightsPolicy, UnitAttributes,
};
use trixdb_compiler_port::diagnostics::{Condition, ConditionLevel};
use trixdb_compiler_port::schema::{CreateProgramUnit, ObjectTarget};
use trixdb_compiler_port::{Command, CompileInput, SchemaCommand, TriggerEvent, TriggerTiming};
use trixdb_core::{DbError, Value};
use crate::dialect::mysql::command::MysqlCommand;
use crate::dialect::mysql::stored::{
    self, Account, Characteristics, Definition, EventHeader, Header, raise,
};

use crate::dialect::BindConfigExt as _;
use crate::stored::BodySql;

/// Microseconds in a second.
const SECOND: i64 = 1_000_000;

pub(crate) fn lower(command: &MysqlCommand, input: &CompileInput<'_>) -> Result<Command, DbError> {
    let lowering = Lowering { input };
    Ok(Command::Schema(match command {
        MysqlCommand::CreateUnit(definition) => match &definition.header {
            Header::Routine {
                characteristics, ..
            } => lowering.create_routine(definition, characteristics)?,
            Header::Trigger { .. } => lowering.create_trigger(definition)?,
            Header::Event(event) => lowering.create_event(definition, event)?,
        },
        MysqlCommand::AlterEvent(definition) => lowering.alter_event(definition)?,
        MysqlCommand::AlterRoutine { kind, name, change } => {
            lowering.alter_routine(*kind, name, change)?
        }
        MysqlCommand::DropUnit {
            kind,
            if_exists,
            name,
        } => lowering.drop_unit(*kind, *if_exists, name)?,
        MysqlCommand::ShowCreateUnit { .. }
        | MysqlCommand::Show(_)
        | MysqlCommand::Role(_) => {
            return Err(DbError::Internal("SHOW is not a definition".into()));
        }
    }))
}

/// The word MySQL messages use for a unit.
fn kind_word(kind: ProgramUnitKind) -> &'static str {
    match kind {
        ProgramUnitKind::Function => "FUNCTION",
        ProgramUnitKind::Trigger => "TRIGGER",
        ProgramUnitKind::Event => "EVENT",
        _ => "PROCEDURE",
    }
}

fn own(name: &[String]) -> &str {
    name.last().map_or("", String::as_str)
}

struct Lowering<'a> {
    input: &'a CompileInput<'a>,
}

impl Lowering<'_> {
    fn target(&self, name: &[String]) -> ObjectTarget {
        ObjectTarget {
            schema: match name {
                [schema, _] => schema.to_uppercase(),
                _ => self.input.config.schema().to_string(),
            },
            name: own(name).to_uppercase(),
        }
    }

    fn existing(
        &self,
        kind: ProgramUnitKind,
        target: &ObjectTarget,
    ) -> Option<Arc<ProgramUnitDef>> {
        self.input
            .catalog
            .program_unit(&target.schema, kind, &target.name)
    }

    fn note(&self, error: DbError) {
        self.input.notes.borrow_mut().push(Condition {
            level: ConditionLevel::Note,
            error,
        });
    }

    /// The object exists: a note under `IF NOT EXISTS`, else the failure.
    fn exists(&self, tolerated: bool, error: DbError) -> Result<SchemaCommand, DbError> {
        if !tolerated {
            return Err(error);
        }
        self.note(error);
        Ok(SchemaCommand::AlreadyExists)
    }

    /// The account a definition runs as: the one it names or the session's.
    fn definer(&self, definition: &Definition) -> Account {
        definition.definer.clone().unwrap_or_else(|| Account {
            user: self.input.config.user().to_lowercase(),
            host: "%".into(),
        })
    }

    fn unit(
        &self,
        kind: ProgramUnitKind,
        target: ObjectTarget,
        source: String,
        attributes: UnitAttributes,
    ) -> CreateProgramUnit {
        CreateProgramUnit {
            or_replace: attributes.created != 0,
            kind,
            name_scope: target.schema.clone(),
            target,
            source,
            rights: RightsPolicy::Definer,
            // MySQL keeps no validity status: a missing object is reported when
            // the unit runs.
            references: Vec::new(),
            exclusive_name: false,
            attributes,
            reordered: Vec::new(),
            renamed_from: None,
        }
    }

    // --- routines ------------------------------------------------------------

    fn create_routine(
        &self,
        definition: &Definition,
        characteristics: &Characteristics,
    ) -> Result<SchemaCommand, DbError> {
        let target = self.target(&definition.name);
        let qualified = format!("{}.{}", target.schema.to_lowercase(), definition.own_name());
        stored::compile(
            definition,
            &qualified,
            &BodySql(self.input.config.mysql().modes),
            None,
        )?;
        if self.existing(definition.kind, &target).is_some() {
            return self.exists(
                definition.if_not_exists,
                raise::already_exists(kind_word(definition.kind), definition.own_name()),
            );
        }
        let trusted = self
            .input
            .config
            .system_variable("LOG_BIN_TRUST_FUNCTION_CREATORS")
            .is_ok_and(|value| value.truthy() == Some(true));
        if definition.kind == ProgramUnitKind::Function
            && !characteristics.deterministic
            && matches!(characteristics.access, None | Some("MODIFIES SQL DATA"))
            && !trusted
        {
            return Err(raise::unsafe_function());
        }
        self.store_routine(
            definition,
            target,
            characteristics,
            UnitAttributes::default(),
        )
    }

    fn store_routine(
        &self,
        definition: &Definition,
        target: ObjectTarget,
        characteristics: &Characteristics,
        attributes: UnitAttributes,
    ) -> Result<SchemaCommand, DbError> {
        let source = definition.routine_text(&self.definer(definition), characteristics);
        let mut unit = self.unit(definition.kind, target, source, attributes);
        if characteristics.invoker {
            unit.rights = RightsPolicy::CurrentUser;
        }
        Ok(SchemaCommand::CreateProgramUnit(Box::new(unit)))
    }

    fn alter_routine(
        &self,
        kind: ProgramUnitKind,
        name: &[String],
        change: &Characteristics,
    ) -> Result<SchemaCommand, DbError> {
        let target = self.target(name);
        let Some(unit) = self.existing(kind, &target) else {
            return Err(missing_routine(kind, &target, name));
        };
        let definition = crate::stored::definition(&unit)?;
        let Header::Routine {
            characteristics, ..
        } = &definition.header
        else {
            return Err(DbError::Internal("not a routine".into()));
        };
        self.store_routine(
            &definition,
            target,
            &characteristics.clone().changed_by(change),
            UnitAttributes {
                altered: 0,
                ..unit.attributes.clone()
            },
        )
    }

    fn drop_unit(
        &self,
        kind: ProgramUnitKind,
        if_exists: bool,
        name: &[String],
    ) -> Result<SchemaCommand, DbError> {
        let target = self.target(name);
        if let Some(unit) = self.existing(kind, &target) {
            return Ok(SchemaCommand::DropProgramUnit {
                kind,
                target,
                reordered: match kind {
                    ProgramUnitKind::Trigger => self.without(&unit)?,
                    _ => Vec::new(),
                },
            });
        }
        self.exists(
            if_exists,
            match (kind, if_exists) {
                (ProgramUnitKind::Trigger, _) => DbError::DropTargetMissing {
                    kind: trixdb_core::ObjectKind::Trigger,
                    name: own(name).to_string(),
                },
                (ProgramUnitKind::Event, false) => raise::unknown_event(own(name)),
                (ProgramUnitKind::Event, true) => raise::does_not_exist("Event", own(name)),
                _ => missing_routine(kind, &target, name),
            },
        )
    }

    // --- triggers ------------------------------------------------------------

    /// The MySQL triggers of one table, event and timing in their order.
    fn firing_together(
        &self,
        schema: &str,
        table: &str,
        timing: TriggerTiming,
        event: TriggerEvent,
    ) -> Result<Vec<Arc<ProgramUnitDef>>, DbError> {
        let compiler = &crate::stored::SqlTriggerCompiler;
        let mut found = Vec::new();
        for unit in crate::trigger::triggers_on(self.input.catalog, compiler, schema, table) {
            let header = crate::trigger::header(&unit, compiler)?;
            if unit.creation.dialect == trixdb_core::Dialect::MySql
                && header.timing == timing
                && header.events[0].0 == event
            {
                found.push(unit);
            }
        }
        found.sort_by_key(|unit| unit.attributes.action_order);
        Ok(found)
    }

    /// The new order of the triggers after `unit` once it is gone.
    fn without(&self, unit: &ProgramUnitDef) -> Result<Vec<(String, UnitAttributes)>, DbError> {
        let header = crate::trigger::header(unit, &crate::stored::SqlTriggerCompiler)?;
        let Some((schema, table)) = header.target(&unit.creation.schema) else {
            return Ok(Vec::new());
        };
        let siblings = self.firing_together(&schema, &table, header.timing, header.events[0].0)?;
        let place = siblings
            .iter()
            .position(|other| other.name == unit.name)
            .unwrap_or(siblings.len());
        Ok(siblings
            .iter()
            .enumerate()
            .skip(place + 1)
            .map(|(at, other)| (other.name.clone(), at_order(other, at)))
            .collect())
    }

    fn create_trigger(&self, definition: &Definition) -> Result<SchemaCommand, DbError> {
        let Header::Trigger {
            timing,
            event,
            table,
            order,
        } = &definition.header
        else {
            return Err(DbError::Internal("not a trigger".into()));
        };
        let table_target = self.target(table);
        let mut target = self.target(&definition.name);
        if definition.name.len() == 1 {
            target.schema.clone_from(&table_target.schema);
        } else if target.schema != table_target.schema {
            return Err(raise::trigger_in_wrong_schema());
        }
        let catalog = self.input.catalog;
        let Some(owner) = catalog.table(&table_target.schema, &table_target.name) else {
            let view = catalog.view(&table_target.schema, &table_target.name);
            return Err(if view.is_some() {
                raise::not_base_table(&table_target.schema.to_lowercase(), own(table))
            } else {
                DbError::TableNotFound(format!("{}.{}", table_target.schema, table_target.name))
            });
        };
        let compiled = stored::compile(
            definition,
            definition.own_name(),
            &BodySql(self.input.config.mysql().modes),
            Some(&owner.columns),
        )?;
        if self.existing(ProgramUnitKind::Trigger, &target).is_some() {
            return self.exists(definition.if_not_exists, raise::trigger_exists());
        }
        for (new, column) in &compiled.program.row_columns {
            if !owner
                .columns
                .iter()
                .any(|known| !known.hidden && known.name.to_uppercase() == *column)
            {
                return Err(raise::no_column(
                    &column.to_lowercase(),
                    if *new { "NEW" } else { "OLD" },
                ));
            }
        }
        let siblings =
            self.firing_together(&table_target.schema, &table_target.name, *timing, *event)?;
        let place = match order {
            None => siblings.len(),
            Some((follows, other)) => {
                siblings
                    .iter()
                    .position(|unit| unit.name == other.to_uppercase())
                    .ok_or_else(|| raise::referenced_trigger(other))?
                    + usize::from(*follows)
            }
        };
        let source = definition.trigger_text(&self.definer(definition), owner.display_spelling());
        let mut unit = self.unit(
            ProgramUnitKind::Trigger,
            target,
            source,
            UnitAttributes {
                action_order: u32::try_from(place + 1).unwrap_or(u32::MAX),
                table: Some((table_target.schema, table_target.name)),
                ..UnitAttributes::default()
            },
        );
        unit.reordered = siblings
            .iter()
            .enumerate()
            .skip(place)
            .map(|(at, other)| (other.name.clone(), at_order(other, at + 2)))
            .collect();
        Ok(SchemaCommand::CreateProgramUnit(Box::new(unit)))
    }

    // --- events --------------------------------------------------------------

    /// The value of a schedule expression.
    fn value(&self, text: &str) -> Result<Value, DbError> {
        let config = self.input.config;
        let frontend = config.frontend();
        let bound = crate::frontend::expr_bind::Binder::new(
            &[],
            config,
            frontend,
            trixdb_compiler_port::BindLayout::empty(),
        )
        .bind(
            &frontend.parse_scalar_expression(text)?,
            &trixdb_ir::Scope::default(),
        )?;
        let slots = config.capture_runtime_frame();
        let frame = trixdb_compiler_port::Frame::new(&[], config, Some(&slots));
        frame.expr(&bound)?.eval(&trixdb_core::Row::new(Vec::new()))
    }

    /// A point in time, in whole seconds UTC.
    fn instant(&self, clause: &str, text: &str) -> Result<i64, DbError> {
        let value = self.value(text)?;
        let converted =
            trixdb_ir::value::coerce_value(value.clone(), &trixdb_core::DataType::timestamp());
        let Ok(Value::Timestamp(local)) = converted else {
            return Err(raise::wrong_value(
                clause,
                &match value {
                    Value::Null => "NULL".to_string(),
                    Value::Varchar(text) => text,
                    other => format!("{other:?}"),
                },
            ));
        };
        // The offset in force at that local time.
        let offset_at = |at| i64::from(self.input.config.offset_at(at)) * 60 * SECOND;
        let offset = offset_at(local - offset_at(local));
        Ok((local - offset).div_euclid(SECOND) * SECOND)
    }

    /// Evaluate the times of a schedule. One that names no start begins `now`.
    fn times(&self, times: &EventTimes<String>, now: i64) -> Result<EventTimes<i64>, DbError> {
        let (count, field, starts, ends) = match times {
            EventTimes::At(at) => return Ok(EventTimes::At(self.instant("AT", at)?)),
            EventTimes::Every {
                count,
                field,
                starts,
                ends,
            } => (count, field, starts, ends),
        };
        let count = match self.value(count)? {
            Value::Varchar(text) if text.parse::<i64>().is_err() => format!("'{text}'"),
            Value::Varchar(text) => text,
            Value::Int64(count) => count.to_string(),
            _ => return Err(raise::bad_event_interval()),
        };
        if field.length(&count).is_none() {
            return Err(raise::bad_event_interval());
        }
        let starts = match starts {
            Some(starts) => self.instant("STARTS", starts)?,
            None => now,
        };
        let ends = ends
            .as_ref()
            .map(|ends| self.instant("ENDS", ends))
            .transpose()?;
        if ends.is_some_and(|ends| ends <= starts) {
            return Err(raise::event_ends_early());
        }
        Ok(EventTimes::Every {
            count,
            field: *field,
            starts: Some(starts),
            ends,
        })
    }

    /// A schedule already over stores nothing, or a disabled event when it is
    /// to be preserved. Returns whether anything is stored.
    fn check_past(&self, schedule: &mut EventSchedule, now: i64) -> bool {
        let over = match &schedule.times {
            EventTimes::At(at) => *at < now,
            EventTimes::Every { ends, .. } => ends.is_some_and(|ends| ends < now),
        };
        if over && schedule.preserve {
            schedule.status = EventSchedule::DISABLED.into();
            self.note(raise::event_past_disabled());
        } else if over {
            self.note(raise::event_in_past());
        }
        !over || schedule.preserve
    }

    /// The command that stores `definition` with `schedule`.
    fn event(
        &self,
        definition: &Definition,
        target: ObjectTarget,
        name: &str,
        schedule: EventSchedule,
        attributes: UnitAttributes,
    ) -> CreateProgramUnit {
        let source = stored::event_text(
            name,
            &self.definer(definition),
            &schedule,
            |at| event_time(self.input.config, at),
            &definition.body,
        );
        self.unit(
            ProgramUnitKind::Event,
            target,
            source,
            UnitAttributes {
                event: Some(Box::new(schedule)),
                ..attributes
            },
        )
    }

    fn create_event(
        &self,
        definition: &Definition,
        header: &EventHeader,
    ) -> Result<SchemaCommand, DbError> {
        stored::compile(
            definition,
            definition.own_name(),
            &BodySql(self.input.config.mysql().modes),
            None,
        )?;
        let target = self.target(&definition.name);
        if self.existing(ProgramUnitKind::Event, &target).is_some() {
            return self.exists(
                definition.if_not_exists,
                raise::event_exists(definition.own_name()),
            );
        }
        let times = header
            .schedule
            .as_ref()
            .ok_or_else(|| DbError::Internal("an event without a schedule".into()))?;
        let now = now_seconds();
        let mut schedule = EventSchedule {
            times: self.times(times, now)?,
            preserve: header.preserve.unwrap_or(false),
            status: header.status.unwrap_or(EventSchedule::ENABLED).into(),
            comment: header.comment.clone().unwrap_or_default(),
            time_zone: self.time_zone(),
            last_executed: None,
        };
        if !self.check_past(&mut schedule, now) {
            return Ok(SchemaCommand::AlreadyExists);
        }
        Ok(SchemaCommand::CreateProgramUnit(Box::new(self.event(
            definition,
            target,
            definition.own_name(),
            schedule,
            UnitAttributes::default(),
        ))))
    }

    fn time_zone(&self) -> String {
        match self.input.config.system_variable("TIME_ZONE") {
            Ok(Value::Varchar(zone)) => zone,
            _ => "SYSTEM".into(),
        }
    }

    fn alter_event(&self, change: &Definition) -> Result<SchemaCommand, DbError> {
        let Header::Event(header) = &change.header else {
            return Err(DbError::Internal("not an event".into()));
        };
        let target = self.target(&change.name);
        let Some(unit) = self.existing(ProgramUnitKind::Event, &target) else {
            return Err(raise::unknown_event(change.own_name()));
        };
        let mut definition = crate::stored::definition(&unit)?;
        definition.definer = Some(self.definer(change));
        let mut schedule = unit
            .attributes
            .event
            .as_deref()
            .cloned()
            .ok_or_else(|| DbError::Internal("an event without a schedule".into()))?;
        let now = now_seconds();
        if let Some(preserve) = header.preserve {
            schedule.preserve = preserve;
        }
        if let Some(status) = header.status {
            schedule.status = status.into();
        }
        if let Some(comment) = &header.comment {
            schedule.comment.clone_from(comment);
        }
        if let Some(times) = &header.schedule {
            schedule.times = self.times(times, now)?;
            schedule.time_zone = self.time_zone();
            schedule.last_executed = None;
        }
        if !change.body.is_empty() {
            definition.body.clone_from(&change.body);
            stored::compile(
                &definition,
                change.own_name(),
                &BodySql(self.input.config.mysql().modes),
                None,
            )?;
        }
        let (new_target, name) = match &header.rename {
            Some(name) => (self.target(name), own(name).to_string()),
            None => (target.clone(), definition.own_name().to_string()),
        };
        if new_target != target && self.existing(ProgramUnitKind::Event, &new_target).is_some() {
            return Err(raise::event_exists(&name));
        }
        if !self.check_past(&mut schedule, now) {
            return Ok(SchemaCommand::DropProgramUnit {
                kind: ProgramUnitKind::Event,
                target,
                reordered: Vec::new(),
            });
        }
        let mut created = self.event(
            &definition,
            new_target.clone(),
            &name,
            schedule,
            UnitAttributes {
                altered: 0,
                ..unit.attributes.clone()
            },
        );
        created.renamed_from = (new_target != target).then_some(target);
        Ok(SchemaCommand::CreateProgramUnit(Box::new(created)))
    }
}

fn missing_routine(kind: ProgramUnitKind, target: &ObjectTarget, name: &[String]) -> DbError {
    raise::does_not_exist(
        kind_word(kind),
        &format!("{}.{}", target.schema.to_lowercase(), own(name)),
    )
}

fn at_order(unit: &ProgramUnitDef, order: usize) -> UnitAttributes {
    UnitAttributes {
        action_order: u32::try_from(order).unwrap_or(u32::MAX),
        ..unit.attributes.clone()
    }
}

fn now_seconds() -> i64 {
    trixdb_core::datetime::now_micros().div_euclid(SECOND) * SECOND
}

/// A stored point in time as the session's zone writes it.
pub(crate) fn event_time(config: &dyn crate::dialect::BindConfig, at: i64) -> String {
    let local = at + i64::from(config.offset_at(at)) * 60 * SECOND;
    trixdb_core::datetime::timestamp_to_string(local)
        .split('.')
        .next()
        .unwrap_or_default()
        .to_string()
}
