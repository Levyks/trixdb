//! Phase timers for diagnosing the indexed join (P8.3). Compiled to nothing
//! unless the `join-profile` feature is on; accumulators are per thread, so a
//! probe reads exactly its own session's work.

/// One timed region. Regions nest: [`Phase::ProbeNext`] contains the storage
/// phases it triggers, so shares are not additive across levels.
#[derive(Debug, Clone, Copy)]
pub enum Phase {
    /// Pulling one chunk of rows from the outer input.
    OuterPull,
    /// Grouping outer rows by join key.
    Grouping,
    /// Building or resetting the inner probe scan.
    ProbeSetup,
    /// One inner scan pull, including storage and decode.
    ProbeNext,
    /// Join-key recheck on a probed row.
    KeyCheck,
    /// Point get of a base row behind an index entry.
    BaseGet,
    /// Decoding a row out of its index key.
    KeyDecode,
    /// Resolving the redb table handle.
    TableHandle,
    /// Creating a redb range cursor (tree descent).
    RangeSetup,
    /// A whole storage visit after range setup, visitor included.
    Visit,
    /// Time spent inside the visitor callback.
    Visitor,
}

pub const PHASES: [Phase; 11] = [
    Phase::OuterPull,
    Phase::Grouping,
    Phase::ProbeSetup,
    Phase::ProbeNext,
    Phase::KeyCheck,
    Phase::BaseGet,
    Phase::KeyDecode,
    Phase::TableHandle,
    Phase::RangeSetup,
    Phase::Visit,
    Phase::Visitor,
];

#[cfg(feature = "join-profile")]
thread_local! {
    static TOTALS: [std::cell::Cell<(u64, u64)>; 11] =
        std::array::from_fn(|_| std::cell::Cell::new((0, 0)));
}

/// Run `work`, attributing its wall time to `phase`.
#[inline(always)]
pub fn timed<T>(phase: Phase, work: impl FnOnce() -> T) -> T {
    #[cfg(all(feature = "join-profile", not(target_arch = "wasm32")))]
    {
        let start = std::time::Instant::now();
        let out = work();
        let nanos = start.elapsed().as_nanos() as u64;
        TOTALS.with(|totals| {
            let cell = &totals[phase as usize];
            let (sum, calls) = cell.get();
            cell.set((sum + nanos, calls + 1));
        });
        out
    }
    #[cfg(not(all(feature = "join-profile", not(target_arch = "wasm32"))))]
    {
        let _ = phase;
        work()
    }
}

/// When a region began. Holds no clock reading unless `join-profile` is on:
/// reading it would be wasted work, and panics on `wasm32-unknown-unknown`.
#[derive(Debug, Clone, Copy)]
pub struct Start {
    #[cfg(all(feature = "join-profile", not(target_arch = "wasm32")))]
    at: std::time::Instant,
}

/// Begin a region that a closure cannot wrap; [`record`] ends it.
#[inline(always)]
pub fn start() -> Start {
    Start {
        #[cfg(all(feature = "join-profile", not(target_arch = "wasm32")))]
        at: std::time::Instant::now(),
    }
}

/// Attribute the time since `start` to `phase`.
#[inline(always)]
pub fn record(phase: Phase, start: Start) {
    #[cfg(all(feature = "join-profile", not(target_arch = "wasm32")))]
    TOTALS.with(|totals| {
        let cell = &totals[phase as usize];
        let (sum, calls) = cell.get();
        cell.set((sum + start.at.elapsed().as_nanos() as u64, calls + 1));
    });
    #[cfg(not(all(feature = "join-profile", not(target_arch = "wasm32"))))]
    let _ = (phase, start);
}

/// Take and reset this thread's `(phase, nanos, calls)` totals.
pub fn take() -> Vec<(Phase, u64, u64)> {
    #[cfg(all(feature = "join-profile", not(target_arch = "wasm32")))]
    {
        TOTALS.with(|totals| {
            PHASES
                .iter()
                .map(|phase| {
                    let (nanos, calls) = totals[*phase as usize].replace((0, 0));
                    (*phase, nanos, calls)
                })
                .collect()
        })
    }
    #[cfg(not(all(feature = "join-profile", not(target_arch = "wasm32"))))]
    {
        Vec::new()
    }
}
