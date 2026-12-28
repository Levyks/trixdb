//! Connection-scoped MySQL user locks. Transactions never own these locks.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};

use trixdb_core::cancel::{Cancel, CancelHandle};
use trixdb_core::{DbError, Value};
use trixdb_ir::mysql::{NamedLockOp, NamedLockService, NamedLocks};

#[derive(Default)]
pub(crate) struct Registry {
    next_owner: AtomicU64,
    locks: Mutex<HashMap<String, Held>>,
    changed: Condvar,
}

struct Held {
    owner: u64,
    connection: u64,
    count: u64,
}

struct SessionLocks {
    registry: Arc<Registry>,
    owner: u64,
    connection: AtomicU64,
    closed: AtomicBool,
    cancel: CancelHandle,
}

impl Registry {
    pub(crate) fn session(self: &Arc<Self>, connection: u64, cancel: CancelHandle) -> NamedLocks {
        NamedLocks(Some(Arc::new(SessionLocks {
            registry: Arc::clone(self),
            owner: self.next_owner.fetch_add(1, Ordering::Relaxed),
            connection: AtomicU64::new(connection),
            closed: AtomicBool::new(false),
            cancel,
        })))
    }
}

impl NamedLockService for SessionLocks {
    fn set_connection_id(&self, id: u64) {
        self.connection.store(id, Ordering::Relaxed);
    }

    fn close(&self) {
        let mut locks = self
            .registry
            .locks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.closed.store(true, Ordering::Relaxed);
        locks.retain(|_, lock| lock.owner != self.owner);
        self.registry.changed.notify_all();
    }

    fn execute(
        &self,
        op: NamedLockOp,
        name: Option<&str>,
        timeout: f64,
        cancel: &Cancel,
    ) -> Result<Value, DbError> {
        let name = name.map(str::to_lowercase);
        let mut locks = self
            .registry
            .locks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.closed.load(Ordering::Relaxed) {
            return Ok(Value::Null);
        }
        match op {
            NamedLockOp::ReleaseAll => {
                let mut count = 0u64;
                locks.retain(|_, lock| {
                    if lock.owner == self.owner {
                        count = count.saturating_add(lock.count);
                        false
                    } else {
                        true
                    }
                });
                self.registry.changed.notify_all();
                Ok(Value::Int64(i64::try_from(count).unwrap_or(i64::MAX)))
            }
            NamedLockOp::IsFree => Ok(Value::Int64(i64::from(
                !locks.contains_key(name.as_ref().expect("validated lock name")),
            ))),
            NamedLockOp::IsUsed => Ok(locks
                .get(name.as_ref().expect("validated lock name"))
                .map_or(Value::Null, |lock| {
                    Value::Int64(i64::try_from(lock.connection).unwrap_or(i64::MAX))
                })),
            NamedLockOp::Release => {
                let name = name.as_ref().expect("validated lock name");
                let Some(lock) = locks.get_mut(name) else {
                    return Ok(Value::Null);
                };
                if lock.owner != self.owner {
                    return Ok(Value::Int64(0));
                }
                lock.count -= 1;
                if lock.count == 0 {
                    locks.remove(name);
                    self.registry.changed.notify_all();
                }
                Ok(Value::Int64(1))
            }
            NamedLockOp::Acquire => {
                let name = name.expect("validated lock name");
                #[cfg(not(target_arch = "wasm32"))]
                let deadline = if timeout >= 0.0 {
                    Duration::try_from_secs_f64(timeout)
                        .ok()
                        .and_then(|duration| Instant::now().checked_add(duration))
                } else {
                    None
                };
                loop {
                    if self.closed.load(Ordering::Relaxed)
                        || cancel.is_cancelled()
                        || self.cancel.is_cancelled()
                    {
                        return Ok(Value::Null);
                    }
                    match locks.get_mut(&name) {
                        Some(lock) if lock.owner == self.owner => {
                            lock.count = lock.count.saturating_add(1);
                            return Ok(Value::Int64(1));
                        }
                        None => {
                            locks.insert(
                                name,
                                Held {
                                    owner: self.owner,
                                    connection: self.connection.load(Ordering::Relaxed),
                                    count: 1,
                                },
                            );
                            return Ok(Value::Int64(1));
                        }
                        _ => {}
                    }
                    // Nobody else runs while this thread waits.
                    #[cfg(target_arch = "wasm32")]
                    {
                        let _ = timeout;
                        return Ok(Value::Int64(0));
                    }
                    #[cfg(not(target_arch = "wasm32"))]
                    {
                        let wait = match deadline {
                            Some(end) => match end.checked_duration_since(Instant::now()) {
                                Some(rest) if !rest.is_zero() => {
                                    rest.min(Duration::from_millis(20))
                                }
                                _ => return Ok(Value::Int64(0)),
                            },
                            None => Duration::from_millis(20),
                        };
                        // The condition wait releases the registry mutex.
                        locks = self
                            .registry
                            .changed
                            .wait_timeout(locks, wait)
                            .unwrap_or_else(|e| e.into_inner())
                            .0;
                    }
                }
            }
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn waiter_acquires_after_owner_disconnects() {
        let registry = Arc::new(Registry::default());
        let owner = registry.session(11, CancelHandle::default()).0.unwrap();
        let waiter = registry.session(12, CancelHandle::default()).0.unwrap();
        let cancel = Cancel::never();
        assert_eq!(
            owner
                .execute(NamedLockOp::Acquire, Some("migration"), 0.0, &cancel)
                .unwrap(),
            Value::Int64(1)
        );
        assert_eq!(
            waiter
                .execute(NamedLockOp::Acquire, Some("migration"), 0.01, &cancel)
                .unwrap(),
            Value::Int64(0)
        );
        assert_eq!(
            waiter
                .execute(NamedLockOp::IsUsed, Some("migration"), 0.0, &cancel)
                .unwrap(),
            Value::Int64(11)
        );
        let (started, ready) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            started.send(()).unwrap();
            waiter
                .execute(
                    NamedLockOp::Acquire,
                    Some("migration"),
                    2.0,
                    &Cancel::never(),
                )
                .unwrap()
        });
        ready.recv().unwrap();
        owner.close();
        assert_eq!(thread.join().unwrap(), Value::Int64(1));
    }
}
