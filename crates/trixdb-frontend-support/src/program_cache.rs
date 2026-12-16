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

/// A shared, generation-tagged cache payload. Clones share the same slot so a
/// capture copied into a prepared program reuses the compiled result.
#[derive(Default)]
pub struct SharedProgramCache(std::sync::Arc<Mutex<Option<Box<dyn Any + Send + Sync>>>>);

impl SharedProgramCache {
    fn with_payload<T, R>(&self, action: impl FnOnce(&mut Option<T>) -> R) -> R
    where
        T: Send + Sync + 'static,
    {
        let mut guard = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let mut slot = match guard.take() {
            Some(payload) => *payload
                .downcast::<Option<T>>()
                .expect("shared program cache accessed with a different concrete type"),
            None => None,
        };
        let result = action(&mut slot);
        *guard = Some(Box::new(slot));
        result
    }

    /// The value kept for `generation`, if any.
    pub fn get<T: Clone + Send + Sync + 'static>(&self, generation: u64) -> Option<T> {
        self.with_payload(|slot: &mut Option<(u64, T)>| {
            slot.as_ref()
                .filter(|(kept, _)| *kept == generation)
                .map(|(_, value)| value.clone())
        })
    }

    /// Keep `value` for `generation`, replacing any earlier entry.
    pub fn set<T: Send + Sync + 'static>(&self, generation: u64, value: T) {
        self.with_payload(|slot: &mut Option<(u64, T)>| {
            *slot = Some((generation, value));
        });
    }

    /// Return the value kept for `generation`, otherwise derive and keep it.
    /// `T` may itself be an `Option`, so a derived absence is cached too.
    pub fn cached<T: Clone + Send + Sync + 'static>(
        &self,
        generation: u64,
        derive: impl FnOnce() -> T,
    ) -> T {
        self.with_payload(|slot: &mut Option<(u64, T)>| {
            if let Some((kept, value)) = slot.as_ref()
                && *kept == generation
            {
                return value.clone();
            }
            let value = derive();
            *slot = Some((generation, value.clone()));
            value
        })
    }
}

impl Clone for SharedProgramCache {
    fn clone(&self) -> Self {
        Self(std::sync::Arc::clone(&self.0))
    }
}

impl fmt::Debug for SharedProgramCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SharedProgramCache")
    }
}
