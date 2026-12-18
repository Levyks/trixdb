//! Scoped, bench-owned counting allocator with per-thread attribution.
//!
//! A binary installs [`CountingAlloc`] as its `#[global_allocator]`; library
//! code in the product never selects an allocator. Counting is off until
//! [`begin_scope`] and stops at [`end_scope`], so unscoped work (setup,
//! verification, report formatting) is never attributed to a sample.
//!
//! Every thread that allocates inside a scope gets a slot on first use (no
//! allocation involved: slots are a static table). Bench-owned threads call
//! [`set_role`]; engine-owned threads (the commit coordinator, TNS runtime
//! workers) never do, so they appear under role `engine_or_runtime`. Their
//! allocations are included in the sample totals, which is the point: the
//! coordinator and worker threads are charged to the operation that caused
//! them rather than lost.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering::Relaxed};

use serde::{Deserialize, Serialize};

const MAX_SLOTS: usize = 512;
/// Last slot is shared by every thread that arrives after the table is full.
const OVERFLOW: usize = MAX_SLOTS - 1;

struct Slot {
    allocs: AtomicU64,
    bytes: AtomicU64,
    frees: AtomicU64,
    freed_bytes: AtomicU64,
    /// 0 = unregistered; otherwise `1 + role_code`, see [`Role`].
    role: AtomicU64,
}

#[allow(clippy::declare_interior_mutable_const)]
const SLOT_INIT: Slot = Slot {
    allocs: AtomicU64::new(0),
    bytes: AtomicU64::new(0),
    frees: AtomicU64::new(0),
    freed_bytes: AtomicU64::new(0),
    role: AtomicU64::new(0),
};
static SLOTS: [Slot; MAX_SLOTS] = [SLOT_INIT; MAX_SLOTS];
static NEXT_SLOT: AtomicUsize = AtomicUsize::new(0);
static ENABLED: AtomicBool = AtomicBool::new(false);
static INSTALLED: AtomicBool = AtomicBool::new(false);
static LIVE: AtomicI64 = AtomicI64::new(0);
static PEAK: AtomicI64 = AtomicI64::new(0);

/// Slots of finished bench-owned threads, reused by later threads so a long grid run never exhausts the table.
/// A tiny spin-locked stack: the allocator must not allocate or block on anything heavier.
static FREE: [AtomicUsize; MAX_SLOTS] = [const { AtomicUsize::new(0) }; MAX_SLOTS];
static FREE_LEN: AtomicUsize = AtomicUsize::new(0);
static FREE_LOCK: AtomicBool = AtomicBool::new(false);

fn with_free_list<T>(f: impl FnOnce() -> T) -> T {
    while FREE_LOCK
        .compare_exchange_weak(false, true, std::sync::atomic::Ordering::Acquire, Relaxed)
        .is_err()
    {
        std::hint::spin_loop();
    }
    let out = f();
    FREE_LOCK.store(false, std::sync::atomic::Ordering::Release);
    out
}

fn pop_free() -> Option<usize> {
    with_free_list(|| {
        let n = FREE_LEN.load(Relaxed);
        (n > 0).then(|| {
            FREE_LEN.store(n - 1, Relaxed);
            FREE[n - 1].load(Relaxed)
        })
    })
}

/// Return the slots of all `Worker` threads to the free list. Call only after those threads have been
/// joined (their slot numbers are unreachable then) and after `end_scope` has read the counters.
pub fn retire_worker_slots() {
    let used = NEXT_SLOT.load(Relaxed).min(MAX_SLOTS);
    for (index, slot) in SLOTS.iter().enumerate().take(used) {
        let role = slot.role.load(Relaxed);
        if (1 + 0x1_0000..1 + 0x3_0000).contains(&role) {
            slot.role.store(0, Relaxed);
            slot.allocs.store(0, Relaxed);
            slot.bytes.store(0, Relaxed);
            slot.frees.store(0, Relaxed);
            slot.freed_bytes.store(0, Relaxed);
            with_free_list(|| {
                let n = FREE_LEN.load(Relaxed);
                if n < MAX_SLOTS {
                    FREE[n].store(index, Relaxed);
                    FREE_LEN.store(n + 1, Relaxed);
                }
            });
        }
    }
}

thread_local! {
    static MY_SLOT: Cell<usize> = const { Cell::new(usize::MAX) };
}

/// Which part of the benchmark a thread belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Harness,
    Worker(u16),
    Client(u16),
}

impl Role {
    fn code(self) -> u64 {
        match self {
            Role::Harness => 1,
            Role::Worker(n) => 0x1_0000 + n as u64,
            Role::Client(n) => 0x2_0000 + n as u64,
        }
    }
    fn name(code: u64) -> String {
        match code {
            0 => "engine_or_runtime".into(),
            1 => "harness".into(),
            c if c >= 0x2_0000 => format!("client:{}", c - 0x2_0000),
            c => format!("worker:{}", c - 0x1_0000),
        }
    }
}

fn slot_index() -> usize {
    MY_SLOT
        .try_with(|cell| {
            let mut id = cell.get();
            if id == usize::MAX {
                id = pop_free().unwrap_or_else(|| NEXT_SLOT.fetch_add(1, Relaxed).min(OVERFLOW));
                cell.set(id);
            }
            id
        })
        .unwrap_or(OVERFLOW)
}

