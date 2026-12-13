//! Cooperative statement cancellation.
//!
//! A [`Cancel`] token is created per statement and shared with the executors
//! that statement builds. Long-running operators — scans, blocking sorts,
//! hash builds and aggregates — poll it at least every 256 examined rows and
//! at batch boundaries, failing with [`DbError::Cancelled`] when signalled.
//!
//! The wire layer obtains a [`CancelHandle`] for the session's in-flight
//! statement and signals it when a client break arrives; dropping the handle
//! never cancels anything.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use trixdb_core::DbError;

/// Cheaply cloneable cancellation token polled by executors.
#[derive(Clone, Default)]
pub struct Cancel {
    flag: Option<Arc<AtomicBool>>,
}

impl Cancel {
    /// A token that is never cancelled — used by internal statements that
    /// must run to completion regardless of client state.
    pub fn never() -> Self {
        Self { flag: None }
    }

    /// A fresh cancellable token paired with its signalling half.
    pub fn new() -> (Self, CancelSignal) {
        let flag = Arc::new(AtomicBool::new(false));
        (
            Self {
                flag: Some(flag.clone()),
            },
            CancelSignal { flag },
        )
    }

    #[inline]
    pub fn is_cancelled(&self) -> bool {
        self.flag
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
    }

    pub(crate) fn flag_arc(&self) -> Option<Arc<AtomicBool>> {
        self.flag.clone()
    }

    /// Error-out when cancelled. Operators call this at least every 256
    /// examined rows and at batch boundaries.
    #[inline]
    pub fn check(&self) -> Result<(), DbError> {
        if self.is_cancelled() {
            Err(DbError::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// The signalling half of a [`Cancel`] token.
pub struct CancelSignal {
    flag: Arc<AtomicBool>,
}

impl CancelSignal {
    pub fn cancel(&self) {
        self.flag.store(true, Ordering::Relaxed);
    }
}

/// Session-stable handle for cancelling whatever statement is currently in
/// flight. Cloning shares the same slot; cancellation targets only the
/// generation executing right now, never a future statement.
#[derive(Clone, Default)]
pub struct CancelHandle {
    slot: Arc<std::sync::Mutex<Option<CancelSignal>>>,
}

impl CancelHandle {
    /// Cancel the in-flight statement, if any. Cancelling between statements
    /// is a no-op — a break never reaches into a future request.
    pub fn cancel(&self) {
        if let Some(signal) = self.slot.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            signal.cancel();
        }
    }

    pub(crate) fn install(&self, signal: CancelSignal) {
        *self.slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(signal);
    }

    pub(crate) fn clear(&self) {
        *self.slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Clear only when the installed signal is the exact generation `flag`
    /// belongs to. Streaming cursors own their generation after the
    /// statement boundary; a cursor dropped after a newer statement took
    /// the slot must never clear the newer work.
    pub(crate) fn clear_if(&self, flag: &Arc<AtomicBool>) {
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        if slot
            .as_ref()
            .is_some_and(|signal| Arc::ptr_eq(&signal.flag, flag))
        {
            *slot = None;
        }
    }
}
