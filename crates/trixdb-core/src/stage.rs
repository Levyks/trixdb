//! Process-wide stage spans and event counters for layer profiling.
//!
//! Without the `stage-profile` feature every function here is empty, a
//! [`Span`] has no size and no destructor, and no clock is read. With it,
//! totals are atomics, so the commit coordinator and blocking workers are
//! counted along with the calling thread.
//!
//! Stages nest (binding contains subquery binding, apply contains syncs), so
//! their shares are not additive.

macro_rules! names {
    ($kind:ident: $($variant:ident),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $kind {
            $($variant),+
        }

        impl $kind {
            pub const ALL: &'static [$kind] = &[$($kind::$variant),+];
        }
    };
}

names!(Stage:
    Parse, Binding, Optimization, Lowering, Instantiation, CatalogPin, ReadGateWait,
    PartitionSnapshot, Overlay, QueueWait, Validation, Apply, Sync, Publication,
    Completion, Unlock, ClientEncoding, Sink,
);

names!(Counter:
    KeyBytes, GuardChecks, Comparisons, DecodedColumns, RawPredicatePassed,
    RawPredicateFailed,
);

/// Whether this build records anything.
pub const ENABLED: bool = cfg!(all(feature = "stage-profile", not(target_arch = "wasm32")));

#[cfg(all(feature = "stage-profile", not(target_arch = "wasm32")))]
mod totals {
    use std::sync::atomic::AtomicU64;

    pub(super) static NANOS: [AtomicU64; super::Stage::ALL.len()] =
        [const { AtomicU64::new(0) }; super::Stage::ALL.len()];
    pub(super) static CALLS: [AtomicU64; super::Stage::ALL.len()] =
        [const { AtomicU64::new(0) }; super::Stage::ALL.len()];
    pub(super) static COUNTS: [AtomicU64; super::Counter::ALL.len()] =
        [const { AtomicU64::new(0) }; super::Counter::ALL.len()];
}

/// One open stage; the time is recorded when it is dropped.
#[must_use = "a span records the time until it is dropped"]
pub struct Span {
    #[cfg(all(feature = "stage-profile", not(target_arch = "wasm32")))]
    stage: Stage,
    #[cfg(all(feature = "stage-profile", not(target_arch = "wasm32")))]
    start: std::time::Instant,
}

#[inline(always)]
pub fn enter(stage: Stage) -> Span {
    let _ = stage;
    Span {
        #[cfg(all(feature = "stage-profile", not(target_arch = "wasm32")))]
        stage,
        #[cfg(all(feature = "stage-profile", not(target_arch = "wasm32")))]
        start: std::time::Instant::now(),
    }
}

impl Drop for Span {
    #[inline(always)]
    fn drop(&mut self) {
        #[cfg(all(feature = "stage-profile", not(target_arch = "wasm32")))]
        record(self.stage, self.start.elapsed());
    }
}

/// Add one interval that was timed elsewhere to `stage`.
#[inline(always)]
pub fn record(stage: Stage, elapsed: std::time::Duration) {
    #[cfg(all(feature = "stage-profile", not(target_arch = "wasm32")))]
    {
        use std::sync::atomic::Ordering;
        let index = stage as usize;
        totals::NANOS[index].fetch_add(elapsed.as_nanos() as u64, Ordering::Relaxed);
        totals::CALLS[index].fetch_add(1, Ordering::Relaxed);
    }
    #[cfg(not(all(feature = "stage-profile", not(target_arch = "wasm32"))))]
    let _ = (stage, elapsed);
}

#[inline(always)]
pub fn count(counter: Counter, amount: u64) {
    #[cfg(all(feature = "stage-profile", not(target_arch = "wasm32")))]
    totals::COUNTS[counter as usize].fetch_add(amount, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(all(feature = "stage-profile", not(target_arch = "wasm32"))))]
    let _ = (counter, amount);
}

/// `(stage, nanos, calls)` for every stage; empty when not recording.
pub fn stages() -> Vec<(Stage, u64, u64)> {
    #[cfg(all(feature = "stage-profile", not(target_arch = "wasm32")))]
    {
        use std::sync::atomic::Ordering;
        Stage::ALL
            .iter()
            .map(|stage| {
                let index = *stage as usize;
                (
                    *stage,
                    totals::NANOS[index].load(Ordering::Relaxed),
                    totals::CALLS[index].load(Ordering::Relaxed),
                )
            })
            .collect()
    }
    #[cfg(not(all(feature = "stage-profile", not(target_arch = "wasm32"))))]
    {
        Vec::new()
    }
}

/// `(counter, total)` for every counter; empty when not recording.
pub fn counters() -> Vec<(Counter, u64)> {
    #[cfg(all(feature = "stage-profile", not(target_arch = "wasm32")))]
    {
        Counter::ALL
            .iter()
            .map(|counter| {
                let total =
                    totals::COUNTS[*counter as usize].load(std::sync::atomic::Ordering::Relaxed);
                (*counter, total)
            })
            .collect()
    }
    #[cfg(not(all(feature = "stage-profile", not(target_arch = "wasm32"))))]
    {
        Vec::new()
    }
}

pub fn reset() {
    #[cfg(all(feature = "stage-profile", not(target_arch = "wasm32")))]
    {
        use std::sync::atomic::Ordering;
        for total in totals::NANOS
            .iter()
            .chain(totals::CALLS.iter())
            .chain(totals::COUNTS.iter())
        {
            total.store(0, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_span_is_recorded_only_when_the_feature_is_on() {
        reset();
        drop(enter(Stage::Parse));
        count(Counter::KeyBytes, 3);
        assert_eq!(stages().is_empty(), !ENABLED);
        if ENABLED {
            assert!(
                counters()
                    .iter()
                    .any(|(c, n)| *c == Counter::KeyBytes && *n >= 3)
            );
        } else {
            assert_eq!(std::mem::size_of::<Span>(), 0);
        }
    }
}
