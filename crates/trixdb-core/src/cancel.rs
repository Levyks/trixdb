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

use crate::DbError;
use std::sync::Arc;
#[cfg(feature = "test-support")]
use std::sync::atomic::AtomicI64;
use std::sync::atomic::{AtomicBool, Ordering};

/// Shared state of one statement generation.
#[derive(Debug)]
pub struct CancelFlag {
    cancelled: AtomicBool,
    /// Polls remaining before the generation cancels itself. Only a test
    /// control arms it (see [`CancelHandle::cancel_after_polls`]); absent from
    /// production builds.
    #[cfg(feature = "test-support")]
    polls_left: AtomicI64,
}

impl CancelFlag {
    fn new() -> Self {
        Self {
            cancelled: AtomicBool::new(false),
            #[cfg(feature = "test-support")]
            polls_left: AtomicI64::new(i64::MAX),
        }
    }

    /// Cancel this exact generation directly. Streaming cursor owners use this
    /// when the session's latest-statement slot has moved on to another cursor.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    /// Whether this generation has been cancelled.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }
}

/// Cheaply cloneable cancellation token polled by executors.
#[derive(Clone, Default)]
pub struct Cancel {
    flag: Option<Arc<CancelFlag>>,
}

impl std::fmt::Debug for Cancel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cancel")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

impl Cancel {
    /// A token that is never cancelled — used by internal statements that
    /// must run to completion regardless of client state.
    pub fn never() -> Self {
        Self { flag: None }
    }

    /// A fresh cancellable token paired with its signalling half.
    pub fn new() -> (Self, CancelSignal) {
        let flag = Arc::new(CancelFlag::new());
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
            .is_some_and(|flag| flag.cancelled.load(Ordering::Relaxed))
    }

    pub fn flag_arc(&self) -> Option<Arc<CancelFlag>> {
        self.flag.clone()
    }

    /// The signalling half of this same generation; `None` for
    /// [`Cancel::never`].
    pub fn signal(&self) -> Option<CancelSignal> {
        self.flag.clone().map(|flag| CancelSignal { flag })
    }

