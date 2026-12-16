//! Opaque per-parsed-statement cache slot. The frontend layer owns the
//! statement representation; the engine stores its lazily compiled write
//! program in this type-erased slot without making the parser depend on engine
//! types. Cloning a parsed statement starts with an empty slot.

use std::any::Any;
use std::fmt;
use std::sync::Mutex;

#[derive(Default)]
pub struct ProgramCache(Mutex<Option<Box<dyn Any + Send + Sync>>>);

impl ProgramCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Access the payload for the concrete engine type stored in the slot.
    /// Called with the same type for every operation on a statement.
    pub fn with<T, R>(&self, action: impl FnOnce(&mut Option<T>) -> R) -> R
    where
        T: Send + Sync + 'static,
    {
        let mut guard = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let mut slot = match guard.take() {
            Some(payload) => *payload
                .downcast::<Option<T>>()
                .expect("program cache accessed with a different concrete type"),
            None => None,
        };
        let result = action(&mut slot);
        *guard = Some(Box::new(slot));
        result
    }
}

impl Clone for ProgramCache {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl fmt::Debug for ProgramCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProgramCache")
    }
}
