//! What the statement boundary observed, for tests that hold it to its order.
//! Production builds record nothing.

use crate::session::Session;

/// What the admission boundary observed for one session (test control).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdmissionEvent {
    /// The statement passed the session restrictions.
    Admitted,
    /// The statement was refused by a session restriction.
    Denied,
    /// The statement passed the privilege check against a catalog cut.
    Authorized,
    /// The session's namespace was registered in storage.
    NamespaceWrite,
    /// Pending work was committed because a DDL statement is about to run.
    PreCommit,
    /// A statement or batch is about to touch data or definitions.
    FirstEffect,
    /// A statement or batch ran to completion.
    Executed,
}

/// Which execution path ran the rows of a prepared batch (test control).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchPath {
    /// The compiled insert, every cell a bind, a constant or a default.
    CompiledCells,
    /// The compiled insert, evaluating each row's expressions.
    CompiledProgram,
    /// One ordinary statement execution per row.
    PerStatement,
}

/// Per-session event log, installed with [`Session::set_admission_recorder`].
#[cfg(feature = "test-support")]
#[derive(Debug, Default)]
pub struct AdmissionRecorder {
    events: std::sync::Mutex<Vec<AdmissionEvent>>,
    paths: std::sync::Mutex<[u64; 3]>,
}

#[cfg(feature = "test-support")]
impl AdmissionRecorder {
    pub fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self::default())
    }

    fn log(&self) -> std::sync::MutexGuard<'_, Vec<AdmissionEvent>> {
        self.events
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    /// The events recorded so far, in order.
    pub fn events(&self) -> Vec<AdmissionEvent> {
        self.log().clone()
    }

    /// Return the events recorded so far and start a new log.
    pub fn take(&self) -> Vec<AdmissionEvent> {
        std::mem::take(&mut *self.log())
    }

    pub fn count(&self, event: AdmissionEvent) -> usize {
        self.log().iter().filter(|seen| **seen == event).count()
    }

    /// How many rows of batches this session ran on `path`.
    pub fn rows_on(&self, path: BatchPath) -> u64 {
        self.paths.lock().unwrap_or_else(|error| error.into_inner())[path as usize]
    }
}

/// Test controls of one session.
#[cfg(feature = "test-support")]
#[derive(Default)]
pub(crate) struct Observers {
    recorder: Option<std::sync::Arc<AdmissionRecorder>>,
    /// Called once after the first row of a batch was written, so a test can
    /// synchronise with the batch instead of sleeping.
    batch: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
}

#[cfg(feature = "test-support")]
impl Session {
    pub fn set_admission_recorder(&mut self, recorder: std::sync::Arc<AdmissionRecorder>) {
        self.observers.recorder = Some(recorder);
    }

    pub fn set_batch_observer(&mut self, observer: std::sync::Arc<dyn Fn() + Send + Sync>) {
        self.observers.batch = Some(observer);
    }

    pub(crate) fn observe(&self, event: AdmissionEvent) {
        if let Some(recorder) = &self.observers.recorder {
            recorder.log().push(event);
        }
    }

    pub(crate) fn observe_batch_row(&self, path: BatchPath, index: usize) {
        if let Some(recorder) = &self.observers.recorder {
            recorder
                .paths
                .lock()
                .unwrap_or_else(|error| error.into_inner())[path as usize] += 1;
        }
        if index == 0 {
            self.observe(AdmissionEvent::FirstEffect);
            if let Some(observer) = &self.observers.batch {
                observer();
            }
        }
    }
}

#[cfg(not(feature = "test-support"))]
impl Session {
    #[inline(always)]
    pub(crate) fn observe(&self, _event: AdmissionEvent) {}

    #[inline(always)]
    pub(crate) fn observe_batch_row(&self, _path: BatchPath, _index: usize) {}
}
