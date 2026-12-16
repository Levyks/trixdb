//! Listener-wide bound and accounting for blocking engine workers (G20.A/C).
//! Runtime neutral, so the Tokio and smol listeners share it.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};

/// A first-come counting semaphore.
pub(crate) struct WorkerGate {
    state: Mutex<GateState>,
}

struct GateState {
    free: usize,
    next_ticket: u64,
    queue: VecDeque<(u64, Waker)>,
}

impl GateState {
    fn wake_front(&self) {
        if self.free > 0
            && let Some((_, waker)) = self.queue.front()
        {
            waker.wake_by_ref();
        }
    }
}

impl WorkerGate {
    pub(crate) fn new(permits: usize) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(GateState {
                free: permits.max(1),
                next_ticket: 0,
                queue: VecDeque::new(),
            }),
        })
    }

    fn state(&self) -> MutexGuard<'_, GateState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn acquire(self: &Arc<Self>) -> Acquire {
        Acquire {
            gate: Arc::clone(self),
            ticket: None,
        }
    }
}

struct Acquire {
    gate: Arc<WorkerGate>,
    ticket: Option<u64>,
}

impl Future for Acquire {
    type Output = Permit;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Permit> {
        let this = &mut *self;
        let mut state = this.gate.state();
        let my_turn = match (state.queue.front(), this.ticket) {
            (None, _) => true,
            (Some((front, _)), Some(mine)) => *front == mine,
            (Some(_), None) => false,
        };
        if my_turn && state.free > 0 {
            state.free -= 1;
            if this.ticket.take().is_some() {
                state.queue.pop_front();
            }
            state.wake_front();
            return Poll::Ready(Permit {
                gate: Arc::clone(&this.gate),
            });
        }
        match this.ticket {
            Some(mine) => {
                if let Some(entry) = state.queue.iter_mut().find(|(ticket, _)| *ticket == mine) {
                    entry.1.clone_from(cx.waker());
                }
            }
            None => {
                let ticket = state.next_ticket;
                state.next_ticket += 1;
                state.queue.push_back((ticket, cx.waker().clone()));
                this.ticket = Some(ticket);
            }
        }
        Poll::Pending
    }
}

impl Drop for Acquire {
    fn drop(&mut self) {
        // An abandoned waiter gives up its place and passes any wakeup on.
        if let Some(mine) = self.ticket.take() {
            let mut state = self.gate.state();
            state.queue.retain(|(ticket, _)| *ticket != mine);
            state.wake_front();
        }
    }
}

struct Permit {
    gate: Arc<WorkerGate>,
}

impl Drop for Permit {
    fn drop(&mut self) {
        let mut state = self.gate.state();
        state.free += 1;
        state.wake_front();
    }
}

/// The blocking workers of one listener.
#[derive(Clone)]
pub(crate) struct Workers {
    active: Arc<AtomicUsize>,
    gate: Option<Arc<WorkerGate>>,
}

impl Workers {
    pub(crate) fn new(limit: Option<usize>) -> Self {
        Self {
            active: Arc::new(AtomicUsize::new(0)),
            gate: limit.map(WorkerGate::new),
        }
    }

    /// Change the bound while keeping the shared counter.
    pub(crate) fn set_limit(&mut self, limit: Option<usize>) {
        self.gate = limit.map(WorkerGate::new);
    }

    pub(crate) fn active(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.active)
    }

    /// Wait for a worker slot, counting the task as soon as it is queued.
    /// Dropping the future before a permit is granted releases the queued
    /// count; after submission the guard lives inside the blocking closure
    /// and releases only when the worker has actually completed.
    pub(crate) async fn admit(&self) -> ActiveWorker {
        let mut worker = ActiveWorker::pending(Arc::clone(&self.active));
        if let Some(gate) = &self.gate {
            worker._permit = Some(gate.acquire().await);
        }
        worker
    }

    /// Commit and rollback release what other workers may be waiting on, so
    /// they are counted but never queued.
    pub(crate) fn admit_settlement(&self) -> ActiveWorker {
        ActiveWorker::pending(Arc::clone(&self.active))
    }
}

/// Held by the blocking closure itself, so an abandoned future never releases
/// the slot or the count before the worker has actually finished.
pub(crate) struct ActiveWorker {
    active: Arc<AtomicUsize>,
    _permit: Option<Permit>,
}

impl ActiveWorker {
    fn pending(active: Arc<AtomicUsize>) -> Self {
        active.fetch_add(1, Ordering::AcqRel);
        Self {
            active,
            _permit: None,
        }
    }
}

impl Drop for ActiveWorker {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::AcqRel);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn poll(acquire: &mut Acquire) -> Poll<Permit> {
        Pin::new(acquire).poll(&mut Context::from_waker(Waker::noop()))
    }

    #[test]
    fn permits_are_bounded_first_come_and_survive_an_abandoned_waiter() {
        let gate = WorkerGate::new(1);
        let mut first = gate.acquire();
        let Poll::Ready(held) = poll(&mut first) else {
            panic!("a free permit is granted at once");
        };
        let mut abandoned = gate.acquire();
        let mut patient = gate.acquire();
        assert!(poll(&mut abandoned).is_pending());
        assert!(poll(&mut patient).is_pending());
        drop(held);
        // The earlier waiter is still ahead.
        assert!(poll(&mut patient).is_pending());
        drop(abandoned);
        assert!(poll(&mut patient).is_ready());
    }
}