    /// Error-out when cancelled. Operators call this at least every 256
    /// examined rows and at batch boundaries.
    #[inline]
    pub fn check(&self) -> Result<(), DbError> {
        #[cfg(feature = "test-support")]
        if let Some(flag) = &self.flag
            && flag.polls_left.fetch_sub(1, Ordering::Relaxed) <= 1
        {
            // A generation armed by a test cancels at the poll where its
            // budget runs out, never at a timing point.
            flag.cancelled.store(true, Ordering::Relaxed);
        }
        if self.is_cancelled() {
            Err(DbError::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// The signalling half of a [`Cancel`] token.
#[derive(Clone)]
pub struct CancelSignal {
    flag: Arc<CancelFlag>,
}

impl CancelSignal {
    /// This generation's flag as a new token pair, when nothing else holds
    /// it and it was never cancelled: nothing can observe it, so it is as
    /// good as a fresh one.
    pub fn reuse(self) -> Option<(Cancel, CancelSignal)> {
        if Arc::strong_count(&self.flag) != 1 || self.flag.cancelled.load(Ordering::Relaxed) {
            return None;
        }
        #[cfg(feature = "test-support")]
        self.flag.polls_left.store(i64::MAX, Ordering::Relaxed);
        Some((
            Cancel {
                flag: Some(Arc::clone(&self.flag)),
            },
            self,
        ))
    }

    pub fn cancel(&self) {
        self.flag.cancelled.store(true, Ordering::Relaxed);
    }
}

/// Session-stable handle for cancelling whatever statement is currently in
/// flight. Cloning shares the same slot; cancellation targets only the
/// generation executing right now, never a future statement.
#[derive(Clone)]
pub struct CancelHandle {
    slot: Arc<std::sync::Mutex<Slot>>,
    /// Monotonic generation of this cancellation slot. Reset bumps it so a
    /// pooled borrower can never observe or cancel the previous borrower's
    /// statement generation.
    generation: Arc<std::sync::atomic::AtomicU64>,
    /// Test control: poll budget for the next statement generation installed.
    #[cfg(feature = "test-support")]
    armed: Arc<std::sync::Mutex<Option<i64>>>,
}

/// The statement generation a session's cancel reaches, and the last one
/// that ended, whose flag the next statement may reuse.
#[derive(Default)]
struct Slot {
    active: Option<CancelSignal>,
    spare: Option<CancelSignal>,
}

impl Slot {
    /// End the active generation, keeping its flag for reuse.
    fn end(&mut self) {
        if let Some(signal) = self.active.take() {
            self.spare = Some(signal);
        }
    }
}

impl Default for CancelHandle {
    fn default() -> Self {
        Self {
            slot: Arc::default(),
            generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            #[cfg(feature = "test-support")]
            armed: Arc::new(std::sync::Mutex::new(None)),
        }
    }
}

impl CancelHandle {
    /// Whether the currently executing statement has been cancelled.
    pub fn is_cancelled(&self) -> bool {
        self.slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active
            .as_ref()
            .is_some_and(|signal| signal.flag.cancelled.load(Ordering::Relaxed))
    }

    /// Cancel the in-flight statement, if any. Cancelling between statements
    /// is a no-op - a break never reaches into a future request.
    pub fn cancel(&self) {
        if let Some(signal) = &self.slot.lock().unwrap_or_else(|e| e.into_inner()).active {
            signal.cancel();
        }
    }

    /// The current statement/reset generation of this slot.
    pub fn generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Deterministically close the previous cancellation generation and
    /// start a fresh one for the next pool borrower.
    pub fn reset_generation(&self) -> u64 {
        let next = self
            .generation
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
            .wrapping_add(1);
        self.clear();
        next
    }

    /// Test control, deterministic and free of timing: the next statement
    /// generation cancels itself at its `polls`-th cooperative check (checks
    /// run every 256 examined rows and at batch boundaries). The budget is
    /// consumed by that statement only; a later one runs normally.
    #[cfg(feature = "test-support")]
    pub fn cancel_after_polls(&self, polls: u64) {
        *self.armed.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(i64::try_from(polls).unwrap_or(i64::MAX));
    }

    /// The token of the next statement. The flag of the statement that
    /// ended last is reused when this slot alone still holds it and it was
    /// never cancelled: nothing else can observe it, so it is as fresh as a
    /// new one. Otherwise a new flag is made. Cancellers go through the
    /// slot's lock, which this check holds.
    pub fn next_statement(&self) -> (Cancel, CancelSignal) {
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        let reusable = |signal: &CancelSignal| {
            Arc::strong_count(&signal.flag) == 1 && !signal.flag.cancelled.load(Ordering::Relaxed)
        };
        let flag = match slot.spare.take() {
            Some(spare) if reusable(&spare) => Some(spare.flag),
            _ => slot
                .active
                .as_ref()
                .filter(|signal| reusable(signal))
                .map(|signal| Arc::clone(&signal.flag)),
        };
        drop(slot);
        let Some(flag) = flag else {
            return Cancel::new();
        };
        #[cfg(feature = "test-support")]
        flag.polls_left.store(i64::MAX, Ordering::Relaxed);
        (
            Cancel {
                flag: Some(Arc::clone(&flag)),
            },
            CancelSignal { flag },
        )
    }

    pub fn install(&self, signal: CancelSignal) {
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        #[cfg(feature = "test-support")]
        if let Some(polls) = self.armed.lock().unwrap_or_else(|e| e.into_inner()).take() {
            signal.flag.polls_left.store(polls, Ordering::Relaxed);
        }
        self.slot.lock().unwrap_or_else(|e| e.into_inner()).active = Some(signal);
    }

    pub fn clear(&self) {
        self.slot.lock().unwrap_or_else(|e| e.into_inner()).end();
    }

    /// Clear only when the installed signal is the exact generation `flag`
    /// belongs to. Streaming cursors own their generation after the
    /// statement boundary; a cursor dropped after a newer statement took
    /// the slot must never clear the newer work.
    pub fn clear_if(&self, flag: &Arc<CancelFlag>) {
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        if slot
            .active
            .as_ref()
            .is_some_and(|signal| Arc::ptr_eq(&signal.flag, flag))
        {
            slot.end();
        }
    }
}