/// Tag the calling thread. Safe to call outside a scope.
pub fn set_role(role: Role) {
    SLOTS[slot_index()].role.store(role.code() + 1, Relaxed);
}

/// The allocator to install: `#[global_allocator] static A: CountingAlloc = CountingAlloc;`
/// It forwards to the allocator selected by the bench-only features
/// (`jemalloc`, `mimalloc`, otherwise the system allocator).
pub struct CountingAlloc;

#[cfg(feature = "jemalloc")]
static INNER: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;
#[cfg(all(feature = "mimalloc", not(feature = "jemalloc")))]
static INNER: mimalloc::MiMalloc = mimalloc::MiMalloc;
#[cfg(not(any(feature = "jemalloc", feature = "mimalloc")))]
static INNER: System = System;

/// Name of the allocator `CountingAlloc` forwards to.
pub fn inner_name() -> &'static str {
    if cfg!(feature = "jemalloc") {
        "jemalloc"
    } else if cfg!(feature = "mimalloc") {
        "mimalloc"
    } else {
        "system"
    }
}

#[inline]
fn on_alloc(size: usize) {
    INSTALLED.store(true, Relaxed);
    if !ENABLED.load(Relaxed) {
        return;
    }
    let slot = &SLOTS[slot_index()];
    slot.allocs.fetch_add(1, Relaxed);
    slot.bytes.fetch_add(size as u64, Relaxed);
    let live = LIVE.fetch_add(size as i64, Relaxed) + size as i64;
    PEAK.fetch_max(live, Relaxed);
}

#[inline]
fn on_free(size: usize) {
    if !ENABLED.load(Relaxed) {
        return;
    }
    let slot = &SLOTS[slot_index()];
    slot.frees.fetch_add(1, Relaxed);
    slot.freed_bytes.fetch_add(size as u64, Relaxed);
    LIVE.fetch_sub(size as i64, Relaxed);
}

// SAFETY: every method forwards to the selected allocator unchanged and only
// adds relaxed atomic counting that never allocates.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        on_alloc(layout.size());
        unsafe { INNER.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        on_alloc(layout.size());
        unsafe { INNER.alloc_zeroed(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        on_free(layout.size());
        unsafe { INNER.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        on_free(layout.size());
        on_alloc(new_size);
        unsafe { INNER.realloc(ptr, layout, new_size) }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ThreadAlloc {
    pub slot: u32,
    pub role: String,
    pub allocs: u64,
    pub bytes: u64,
    pub frees: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AllocReport {
    pub allocs: u64,
    pub bytes: u64,
    pub frees: u64,
    /// Peak of (bytes allocated - bytes freed) inside the scope, process wide.
    pub high_water: u64,
    /// Net bytes allocated minus freed inside the scope when the scope ended.
    /// Signed because pre-scope buffers can be freed inside the scope.
    pub retained: i64,
    pub threads: Vec<ThreadAlloc>,
}

/// True once the counting allocator has served at least one allocation, i.e.
/// the binary really installed it.
pub fn installed() -> bool {
    INSTALLED.load(Relaxed)
}

/// Zero all counters and start counting. Not reentrant: one scope at a time.
pub fn begin_scope() {
    for slot in SLOTS.iter().take(NEXT_SLOT.load(Relaxed).min(MAX_SLOTS)) {
        slot.allocs.store(0, Relaxed);
        slot.bytes.store(0, Relaxed);
        slot.frees.store(0, Relaxed);
        slot.freed_bytes.store(0, Relaxed);
    }
    LIVE.store(0, Relaxed);
    PEAK.store(0, Relaxed);
    ENABLED.store(true, Relaxed);
}

/// Stop counting and return the totals, or `None` when the binary did not
/// install [`CountingAlloc`] (the numbers would be meaningless zeros).
pub fn end_scope() -> Option<AllocReport> {
    ENABLED.store(false, Relaxed);
    if !installed() {
        return None;
    }
    let used = NEXT_SLOT.load(Relaxed).min(MAX_SLOTS);
    let mut report = AllocReport {
        allocs: 0,
        bytes: 0,
        frees: 0,
        high_water: PEAK.load(Relaxed).max(0) as u64,
        retained: LIVE.load(Relaxed),
        threads: Vec::new(),
    };
    for (index, slot) in SLOTS.iter().enumerate().take(used) {
        let allocs = slot.allocs.load(Relaxed);
        let frees = slot.frees.load(Relaxed);
        if allocs == 0 && frees == 0 {
            continue;
        }
        let bytes = slot.bytes.load(Relaxed);
        let stored = slot.role.load(Relaxed);
        // The measuring thread is Role::Harness (stored as code + 1). Its poll
        // allocations stay visible on the thread line and out of the sample totals.
        let harness = stored == Role::Harness.code() + 1;
        if !harness {
            report.allocs += allocs;
            report.bytes += bytes;
            report.frees += frees;
        }
        report.threads.push(ThreadAlloc {
            slot: index as u32,
            role: Role::name(slot.role.load(Relaxed).saturating_sub(1)),
            allocs,
            bytes,
            frees,
        });
    }
    Some(report)
}
