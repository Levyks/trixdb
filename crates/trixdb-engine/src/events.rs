//! Scheduled events.
//!
//! The engine has no threads or clock of its own, so it never starts an event:
//! whoever owns the process asks it to. The MySQL listener does so while it
//! serves; an embedder without one calls [`Engine::run_due_events`] itself, on
//! the schedule [`Engine::next_event`] gives. With no such owner events are
//! stored and listed but do not run.
//!
//! A run is claimed before its body starts, in a transaction of its own that
//! records the scheduled time or removes a finished event. Two owners of one
//! database therefore never run the same occurrence twice, and a crash during a
//! body loses that occurrence instead of repeating it. Occurrences missed while
//! nobody ran events are not made up for: only the latest one due runs.

use std::sync::Arc;

use trixdb_catalog::{CatalogState, EventSchedule, EventTimes, ProgramUnitDef, ProgramUnitKind};
use trixdb_core::DbError;

use crate::config::SessionConfig;
use crate::engine::Engine;
use crate::session::{CancelSlotGuard, Session};

/// One event that was due.
#[derive(Debug)]
pub struct EventRun {
    pub schema: String,
    pub name: String,
    /// The scheduled time in microseconds UTC.
    pub scheduled: i64,
    pub result: Result<(), DbError>,
}

fn events(catalog: &CatalogState) -> impl Iterator<Item = (&Arc<ProgramUnitDef>, &EventSchedule)> {
    catalog
        .program_units()
        .filter(|unit| unit.kind == ProgramUnitKind::Event)
        .filter_map(|unit| Some((unit, unit.attributes.event.as_deref()?)))
        .filter(|(_, schedule)| schedule.status == EventSchedule::ENABLED)
}

/// The offset calendar units of an event are counted in.
fn offset(unit: &ProgramUnitDef) -> i64 {
    i64::from(unit.creation.settings.time_zone_minutes) * 60_000_000
}

/// The first scheduled time nothing has run for yet.
fn pending(unit: &ProgramUnitDef, schedule: &EventSchedule) -> Option<i64> {
    let after = schedule.last_executed.unwrap_or(match &schedule.times {
        EventTimes::At(at) => *at,
        EventTimes::Every { starts, .. } => starts.unwrap_or(unit.attributes.created) - 1,
    });
    schedule.next_after(after, offset(unit))
}

impl Engine {
    /// When the next enabled event is due, in microseconds UTC. The time may
    /// have passed already.
    pub fn next_event(&self) -> Option<i64> {
        events(&self.catalog().pin())
            .filter_map(|(unit, schedule)| pending(unit, schedule))
            .min()
    }

    /// Run every event due at `now`, one after another, each in a session of
    /// its own. A failing body is reported and does not stop the others.
    pub fn run_due_events(&self, now: i64) -> Result<Vec<EventRun>, DbError> {
        let catalog = self.catalog().pin();
        let mut due: Vec<_> = events(&catalog)
            .filter_map(|(unit, schedule)| {
                pending(unit, schedule)
                    .filter(|at| *at <= now)
                    .map(|at| (at, Arc::clone(unit)))
            })
            .collect();
        due.sort_by_key(|(at, _)| *at);
        let mut runs = Vec::with_capacity(due.len());
        for (_, unit) in due {
            let mut session = self.try_session(SessionConfig {
                schema: unit.schema.clone(),
                schema_selected: true,
                ..SessionConfig::mysql()
            })?;
            if let Some((scheduled, unit)) = session.claim_event(&unit, now)? {
                runs.push(EventRun {
                    schema: unit.schema.clone(),
                    name: unit.name.clone(),
                    scheduled,
                    result: session.run_event(&unit),
                });
            }
        }
        Ok(runs)
    }
}

impl Session {
    /// Record that the latest occurrence due runs now. `None` when the event
    /// changed or another owner took it since it was found.
    fn claim_event(
        &mut self,
        found: &ProgramUnitDef,
        now: i64,
    ) -> Result<Option<(i64, Arc<ProgramUnitDef>)>, DbError> {
        self.precommit_before_ddl()?;
        let admission = self.engine.inner.schema_admission.clone().write_owned();
        self.core.ensure_txn(&self.engine, &mut self.txn_manager)?;
        self.txn_manager.ddl_private_txn = true;
        let cut = self.current_cut();
        let Some((mut scheduled, unit, schedule)) = cut
            .program_unit(&found.schema, ProgramUnitKind::Event, &found.name)
            .and_then(|unit| {
                let schedule = unit.attributes.event.as_deref().cloned()?;
                let at = pending(&unit, &schedule)
                    .filter(|at| *at <= now && schedule.status == EventSchedule::ENABLED)?;
                Some((at, unit, schedule))
            })
        else {
            self.txn_manager.discard_ddl_private_txn();
            return Ok(None);
        };
        while let Some(later) = schedule
            .next_after(scheduled, offset(&unit))
            .filter(|later| *later <= now && *later > scheduled)
        {
            scheduled = later;
        }
        let mut next = schedule;
        next.last_executed = Some(scheduled);
        let finished = next.next_after(scheduled, offset(&unit)).is_none();
        let txn = self.txn_manager.txn.as_mut().expect("transaction ensured");
        let stored = if finished && !next.preserve {
            trixdb_catalog::delete_program_unit(
                txn,
                &unit.schema,
                ProgramUnitKind::Event,
                &unit.name,
            );
            Ok(())
        } else {
            if finished {
                next.status = EventSchedule::DISABLED.into();
            }
            let mut stored = (*unit).clone();
            stored.attributes.event = Some(Box::new(next));
            trixdb_catalog::persist_program_unit(txn, &stored)
        };
        if let Err(error) = stored {
            self.txn_manager.discard_ddl_private_txn();
            return Err(error);
        }
        self.commit_schema_change(admission, false, Vec::new())?;
        Ok(Some((scheduled, unit)))
    }

    /// Run an event body with the rights of the schema that owns it, like any
    /// other stored unit. Result sets have no receiver.
    fn run_event(&mut self, unit: &Arc<ProgramUnitDef>) -> Result<(), DbError> {
        let (cancel, _slot): (_, CancelSlotGuard) = self.core.open_statement_cancel()?;
        let cut = self.current_cut();
        let frame = self
            .rights_on(&cut)
            .trigger_frame(&unit.schema, unit.owner_id, &unit.creation);
        self.core.block_commits = true;
        self.core.block_cancel = Some(cancel.clone());
        self.push_frame(
            frame.rights.clone(),
            (unit.schema.clone(), unit.name.clone()),
        );
        let compiler = Arc::clone(&self.engine.inner.compiler);
        let ran = compiler
            .procedures()
            .run_event(&mut crate::procedure::SessionHost::new(self, cancel), unit);
        self.unwind_frames(0);
        self.core.block_cancel = None;
        self.results.clear();
        // A transaction the body left open ends with its session.
        self.rollback()?;
        ran
    }
}
