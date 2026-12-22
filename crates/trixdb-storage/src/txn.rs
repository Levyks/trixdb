//! MVCC session transactions and the single group-commit coordinator.
//!
//! The coordinator serializes OCC validation and makes one `apply_batch` call
//! per accepted group. `InMemoryKv` is atomic in process. `RedbKv` commits
//! multi-partition batches through a partition-zero roll-forward WAL: the
//! complete final-state write record becomes durable before any data partition
//! commit, startup recovery replays incomplete records idempotently, and the
//! metadata operations plus WAL deletion finish in one final redb transaction.

type KvVisitor<'a> = dyn FnMut(&[u8], &[u8]) -> Result<(), DbError> + 'a;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use trixdb_core::cancel::Cancel;
use trixdb_core::stage::{self, Counter, Stage};
use trixdb_core::{DbError, PartitionId};

use crate::kv::{KvPair, KvSnapshot, OrderedKv, PartitionWrites, WriteOp};

/// Monotonic commit sequence number.
pub type SequenceNumber = u64;

/// Monotonic logical transaction id used to track row locks and wait-for edges.
pub type TxnId = u64;

/// Row lock strength in the transaction layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockMode {
    /// Compatible with other writers but conflicts with explicit table locks.
    WriteIntent,
    Shared,
    Exclusive,
}

/// Wait policy when acquiring a row lock under contention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockWait {
    Wait(std::time::Duration),
    NoWait,
    SkipLocked,
}

/// Compound physical key used by the transaction/OCC layer.
/// A partition and key a transaction locks or writes. The key is shared:
/// the lock table, the transaction's lock log and the commit history hold
/// the same bytes.
pub type ConflictKey = (PartitionId, Arc<[u8]>);

/// Tables of keys on the write path. The hasher is seeded per process, so
/// keys a client chooses cannot be made to collide.
type KeyMap<K, V> = HashMap<K, V, foldhash::fast::RandomState>;
type KeySet = HashSet<ConflictKey, foldhash::fast::RandomState>;

/// A [`ConflictKey`] looked up by the parts of one, without owning the key.
trait KeyParts {
    fn parts(&self) -> (PartitionId, &[u8]);
}

impl KeyParts for ConflictKey {
    fn parts(&self) -> (PartitionId, &[u8]) {
        (self.0, &self.1)
    }
}

impl KeyParts for (PartitionId, &[u8]) {
    fn parts(&self) -> (PartitionId, &[u8]) {
        *self
    }
}

impl<'a> std::borrow::Borrow<dyn KeyParts + 'a> for ConflictKey {
    fn borrow(&self) -> &(dyn KeyParts + 'a) {
        self
    }
}

impl std::hash::Hash for dyn KeyParts + '_ {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

impl PartialEq for dyn KeyParts + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

impl Eq for dyn KeyParts + '_ {}

/// Undo records of one savepoint frame: by partition and key, the write
/// buffer's entry before the frame first wrote the key. Keys are shared, so
/// the statement's new keys reach the lock table without a copy.
pub type UndoLog = KeyMap<PartitionId, KeyMap<Arc<[u8]>, Option<WriteOp>>>;

/// Who created one savepoint frame. User frames are visible to SQL
/// SAVEPOINT/ROLLBACK TO/RELEASE by name; statement frames are private to the
/// statement-atomicity machinery and can never be matched by a user-supplied
/// name, so no user savepoint can alias or corrupt them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SavepointKind {
    User(String),
    Statement,
}

/// Handle to an accepted commit whose outcome is still in flight (E2).
/// Once `Transaction::submit_commit` returns this, the commit has been
/// accepted by the coordinator: it will publish or reject exactly once, and
/// the outcome always arrives here — even if the caller's original future
/// was dropped. The waiter is deliberately independent of the submitting
/// future so a session can install it before the first post-acceptance
/// await and settle it on a later operation after a cancellation.
pub struct CommitWaiter {
    rx: mpsc::Receiver<Result<u64, DbError>>,
}

impl CommitWaiter {
    /// Block until the commit outcome arrives. If the receiver is dropped
    /// without receiving an answer, the outcome is unknown.
    pub fn wait(&mut self) -> Result<u64, DbError> {
        self.rx.recv().map_err(|_| DbError::CommitOutcomeUnknown {
            batch_id: None,
            detail: "commit coordinator dropped the outcome reply".into(),
        })?
    }

    /// Non-blocking outcome check for the settle path. `Some` means the
    /// coordinator has resolved the commit definitively — either outcome —
    /// and the waiter is consumed by the caller. `None` means the outcome
    /// is still in flight.
    pub fn try_settle(&mut self) -> Option<Result<u64, DbError>> {
        match self.rx.try_recv() {
            Ok(outcome) => Some(outcome),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err(DbError::CommitOutcomeUnknown {
                batch_id: None,
                detail: "commit coordinator dropped the outcome reply".into(),
            })),
        }
    }
}

/// One savepoint frame: undo records for writes made after the frame was
/// pushed, plus the conflict-key depth at push time so a rolled-back frame
/// can also retract its optimistic-concurrency footprint.
#[derive(Debug)]
pub struct Savepoint {
    pub kind: SavepointKind,
    pub undo: UndoLog,
    pub conflict_len: usize,
    pub lock_log_len: usize,
}

impl Savepoint {
    fn user(name: String, conflict_len: usize, lock_log_len: usize) -> Self {
        Self {
            kind: SavepointKind::User(name),
            undo: UndoLog::default(),
            conflict_len,
            lock_log_len,
        }
    }

    fn statement(conflict_len: usize, lock_log_len: usize) -> Self {
        Self {
            kind: SavepointKind::Statement,
            undo: UndoLog::default(),
            conflict_len,
            lock_log_len,
        }
    }

    fn user_name(&self) -> Option<&str> {
        match &self.kind {
            SavepointKind::User(name) => Some(name),
            SavepointKind::Statement => None,
        }
    }
}

/// Proof token for one live statement frame. The token records the frame
/// depth it refers to; rolling back or committing a statement frame validates
/// the token against the current stack so a mismatched frame is detected
/// rather than silently corrupting the undo structure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatementFrameToken {
    depth: usize,
    conflict_len: usize,
    lock_log_len: usize,
}

impl StatementFrameToken {
    pub fn depth(&self) -> usize {
        self.depth
    }
}

/// Publication state shared by transaction capture and the commit coordinator.
/// During durable I/O readers use the preceding snapshot. Completion hooks,
/// snapshot removal and the sequence bump are published under the same gate.
///
/// Lock order (documented, single direction): a holder of the publication
/// gate — read or write — may acquire the leaf lease-registry lock inside
/// the section; nothing ever acquires the publication gate while holding
/// the lease registry. Lease destruction only ever touches the registry,
/// so drop paths can never deadlock against the gate.
#[derive(Default)]
pub struct Publication {
    seq: u64,
    applying_snapshot: Option<Arc<dyn KvSnapshot>>,
    /// Captures that waited for publication or used an in-flight snapshot
    /// request detachment for the next durable batch.
    contention: Arc<AtomicBool>,
    failed: bool,
}

impl Publication {
    fn snapshot(&self, kv: &dyn OrderedKv) -> Result<Arc<dyn KvSnapshot>, DbError> {
        if self.failed {
            return Err(DbError::CommitOutcomeUnknown {
                batch_id: None,
                detail: "publication failed during commit".into(),
            });
        }
        match &self.applying_snapshot {
            Some(snapshot) => Ok(Arc::clone(snapshot)),
            None => kv.snapshot(),
        }
    }
}

/// Writer-lease registry: open transaction snapshot sequences with
/// reference counts. A distinct leaf lock (never nested inside anything,
/// never nests the publication gate) so lease destruction on error and
/// drop paths cannot reenter the gate. Registration inside a begin's read
/// section is ordered before any GC cutoff evaluation that publication
/// could otherwise race.
#[derive(Default)]
pub struct LeaseRegistry {
    leases: std::collections::BTreeMap<u64, usize>,
}

impl LeaseRegistry {
    fn oldest(&self) -> Option<u64> {
        self.leases.keys().next().copied()
    }
}

type SharedLeases = Arc<std::sync::Mutex<LeaseRegistry>>;

/// RAII writer lease. While a transaction is open, conflict history for keys
/// written after its snapshot sequence must be retained or its commit-time
/// OCC validation could miss a newer overwrite. The lease is created in
/// `begin`, moved into the commit request before the snapshot is released,
/// and released on every terminal path — commit, rollback, drop, conflict or
/// coordinator failure — by this Drop.
pub struct WriterLease {
    seq: u64,
    leases: SharedLeases,
}

impl WriterLease {
    /// Register inside the caller's publication read section. The registry
    /// is a leaf lock: this never reenters the gate, so registration is
    /// safe under either gate section and never upgrades or recurses.
    fn register_locked(seq: u64, leases: &SharedLeases) -> Self {
        {
            let mut registry = leases.lock().unwrap_or_else(|e| e.into_inner());
            *registry.leases.entry(seq).or_insert(0) += 1;
        }
        Self {
            seq,
            leases: leases.clone(),
        }
    }
}

impl std::fmt::Debug for WriterLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WriterLease")
            .field("seq", &self.seq)
            .finish()
    }
}

impl Drop for WriterLease {
    fn drop(&mut self) {
        let mut registry = self.leases.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = registry.leases.get_mut(&self.seq) {
            *count -= 1;
            if *count == 0 {
                registry.leases.remove(&self.seq);
            }
        }
    }
}

/// Uncommitted writes partitioned by `PartitionId` -> sorted key bytes so
/// point/range probes accept `&[u8]` without allocating a `Vec<u8>`.
pub type PartitionWriteOverlay = BTreeMap<PartitionId, BTreeMap<Vec<u8>, WriteOp>>;

/// Per-session transaction state. The snapshot is immutable; all mutations are
/// buffered in memory until the commit coordinator validates and flushes them.
pub struct TxnContext {
    pub snapshot_seq: u64,
    pub snapshot: Option<Arc<dyn KvSnapshot>>,
    /// Uncommitted writes for this session, partitioned by `PartitionId`.
    /// Shared with the read views captured from this transaction, so a capture
    /// is a pointer copy and only a write made while a view is alive copies
    /// the buffer.
    pub write_buf: Arc<PartitionWriteOverlay>,
    /// Keys modified or explicitly locked by this transaction. They are checked
    /// against committed write sets at commit time (optimistic concurrency).
    pub conflict_keys: Vec<ConflictKey>,
    /// Savepoint stack. Each entry owns the undo records for writes made after
    /// that savepoint (and before any child savepoint).
    pub savepoints: Vec<Savepoint>,
    /// Lock acquisitions/upgrades recorded for savepoint & statement undo.
    pub(crate) lock_log: Vec<(ConflictKey, Option<LockMode>)>,
    /// The relation locks this transaction holds, so that a write to a table
    /// it has announced already does not visit the shared lock table.
    relations: Vec<(u32, LockMode)>,
    overtaken: bool,
}

/// The most keys a recycled statement undo table may have room for.
const SPARE_UNDO_KEYS: usize = 1024;

/// How long a writer waits for an explicit table lock to go away.
pub const DEFAULT_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// How often a lock wait looks at its statement's cancellation.
#[cfg(not(target_arch = "wasm32"))]
const CANCEL_POLL: std::time::Duration = std::time::Duration::from_millis(10);

/// The lock-table key of a relation. No row or metadata key starts like it.
const RELATION_LOCK: [u8; 2] = [0xFE, b'L'];

fn relation_lock_key(id: u32) -> ConflictKey {
    let mut key = [0u8; 6];
    key[..2].copy_from_slice(&RELATION_LOCK);
    key[2..].copy_from_slice(&id.to_be_bytes());
    (0, Arc::from(&key[..]))
}

fn locked_relation((partition, key): &ConflictKey) -> Option<u32> {
    let id = key.strip_prefix(&RELATION_LOCK)?;
    (*partition == 0)
        .then(|| id.try_into().ok().map(u32::from_be_bytes))
        .flatten()
}

/// Shared leaf lock manager for row locks, upgrade tracking, and wait-for
/// graph deadlock detection. Never acquires `Publication` or `LeaseRegistry`.
#[derive(Default)]
struct LockTable {
    state: Mutex<LockTableState>,
    cvar: std::sync::Condvar,
}

/// A held interval lock over encoded row keys in one partition, used for
/// gap and next-key locking of locking reads. Intervals are half-open
/// `[start, end)` in byte order.
struct RangeHold {
    partition: PartitionId,
    start: Vec<u8>,
    end: Vec<u8>,
    holders: Holders,
}

/// The transactions holding one lock. Almost always there is one.
struct Holders {
    first: (TxnId, LockMode),
    others: Vec<(TxnId, LockMode)>,
}

impl Holders {
    fn new(txn_id: TxnId, mode: LockMode) -> Self {
        Self {
            first: (txn_id, mode),
            others: Vec::new(),
        }
    }

    fn iter(&self) -> impl Iterator<Item = (TxnId, LockMode)> {
        std::iter::once(self.first).chain(self.others.iter().copied())
    }

    fn mode(&self, txn_id: TxnId) -> Option<LockMode> {
        self.iter()
            .find_map(|(holder, mode)| (holder == txn_id).then_some(mode))
    }

    fn held_by_another(&self, txn_id: TxnId) -> bool {
        self.iter().any(|(holder, _)| holder != txn_id)
    }

    /// Hold the lock in `mode`, whatever `txn_id` held it in before.
    fn set(&mut self, txn_id: TxnId, mode: LockMode) {
        match std::iter::once(&mut self.first)
            .chain(&mut self.others)
            .find(|(holder, _)| *holder == txn_id)
        {
            Some(held) => held.1 = mode,
            None => self.others.push((txn_id, mode)),
        }
    }

    /// Let `txn_id` go; `true` when nobody holds the lock any more.
    fn release(&mut self, txn_id: TxnId) -> bool {
        if self.first.0 == txn_id {
            let Some(next) = self.others.pop() else {
                return true;
            };
            self.first = next;
        } else {
            self.others.retain(|(holder, _)| *holder != txn_id);
        }
        false
    }
}

#[derive(Default)]
struct LockTableState {
    keys: KeyMap<ConflictKey, Holders>,
    ranges: KeyMap<ConflictKey, RangeHold>,
    /// The writes of transactions being committed. Their keys are locked for
    /// the time it takes, held as the sorted lists the commit has anyway.
    committing: Vec<(TxnId, Arc<Vec<PartitionWrites>>)>,
    /// What each transaction holds, each lock once, in the order taken.
    held_by_txn: KeyMap<TxnId, Vec<ConflictKey>>,
    waiting_for: KeyMap<TxnId, HashSet<TxnId>>,
    /// Number of live explicit exclusive relation-lock holds, so plain reads
    /// can skip the lock-table check on the hot path when none exist.
    exclusive_relations: usize,
    /// When each signal a live transaction may ask about was last published.
    signals: HashMap<Vec<u8>, u64>,
    /// Emptied held-key lists, reused by later transactions.
    spare_held: Vec<Vec<ConflictKey>>,
}

/// Spare held-key lists kept for reuse, and the most keys one may have room
/// for.
const LOCK_SPARES: usize = 256;
const SPARE_HELD_KEYS: usize = 1024;

impl LockTableState {
    /// Hold `key`, which `txn_id` holds in `current` now, in `mode`.
    fn hold_key(
        &mut self,
        key: ConflictKey,
        current: Option<LockMode>,
        txn_id: TxnId,
        mode: LockMode,
    ) {
        if current.is_none() {
            self.note_held(txn_id, key.clone());
        }
        match self.keys.entry(key) {
            std::collections::hash_map::Entry::Occupied(held) => {
                held.into_mut().set(txn_id, mode);
            }
            std::collections::hash_map::Entry::Vacant(free) => {
                free.insert(Holders::new(txn_id, mode));
            }
        }
    }

    /// Note a lock `txn_id` did not hold before, for its release.
    fn note_held(&mut self, txn_id: TxnId, key: ConflictKey) {
        let spare = &mut self.spare_held;
        self.held_by_txn
            .entry(txn_id)
            .or_insert_with(|| spare.pop().unwrap_or_default())
            .push(key);
    }

    /// Release the lock on `key` that `txn_id` holds.
    fn drop_hold(&mut self, txn_id: TxnId, key: ConflictKey) {
        if let Some(range) = self.ranges.get_mut(&key) {
            if range.holders.release(txn_id) {
                self.ranges.remove(&key);
            }
            return;
        }
        let relation = locked_relation(&key).is_some();
        let std::collections::hash_map::Entry::Occupied(mut held) = self.keys.entry(key) else {
            return;
        };
        let was_exclusive = held.get().mode(txn_id) == Some(LockMode::Exclusive);
        if held.get_mut().release(txn_id) {
            held.remove();
        }
        if was_exclusive && relation {
            self.exclusive_relations = self.exclusive_relations.saturating_sub(1);
        }
    }

    /// The other transactions being committed whose writes to `partition`
    /// `touch` says a request meets.
    fn committing_in(
        &self,
        txn_id: TxnId,
        partition: PartitionId,
        touch: impl Fn(&[(Vec<u8>, WriteOp)]) -> bool,
    ) -> impl Iterator<Item = TxnId> {
        self.committing
            .iter()
            .filter(move |(writer, writes)| {
                *writer != txn_id
                    && writes
                        .iter()
                        .any(|(written, ops)| *written == partition && touch(ops))
            })
            .map(|(writer, _)| *writer)
    }

    /// The interval locks that cover `key`.
    fn ranges_over(&self, partition: PartitionId, key: &[u8]) -> impl Iterator<Item = &RangeHold> {
        self.ranges.values().filter(move |held| {
            held.partition == partition && held.start.as_slice() <= key && key < held.end.as_slice()
        })
    }
}

type SharedLockTable = Arc<LockTable>;

fn lock_modes_conflict(requested: LockMode, held: LockMode) -> bool {
    !matches!(
        (requested, held),
        (LockMode::Shared, LockMode::Shared) | (LockMode::WriteIntent, LockMode::WriteIntent)
    )
}

/// The synthetic conflict-key identity of an interval lock. The `[0xFE, 'R']`
/// prefix cannot collide with catalog, row, index or relation lock keys.
fn range_lock_key(partition: PartitionId, start: &[u8], end: &[u8]) -> ConflictKey {
    let mut key = Vec::with_capacity(2 + 4 + start.len() + 4 + end.len());
    key.extend_from_slice(&[0xFE, b'R']);
    key.extend_from_slice(&(start.len() as u32).to_be_bytes());
    key.extend_from_slice(start);
    key.extend_from_slice(&(end.len() as u32).to_be_bytes());
    key.extend_from_slice(end);
    (partition, key.into())
}

fn relation_control_key(key: &[u8]) -> bool {
    key.starts_with(&RELATION_LOCK) || key.starts_with(&[0xFE, b'R'])
}

#[derive(Clone, Copy)]
struct RangeRequest<'a> {
    partition: PartitionId,
    start: &'a [u8],
    end: &'a [u8],
}

impl LockTableState {
    fn collect_blockers(
        out: &mut HashSet<TxnId>,
        holders: &Holders,
        txn_id: TxnId,
        mode: LockMode,
        skip_owner: Option<TxnId>,
    ) {
        for (holder, held_mode) in holders.iter() {
            if holder == txn_id || Some(holder) == skip_owner {
                continue;
            }
            if lock_modes_conflict(mode, held_mode) {
                out.insert(holder);
            }
        }
    }

    fn blockers(
        &self,
        key: &ConflictKey,
        range: Option<RangeRequest<'_>>,
        txn_id: TxnId,
        mode: LockMode,
        skip_owner: Option<TxnId>,
    ) -> HashSet<TxnId> {
        let mut out = HashSet::new();
        match range {
            Some(range) => {
                // Gap locks coexist, including exclusive gap locks. The reader
                // separately locks the records it visits. Inserts and changes
                // still conflict with a range through their exact index keys.
                for (exact_key, holders) in &self.keys {
                    if exact_key.0 == range.partition
                        && !relation_control_key(&exact_key.1)
                        && &exact_key.1[..] >= range.start
                        && &exact_key.1[..] < range.end
                    {
                        Self::collect_blockers(&mut out, holders, txn_id, mode, skip_owner);
                    }
                }
                out.extend(self.committing_in(txn_id, range.partition, |ops| {
                    let at = ops.partition_point(|(key, _)| key.as_slice() < range.start);
                    ops.get(at)
                        .is_some_and(|(key, _)| key.as_slice() < range.end)
                }));
            }
            None => {
                if let Some(holders) = self.keys.get(key) {
                    Self::collect_blockers(&mut out, holders, txn_id, mode, skip_owner);
                }
                for held in self.ranges_over(key.0, &key.1) {
                    Self::collect_blockers(&mut out, &held.holders, txn_id, mode, skip_owner);
                }
                out.extend(self.committing_in(txn_id, key.0, |ops| {
                    ops.binary_search_by(|(written, _)| written[..].cmp(&key.1))
                        .is_ok()
                }));
            }
        }
        out
    }

    /// Whether `txn_id` can take `key`, a lock nobody holds, without looking
    /// further: no interval covers it and nobody committing writes it.
    fn is_free(&self, txn_id: TxnId, key: &ConflictKey) -> bool {
        self.ranges_over(key.0, &key.1).next().is_none()
            && self
                .committing_in(txn_id, key.0, |ops| {
                    ops.binary_search_by(|(written, _)| written[..].cmp(&key.1))
                        .is_ok()
                })
                .next()
                .is_none()
    }

    fn has_wait_cycle(&self, blockers: &HashSet<TxnId>, target: TxnId) -> bool {
        let mut stack: Vec<TxnId> = blockers.iter().copied().collect();
        let mut visited: HashSet<TxnId> = HashSet::new();
        while let Some(cur) = stack.pop() {
            if cur == target {
                return true;
            }
            if !visited.insert(cur) {
                continue;
            }
            if let Some(next) = self.waiting_for.get(&cur) {
                stack.extend(next.iter().copied());
            }
        }
        false
    }
}

impl LockTable {
    fn state(&self) -> std::sync::MutexGuard<'_, LockTableState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// Take exclusively every key nothing stands in the way of, telling
    /// `taken`, and return the others. A key `txn_id` holds exclusively
    /// already is in neither.
    fn acquire_free<'k>(
        &self,
        txn_id: TxnId,
        keys: &'k [ConflictKey],
        mut taken: impl FnMut(&ConflictKey),
    ) -> Vec<&'k ConflictKey> {
        let mut state = self.state();
        let mut contended = Vec::new();
        state.keys.reserve(keys.len());
        for key in keys {
            let held = state.keys.get(key);
            if held.is_some_and(|held| held.mode(txn_id) == Some(LockMode::Exclusive)) {
                continue;
            }
            // Signals take no lock, and exclusive relation locks are counted.
            if held.is_some()
                || key.0 == SIGNAL_PUBLISH
                || locked_relation(key).is_some()
                || !state.is_free(txn_id, key)
            {
                contended.push(key);
                continue;
            }
            state.hold_key(key.clone(), None, txn_id, LockMode::Exclusive);
            taken(key);
        }
        contended
    }

    fn publish_signal(&self, signal: &[u8], sequence: u64) {
        self.state().signals.insert(signal.to_vec(), sequence);
    }

    fn forget_signal(&self, signal: &[u8]) {
        self.state().signals.remove(signal);
    }

    fn signal_published(&self, signal: &[u8]) -> Option<u64> {
        self.state().signals.get(signal).copied()
    }

    /// Returns `(acquired, Some(prev_mode))` when a new lock or upgrade occurred,
    /// `(true, None)` when re-entrant, or `(false, None)` for `SkipLocked`.
    fn acquire(
        &self,
        txn_id: TxnId,
        key: ConflictKey,
        mode: LockMode,
        wait: LockWait,
        cancel: &Cancel,
        skip_owner: Option<TxnId>,
    ) -> Result<(bool, Option<Option<LockMode>>), DbError> {
        self.acquire_impl(txn_id, key, None, mode, wait, cancel, skip_owner)
    }

    /// Acquire an interval lock over encoded row keys, returning the same
    /// status convention as [`LockTable::acquire`].
    #[allow(clippy::too_many_arguments)]
    fn acquire_range(
        &self,
        txn_id: TxnId,
        partition: PartitionId,
        start: &[u8],
        end: &[u8],
        mode: LockMode,
        wait: LockWait,
        cancel: &Cancel,
        skip_owner: Option<TxnId>,
    ) -> Result<(bool, Option<Option<LockMode>>), DbError> {
        let key = range_lock_key(partition, start, end);
        self.acquire_impl(
            txn_id,
            key,
            Some(RangeRequest {
                partition,
                start,
                end,
            }),
            mode,
            wait,
            cancel,
            skip_owner,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn acquire_impl(
        &self,
        txn_id: TxnId,
        key: ConflictKey,
        range: Option<RangeRequest<'_>>,
        mode: LockMode,
        wait: LockWait,
        cancel: &Cancel,
        skip_owner: Option<TxnId>,
    ) -> Result<(bool, Option<Option<LockMode>>), DbError> {
        if key.0 == SIGNAL_PUBLISH {
            return Ok((true, None));
        }
        #[cfg(not(target_arch = "wasm32"))]
        let mut deadline = None;
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg_attr(target_arch = "wasm32", allow(clippy::never_loop))]
        loop {
            let current_mode = match range {
                Some(_) => guard
                    .ranges
                    .get(&key)
                    .and_then(|held| held.holders.mode(txn_id)),
                None => guard
                    .keys
                    .get(&key)
                    .and_then(|holders| holders.mode(txn_id)),
            };
            if current_mode == Some(LockMode::Exclusive) || current_mode == Some(mode) {
                guard.waiting_for.remove(&txn_id);
                return Ok((true, None));
            }
            // Owning both a shared table lock and write intent excludes both
            // other readers of the table lock and other writers.
            let mode = if current_mode.is_some() {
                LockMode::Exclusive
            } else {
                mode
            };
            let blockers = guard.blockers(&key, range, txn_id, mode, skip_owner);
            if blockers.is_empty() {
                guard.waiting_for.remove(&txn_id);
                match range {
                    Some(range) => {
                        if current_mode.is_none() {
                            guard.note_held(txn_id, key.clone());
                        }
                        guard
                            .ranges
                            .entry(key)
                            .and_modify(|held| held.holders.set(txn_id, mode))
                            .or_insert_with(|| RangeHold {
                                partition: range.partition,
                                start: range.start.to_vec(),
                                end: range.end.to_vec(),
                                holders: Holders::new(txn_id, mode),
                            });
                    }
                    None => {
                        if locked_relation(&key).is_some()
                            && mode == LockMode::Exclusive
                            && current_mode != Some(LockMode::Exclusive)
                        {
                            guard.exclusive_relations += 1;
                        }
                        guard.hold_key(key, current_mode, txn_id, mode);
                    }
                }
                return Ok((true, Some(current_mode)));
            }
            match wait {
                LockWait::NoWait => {
                    return Err(DbError::ResourceBusy(format!(
                        "row in partition {} is locked by another transaction",
                        key.0
                    )));
                }
                LockWait::SkipLocked => return Ok((false, None)),
                #[cfg_attr(target_arch = "wasm32", allow(unused_variables))]
                LockWait::Wait(duration) => {
                    if guard.has_wait_cycle(&blockers, txn_id) {
                        guard.waiting_for.remove(&txn_id);
                        return Err(DbError::DeadlockDetected);
                    }
                    #[cfg(target_arch = "wasm32")]
                    {
                        guard.waiting_for.remove(&txn_id);
                        return Err(DbError::LockWaitTimeout);
                    }
                    #[cfg(not(target_arch = "wasm32"))]
                    {
                        let now = std::time::Instant::now();
                        let deadline = *deadline.get_or_insert(now + duration);
                        let Some(remaining) = deadline.checked_duration_since(now) else {
                            guard.waiting_for.remove(&txn_id);
                            return Err(DbError::LockWaitTimeout);
                        };
                        if remaining.is_zero() {
                            guard.waiting_for.remove(&txn_id);
                            return Err(DbError::LockWaitTimeout);
                        }
                        guard.waiting_for.insert(txn_id, blockers);
                        let (next_guard, timeout_res) = self
                            .cvar
                            .wait_timeout(guard, remaining.min(CANCEL_POLL))
                            .unwrap_or_else(|e| e.into_inner());
                        guard = next_guard;
                        // A lock that is free now is taken even if the
                        // statement was cancelled meanwhile; the statement
                        // notices at its next poll.
                        if timeout_res.timed_out()
                            && !guard
                                .blockers(&key, range, txn_id, mode, skip_owner)
                                .is_empty()
                            && let Err(cancelled) = cancel.check()
                        {
                            guard.waiting_for.remove(&txn_id);
                            return Err(cancelled);
                        }
                    }
                }
            }
        }
    }

    /// Hold every key `writes` changes until its transaction is released, so
    /// nobody can lock one of them and read the image the commit replaces.
    /// `false` when another transaction holds one already.
    fn pin_for_commit(&self, txn_id: TxnId, writes: &Arc<Vec<PartitionWrites>>) -> bool {
        if txn_id == 0 {
            return true;
        }
        let mut guard = self.state();
        // Nothing to look for where this transaction is the only holder.
        if guard.held_by_txn.keys().any(|holder| *holder != txn_id) {
            for (partition, ops) in writes.iter() {
                for (key, _) in ops {
                    if guard
                        .keys
                        .get(&(*partition, key.as_slice()) as &dyn KeyParts)
                        .is_some_and(|holders| holders.held_by_another(txn_id))
                        || guard
                            .ranges_over(*partition, key)
                            .any(|held| held.holders.held_by_another(txn_id))
                    {
                        return false;
                    }
                }
            }
        }
        guard.committing.push((txn_id, Arc::clone(writes)));
        true
    }

    fn restore(&self, txn_id: TxnId, key: &ConflictKey, prev: Option<LockMode>) {
        if txn_id == 0 || key.0 == SIGNAL_PUBLISH {
            return;
        }
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match prev {
            Some(mode) => {
                if let Some(held) = guard.ranges.get_mut(key) {
                    if held.holders.mode(txn_id).is_some() {
                        held.holders.set(txn_id, mode);
                    }
                } else if let Some(holders) = guard.keys.get_mut(key)
                    && let Some(held) = holders.mode(txn_id)
                {
                    holders.set(txn_id, mode);
                    if held == LockMode::Exclusive
                        && mode != LockMode::Exclusive
                        && locked_relation(key).is_some()
                    {
                        guard.exclusive_relations = guard.exclusive_relations.saturating_sub(1);
                    }
                }
            }
            None => {
                guard.drop_hold(txn_id, key.clone());
                // Locks are undone latest first.
                if let Some(held) = guard.held_by_txn.get_mut(&txn_id) {
                    if let Some(at) = held.iter().rposition(|held| held == key) {
                        held.remove(at);
                    }
                    if held.is_empty() {
                        guard.held_by_txn.remove(&txn_id);
                    }
                }
            }
        }
        self.cvar.notify_all();
    }

    fn release_all(&self, txn_id: TxnId) {
        if txn_id == 0 {
            return;
        }
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.waiting_for.remove(&txn_id);
        let pinned = guard.committing.len();
        guard.committing.retain(|(writer, _)| *writer != txn_id);
        let pinned = pinned != guard.committing.len();
        let Some(mut held) = guard.held_by_txn.remove(&txn_id) else {
            if pinned {
                self.cvar.notify_all();
            }
            return;
        };
        // Without other holders every lock goes. Emptying the table costs its
        // capacity, so not for a few locks in one that once held many.
        if guard.held_by_txn.is_empty() && held.len() >= guard.keys.capacity() / 8 {
            held.clear();
            guard.keys.clear();
            guard.ranges.clear();
            guard.exclusive_relations = 0;
        }
        for key in held.drain(..) {
            guard.drop_hold(txn_id, key);
        }
        if guard.spare_held.len() < LOCK_SPARES && held.capacity() <= SPARE_HELD_KEYS {
            guard.spare_held.push(held);
        }
        self.cvar.notify_all();
    }

    fn has_exclusive_relations(&self) -> bool {
        self.state().exclusive_relations > 0
    }

    fn wait_readable(
        &self,
        table: u32,
        skip_owners: &[TxnId],
        wait: LockWait,
        cancel: &Cancel,
    ) -> Result<(), DbError> {
        #[cfg(not(target_arch = "wasm32"))]
        let deadline = match wait {
            LockWait::Wait(duration) => Some(std::time::Instant::now() + duration),
            _ => None,
        };
        let key = relation_lock_key(table);
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let blocked = guard.keys.get(&key).is_some_and(|holders| {
                holders.iter().any(|(holder, mode)| {
                    mode == LockMode::Exclusive && holder != 0 && !skip_owners.contains(&holder)
                })
            });
            if !blocked {
                return Ok(());
            }
            match wait {
                LockWait::NoWait => {
                    return Err(DbError::ResourceBusy(format!(
                        "table {table} is locked by another transaction"
                    )));
                }
                // A skipped reader does not need to wait for the lock.
                LockWait::SkipLocked => return Ok(()),
                LockWait::Wait(_) => {
                    #[cfg(target_arch = "wasm32")]
                    {
                        return Err(DbError::LockWaitTimeout);
                    }
                    #[cfg(not(target_arch = "wasm32"))]
                    {
                        let Some(remaining) = deadline
                            .and_then(|d| d.checked_duration_since(std::time::Instant::now()))
                        else {
                            return Err(DbError::LockWaitTimeout);
                        };
                        if remaining.is_zero() {
                            return Err(DbError::LockWaitTimeout);
                        }
                        let (next_guard, _) = self
                            .cvar
                            .wait_timeout(guard, remaining.min(CANCEL_POLL))
                            .unwrap_or_else(|e| e.into_inner());
                        guard = next_guard;
                        cancel.check()?;
                    }
                }
            }
        }
    }
}

/// Completion hook invoked by the commit coordinator inside the publication
/// critical section, after the batch is physically applied and in the same
/// cut as the sequence publication (C3). The hook runs synchronously under
/// the publication write lock; it must be cheap, infallible, non-blocking
/// and must never perform I/O, acquire the schema-admission lock, or call
/// back into the storage engine — a violation can deadlock the coordinator.
/// Rejected or uncertain commits never run their hook.
pub type CommitCompletion = Box<dyn FnOnce() + Send>;

pub struct CommitRequest {
    pub snapshot_seq: u64,
    pub writes: Vec<PartitionWrites>,
    pub conflict_keys: Vec<ConflictKey>,
    pub reply: mpsc::SyncSender<Result<u64, DbError>>,
    /// Optional publication-atomic completion; see [`CommitCompletion`].
    pub completion: Option<CommitCompletion>,
    /// The writer lease moves here before the transaction releases its
    /// snapshot, so conflict history stays pinned through queueing,
    /// validation and publication even if the caller drops the reply waiter.
    pub lease: Option<WriterLease>,
}

enum CoordinatorMsg {
    /// The span covers the time the request waits to be dequeued.
    Request(CommitRequest, TxnId, stage::Span),
    Shutdown,
}

/// Reserved partition id in [`TxnContext::conflict_keys`] for facts about
/// transactions that write no common physical key, such as a child insert
/// racing a parent delete under a foreign key. An entry is recorded as written
/// when its transaction commits and conflicts with nothing;
/// [`Transaction::signalled`] asks whether that happened after its snapshot.
pub const SIGNAL_PUBLISH: PartitionId = PartitionId::MAX;
/// Reserved partition id for locks on what no stored key stands for.
pub const LOGICAL_LOCK: PartitionId = PartitionId::MAX - 1;

fn key_has_conflict(
    committed_writers: &KeyMap<ConflictKey, u64>,
    batch_written: &KeySet,
    snapshot_seq: u64,
    key: &dyn KeyParts,
) -> bool {
    batch_written.contains(key)
        || committed_writers
            .get(key)
            .is_some_and(|commit_seq| *commit_seq > snapshot_seq)
}

fn collect_batch(
    first: CommitRequest,
    rx: &mpsc::Receiver<CommitRequest>,
    batch: &mut Vec<(CommitRequest, TxnId)>,
) {
    batch.push((first, 0));
    while batch.len() < 64 {
        match rx.try_recv() {
            Ok(req) => batch.push((req, 0)),
            Err(_) => break,
        }
    }
}

fn collect_msg_batch(
    first: CommitRequest,
    first_txn_id: TxnId,
    rx: &mpsc::Receiver<CoordinatorMsg>,
    shutdown_seen: &mut bool,
    batch: &mut Vec<(CommitRequest, TxnId)>,
) {
    batch.push((first, first_txn_id));
    while batch.len() < 64 {
        match rx.try_recv() {
            Ok(CoordinatorMsg::Request(req, txn_id, queued)) => {
                drop(queued);
                batch.push((req, txn_id));
            }
            Ok(CoordinatorMsg::Shutdown) => {
                *shutdown_seen = true;
            }
            Err(_) => break,
        }
    }
}

/// Data partitions are made durable before catalog/metadata writes. Redb
/// uses this order inside its roll-forward WAL protocol; keeping it in the
/// coordinator contract also prevents metadata visibility from preceding
/// data durability in alternative OrderedKv implementations.
fn apply_order((partition, _): &PartitionWrites) -> (bool, PartitionId) {
    (*partition == 0, *partition)
}

/// One list of operations per partition out of the writes of a batch's
/// transactions, which have no key in common.
fn merge_writes(batch: &[Arc<Vec<PartitionWrites>>]) -> std::borrow::Cow<'_, [PartitionWrites]> {
    if let [writes] = batch
        && writes.is_sorted_by_key(apply_order)
    {
        return writes.as_slice().into();
    }
    let mut merged: Vec<PartitionWrites> = Vec::new();
    for (partition, ops) in batch.iter().flat_map(|writes| writes.iter()) {
        match merged.iter_mut().find(|(written, _)| written == partition) {
            Some((_, merged)) => merged.extend_from_slice(ops),
            None => merged.push((*partition, ops.clone())),
        }
    }
    merged.sort_unstable_by_key(apply_order);
    merged.into()
}

/// A commit's reply channel.
type CommitReply = mpsc::SyncSender<Result<u64, DbError>>;

/// Lists one coordinator batch fills and empties again, kept between
/// batches.
#[derive(Default)]
struct BatchScratch {
    leases: Vec<Option<WriterLease>>,
    txns: Vec<TxnId>,
    writes: Vec<Arc<Vec<PartitionWrites>>>,
    accepted: Vec<(CommitReply, Option<CommitCompletion>)>,
    /// The [`SIGNAL_PUBLISH`] entries of the accepted requests.
    signals: Vec<ConflictKey>,
    replies: Vec<CommitReply>,
}

/// Maximum key visits per conflict-history GC pass. Continuation happens on
/// the next batch, so garbage only accumulates while new commits arrive —
/// the history stays bounded when work goes idle.
const GC_KEY_VISIT_BUDGET: usize = 4096;

struct CoordinatorState {
    kv: Arc<dyn OrderedKv>,
    current_seq: Arc<AtomicU64>,
    publication: Arc<std::sync::RwLock<Publication>>,
    leases: SharedLeases,
    locks: Option<SharedLockTable>,
    // Latest committed writer per key. Entries newer than every open writer
    /// lease are required for OCC validation; older entries can never
    /// conflict with a live transaction and are reclaimed by GC.
    committed_writers: KeyMap<ConflictKey, u64>,
    /// FIFO of `(seq, keys written at seq)` in publication order. GC pops
    /// entries whose sequence cannot conflict with any open transaction and
    /// removes the map entry only when it still names that sequence — a
    /// newer overwrite is never deleted.
    write_history: std::collections::VecDeque<(u64, Vec<ConflictKey>)>,
    scratch: BatchScratch,
    /// The batch being collected, kept between batches.
    incoming: Vec<(CommitRequest, TxnId)>,
}

impl CoordinatorState {
    fn new(
        kv: Arc<dyn OrderedKv>,
        current_seq: Arc<AtomicU64>,
        publication: Arc<std::sync::RwLock<Publication>>,
        leases: SharedLeases,
    ) -> Self {
        Self {
            kv,
            current_seq,
            publication,
            leases,
            locks: None,
            committed_writers: KeyMap::default(),
            write_history: std::collections::VecDeque::new(),
            scratch: BatchScratch::default(),
            incoming: Vec::new(),
        }
    }

    fn with_locks(mut self, locks: SharedLockTable) -> Self {
        self.locks = Some(locks);
        self
    }

    /// The newest sequence whose writes no open writer lease can still
    /// conflict with. It is the oldest open lease's snapshot sequence, or the
    /// current published sequence when no transaction is open: entries at or
    /// below it are invisible to any future validation because newer
    /// transactions always read at least that sequence. Gate-then-registry
    /// is the documented lock order: registration inside a begin's read
    /// section either completes before this evaluation or registers at the
    /// sequence this publication just produced, which the pass cannot cover.
    fn conflict_cutoff(&self) -> u64 {
        let guard = self.publication.read().unwrap_or_else(|e| e.into_inner());
        let registry = self.leases.lock().unwrap_or_else(|e| e.into_inner());
        registry.oldest().unwrap_or(guard.seq)
    }

    /// Reclaim the entries [`Self::conflict_cutoff`] allows.
    fn gc_conflict_history(&mut self, cutoff: u64) {
        let mut visits = 0usize;
        while let Some((seq, keys)) = self.write_history.front() {
            if *seq > cutoff {
                break;
            }
            if visits >= GC_KEY_VISIT_BUDGET {
                // Bounded pass: continuation happens on the next batch, so
                // garbage only accumulates while new commits keep arriving.
                break;
            }
            // Always process the whole front entry even when it exceeds the
            // remaining budget, so one very large batch cannot starve GC.
            visits += keys.len();
            let (seq, keys) = self.write_history.pop_front().expect("front exists");
            for key in keys {
                if self.committed_writers.get(&key) == Some(&seq) {
                    self.committed_writers.remove(&key);
                    if key.0 == SIGNAL_PUBLISH
                        && let Some(locks) = &self.locks
                    {
                        locks.forget_signal(&key.1);
                    }
                }
            }
        }
    }

    /// Commit the collected batch in `incoming`.
    fn process_incoming(&mut self) {
        let mut batch = std::mem::take(&mut self.incoming);
        self.process_batch(&mut batch);
        self.incoming = batch;
    }

    fn process_batch(&mut self, batch: &mut Vec<(CommitRequest, TxnId)>) {
        // The per-batch lists live on the coordinator so a commit allocates
        // none of them; each is empty again when a batch is done.
        let mut scratch = std::mem::take(&mut self.scratch);
        self.process_batch_in(batch, &mut scratch);
        debug_assert!(batch.is_empty());
        self.scratch = scratch;
    }

    fn process_batch_in(
        &mut self,
        batch: &mut Vec<(CommitRequest, TxnId)>,
        scratch: &mut BatchScratch,
    ) {
        #[cfg(not(target_arch = "wasm32"))]
        let validation_start = Some(std::time::Instant::now());
        #[cfg(target_arch = "wasm32")]
        let validation_start: Option<()> = None;
        bump(&CM_BATCHES, 1);
        bump(&CM_BATCH_TRANSACTIONS, batch.len() as u64);
        bump(&CM_DEQUEUED, batch.len() as u64);
        let batch_len = batch.len();
        // Leases stay pinned through validation and publication even when a
        // reply receiver was dropped; they release at the end of processing.
        let BatchScratch {
            leases: held_leases,
            txns: committed_txns,
            writes: write_vec,
            accepted,
            signals,
            replies,
        } = scratch;
        // Only physical writes belong in this set. Lock-only validation keys
        // must not poison later independent writers, while a lock key is still
        // checked against writes that were serialized before it in this batch.
        let mut batch_written = KeySet::default();
        let validation_span = stage::enter(Stage::Validation);

        for (req, txn_id) in batch.drain(..) {
            bump(&CM_VALIDATIONS, 1);
            let writes = Arc::new(req.writes);
            let written = writes
                .iter()
                .flat_map(|(partition, ops)| ops.iter().map(|(key, _)| (*partition, &key[..])));
            let has_write_conflict = !(self.committed_writers.is_empty()
                && batch_written.is_empty())
                && written.clone().any(|key| {
                    key_has_conflict(
                        &self.committed_writers,
                        &batch_written,
                        req.snapshot_seq,
                        &key,
                    )
                });
            let checked_at = req
                .lease
                .as_ref()
                .map_or(req.snapshot_seq, |lease| lease.seq.min(req.snapshot_seq));
            let has_lock_conflict = req.conflict_keys.iter().any(|key| {
                key.0 != SIGNAL_PUBLISH
                    && key_has_conflict(&self.committed_writers, &batch_written, checked_at, key)
            });
            let lock_blocked = has_write_conflict
                || has_lock_conflict
                || self
                    .locks
                    .as_ref()
                    .is_some_and(|locks| !locks.pin_for_commit(txn_id, &writes));
            if lock_blocked {
                drop(req.lease);
                if let Some(locks) = &self.locks {
                    locks.release_all(txn_id);
                }
                let _ = req.reply.send(Err(DbError::SerializationConflict));
                continue;
            }

            let signalled = req
                .conflict_keys
                .iter()
                .filter(|key| key.0 == SIGNAL_PUBLISH);
            signals.extend(signalled.cloned());
            if batch_len > 1 {
                batch_written.extend(written.map(|(partition, key)| {
                    bump(&CM_PAYLOAD_BYTES_CLONED, key.len() as u64);
                    (partition, Arc::from(key))
                }));
            }
            write_vec.push(writes);
            held_leases.push(req.lease);
            committed_txns.push(txn_id);
            accepted.push((req.reply, req.completion));
        }

        drop(validation_span);
        if accepted.is_empty() {
            held_leases.clear();
            return;
        }

        #[cfg(not(target_arch = "wasm32"))]
        bump(
            &CM_VALIDATION_NANOS,
            validation_start
                .map(|s| s.elapsed().as_nanos() as u64)
                .unwrap_or(0),
        );
        #[cfg(target_arch = "wasm32")]
        let _ = validation_start;
        let merged = merge_writes(write_vec);
        #[cfg(not(target_arch = "wasm32"))]
        let apply_start = Some(std::time::Instant::now());
        bump(&CM_APPLIES, 1);
        // Durable application can wait on disk. Pin the preceding physical
        // snapshot under the gate before releasing it, so readers can still
        // capture the old catalog and data while the write is in flight.
        #[cfg(not(target_arch = "wasm32"))]
        let publication_start = Some(std::time::Instant::now());
        let outcome = (|| -> Result<u64, DbError> {
            let mut guard = Some(self.publication.write().unwrap_or_else(|e| e.into_inner()));
            if guard.as_ref().unwrap().failed {
                return Err(DbError::CommitOutcomeUnknown {
                    batch_id: None,
                    detail: "publication failed during commit".into(),
                });
            }
            let detached = self.kv.ordinary_commit_durable()
                && guard
                    .as_ref()
                    .unwrap()
                    .contention
                    .swap(false, Ordering::Relaxed);
            if detached {
                guard.as_mut().unwrap().applying_snapshot = Some(self.kv.snapshot()?);
                drop(guard.take());
            }
            let _publication = stage::enter(Stage::Publication);
            let apply = || {
                let _apply = stage::enter(Stage::Apply);
                self.kv.apply_batch(&merged)
            };
            // A panic after physical application leaves the outcome unknown.
            // Fence future captures rather than expose an unpublished store.
            let applied = std::panic::catch_unwind(std::panic::AssertUnwindSafe(apply));
            let mut guard = guard
                .unwrap_or_else(|| self.publication.write().unwrap_or_else(|e| e.into_inner()));
            let applied = match applied {
                Ok(result) => result,
                Err(_) => {
                    guard.failed = true;
                    guard.applying_snapshot = None;
                    return Err(DbError::CommitOutcomeUnknown {
                        batch_id: None,
                        detail: "storage application panicked".into(),
                    });
                }
            };
            let result = match applied {
                Ok(()) => {
                    bump(&CM_PUBLICATIONS, 1);
                    // Completions publish derived state in the same cut as
                    // the sequence: a begin_with capture either precedes the
                    // whole publication or observes all of it.
                    let _completion = stage::enter(Stage::Completion);
                    let completed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        for (_, completion) in accepted.iter_mut() {
                            if let Some(completion) = completion.take() {
                                completion();
                            }
                        }
                    }));
                    if completed.is_err() {
                        guard.failed = true;
                        guard.applying_snapshot = None;
                        return Err(DbError::CommitOutcomeUnknown {
                            batch_id: None,
                            detail: "publication completion panicked".into(),
                        });
                    }
                    guard.seq += 1;
                    let new_seq = guard.seq;
                    self.current_seq.store(new_seq, Ordering::Release);
                    Ok(new_seq)
                }
                Err(error) => {
                    if matches!(error, DbError::CommitOutcomeUnknown { .. }) {
                        guard.failed = true;
                    }
                    Err(error)
                }
            };
            guard.applying_snapshot = None;
            result
        })();
        match outcome {
            Ok(new_seq) => {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    bump(
                        &CM_APPLY_NANOS,
                        apply_start
                            .map(|s| s.elapsed().as_nanos() as u64)
                            .unwrap_or(0),
                    );
                    bump(
                        &CM_PUBLICATION_NANOS,
                        publication_start
                            .map(|s| s.elapsed().as_nanos() as u64)
                            .unwrap_or(0),
                    );
                }
                replies.extend(accepted.drain(..).map(|(reply, _)| reply));
                // The batch's own leases are released first: they ask nothing
                // about the batch itself.
                held_leases.clear();
                let cutoff = self.conflict_cutoff();
                // Only actual writes become committed versions. Lock-only keys
                // validate against committed writes but never create a
                // version, and nobody asks about a version no open
                // transaction is older than.
                if cutoff < new_seq {
                    let mut keys = std::mem::take(signals);
                    if let Some(locks) = &self.locks {
                        for (_, signal) in &keys {
                            locks.publish_signal(signal, new_seq);
                        }
                    }
                    for (partition, ops) in merged.iter() {
                        keys.extend(ops.iter().map(|(key, _)| {
                            bump(&CM_PAYLOAD_BYTES_CLONED, key.len() as u64);
                            (*partition, Arc::from(&key[..]))
                        }));
                    }
                    for key in &keys {
                        self.committed_writers.insert(key.clone(), new_seq);
                    }
                    bump(&CM_HISTORY_KEYS_RETAINED, keys.len() as u64);
                    self.write_history.push_back((new_seq, keys));
                }
                // Release row locks before waking callers or sweeping history
                // so `commit()` returns with the lease and locks already released.
                let unlock_span = stage::enter(Stage::Unlock);
                if let Some(locks) = &self.locks {
                    for txn_id in committed_txns.drain(..) {
                        locks.release_all(txn_id);
                    }
                }
                committed_txns.clear();
                drop(unlock_span);
                self.gc_conflict_history(cutoff);
                for reply in replies.drain(..) {
                    bump(&CM_REPLIES, 1);
                    let _ = reply.send(Ok(new_seq));
                }
            }
            Err(error) => {
                // Preserve the structured outcome for every accepted member:
                // a rejected conflict stays a conflict and an uncertain
                // commit stays `CommitOutcomeUnknown` — stringifying here
                // would force adapters to parse display text. On an unknown
                // outcome no sequence is published and no writer history is
                // recorded: whether the batch applied is not decidable in
                // this process, so speculative state is forbidden.
                held_leases.clear();
                if let Some(locks) = &self.locks {
                    for txn_id in committed_txns.drain(..) {
                        locks.release_all(txn_id);
                    }
                }
                committed_txns.clear();
                for (reply, _) in accepted.drain(..) {
                    let _ = reply.send(Err(error.clone()));
                }
            }
        }
        write_vec.clear();
        signals.clear();
    }
}

/// Single background loop owning physical commits. Concurrent, non-conflicting
/// transactions are validated in order and then flushed as one physical batch.
pub fn run_commit_coordinator(
    kv: Arc<dyn OrderedKv>,
    rx: mpsc::Receiver<CommitRequest>,
    current_seq: Arc<AtomicU64>,
    publication: Arc<std::sync::RwLock<Publication>>,
    leases: SharedLeases,
) {
    let mut state = CoordinatorState::new(kv, current_seq, publication, leases);
    while let Ok(first) = rx.recv() {
        collect_batch(first, &rx, &mut state.incoming);
        state.process_incoming();
    }
}

/// Coordinator loop used by [`Storage`]. Shutdown is graceful: once signalled,
/// already queued requests are drained before the dedicated thread exits.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn run_commit_coordinator_with_shutdown(
    kv: Arc<dyn OrderedKv>,
    rx: mpsc::Receiver<CoordinatorMsg>,
    current_seq: Arc<AtomicU64>,
    publication: Arc<std::sync::RwLock<Publication>>,
    leases: SharedLeases,
    locks: SharedLockTable,
    shutdown: Arc<AtomicBool>,
) {
    let mut state = CoordinatorState::new(kv, current_seq, publication, leases).with_locks(locks);
    let mut shutdown_seen = false;
    loop {
        if shutdown_seen || shutdown.load(Ordering::Acquire) {
            // Drain any remaining queued requests without blocking.
            while let Ok(msg) = rx.try_recv() {
                if let CoordinatorMsg::Request(first, txn_id, queued) = msg {
                    drop(queued);
                    collect_msg_batch(first, txn_id, &rx, &mut shutdown_seen, &mut state.incoming);
                    state.process_incoming();
                }
            }
            break;
        }
        match rx.recv() {
            Ok(CoordinatorMsg::Request(first, txn_id, queued)) => {
                drop(queued);
                collect_msg_batch(first, txn_id, &rx, &mut shutdown_seen, &mut state.incoming);
                state.process_incoming();
            }
            Ok(CoordinatorMsg::Shutdown) => {
                shutdown_seen = true;
            }
            Err(_) => break,
        }
    }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
struct CoordinatorHandle {
    shutdown: Arc<AtomicBool>,
    wake_tx: mpsc::SyncSender<CoordinatorMsg>,
    join: std::thread::JoinHandle<()>,
}

impl CoordinatorHandle {
    /// Ask the coordinator to drain queued work and exit, then synchronously
    /// join its dedicated thread. Joining is what makes database close/drop
    /// deterministic enough for an immediate redb reopen.
    fn shutdown_and_join(self) -> Result<(), DbError> {
        self.shutdown.store(true, Ordering::Release);
        let _ = self.wake_tx.try_send(CoordinatorMsg::Shutdown);
        self.join
            .join()
            .map_err(|_| DbError::Storage("commit coordinator panicked".into()))
    }
}

/// How commits are serialized and applied (M2). `Group` is the threaded
/// group-commit coordinator used for redb and custom backends. `Inline` is
/// the serialized in-process coordinator for built-in memory storage: no
/// dedicated commit thread per database, serialized directly by a mutex.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
enum CommitStrategy {
    Group {
        commit_tx: mpsc::SyncSender<CoordinatorMsg>,
        coordinator: Mutex<Option<CoordinatorHandle>>,
    },
    Inline(Arc<InlineCommit>),
}

/// State for the inline memory coordinator. Validation, application and
/// publication run inside the synchronous state mutex.
struct InlineCommit {
    state: std::sync::Mutex<CoordinatorState>,
}

struct StorageInner {
    kv: Arc<dyn OrderedKv>,
    layout: Option<crate::StorageLayout>,
    strategy: CommitStrategy,
    current_seq: Arc<AtomicU64>,
    publication: Arc<std::sync::RwLock<Publication>>,
    /// Absent for memory and relaxed storage, which never detach application.
    read_contention: Option<Arc<AtomicBool>>,
    leases: SharedLeases,
    locks: SharedLockTable,
    next_txn_id: AtomicU64,
    /// Session-duration table-lock owners are distinct from transaction ids so
    /// `LOCK TABLES` survives statements that commit and roll back.
    next_session_lock_owner: AtomicU64,
}

impl StorageInner {
    fn publication_read(&self) -> std::sync::RwLockReadGuard<'_, Publication> {
        let Some(contention) = &self.read_contention else {
            return self.publication.read().unwrap_or_else(|e| e.into_inner());
        };
        let guard = match self.publication.try_read() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                contention.store(true, Ordering::Relaxed);
                self.publication.read().unwrap_or_else(|e| e.into_inner())
            }
        };
        // A reader overlapping detached I/O renews the next batch. Avoid a
        // write to the shared cache line once another reader has signaled.
        if guard.applying_snapshot.is_some() && !contention.load(Ordering::Relaxed) {
            contention.store(true, Ordering::Relaxed);
        }
        guard
    }
}

fn read_contention(
    kv: &dyn OrderedKv,
    publication: &std::sync::RwLock<Publication>,
) -> Option<Arc<AtomicBool>> {
    kv.ordinary_commit_durable().then(|| {
        Arc::clone(
            &publication
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .contention,
        )
    })
}

impl Drop for StorageInner {
    fn drop(&mut self) {
        if let CommitStrategy::Group { coordinator, .. } = &self.strategy
            && let Some(handle) = coordinator.lock().unwrap_or_else(|e| e.into_inner()).take()
        {
            let _ = handle.shutdown_and_join();
        }
        let _ = self.kv.close();
    }
}

/// Commit pipeline cost counters (P1.2). Each stage counts events and
/// nanoseconds so instrumented runs can attribute cost to enqueue, dequeue,
/// validation, grouping, apply, publication and reply delivery without
/// external tracing. All counters are process-wide atomics; read deltas
/// around measured sections and compare against a clean build only for
/// absolute overhead, never for attribution ratios.
#[derive(Debug, Default, Clone, Copy)]
pub struct CommitMetrics {
    pub enqueued: u64,
    pub dequeued: u64,
    pub validations: u64,
    pub validation_nanos: u64,
    pub batches: u64,
    pub batch_transactions: u64,
    pub applies: u64,
    pub apply_nanos: u64,
    pub publications: u64,
    pub publication_nanos: u64,
    pub replies: u64,
    pub payload_bytes_cloned: u64,
    pub history_keys_retained: u64,
}

macro_rules! commit_counter {
    ($name:ident) => {
        static $name: AtomicU64 = AtomicU64::new(0);
    };
}

commit_counter!(CM_ENQUEUED);
commit_counter!(CM_DEQUEUED);
commit_counter!(CM_VALIDATIONS);
commit_counter!(CM_VALIDATION_NANOS);
commit_counter!(CM_BATCHES);
commit_counter!(CM_BATCH_TRANSACTIONS);
commit_counter!(CM_APPLIES);
commit_counter!(CM_APPLY_NANOS);
commit_counter!(CM_PUBLICATIONS);
commit_counter!(CM_PUBLICATION_NANOS);
commit_counter!(CM_REPLIES);
commit_counter!(CM_PAYLOAD_BYTES_CLONED);
commit_counter!(CM_HISTORY_KEYS_RETAINED);

fn bump(counter: &AtomicU64, amount: u64) {
    counter.fetch_add(amount, Ordering::Relaxed);
}

/// Reset all commit pipeline counters.
pub fn reset_commit_metrics() {
    for counter in [
        &CM_ENQUEUED,
        &CM_DEQUEUED,
        &CM_VALIDATIONS,
        &CM_VALIDATION_NANOS,
        &CM_BATCHES,
        &CM_BATCH_TRANSACTIONS,
        &CM_APPLIES,
        &CM_APPLY_NANOS,
        &CM_PUBLICATIONS,
        &CM_PUBLICATION_NANOS,
        &CM_REPLIES,
        &CM_PAYLOAD_BYTES_CLONED,
        &CM_HISTORY_KEYS_RETAINED,
    ] {
        counter.store(0, Ordering::Relaxed);
    }
}

/// Snapshot the commit pipeline counters.
pub fn commit_metrics() -> CommitMetrics {
    CommitMetrics {
        enqueued: CM_ENQUEUED.load(Ordering::Relaxed),
        dequeued: CM_DEQUEUED.load(Ordering::Relaxed),
        validations: CM_VALIDATIONS.load(Ordering::Relaxed),
        validation_nanos: CM_VALIDATION_NANOS.load(Ordering::Relaxed),
        batches: CM_BATCHES.load(Ordering::Relaxed),
        batch_transactions: CM_BATCH_TRANSACTIONS.load(Ordering::Relaxed),
        applies: CM_APPLIES.load(Ordering::Relaxed),
        apply_nanos: CM_APPLY_NANOS.load(Ordering::Relaxed),
        publications: CM_PUBLICATIONS.load(Ordering::Relaxed),
        publication_nanos: CM_PUBLICATION_NANOS.load(Ordering::Relaxed),
        replies: CM_REPLIES.load(Ordering::Relaxed),
        payload_bytes_cloned: CM_PAYLOAD_BYTES_CLONED.load(Ordering::Relaxed),
        history_keys_retained: CM_HISTORY_KEYS_RETAINED.load(Ordering::Relaxed),
    }
}

/// Process-wide count of commit coordinator threads currently running. This
/// is a lifecycle diagnostic: fixture tests use it to prove that dropping a
/// database joins its coordinator instead of leaking one thread per child.
static LIVE_COORDINATORS: AtomicU64 = AtomicU64::new(0);

/// Number of commit coordinator threads currently alive in this process.
pub fn live_commit_coordinators() -> u64 {
    LIVE_COORDINATORS.load(Ordering::Acquire)
}

/// Shared storage owner. Clones share the same backend, sequence counter,
/// coordinator thread, and commit coordinator channel.
#[derive(Clone)]
pub struct Storage {
    inner: Arc<StorageInner>,
}

/// Shared empty overlay buffer reused across read transactions and views
/// so starting a read query never allocates a fresh `Arc<BTreeMap<..>>`.
fn empty_write_buf() -> &'static Arc<PartitionWriteOverlay> {
    static EMPTY: std::sync::OnceLock<Arc<PartitionWriteOverlay>> = std::sync::OnceLock::new();
    EMPTY.get_or_init(|| Arc::new(BTreeMap::new()))
}

impl Storage {
    /// Expensive backend-level tree statistics. Shared KV tree pages cannot be
    /// attributed to individual SQL tables or indexes.
    pub fn physical_usage(&self) -> Result<Option<crate::PhysicalUsage>, DbError> {
        self.inner.kv.physical_usage()
    }

    /// Create storage around an ordered KV backend. A small dedicated thread
    /// runs the coordinator, so constructors are safe both inside and outside
    /// an application Tokio runtime.
    pub fn new(kv: Arc<dyn OrderedKv>) -> Result<Self, DbError> {
        Self::new_with_layout(kv, None)
    }

    fn new_with_layout(
        kv: Arc<dyn OrderedKv>,
        layout: Option<crate::StorageLayout>,
    ) -> Result<Self, DbError> {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = layout;
            Ok(Self::inline_memory(kv))
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let (tx, rx) = mpsc::sync_channel(1024);
            let shutdown = Arc::new(AtomicBool::new(false));
            let current_seq = Arc::new(AtomicU64::new(0));
            let publication = Arc::new(std::sync::RwLock::new(Publication::default()));
            let leases: SharedLeases = Arc::new(std::sync::Mutex::new(LeaseRegistry::default()));
            let locks: SharedLockTable = Arc::new(LockTable::default());
            let coordinator_kv = kv.clone();
            let coordinator_seq = current_seq.clone();
            let coordinator_publication = publication.clone();
            let coordinator_leases = leases.clone();
            let coordinator_locks = locks.clone();
            let coordinator_shutdown = shutdown.clone();
            LIVE_COORDINATORS.fetch_add(1, Ordering::AcqRel);
            let join = std::thread::Builder::new()
                .name("trixdb-commit-coordinator".into())
                .spawn(move || {
                    struct DecrementOnDrop;
                    impl Drop for DecrementOnDrop {
                        fn drop(&mut self) {
                            LIVE_COORDINATORS.fetch_sub(1, Ordering::AcqRel);
                        }
                    }
                    let _guard = DecrementOnDrop;
                    run_commit_coordinator_with_shutdown(
                        coordinator_kv,
                        rx,
                        coordinator_seq,
                        coordinator_publication,
                        coordinator_leases,
                        coordinator_locks,
                        coordinator_shutdown,
                    );
                })
                .map_err(|e| {
                    LIVE_COORDINATORS.fetch_sub(1, Ordering::AcqRel);
                    DbError::Storage(format!("could not spawn commit coordinator: {e}"))
                })?;
            let read_contention = read_contention(kv.as_ref(), &publication);
            Ok(Self {
                inner: Arc::new(StorageInner {
                    kv,
                    layout,
                    strategy: CommitStrategy::Group {
                        commit_tx: tx.clone(),
                        coordinator: Mutex::new(Some(CoordinatorHandle {
                            shutdown,
                            wake_tx: tx,
                            join,
                        })),
                    },
                    current_seq,
                    publication,
                    read_contention,
                    leases,
                    locks,
                    next_txn_id: AtomicU64::new(1),
                    next_session_lock_owner: AtomicU64::new(1 << 63),
                }),
            })
        }
    }

    /// Storage around a built-in memory backend with the serialized inline
    /// coordinator (M2): no dedicated commit thread, no channel machinery.
    fn inline_memory(kv: Arc<dyn OrderedKv>) -> Self {
        let current_seq = Arc::new(AtomicU64::new(0));
        let publication = Arc::new(std::sync::RwLock::new(Publication::default()));
        let leases: SharedLeases = Arc::new(std::sync::Mutex::new(LeaseRegistry::default()));
        let locks: SharedLockTable = Arc::new(LockTable::default());
        let read_contention = read_contention(kv.as_ref(), &publication);
        let state = CoordinatorState::new(
            kv.clone(),
            current_seq.clone(),
            publication.clone(),
            leases.clone(),
        )
        .with_locks(locks.clone());
        Self {
            inner: Arc::new(StorageInner {
                kv,
                layout: None,
                strategy: CommitStrategy::Inline(Arc::new(InlineCommit {
                    state: std::sync::Mutex::new(state),
                })),
                current_seq,
                publication,
                read_contention,
                leases,
                locks,
                next_txn_id: AtomicU64::new(1),
                next_session_lock_owner: AtomicU64::new(1 << 63),
            }),
        }
    }

    pub fn in_memory() -> Result<Self, DbError> {
        Ok(Self::inline_memory(Arc::new(
            crate::kv::InMemoryKv::default(),
        )))
    }

    /// Capture a frozen committed image of an in-memory backend. Returns the
    /// backend's `Unsupported` error for persistent or custom backends.
    pub fn memory_image(&self) -> Result<crate::kv::MemoryImage, DbError> {
        self.inner.kv.memory_image()
    }

    #[cfg(feature = "redb")]
    pub fn redb(path: impl AsRef<std::path::Path>) -> Result<Self, DbError> {
        Self::redb_with_durability(path, crate::RedbDurability::Immediate)
    }

    /// Open persistent storage with an explicitly selected layout. The
    /// persisted marker and layout id must match; the default [`Storage::redb`]
    /// remains explicit file-per-partition compatibility.
    #[cfg(feature = "redb")]
    pub fn redb_with_layout(
        path: impl AsRef<std::path::Path>,
        layout: crate::StorageLayout,
    ) -> Result<Self, DbError> {
        let kv = crate::layout_migration::open_persistent_layout(path, layout)?;
        Self::new_with_layout(kv, Some(layout))
    }

    /// Explicit layout selection with an ordinary-commit durability mode.
    #[cfg(feature = "redb")]
    pub fn redb_with_layout_and_durability(
        path: impl AsRef<std::path::Path>,
        layout: crate::StorageLayout,
        durability: crate::RedbDurability,
    ) -> Result<Self, DbError> {
        let kv = crate::layout_migration::open_persistent_layout_with_durability(
            path, layout, durability,
        )?;
        Self::new_with_layout(kv, Some(layout))
    }

    /// Open persistent redb storage with an explicit ordinary-commit
    /// durability mode. Multi-file atomic commits remain immediately durable;
    /// see [`crate::RedbDurability`] for the exact relaxed-durability contract.
    #[cfg(feature = "redb")]
    pub fn redb_with_durability(
        path: impl AsRef<std::path::Path>,
        durability: crate::RedbDurability,
    ) -> Result<Self, DbError> {
        Self::redb_with_layout_and_durability(
            path,
            crate::StorageLayout::FilePerPartition,
            durability,
        )
    }

    /// Open an existing persistent store in its recorded layout, or create a
    /// new store in the default layout when `path` is missing or empty.
    /// `layout: Some(layout)` requires the existing store to match exactly.
    #[cfg(feature = "redb")]
    pub fn open_persistent(
        path: impl AsRef<std::path::Path>,
        layout: Option<crate::StorageLayout>,
        durability: crate::RedbDurability,
    ) -> Result<(Self, crate::StorageLayout), DbError> {
        let (kv, actual) = match layout {
            Some(layout) => (
                crate::layout_migration::open_persistent_layout_with_durability(
                    path, layout, durability,
                )?,
                layout,
            ),
            None => crate::layout_migration::open_persistent_with_default(
                path,
                crate::DEFAULT_PERSISTENT_LAYOUT,
                durability,
            )?,
        };
        let storage = Self::new_with_layout(kv, Some(actual))?;
        Ok((storage, actual))
    }

    /// Layout selected for persistent storage, or `None` for memory/custom
    /// backends without a recorded on-disk layout.
    pub fn layout(&self) -> Option<crate::StorageLayout> {
        self.inner.layout
    }

    pub fn kv(&self) -> Arc<dyn OrderedKv> {
        self.inner.kv.clone()
    }

    pub fn current_seq(&self) -> u64 {
        self.inner.current_seq.load(Ordering::Acquire)
    }

    /// Live writer-lease count across the whole registry (E5 resource
    /// counting). Every open transaction pins exactly one lease; the count
    /// returns to zero only when every transaction has committed, rolled
    /// back or been dropped. Introspection for leak detection — never a
    /// correctness input.
    pub fn live_writer_leases(&self) -> usize {
        self.inner
            .leases
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .leases
            .values()
            .sum()
    }

    /// Long-form alias for [`Storage::current_seq`].
    pub fn current_sequence(&self) -> u64 {
        self.current_seq()
    }

    /// Allocate a lock-table owner id for session-duration table locks.
    pub fn new_session_lock_owner(&self) -> TxnId {
        self.inner
            .next_session_lock_owner
            .fetch_add(1, Ordering::Relaxed)
    }

    /// Acquire a session-duration relation lock. These locks are held under a
    /// session owner id, independent of any transaction that commits while
    /// `LOCK TABLES` remains active.
    pub fn lock_relation_owner(
        &self,
        owner: TxnId,
        table: u32,
        mode: LockMode,
        wait: LockWait,
        cancel: &Cancel,
    ) -> Result<bool, DbError> {
        self.inner
            .locks
            .acquire(owner, relation_lock_key(table), mode, wait, cancel, None)
            .map(|(acquired, _)| acquired)
    }

    /// Release one relation lock held by `owner`.
    pub fn unlock_relation_owner(&self, owner: TxnId, table: u32) {
        self.inner
            .locks
            .restore(owner, &relation_lock_key(table), None);
    }

    /// Release every lock held by `owner`.
    pub fn release_lock_owner(&self, owner: TxnId) {
        self.inner.locks.release_all(owner);
    }

    /// Whether any explicit exclusive relation lock is currently held.
    pub fn has_exclusive_relation_locks(&self) -> bool {
        self.inner.locks.has_exclusive_relations()
    }

    /// Wait until no other transaction or session holds an explicit exclusive
    /// relation lock on `table`.
    pub fn wait_relation_readable(
        &self,
        table: u32,
        skip_owners: &[TxnId],
        wait: LockWait,
        cancel: &Cancel,
    ) -> Result<(), DbError> {
        self.inner
            .locks
            .wait_readable(table, skip_owners, wait, cancel)
    }

    pub fn begin(&self) -> Result<Transaction, DbError> {
        let (txn, ()) = self.begin_with(|| ())?;
        Ok(txn)
    }

    /// Capture a consistent read-only snapshot plus caller state under the
    /// publication read gate without creating a `Transaction` or registering a
    /// `WriterLease`.
    pub fn read_snapshot_with<T>(
        &self,
        capture: impl FnOnce() -> T,
    ) -> Result<(u64, Arc<dyn KvSnapshot>, T), DbError> {
        let guard = {
            let _wait = stage::enter(Stage::ReadGateWait);
            self.inner.publication_read()
        };
        let snapshot_seq = guard.seq;
        let captured = {
            let _pin = stage::enter(Stage::CatalogPin);
            capture()
        };
        let partitions = stage::enter(Stage::PartitionSnapshot);
        let snapshot = match guard.snapshot(self.inner.kv.as_ref()) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                drop(guard);
                return Err(error);
            }
        };
        drop(partitions);
        drop(guard);
        Ok((snapshot_seq, snapshot, captured))
    }

    /// Begin a transaction while capturing caller-chosen state inside the
    /// same publication critical section (C3). The closure runs synchronously
    /// under the publication read gate — it must be cheap, infallible and
    /// free of I/O — so whatever it captures (for SQL: the immutable catalog
    /// state) is one consistent cut with the transaction's snapshot sequence.
    /// No nested begin is possible because the closure receives nothing.
    pub fn begin_with<T>(&self, capture: impl FnOnce() -> T) -> Result<(Transaction, T), DbError> {
        // One consistent capture under the publication read gate (E1): the
        // published sequence, the caller's captured state (catalog pin and
        // destructive generation for SQL), the physical snapshot and the
        // writer lease registration all happen inside the same critical
        // section. Because the coordinator applies physical writes inside
        // the write section, no commit can partially interleave with this
        // capture — the returned triple is one logical cut. The lease
        // registers before the gate releases, so conflict history needed to
        // validate this transaction can never be reclaimed before the lease
        // exists. The lease registry is a leaf lock: registration here never
        // reenters the gate.
        let guard = {
            let _wait = stage::enter(Stage::ReadGateWait);
            self.inner.publication_read()
        };
        let snapshot_seq = guard.seq;
        let captured = {
            let _pin = stage::enter(Stage::CatalogPin);
            capture()
        };
        let partitions = stage::enter(Stage::PartitionSnapshot);
        let snapshot = match guard.snapshot(self.inner.kv.as_ref()) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                drop(guard);
                return Err(error);
            }
        };
        drop(partitions);
        let lease = WriterLease::register_locked(snapshot_seq, &self.inner.leases);
        drop(guard);
        let txn_id = self.inner.next_txn_id.fetch_add(1, Ordering::Relaxed);
        Ok((
            Transaction {
                txn_id,
                ctx: TxnContext {
                    snapshot_seq,
                    snapshot: Some(snapshot),
                    write_buf: Arc::clone(empty_write_buf()),
                    conflict_keys: Vec::new(),
                    savepoints: Vec::new(),
                    lock_log: Vec::new(),
                    relations: Vec::new(),
                    overtaken: false,
                },
                branch_base: None,
                branch_dirty: false,
                spare_undo: UndoLog::default(),
                submit: match &self.inner.strategy {
                    CommitStrategy::Group { commit_tx, .. } => {
                        CommitSubmit::Group(commit_tx.clone())
                    }
                    CommitStrategy::Inline(inline) => CommitSubmit::Inline(inline.clone()),
                },
                lease: Some(lease),
                lock_table: self.inner.locks.clone(),
                finished: false,
                suppress_statement_undo: false,
                cancel: Cancel::never(),
                lock_wait: DEFAULT_LOCK_WAIT,
                session_lock_owner: None,
            },
            captured,
        ))
    }

    /// Read the committed value of a single key at the latest published snapshot.
    /// Sequence number of the latest published commit.
    pub fn committed_seq(&self) -> u64 {
        self.inner
            .publication
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .seq
    }

    pub fn committed_get(
        &self,
        partition: PartitionId,
        key: &[u8],
    ) -> Result<(u64, Option<Vec<u8>>), DbError> {
        let guard = self.inner.publication_read();
        let seq = guard.seq;
        let snap = guard.snapshot(self.inner.kv.as_ref())?;
        drop(guard);
        Ok((seq, snap.get(partition, key)?))
    }

    /// Ensure a partition exists. Concurrent creation is synchronized by the
    /// backend implementation.
    pub fn ensure_partition(&self, partition: PartitionId) -> Result<(), DbError> {
        self.inner.kv.ensure_partition(partition)
    }

    /// Whether an ordinary successful commit on this backend is crash-durable.
    /// Memory and relaxed redb modes return false. This is the value a commit
    /// receipt reports; it is not a constant.
    pub fn ordinary_commits_durable(&self) -> bool {
        self.inner.kv.ordinary_commit_durable()
    }

    /// Whether both handles own the same underlying committed store. Copy
    /// upgrade refuses a source and destination that alias one store.
    pub fn same_storage(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner) || Arc::ptr_eq(&self.inner.kv, &other.inner.kv)
    }

    /// Physical partitions that hold committed data, including partition zero.
    pub fn live_partition_ids(&self) -> Result<Vec<PartitionId>, DbError> {
        self.inner.kv.live_partition_ids()
    }

    /// Physical partitions recorded as dropped tombstones.
    pub fn dropped_partition_ids(&self) -> Result<Vec<PartitionId>, DbError> {
        self.inner.kv.dropped_partition_ids()
    }

    pub fn mark_partition_dropped(&self, partition: PartitionId) -> Result<(), DbError> {
        self.inner.kv.mark_partition_dropped(partition)
    }

    /// Flush backend-level volatile committed state. This is meaningful for
    /// redb's explicit volatile durability mode and is a no-op otherwise.
    pub fn sync(&self) -> Result<(), DbError> {
        self.inner.kv.sync()
    }

    /// Gracefully stop and join the commit coordinator, then close persistent
    /// backend handles. This is idempotent; after it returns an immediate
    /// redb reopen is deterministic once callers have dropped old snapshots.
    pub fn close(&self) -> Result<(), DbError> {
        let shutdown_result = match &self.inner.strategy {
            CommitStrategy::Group { coordinator, .. } => {
                let handle = coordinator.lock().unwrap_or_else(|e| e.into_inner()).take();
                match handle {
                    Some(handle) => handle.shutdown_and_join(),
                    None => Ok(()),
                }
            }
            // Inline commits run on caller tasks: nothing to drain or join.
            CommitStrategy::Inline(_) => Ok(()),
        };
        let close_result = self.inner.kv.close();
        shutdown_result?;
        close_result
    }
}

impl crate::kv::MemoryImage {
    /// Open an independent in-memory storage whose initial committed contents
    /// are this image. The child owns a fresh commit coordinator, sequence
    /// counter and partition-directory lock. Partition maps are shared
    /// copy-on-write, so neither parent nor sibling writes can ever become
    /// visible in the child.
    pub fn open_storage(&self) -> Result<Storage, DbError> {
        // Memory children deliberately use the inline coordinator: a fixture
        // child must not cost one dedicated commit thread each (M2.4).
        Ok(Storage::inline_memory(Arc::new(self.open_kv())))
    }
}

/// One session transaction. Reads merge the immutable snapshot with this
/// transaction's private write buffer, giving read-your-own-writes behavior
/// without blocking other sessions.
/// How a transaction hands its commit to the storage engine (M2). Group
/// routes through the coordinator channel; inline serializes on the shared
/// admission mutex and applies inside the caller's task for small batches.
#[derive(Clone)]
enum CommitSubmit {
    Group(mpsc::SyncSender<CoordinatorMsg>),
    Inline(Arc<InlineCommit>),
}

/// Handle used by pull-based executors (such as `FOR UPDATE`) to acquire row
/// locks directly in the active transaction's lock table before handing the
/// recorded undo log back to [`Transaction::adopt_locks`].
type LockUndoLog = Vec<(ConflictKey, Option<LockMode>)>;

#[derive(Clone)]
pub struct TxnLockHandle {
    txn_id: TxnId,
    lock_table: SharedLockTable,
    acquired: Arc<Mutex<LockUndoLog>>,
    cancel: Cancel,
    /// Locks held by this transaction's session (`LOCK TABLES`) do not block
    /// its own statements.
    session_lock_owner: Option<TxnId>,
}

impl TxnLockHandle {
    pub fn txn_id(&self) -> TxnId {
        self.txn_id
    }

    pub fn lock_key(
        &self,
        key: ConflictKey,
        mode: LockMode,
        wait: LockWait,
    ) -> Result<bool, DbError> {
        let (acquired, prev) = self.lock_table.acquire(
            self.txn_id,
            key.clone(),
            mode,
            wait,
            &self.cancel,
            self.session_lock_owner,
        )?;
        if let Some(prev_mode) = prev {
            self.acquired
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((key, prev_mode));
        }
        Ok(acquired)
    }

    /// Acquire an interval (gap/next-key) lock over encoded row keys.
    pub fn lock_range(
        &self,
        partition: PartitionId,
        start: &[u8],
        end: &[u8],
        mode: LockMode,
        wait: LockWait,
    ) -> Result<bool, DbError> {
        let key = range_lock_key(partition, start, end);
        let (acquired, prev) = self.lock_table.acquire_range(
            self.txn_id,
            partition,
            start,
            end,
            mode,
            wait,
            &self.cancel,
            self.session_lock_owner,
        )?;
        if let Some(prev_mode) = prev {
            self.acquired
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((key, prev_mode));
        }
        Ok(acquired)
    }

    /// Undo locks acquired through this handle (used when an execution fails
    /// before reaching [`Transaction::adopt_locks`]).
    pub fn rollback_acquired(&self) {
        let mut guard = self.acquired.lock().unwrap_or_else(|e| e.into_inner());
        while let Some((key, prev)) = guard.pop() {
            self.lock_table.restore(self.txn_id, &key, prev);
        }
    }
}

pub struct Transaction {
    txn_id: TxnId,
    ctx: TxnContext,
    /// The write overlay a branch started from, so only keys the branch
    /// changed are replayed into the owner.
    branch_base: Option<Arc<PartitionWriteOverlay>>,
    /// Whether a branch has written since it was forked.
    branch_dirty: bool,
    /// The undo tables of the last statement frame that ended without a
    /// parent, emptied, for the next statement frame.
    spare_undo: UndoLog,
    submit: CommitSubmit,
    lease: Option<WriterLease>,
    lock_table: SharedLockTable,
    finished: bool,
    suppress_statement_undo: bool,
    /// Ends a lock wait of the statement running in this transaction.
    cancel: Cancel,
    lock_wait: std::time::Duration,
    /// Session table-lock owner whose relation locks this transaction shares.
    session_lock_owner: Option<TxnId>,
}

impl Transaction {
    pub fn txn_id(&self) -> TxnId {
        self.txn_id
    }

    pub fn set_session_lock_owner(&mut self, owner: Option<TxnId>) {
        self.session_lock_owner = owner;
    }

    /// Suppress recording per-key undo entries in statement savepoints for
    /// callers that guarantee whole-transaction rollback on failure (e.g.
    /// fresh autocommit non-READ-COMMITTED batches).
    pub fn set_suppress_statement_undo(&mut self, suppress: bool) {
        self.suppress_statement_undo = suppress;
    }

    /// Fork a write overlay over this transaction's snapshot and committed
    /// work, for nested work that cannot borrow the owning transaction mutably
    /// (a stored function called from a query). The branch keeps the owner's
    /// transaction identity, lock table and snapshot; its writes belong to the
    /// owner only when [`Self::merge_branch`] is called. Dropping it without a
    /// merge leaves the owner untouched.
    pub fn branch(&self) -> Transaction {
        Transaction {
            txn_id: self.txn_id,
            ctx: TxnContext {
                snapshot_seq: self.ctx.snapshot_seq,
                snapshot: self.ctx.snapshot.clone(),
                write_buf: Arc::clone(&self.ctx.write_buf),
                conflict_keys: Vec::new(),
                savepoints: Vec::new(),
                lock_log: Vec::new(),
                relations: Vec::new(),
                overtaken: false,
            },
            branch_base: Some(Arc::clone(&self.ctx.write_buf)),
            branch_dirty: false,
            spare_undo: UndoLog::default(),
            submit: self.submit.clone(),
            lease: None,
            lock_table: self.lock_table.clone(),
            session_lock_owner: self.session_lock_owner,
            // The owner releases the shared locks; the branch never commits.
            finished: true,
            suppress_statement_undo: false,
            cancel: self.cancel.clone(),
            lock_wait: self.lock_wait,
        }
    }

    /// Take back the writes, conflict keys and lock acquisitions of a branch
    /// without touching the owner transaction.
    pub fn discard(mut self) {
        for (key, prev) in self.ctx.lock_log.drain(..).rev() {
            self.lock_table.restore(self.txn_id, &key, prev);
        }
        self.ctx.conflict_keys.clear();
        self.ctx.savepoints.clear();
        self.ctx.write_buf = Arc::clone(empty_write_buf());
    }

    /// Apply everything `branch` changed to this transaction, recording it in
    /// the owner's current savepoint frame so statement undo still works.
    pub fn merge_branch(&mut self, mut branch: Transaction) -> Result<(), DbError> {
        if branch.txn_id != self.txn_id {
            return Err(DbError::Internal(
                "cannot merge a branch of another transaction".into(),
            ));
        }
        if branch.branch_dirty {
            let base = branch
                .branch_base
                .take()
                .unwrap_or_else(|| Arc::clone(&branch.ctx.write_buf));
            let branch_overlay = Arc::unwrap_or_clone(std::mem::take(&mut branch.ctx.write_buf));
            for (partition, ops) in branch_overlay {
                let base_part = base.get(&partition);
                for (key, op) in ops {
                    if base_part.and_then(|part| part.get(&key)) == Some(&op) {
                        continue;
                    }
                    match op {
                        WriteOp::Put(value) => self.put(partition, key, value),
                        WriteOp::Delete => self.delete(partition, key),
                    }
                }
            }
        }
        for key in std::mem::take(&mut branch.ctx.conflict_keys) {
            if !self.ctx.conflict_keys.contains(&key) {
                self.ctx.conflict_keys.push(key);
            }
        }
        self.ctx.lock_log.append(&mut branch.ctx.lock_log);
        if branch.ctx.overtaken {
            self.ctx.overtaken = true;
        }
        Ok(())
    }

    /// Zero-copy existence check through the overlay-then-snapshot resolution order.
    pub fn contains_key(&self, partition: PartitionId, key: &[u8]) -> Result<bool, DbError> {
        self.get_with(partition, key, &mut |_| Ok(()))
    }

    pub fn lock_handle(&self) -> TxnLockHandle {
        TxnLockHandle {
            txn_id: self.txn_id,
            lock_table: self.lock_table.clone(),
            acquired: Arc::new(Mutex::new(Vec::new())),
            cancel: self.cancel.clone(),
            session_lock_owner: self.session_lock_owner,
        }
    }

    /// Record locks acquired via [`TxnLockHandle`] in this transaction's
    /// savepoint/statement lock log so future savepoint/statement rollbacks
    /// undo them consistently.
    pub fn adopt_locks(&mut self, handle: &TxnLockHandle) {
        if handle.txn_id != self.txn_id {
            return;
        }
        let mut guard = handle.acquired.lock().unwrap_or_else(|e| e.into_inner());
        self.ctx.lock_log.append(&mut guard);
    }

    /// Point read directly from this transaction's base snapshot, bypassing the
    /// uncommitted write buffer.
    pub fn snapshot_raw_get(
        &self,
        partition: PartitionId,
        key: &[u8],
    ) -> Result<Option<Vec<u8>>, DbError> {
        self.ctx
            .snapshot
            .as_ref()
            .expect("transaction snapshot is present before commit")
            .get(partition, key)
    }

    /// Advance this transaction's read snapshot to the latest committed cut
    /// while keeping buffered writes, conflict keys, savepoints, and locks.
    pub fn refresh_snapshot_with<T>(
        &mut self,
        storage: &Storage,
        capture: impl FnOnce() -> T,
    ) -> Result<(u64, T), DbError> {
        let guard = storage.inner.publication_read();
        let new_seq = guard.seq;
        if guard.failed {
            return Err(DbError::CommitOutcomeUnknown {
                batch_id: None,
                detail: "publication failed during commit".into(),
            });
        }
        let captured = capture();
        // Nothing was published since the snapshot held was taken, so it is
        // already the committed state at this cut: a partition created since
        // is empty, and one is dropped only after a commit moved the cut.
        let new_snapshot = match &self.ctx.snapshot {
            Some(held) if self.ctx.snapshot_seq == new_seq => Arc::clone(held),
            _ => guard.snapshot(storage.inner.kv.as_ref())?,
        };
        // Checks already recorded (foreign keys, catalog) were made against an
        // older cut and must still be validated from there: the lease stays
        // at that cut, and commit reads it back.
        let checked_at = match &self.lease {
            Some(lease) if !self.ctx.conflict_keys.is_empty() => lease.seq,
            _ => new_seq,
        };
        let new_lease = WriterLease::register_locked(checked_at, &storage.inner.leases);
        drop(guard);
        self.ctx.snapshot_seq = new_seq;
        self.ctx.snapshot = Some(new_snapshot);
        self.lease = Some(new_lease);
        Ok((new_seq, captured))
    }

    /// Keys first written by the statement that owns `token`.
    pub fn statement_new_keys(&self, token: StatementFrameToken) -> Vec<ConflictKey> {
        self.ctx
            .savepoints
            .get(token.depth - 1)
            .map_or_else(Vec::new, |frame| {
                frame
                    .undo
                    .iter()
                    .flat_map(|(partition, undo)| {
                        undo.iter()
                            .filter(|(_, prior)| prior.is_none())
                            .map(|(key, _)| (*partition, Arc::clone(key)))
                    })
                    .collect()
            })
    }

    /// Whether a transaction that published `signal` committed after this
    /// one's snapshot. Ask while holding the lock that keeps new ones out.
    pub fn signalled(&self, signal: &[u8]) -> bool {
        self.lock_table
            .signal_published(signal)
            .is_some_and(|sequence| sequence > self.ctx.snapshot_seq)
    }

    /// Note that the running statement read something a concurrent commit has
    /// replaced, so it has to run again on a newer snapshot.
    pub fn mark_overtaken(&mut self) {
        self.ctx.overtaken = true;
    }

    /// Whether [`Transaction::mark_overtaken`] was called since the last call.
    pub fn take_overtaken(&mut self) -> bool {
        std::mem::take(&mut self.ctx.overtaken)
    }

    /// Acquire a row lock on `key` (`SIGNAL_PUBLISH` skipped).
    pub fn lock_key(
        &mut self,
        key: ConflictKey,
        mode: LockMode,
        wait: LockWait,
    ) -> Result<bool, DbError> {
        let (acquired, prev) = self.lock_table.acquire(
            self.txn_id,
            key.clone(),
            mode,
            wait,
            &self.cancel,
            self.session_lock_owner,
        )?;
        if let Some(prev_mode) = prev {
            self.ctx.lock_log.push((key, prev_mode));
        }
        Ok(acquired)
    }

    /// Lock every one of `keys` exclusively, waiting for each as `wait` says.
    pub fn lock_keys(&mut self, keys: &[ConflictKey], wait: LockWait) -> Result<(), DbError> {
        let log = &mut self.ctx.lock_log;
        let contended = self.lock_table.acquire_free(self.txn_id, keys, |key| {
            log.push((key.clone(), None));
        });
        for key in contended {
            self.lock_key(key.clone(), LockMode::Exclusive, wait)?;
        }
        Ok(())
    }

    /// Lock a whole relation. Writers of its rows hold
    /// [`LockMode::WriteIntent`], so an explicit table lock excludes them
    /// whether or not the table has rows.
    pub fn lock_relation(
        &mut self,
        id: u32,
        mode: LockMode,
        wait: LockWait,
    ) -> Result<bool, DbError> {
        if self.ctx.relations.iter().any(|(held, held_mode)| {
            *held == id && (*held_mode == mode || *held_mode == LockMode::Exclusive)
        }) {
            return Ok(true);
        }
        let key = relation_lock_key(id);
        let (acquired, prev) = self.lock_table.acquire(
            self.txn_id,
            key.clone(),
            mode,
            wait,
            &self.cancel,
            self.session_lock_owner,
        )?;
        if let Some(prev) = prev {
            // Holding a second kind of lock is held as an exclusive one.
            let held = if prev.is_some() {
                LockMode::Exclusive
            } else {
                mode
            };
            self.ctx.lock_log.push((key, prev));
            self.note_relation(id, Some(held));
        }
        Ok(acquired)
    }

    /// Announce a write to rows of `table`.
    pub fn intend_write(&mut self, table: u32) -> Result<(), DbError> {
        self.lock_relation(table, LockMode::WriteIntent, LockWait::Wait(self.lock_wait))
            .map(|_| ())
    }

    /// How long a lock request that names no wait of its own waits.
    pub fn lock_wait(&self) -> std::time::Duration {
        self.lock_wait
    }

    pub fn set_lock_wait(&mut self, wait: std::time::Duration) {
        self.lock_wait = wait;
    }

    /// The cancellation of the statement about to run, which also ends its
    /// lock waits.
    pub fn set_cancel(&mut self, cancel: Cancel) {
        self.cancel = cancel;
    }

    fn note_relation(&mut self, id: u32, mode: Option<LockMode>) {
        self.ctx.relations.retain(|(held, _)| *held != id);
        if let Some(mode) = mode {
            self.ctx.relations.push((id, mode));
        }
    }

    fn restore_locks_to(&mut self, len: usize) {
        while self.ctx.lock_log.len() > len {
            if let Some((key, prev)) = self.ctx.lock_log.pop() {
                self.lock_table.restore(self.txn_id, &key, prev);
                if let Some(id) = locked_relation(&key) {
                    self.note_relation(id, prev);
                }
            }
        }
    }

    /// Immutable access to the underlying transaction context for executors
    /// that need write-buffer/savepoint metadata.
    pub fn context(&self) -> &TxnContext {
        &self.ctx
    }

    /// Mutable context access. Prefer the `Transaction` methods so undo and
    /// conflict-key invariants are maintained.
    pub fn context_mut(&mut self) -> &mut TxnContext {
        &mut self.ctx
    }

    pub fn snapshot_seq(&self) -> u64 {
        self.ctx.snapshot_seq
    }

    pub fn is_empty(&self) -> bool {
        self.ctx.write_buf.is_empty()
    }

    pub fn get(&self, partition: PartitionId, key: &[u8]) -> Result<Option<Vec<u8>>, DbError> {
        merged_get(&self.ctx.snapshot, &self.ctx.write_buf, partition, key)
    }

    /// Visit every key visible in this transaction, overlay included.
    /// An empty write buffer walks the snapshot directly.
    pub fn for_each_key(
        &self,
        partition: PartitionId,
        visitor: &mut KvVisitor<'_>,
    ) -> Result<(), DbError> {
        let snapshot = self
            .ctx
            .snapshot
            .as_ref()
            .expect("transaction snapshot is present before commit");
        let overlay_empty = self
            .ctx
            .write_buf
            .get(&partition)
            .is_none_or(|part| part.is_empty());
        if overlay_empty {
            return snapshot.for_each(partition, visitor);
        }
        let Some(overlay) = self.ctx.write_buf.get(&partition) else {
            return snapshot.for_each(partition, visitor);
        };
        let mut buffered = overlay.iter().peekable();
        snapshot.for_each(partition, &mut |key, value| {
            while let Some((buffer_key, _)) = buffered.peek()
                && buffer_key.as_slice() < key
            {
                let (buffer_key, op) = buffered.next().expect("peeked entry");
                if let WriteOp::Put(updated) = op {
                    visitor(buffer_key, updated)?;
                }
            }
            if let Some((buffer_key, _)) = buffered.peek()
                && buffer_key.as_slice() == key
            {
                let (_, op) = buffered.next().expect("peeked entry");
                return match op {
                    WriteOp::Delete => Ok(()),
                    WriteOp::Put(updated) => visitor(key, updated),
                };
            }
            visitor(key, value)
        })?;
        for (key, op) in buffered {
            if let WriteOp::Put(value) = op {
                visitor(key, value)?;
            }
        }
        Ok(())
    }

    pub fn get_with(
        &self,
        partition: PartitionId,
        key: &[u8],
        f: &mut dyn FnMut(&[u8]) -> Result<(), DbError>,
    ) -> Result<bool, DbError> {
        merged_get_with(&self.ctx.snapshot, &self.ctx.write_buf, partition, key, f)
    }

    /// Two-way merged ordered scan over `[start, end)`. Buffered writes shadow
    /// snapshot rows and buffered deletes suppress them.
    pub fn scan(
        &self,
        partition: PartitionId,
        start: &[u8],
        end: &[u8],
    ) -> Result<Vec<KvPair>, DbError> {
        merged_scan(
            &self.ctx.snapshot,
            &self.ctx.write_buf,
            partition,
            start,
            end,
        )
    }

    /// Streaming merged scan over the snapshot and the transaction overlay
    /// (P3): a peeking sorted merge that emits pairs in order without any
    /// temporary result queue. Overlay puts sort before, replace or suppress
    /// base rows; tombstones suppress without emitting. The visitor controls
    /// termination — `Stop` ends the walk without touching the rest of the
    /// range in either source.
    pub fn scan_visit(
        &self,
        partition: PartitionId,
        start: &[u8],
        end: &[u8],
        visitor: &mut crate::kv::Visitor<'_>,
    ) -> Result<(), DbError> {
        merged_scan_visit(
            &self.ctx.snapshot,
            &self.ctx.write_buf,
            partition,
            start,
            end,
            visitor,
        )
    }

    /// Reverse counterpart of [`Transaction::scan_visit`]: the same overlay
    /// merge walking `[start, end)` in descending key order. Overlay puts
    /// still replace or suppress base rows; `Stop` ends the walk without
    /// touching the remainder of either source.
    pub fn scan_visit_reverse(
        &self,
        partition: PartitionId,
        start: &[u8],
        end: &[u8],
        visitor: &mut crate::kv::Visitor<'_>,
    ) -> Result<(), DbError> {
        merged_scan_visit_reverse(
            &self.ctx.snapshot,
            &self.ctx.write_buf,
            partition,
            start,
            end,
            visitor,
        )
    }

    pub fn put(&mut self, partition: PartitionId, key: Vec<u8>, value: Vec<u8>) {
        self.write_op(partition, key, WriteOp::Put(value));
    }

    pub fn delete(&mut self, partition: PartitionId, key: Vec<u8>) {
        self.write_op(partition, key, WriteOp::Delete);
    }

    /// Write many keys, given in ascending order without repeats.
    pub fn put_sorted(&mut self, partition: PartitionId, writes: Vec<(Vec<u8>, WriteOp)>) {
        debug_assert!(writes.is_sorted_by(|a, b| a.0 < b.0));
        let untouched = !self.ctx.write_buf.get(&partition).is_some_and(|written| {
            match (writes.first(), writes.last()) {
                (Some(first), Some(last)) => written
                    .range::<[u8], _>((
                        std::ops::Bound::Included(first.0.as_slice()),
                        std::ops::Bound::Included(last.0.as_slice()),
                    ))
                    .next()
                    .is_some(),
                _ => false,
            }
        });
        // Keys written before keep their undo record and their place. Joining a
        // run to the buffer rebuilds it whole.
        let buffered = self.ctx.write_buf.get(&partition).map_or(0, BTreeMap::len);
        if writes.len() < 64.max(buffered / 16) || !untouched {
            for (key, op) in writes {
                self.write_op(partition, key, op);
            }
            return;
        }
        if !self.suppress_statement_undo
            && let Some(frame) = self.ctx.savepoints.last_mut()
        {
            let undo = frame.undo.entry(partition).or_default();
            undo.reserve(writes.len());
            for (key, _) in &writes {
                undo.entry(Arc::from(key.as_slice())).or_insert(None);
            }
        }
        self.branch_dirty = true;
        Arc::make_mut(&mut self.ctx.write_buf)
            .entry(partition)
            .or_default()
            .append(&mut writes.into_iter().collect());
    }

    fn write_op(&mut self, partition: PartitionId, key: Vec<u8>, op: WriteOp) {
        stage::count(Counter::KeyBytes, key.len() as u64);
        // The first write to a key in this frame owns the previous overlay
        // value. Insert returns that value, avoiding a second tree lookup and
        // a copy of the previous payload. The Arc snapshot may still share
        // the old tree; make_mut preserves that view before the insertion.
        let undo = if self.suppress_statement_undo {
            None
        } else {
            self.ctx.savepoints.last_mut().and_then(|frame| {
                let keys = frame.undo.entry(partition).or_default();
                match keys.entry(Arc::from(key.as_slice())) {
                    std::collections::hash_map::Entry::Occupied(_) => None,
                    std::collections::hash_map::Entry::Vacant(first) => Some(first),
                }
            })
        };
        self.branch_dirty = true;
        let prior = Arc::make_mut(&mut self.ctx.write_buf)
            .entry(partition)
            .or_default()
            .insert(key, op);
        if let Some(first) = undo {
            first.insert(prior);
        }
    }

    pub fn savepoint(&mut self, name: impl Into<String>) {
        let conflict_len = self.ctx.conflict_keys.len();
        let lock_log_len = self.ctx.lock_log.len();
        self.ctx
            .savepoints
            .push(Savepoint::user(name.into(), conflict_len, lock_log_len));
    }

    fn replay_frames(&mut self, frames: Vec<Savepoint>) {
        for frame in frames.into_iter().rev() {
            self.ctx.conflict_keys.truncate(frame.conflict_len);
            self.restore_locks_to(frame.lock_log_len);
            let overlay = Arc::make_mut(&mut self.ctx.write_buf);
            for (partition, undo) in frame.undo {
                for (key, prior) in undo {
                    match prior {
                        Some(op) => {
                            overlay
                                .entry(partition)
                                .or_default()
                                .insert(key.to_vec(), op);
                        }
                        None => {
                            if let Some(part) = overlay.get_mut(&partition) {
                                part.remove(&*key);
                                if part.is_empty() {
                                    overlay.remove(&partition);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// Absorb released frame undo into the parent frame, keeping the oldest
    /// record for every key. Without a parent the undo can be dropped: no
    /// earlier frame exists that could still roll back to it.
    fn merge_frames_down(&mut self, frames: impl IntoIterator<Item = Savepoint>) {
        let Some(parent) = self.ctx.savepoints.last_mut() else {
            for frame in frames {
                self.recycle_undo(frame.undo);
            }
            return;
        };
        for frame in frames {
            for (partition, undo) in frame.undo {
                let parent = parent.undo.entry(partition).or_default();
                for (key, prior) in undo {
                    parent.entry(key).or_insert(prior);
                }
            }
        }
    }

    /// Keep a spent frame's undo tables, emptied, for the next statement
    /// frame. A table a very large statement grew is let go.
    fn recycle_undo(&mut self, mut undo: UndoLog) {
        undo.retain(|_, keys| {
            keys.clear();
            keys.capacity() <= SPARE_UNDO_KEYS
        });
        self.spare_undo = undo;
    }

    pub fn rollback_to_savepoint(&mut self, name: &str) -> Result<(), DbError> {
        let Some(index) = self.ctx.savepoints.iter().rposition(|frame| {
            frame
                .user_name()
                .is_some_and(|n| n.eq_ignore_ascii_case(name))
        }) else {
            return Err(DbError::SavepointMissing(name.to_string()));
        };
        let frames = self.ctx.savepoints.split_off(index);
        let target = frames
            .first()
            .and_then(|frame| frame.user_name().map(str::to_string))
            .unwrap_or_else(|| name.to_string());
        self.replay_frames(frames);
        // Oracle keeps the named savepoint after ROLLBACK TO, but its already
        // consumed undo entries must not be replayed by a second rollback.
        let conflict_len = self.ctx.conflict_keys.len();
        let lock_log_len = self.ctx.lock_log.len();
        self.ctx
            .savepoints
            .push(Savepoint::user(target, conflict_len, lock_log_len));
        Ok(())
    }

    pub fn release_savepoint(&mut self, name: &str) -> Result<(), DbError> {
        let Some(index) = self.ctx.savepoints.iter().rposition(|frame| {
            frame
                .user_name()
                .is_some_and(|n| n.eq_ignore_ascii_case(name))
        }) else {
            return Err(DbError::SavepointMissing(name.to_string()));
        };
        // RELEASE also destroys savepoints nested after the target.
        let released = self.ctx.savepoints.split_off(index);
        self.merge_frames_down(released);
        Ok(())
    }

    /// Push a private statement frame. The returned token is the only handle
    /// for resolving it; user savepoint operations can never see or match the
    /// frame.
    pub fn push_statement_frame(&mut self) -> StatementFrameToken {
        let conflict_len = self.ctx.conflict_keys.len();
        let lock_log_len = self.ctx.lock_log.len();
        let mut frame = Savepoint::statement(conflict_len, lock_log_len);
        frame.undo = std::mem::take(&mut self.spare_undo);
        self.ctx.savepoints.push(frame);
        StatementFrameToken {
            depth: self.ctx.savepoints.len(),
            conflict_len,
            lock_log_len,
        }
    }

    fn validate_statement_frame(&self, token: StatementFrameToken) -> Result<(), DbError> {
        let valid = self.ctx.savepoints.len() == token.depth
            && self
                .ctx
                .savepoints
                .last()
                .is_some_and(|frame| frame.kind == SavepointKind::Statement);
        if valid {
            Ok(())
        } else {
            Err(DbError::Internal(
                "statement frame token does not match the savepoint stack;                  statement atomicity cannot be proved"
                    .into(),
            ))
        }
    }

    /// Statement failed: replay the frame's undo, retract its conflict keys
    /// and drop the frame entirely. User frames below are untouched.
    pub fn rollback_statement_frame(&mut self, token: StatementFrameToken) -> Result<(), DbError> {
        self.validate_statement_frame(token)?;
        let frame = self.ctx.savepoints.pop().expect("depth validated");
        self.replay_frames(vec![frame]);
        self.ctx.conflict_keys.truncate(token.conflict_len);
        self.restore_locks_to(token.lock_log_len);
        Ok(())
    }

    /// Statement succeeded: drop the frame while retaining undo required by
    /// earlier user savepoints. Conflict keys stay because the writes stay.
    pub fn commit_statement_frame(&mut self, token: StatementFrameToken) -> Result<(), DbError> {
        self.validate_statement_frame(token)?;
        let frame = self.ctx.savepoints.pop().expect("depth validated");
        self.merge_frames_down(std::iter::once(frame));
        Ok(())
    }

    /// Commit through the group coordinator. On success the transaction is
    /// consumed and the returned sequence is the commit sequence.
    pub fn commit(self) -> Result<u64, DbError> {
        self.commit_with(None)
    }

    /// Commit with a publication-atomic completion hook (C3).
    pub fn commit_with(self, completion: Option<CommitCompletion>) -> Result<u64, DbError> {
        let mut waiter = self.submit_commit(completion)?;
        waiter.wait()
    }

    /// Phase one of the commit protocol (E2): move the transaction's writes,
    /// conflict keys, lease and completion into a coordinator request and
    /// get it accepted — or fail before acceptance.
    pub fn submit_commit(
        mut self,
        completion: Option<CommitCompletion>,
    ) -> Result<CommitWaiter, DbError> {
        if self.finished {
            return Err(DbError::Internal("transaction already finished".into()));
        }
        self.finished = true;
        let lease = self.lease.take();
        let mut writes: Vec<_> = Arc::unwrap_or_clone(std::mem::take(&mut self.ctx.write_buf))
            .into_iter()
            .filter_map(|(partition, ops)| {
                if ops.is_empty() {
                    None
                } else {
                    Some((partition, ops.into_iter().collect()))
                }
            })
            .collect();
        writes.sort_unstable_by_key(apply_order);
        if writes.is_empty() && self.ctx.conflict_keys.is_empty() {
            drop(lease);
            self.ctx.lock_log.clear();
            self.lock_table.release_all(self.txn_id);
            drop(self.ctx.snapshot.take());
            let (tx, rx) = mpsc::sync_channel(1);
            let _ = tx.send(Ok(self.ctx.snapshot_seq));
            return Ok(CommitWaiter { rx });
        }
        let txn_id = self.txn_id;
        let submit = self.submit.clone();
        match submit {
            CommitSubmit::Group(commit_tx) => {
                let (tx, rx) = mpsc::sync_channel(1);
                let request = CommitRequest {
                    snapshot_seq: self.ctx.snapshot_seq,
                    writes,
                    conflict_keys: std::mem::take(&mut self.ctx.conflict_keys),
                    reply: tx,
                    lease,
                    completion,
                };
                self.ctx.lock_log.clear();
                drop(self.ctx.snapshot.take());
                bump(&CM_ENQUEUED, 1);
                if commit_tx
                    .send(CoordinatorMsg::Request(
                        request,
                        txn_id,
                        stage::enter(Stage::QueueWait),
                    ))
                    .is_err()
                {
                    self.lock_table.release_all(txn_id);
                    return Err(DbError::Storage("commit coordinator stopped".into()));
                }
                Ok(CommitWaiter { rx })
            }
            CommitSubmit::Inline(inline) => {
                let (tx, rx) = mpsc::sync_channel(1);
                let request = CommitRequest {
                    snapshot_seq: self.ctx.snapshot_seq,
                    writes,
                    conflict_keys: std::mem::take(&mut self.ctx.conflict_keys),
                    reply: tx,
                    lease,
                    completion,
                };
                self.ctx.lock_log.clear();
                drop(self.ctx.snapshot.take());
                {
                    let mut state = inline.state.lock().unwrap_or_else(|e| e.into_inner());
                    state.incoming.push((request, txn_id));
                    state.process_incoming();
                }
                Ok(CommitWaiter { rx })
            }
        }
    }

    /// Roll back by discarding the in-memory write buffer. Nothing was written
    /// to the backend before commit, so no physical undo is needed.
    pub fn rollback(mut self) {
        self.finished = true;
        self.ctx.write_buf = Arc::clone(empty_write_buf());
        self.ctx.conflict_keys.clear();
        self.ctx.savepoints.clear();
        self.ctx.lock_log.clear();
        self.lock_table.release_all(self.txn_id);
    }
}

impl Drop for Transaction {
    fn drop(&mut self) {
        // Dropping without commit is rollback-by-abandonment. The snapshot Arc
        // is released here, which also allows a dropped redb partition file to
        // unlink once it was the last reader.
        self.ctx.write_buf = Arc::clone(empty_write_buf());
        if !self.finished {
            self.ctx.lock_log.clear();
            self.lock_table.release_all(self.txn_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kv::InMemoryKv;

    fn storage() -> Storage {
        Storage::new(Arc::new(InMemoryKv::default())).unwrap()
    }

    struct PausedKv {
        inner: InMemoryKv,
        entered: std::sync::mpsc::Sender<()>,
        resume: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
        action: std::sync::atomic::AtomicU8,
    }

    impl OrderedKv for PausedKv {
        fn snapshot(&self) -> Result<Arc<dyn KvSnapshot>, DbError> {
            self.inner.snapshot()
        }

        fn apply_batch(&self, writes: &[PartitionWrites]) -> Result<(), DbError> {
            let action = self.action.swap(0, Ordering::SeqCst);
            if action != 0 {
                self.entered.send(()).unwrap();
                self.resume.lock().unwrap().recv().unwrap();
            }
            match action {
                2 => Err(DbError::Storage("injected before apply".into())),
                3 => panic!("injected apply panic"),
                _ => self.inner.apply_batch(writes),
            }
        }

        fn ensure_partition(&self, partition: PartitionId) -> Result<(), DbError> {
            self.inner.ensure_partition(partition)
        }

        fn mark_partition_dropped(&self, partition: PartitionId) -> Result<(), DbError> {
            self.inner.mark_partition_dropped(partition)
        }
    }

    #[test]
    fn durable_apply_keeps_old_snapshot_readable_until_publication() {
        let (entered, waiting) = std::sync::mpsc::channel();
        let (resume, resumed) = std::sync::mpsc::channel();
        let kv = Arc::new(PausedKv {
            inner: InMemoryKv::default(),
            entered,
            resume: std::sync::Mutex::new(resumed),
            action: std::sync::atomic::AtomicU8::new(0),
        });
        let storage = Storage::new(kv.clone()).unwrap();
        let mut seed = storage.begin().unwrap();
        seed.put(0, b"key".to_vec(), b"old".to_vec());
        seed.commit().unwrap();
        let mut update = storage.begin().unwrap();
        update.put(0, b"key".to_vec(), b"new".to_vec());
        // This test exercises an already activated detached batch.
        storage
            .inner
            .read_contention
            .as_ref()
            .unwrap()
            .store(true, Ordering::Relaxed);
        kv.action.store(1, Ordering::SeqCst);
        let writer = std::thread::spawn(move || update.commit());
        waiting
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        let reader_storage = storage.clone();
        let (captured, result) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            let (seq, snapshot, ()) = reader_storage.read_snapshot_with(|| ()).unwrap();
            let transaction = reader_storage.begin().unwrap();
            captured.send((seq, snapshot, transaction)).unwrap();
        });
        // Always unblock the writer before asserting, even if captures were blocked.
        let capture = result.recv_timeout(std::time::Duration::from_secs(5));
        resume.send(()).unwrap();
        let new_seq = writer.join().unwrap().unwrap();
        reader.join().unwrap();
        let (old_seq, snapshot, mut transaction) = capture.expect("capture blocked on durable I/O");
        assert!(old_seq < new_seq);
        assert_eq!(
            snapshot.get(0, b"key").unwrap().as_deref(),
            Some(b"old".as_slice())
        );
        assert_eq!(
            transaction.get(0, b"key").unwrap().as_deref(),
            Some(b"old".as_slice())
        );
        assert_eq!(
            storage.committed_get(0, b"key").unwrap().1.as_deref(),
            Some(b"new".as_slice())
        );
        // A writer that captured the old cut during I/O retains its lease and
        // must conflict if it later attempts to overwrite the committed key.
        transaction.put(0, b"key".to_vec(), b"stale".to_vec());
        assert!(matches!(
            transaction.commit(),
            Err(DbError::SerializationConflict)
        ));
    }

    #[test]
    fn durable_publication_adapts_only_while_readers_overlap() {
        let (entered, waiting) = std::sync::mpsc::channel();
        let (resume, resumed) = std::sync::mpsc::channel();
        let kv = Arc::new(PausedKv {
            inner: InMemoryKv::default(),
            entered,
            resume: std::sync::Mutex::new(resumed),
            action: std::sync::atomic::AtomicU8::new(0),
        });
        let storage = Storage::new(kv.clone()).unwrap();
        let contention = storage.inner.read_contention.as_ref().unwrap();

        let start_write = |value: u8| {
            let mut txn = storage.begin().unwrap();
            txn.put(0, b"key".to_vec(), vec![value]);
            kv.action.store(1, Ordering::SeqCst);
            let writer = std::thread::spawn(move || txn.commit());
            waiting
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            writer
        };

        // The first uncontended batch uses the original gate without a
        // snapshot. A blocked capture requests detachment of the next batch.
        let writer = start_write(1);
        let cold_locked = storage.inner.publication.try_read().is_err();
        let reader_storage = storage.clone();
        let reader = std::thread::spawn(move || reader_storage.committed_get(0, b"key"));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !contention.load(Ordering::Relaxed) && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
        let signaled = contention.load(Ordering::Relaxed);
        resume.send(()).unwrap();
        writer.join().unwrap().unwrap();
        reader.join().unwrap().unwrap();
        assert!(cold_locked && signaled);

        // A capture during detached I/O sees the previous cut and renews
        // detachment for one further batch.
        let writer = start_write(2);
        let detached = storage
            .inner
            .publication
            .try_read()
            .is_ok_and(|g| g.applying_snapshot.is_some());
        let old = if detached {
            Some(storage.committed_get(0, b"key").unwrap().1)
        } else {
            None
        };
        let renewed = contention.load(Ordering::Relaxed);
        resume.send(()).unwrap();
        writer.join().unwrap().unwrap();
        assert!(detached && renewed);
        assert_eq!(old, Some(Some(vec![1])));

        // No capture overlaps this batch, so the following one returns to
        // the serial path. Inspect the gate without introducing a capture.
        let writer = start_write(3);
        let detached_again = storage
            .inner
            .publication
            .try_read()
            .is_ok_and(|g| g.applying_snapshot.is_some());
        resume.send(()).unwrap();
        writer.join().unwrap().unwrap();
        assert!(detached_again);
        let writer = start_write(4);
        let serial_again = storage.inner.publication.try_read().is_err();
        resume.send(()).unwrap();
        writer.join().unwrap().unwrap();
        assert!(serial_again);
        assert_eq!(storage.committed_get(0, b"key").unwrap().1, Some(vec![4]));
    }

    #[test]
    fn failed_durable_apply_preserves_or_fences_publication() {
        for action in [2, 3] {
            let (entered, waiting) = std::sync::mpsc::channel();
            let (resume, resumed) = std::sync::mpsc::channel();
            let kv = Arc::new(PausedKv {
                inner: InMemoryKv::default(),
                entered,
                resume: std::sync::Mutex::new(resumed),
                action: std::sync::atomic::AtomicU8::new(0),
            });
            let storage = Storage::new(kv.clone()).unwrap();
            let mut seed = storage.begin().unwrap();
            seed.put(0, b"key".to_vec(), b"old".to_vec());
            seed.commit().unwrap();
            let mut update = storage.begin().unwrap();
            update.put(0, b"key".to_vec(), b"new".to_vec());
            kv.action.store(action, Ordering::SeqCst);
            let writer = std::thread::spawn(move || update.commit());
            waiting
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            resume.send(()).unwrap();
            let outcome = writer.join().unwrap();
            if action == 2 {
                assert!(matches!(outcome, Err(DbError::Storage(_))));
                assert_eq!(
                    storage.committed_get(0, b"key").unwrap().1.as_deref(),
                    Some(b"old".as_slice())
                );
                let mut retry = storage.begin().unwrap();
                retry.put(0, b"key".to_vec(), b"retry".to_vec());
                retry.commit().unwrap();
            } else {
                assert!(matches!(outcome, Err(DbError::CommitOutcomeUnknown { .. })));
                assert!(matches!(
                    storage.begin(),
                    Err(DbError::CommitOutcomeUnknown { .. })
                ));
                assert!(matches!(
                    storage.committed_get(0, b"key"),
                    Err(DbError::CommitOutcomeUnknown { .. })
                ));
            }
        }
    }

    fn coordinator_state() -> CoordinatorState {
        CoordinatorState::new(
            Arc::new(InMemoryKv::default()),
            Arc::new(AtomicU64::new(0)),
            Arc::new(std::sync::RwLock::new(Publication::default())),
            Arc::new(std::sync::Mutex::new(LeaseRegistry::default())),
        )
    }

    #[test]
    fn completion_runs_exactly_once_on_successful_commit() {
        let storage = storage();
        storage.ensure_partition(1).unwrap();
        let ran = Arc::new(AtomicU64::new(0));
        let ran2 = ran.clone();
        let mut txn = storage.begin().unwrap();
        txn.put(1, b"k".to_vec(), b"v".to_vec());
        txn.commit_with(Some(Box::new(move || {
            ran2.fetch_add(1, Ordering::SeqCst);
        })))
        .unwrap();
        assert_eq!(ran.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn completion_never_runs_on_conflict() {
        let storage = storage();
        storage.ensure_partition(1).unwrap();
        let mut seed = storage.begin().unwrap();
        seed.put(1, b"k".to_vec(), b"v0".to_vec());
        seed.commit().unwrap();

        let ran = Arc::new(AtomicU64::new(0));
        let mut stale = {
            let t = storage.begin().unwrap();
            let mut seed2 = storage.begin().unwrap();
            seed2.put(1, b"k".to_vec(), b"v1".to_vec());
            seed2.commit().unwrap();
            t
        };
        let ran2 = ran.clone();
        stale.put(1, b"k".to_vec(), b"v2".to_vec());
        let outcome = stale.commit_with(Some(Box::new(move || {
            ran2.fetch_add(1, Ordering::SeqCst);
        })));
        assert!(matches!(outcome, Err(DbError::SerializationConflict)));
        assert_eq!(ran.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn completion_publish_is_atomic_with_begin_capture() {
        let storage = storage();
        storage.ensure_partition(1).unwrap();
        let published = Arc::new(AtomicU64::new(0));
        let cell = published.clone();

        let mut txn = storage.begin().unwrap();
        txn.put(1, b"k".to_vec(), b"v".to_vec());
        let seq = txn
            .commit_with(Some(Box::new(move || {
                cell.store(1, Ordering::SeqCst);
            })))
            .unwrap();
        assert_eq!(published.load(Ordering::SeqCst), 1);

        let (_after, seen_after) = storage
            .begin_with({
                let cell = published.clone();
                move || cell.load(Ordering::SeqCst)
            })
            .unwrap();
        assert_eq!(seen_after, 1);
        assert!(seq > 0);
    }

    /// A commit in flight holds its keys against other transactions, whole
    /// ranges included, and lets go of them with the transaction.
    #[test]
    fn a_commit_in_flight_locks_what_it_writes() {
        let locks = LockTable::default();
        let key = |name: &str| -> ConflictKey { (3, Arc::from(name.as_bytes())) };
        let busy = |txn: TxnId, name: &str| {
            let wait = LockWait::NoWait;
            let mode = LockMode::Exclusive;
            let taken = locks.acquire(txn, key(name), mode, wait, &Cancel::default(), None);
            locks.release_all(txn);
            taken.is_err()
        };
        let busy_range = |start: &str, end: &str| {
            let (start, end) = (start.as_bytes(), end.as_bytes());
            let (mode, wait) = (LockMode::Shared, LockWait::NoWait);
            let taken = locks.acquire_range(9, 3, start, end, mode, wait, &Cancel::default(), None);
            locks.release_all(9);
            taken.is_err()
        };
        let put = |name: &str| (name.as_bytes().to_vec(), WriteOp::Delete);
        let writes = Arc::new(vec![(3, vec![put("b"), put("d")])]);
        assert!(locks.pin_for_commit(7, &writes));
        assert!(busy(8, "b") && busy(8, "d") && !busy(8, "c"));
        assert!(!busy(7, "b"));
        assert!(locks.pin_for_commit(7, &writes));
        assert!(busy_range("a", "c") && busy_range("d", "z"));
        assert!(!busy_range("c", "d") && !busy_range("e", "z"));
        locks.release_all(7);
        assert!(!busy(8, "b") && !busy_range("a", "z"));

        // Not while another transaction holds one of the keys.
        let (mode, wait) = (LockMode::Shared, LockWait::NoWait);
        locks
            .acquire(8, key("d"), mode, wait, &Cancel::default(), None)
            .unwrap();
        assert!(!locks.pin_for_commit(7, &writes));
        assert!(!busy(9, "b"));
    }

    #[test]
    fn gc_reclaims_entries_older_than_every_lease() {
        let mut state = coordinator_state();
        let key: ConflictKey = (0, b"k".to_vec().into());
        state.committed_writers.insert(key.clone(), 3);
        state.write_history.push_back((3, vec![key.clone()]));
        // No leases: cutoff is the published sequence, entries at or below it
        // can never conflict with any future transaction.
        state
            .publication
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .seq = 3;
        state.gc_conflict_history(state.conflict_cutoff());
        assert!(state.committed_writers.is_empty());
        assert!(state.write_history.is_empty());
    }

    #[test]
    fn gc_never_deletes_a_newer_overwrite() {
        let mut state = coordinator_state();
        let key: ConflictKey = (0, b"k".to_vec().into());
        // Key written at seq 3, overwritten at seq 5. The seq-3 FIFO entry
        // must not remove the map entry because it names the newer writer.
        state.committed_writers.insert(key.clone(), 5);
        state.write_history.push_back((3, vec![key.clone()]));
        state.write_history.push_back((5, vec![key.clone()]));
        state
            .publication
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .seq = 5;
        state.gc_conflict_history(state.conflict_cutoff());
        assert!(state.committed_writers.is_empty());
    }

    #[test]
    fn gc_retains_history_pinned_by_open_lease() {
        let mut state = coordinator_state();
        let key: ConflictKey = (0, b"k".to_vec().into());
        state.committed_writers.insert(key.clone(), 4);
        state.write_history.push_back((4, vec![key.clone()]));
        {
            let mut guard = state.publication.write().unwrap_or_else(|e| e.into_inner());
            guard.seq = 6;
        }
        let _lease = WriterLease::register_locked(2, &state.leases);
        state.gc_conflict_history(state.conflict_cutoff());
        // Oldest lease is at seq 2; a write at seq 4 is newer and must be
        // retained for that transaction's validation.
        assert_eq!(state.committed_writers.get(&key), Some(&4));
        assert_eq!(state.write_history.len(), 1);
    }

    #[test]
    fn writer_lease_registration_releases_to_zero() {
        let leases: SharedLeases = Arc::new(std::sync::Mutex::new(LeaseRegistry::default()));
        let a = WriterLease::register_locked(7, &leases);
        let b = WriterLease::register_locked(7, &leases);
        assert_eq!(
            leases
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .leases
                .get(&7),
            Some(&2)
        );
        drop(a);
        assert_eq!(
            leases
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .leases
                .get(&7),
            Some(&1)
        );
        drop(b);
        assert!(
            leases
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .leases
                .is_empty()
        );
    }

    #[test]
    fn transactions_release_leases_on_commit_rollback_and_drop() {
        let storage = storage();
        let mut committed = storage.begin().unwrap();
        committed.put(0, b"a".to_vec(), b"1".to_vec());
        committed.commit().unwrap();
        let rolled_back = storage.begin().unwrap();
        rolled_back.rollback();
        let dropped = storage.begin().unwrap();
        drop(dropped);
        let mut probe = storage.begin().unwrap();
        probe.put(0, b"b".to_vec(), b"2".to_vec());
        probe.commit().unwrap();
        assert!(
            storage
                .inner
                .leases
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .leases
                .is_empty(),
            "every terminal path must release its lease"
        );
    }

    #[test]
    fn read_your_own_writes_and_scan_merge() {
        let storage = storage();
        let mut setup = storage.begin().unwrap();
        setup.put(0, b"b".to_vec(), b"snap".to_vec());
        setup.commit().unwrap();

        let mut txn = storage.begin().unwrap();
        txn.put(0, b"a".to_vec(), b"new".to_vec());
        txn.put(0, b"b".to_vec(), b"shadow".to_vec());
        txn.delete(0, b"c".to_vec());
        assert_eq!(txn.get(0, b"a").unwrap(), Some(b"new".to_vec()));
        assert_eq!(txn.get(0, b"b").unwrap(), Some(b"shadow".to_vec()));
        let rows = txn.scan(0, b"a", b"z").unwrap();
        assert_eq!(
            rows,
            vec![
                (b"a".to_vec(), b"new".to_vec()),
                (b"b".to_vec(), b"shadow".to_vec())
            ]
        );
    }

    #[test]
    fn tombstone_suppresses_snapshot_row() {
        let storage = storage();
        let mut setup = storage.begin().unwrap();
        setup.put(0, b"x".to_vec(), b"old".to_vec());
        setup.commit().unwrap();
        let mut txn = storage.begin().unwrap();
        txn.delete(0, b"x".to_vec());
        assert_eq!(txn.get(0, b"x").unwrap(), None);
        assert!(txn.scan(0, b"a", b"z").unwrap().is_empty());
    }

    #[test]
    fn savepoint_rolls_back_only_later_writes() {
        let storage = storage();
        let mut txn = storage.begin().unwrap();
        txn.put(0, b"a".to_vec(), b"1".to_vec());
        txn.savepoint("s");
        txn.put(0, b"a".to_vec(), b"2".to_vec());
        txn.put(0, b"b".to_vec(), b"2".to_vec());
        txn.rollback_to_savepoint("s").unwrap();
        assert_eq!(txn.get(0, b"a").unwrap(), Some(b"1".to_vec()));
        assert_eq!(txn.get(0, b"b").unwrap(), None);
    }

    #[test]
    fn occ_rejects_concurrent_same_key_commit() {
        let storage = storage();
        let mut a = storage.begin().unwrap();
        let mut b = storage.begin().unwrap();
        a.put(0, b"x".to_vec(), b"a".to_vec());
        b.put(0, b"x".to_vec(), b"b".to_vec());
        a.commit().unwrap();
        assert!(matches!(b.commit(), Err(DbError::SerializationConflict)));
    }

    #[test]
    fn statement_frame_failure_replays_undo_and_restores_depth() {
        let storage = storage();
        let mut txn = storage.begin().unwrap();
        txn.put(0, b"base".to_vec(), b"1".to_vec());
        let depth_before = txn.context().savepoints.len();
        for round in 0..3 {
            let token = txn.push_statement_frame();
            txn.put(0, format!("k{round}").into_bytes(), b"v".to_vec());
            txn.put(0, b"base".to_vec(), b"corrupted".to_vec());
            txn.rollback_statement_frame(token).unwrap();
            assert_eq!(txn.context().savepoints.len(), depth_before);
            assert_eq!(txn.get(0, b"base").unwrap(), Some(b"1".to_vec()));
            assert_eq!(txn.get(0, format!("k{round}").as_bytes()).unwrap(), None);
        }
    }

    #[test]
    fn statement_frame_success_merges_undo_into_user_savepoint() {
        let storage = storage();
        let mut txn = storage.begin().unwrap();
        txn.savepoint("user_sp");
        let token = txn.push_statement_frame();
        txn.put(0, b"x".to_vec(), b"1".to_vec());
        txn.commit_statement_frame(token).unwrap();
        // Statement write is visible now...
        assert_eq!(txn.get(0, b"x").unwrap(), Some(b"1".to_vec()));
        // ...but the user savepoint still owns its undo: rolling back to it
        // removes the successful statement's write.
        txn.rollback_to_savepoint("user_sp").unwrap();
        assert_eq!(txn.get(0, b"x").unwrap(), None);
    }

    #[test]
    fn repeated_writes_preserve_frozen_views_and_nested_undo() {
        let storage = storage();
        let mut txn = storage.begin().unwrap();
        txn.put(0, b"a".to_vec(), b"original".to_vec());
        txn.delete(0, b"b".to_vec());
        let frozen = FrozenReadView::capture(&txn);
        txn.savepoint("outer");
        let frame = txn.push_statement_frame();
        txn.put(0, b"a".to_vec(), b"changed".to_vec());
        txn.delete(0, b"a".to_vec());
        txn.put(0, b"b".to_vec(), b"visible".to_vec());
        txn.put(0, b"c".to_vec(), b"temporary".to_vec());
        txn.delete(0, b"c".to_vec());
        let keys = txn.statement_new_keys(frame);
        assert_eq!(keys.len(), 1);
        assert_eq!(&*keys[0].1, b"c");
        txn.commit_statement_frame(frame).unwrap();
        let inner = txn.push_statement_frame();
        txn.put(0, b"a".to_vec(), b"inner".to_vec());
        txn.delete(0, b"b".to_vec());
        txn.rollback_statement_frame(inner).unwrap();
        assert_eq!(txn.get(0, b"a").unwrap(), None);
        assert_eq!(txn.get(0, b"b").unwrap(), Some(b"visible".to_vec()));
        assert_eq!(frozen.get(0, b"a").unwrap(), Some(b"original".to_vec()));
        assert_eq!(frozen.get(0, b"b").unwrap(), None);
        txn.rollback_to_savepoint("outer").unwrap();
        assert_eq!(txn.get(0, b"a").unwrap(), Some(b"original".to_vec()));
        assert_eq!(txn.get(0, b"b").unwrap(), None);
        assert_eq!(txn.get(0, b"c").unwrap(), None);
        txn.rollback();
        assert_eq!(frozen.get(0, b"a").unwrap(), Some(b"original".to_vec()));
    }

    #[test]
    fn statement_frame_success_without_parent_drops_undo() {
        let storage = storage();
        let mut txn = storage.begin().unwrap();
        let token = txn.push_statement_frame();
        txn.put(0, b"x".to_vec(), b"1".to_vec());
        txn.commit_statement_frame(token).unwrap();
        assert!(txn.context().savepoints.is_empty());
        assert_eq!(txn.get(0, b"x").unwrap(), Some(b"1".to_vec()));
    }

    #[test]
    fn statement_frames_are_invisible_to_user_names() {
        let storage = storage();
        let mut txn = storage.begin().unwrap();
        let token = txn.push_statement_frame();
        // No user savepoint exists; user-directed operations must not see the
        // internal frame even though it is on the stack.
        assert!(txn.rollback_to_savepoint("__trixdb_stmt_1").is_err());
        assert!(txn.release_savepoint("__trixdb_stmt_1").is_err());
        txn.rollback_statement_frame(token).unwrap();
    }

    #[test]
    fn statement_frame_token_validation_rejects_mismatch() {
        let storage = storage();
        let mut txn = storage.begin().unwrap();
        let token = txn.push_statement_frame();
        // A user frame on top invalidates the token's depth proof.
        txn.savepoint("user_sp");
        assert!(txn.rollback_statement_frame(token).is_err());
        assert!(txn.commit_statement_frame(token).is_err());
    }

    #[test]
    fn user_savepoint_mimicking_internal_name_does_not_confuse_frames() {
        let storage = storage();
        let mut txn = storage.begin().unwrap();
        // User creates a savepoint whose name collides with the historical
        // internal naming scheme.
        txn.savepoint("__trixdb_stmt_1");
        txn.put(0, b"before".to_vec(), b"1".to_vec());
        let token = txn.push_statement_frame();
        txn.put(0, b"stmt".to_vec(), b"1".to_vec());
        txn.commit_statement_frame(token).unwrap();
        // ROLLBACK TO the user-named savepoint must undo the statement write
        // exactly once and keep working afterwards.
        txn.rollback_to_savepoint("__trixdb_stmt_1").unwrap();
        assert_eq!(txn.get(0, b"before").unwrap(), None);
        assert_eq!(txn.get(0, b"stmt").unwrap(), None);
    }

    #[test]
    fn group_commit_accepts_many_independent_writers() {
        let storage = storage();
        let mut tasks = Vec::new();
        for i in 0..32u8 {
            let storage = storage.clone();
            tasks.push(std::thread::spawn(move || {
                let mut txn = storage.begin().unwrap();
                txn.put(0, vec![i], vec![i]);
                txn.commit()
            }));
        }
        for task in tasks {
            task.join().unwrap().unwrap();
        }
        let snapshot = storage.kv().snapshot().unwrap();
        for i in 0..32u8 {
            assert_eq!(snapshot.get(0, &[i]).unwrap(), Some(vec![i]));
        }
    }

    #[test]
    fn a_signal_is_seen_by_the_snapshots_before_it_and_then_forgotten() {
        let storage = storage();
        let before = storage.begin().unwrap();
        let mut writer = storage.begin().unwrap();
        writer.put(0, b"w".to_vec(), b"1".to_vec());
        writer
            .context_mut()
            .conflict_keys
            .push((SIGNAL_PUBLISH, b"fk".to_vec().into()));
        assert!(!before.signalled(b"fk"));
        writer.commit().unwrap();
        assert!(before.signalled(b"fk"));
        assert!(!before.signalled(b"other"));
        let mut after = storage.begin().unwrap();
        assert!(!after.signalled(b"fk"), "its snapshot has the commit");
        before.rollback();
        after.put(0, b"w".to_vec(), b"2".to_vec());
        after.commit().unwrap();
        assert!(
            storage
                .begin()
                .unwrap()
                .lock_table
                .state()
                .signals
                .is_empty(),
            "nobody is left to ask"
        );
    }

    #[test]
    fn row_locks_handle_nowait_skip_deadlock_savepoint_and_signals() {
        let storage = storage();
        let k1 = (1u64, b"r1".to_vec().into());
        let k2 = (1u64, b"r2".to_vec().into());

        // Signal keys never enter or block in the lock table.
        let mut t1 = storage.begin().unwrap();
        let mut t2 = storage.begin().unwrap();
        assert!(
            t1.lock_key(
                (SIGNAL_PUBLISH, b"fk".to_vec().into()),
                LockMode::Exclusive,
                LockWait::NoWait
            )
            .unwrap()
        );
        assert!(
            t2.lock_key(
                (SIGNAL_PUBLISH, b"fk".to_vec().into()),
                LockMode::Exclusive,
                LockWait::NoWait
            )
            .unwrap()
        );

        // Exclusive vs NoWait / SkipLocked / Shared.
        assert!(
            t1.lock_key(k1.clone(), LockMode::Exclusive, LockWait::NoWait)
                .unwrap()
        );
        assert!(matches!(
            t2.lock_key(k1.clone(), LockMode::Exclusive, LockWait::NoWait),
            Err(DbError::ResourceBusy(_))
        ));
        assert!(
            !t2.lock_key(k1.clone(), LockMode::Exclusive, LockWait::SkipLocked)
                .unwrap()
        );

        // Savepoint rollback releases only locks acquired after the savepoint.
        t1.savepoint("sp");
        assert!(
            t1.lock_key(k2.clone(), LockMode::Exclusive, LockWait::NoWait)
                .unwrap()
        );
        t1.rollback_to_savepoint("sp").unwrap();
        assert!(
            t2.lock_key(k2.clone(), LockMode::Exclusive, LockWait::NoWait)
                .unwrap()
        );
        t1.rollback();
        t2.rollback();

        // Two-thread deadlock cycle raises DbError::DeadlockDetected (ORA-00060).
        let s1 = storage.clone();
        let s2 = storage.clone();
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let b2 = barrier.clone();
        let h1 = std::thread::spawn(move || {
            let mut tx = s1.begin().unwrap();
            tx.lock_key(
                (1, b"a".to_vec().into()),
                LockMode::Exclusive,
                LockWait::NoWait,
            )
            .unwrap();
            barrier.wait();
            let res = tx.lock_key(
                (1, b"b".to_vec().into()),
                LockMode::Exclusive,
                LockWait::Wait(std::time::Duration::from_secs(2)),
            );
            tx.rollback();
            res
        });
        let h2 = std::thread::spawn(move || {
            let mut tx = s2.begin().unwrap();
            tx.lock_key(
                (1, b"b".to_vec().into()),
                LockMode::Exclusive,
                LockWait::NoWait,
            )
            .unwrap();
            b2.wait();
            let res = tx.lock_key(
                (1, b"a".to_vec().into()),
                LockMode::Exclusive,
                LockWait::Wait(std::time::Duration::from_secs(2)),
            );
            tx.rollback();
            res
        });
        let r1 = h1.join().unwrap();
        let r2 = h2.join().unwrap();
        assert!(
            matches!(r1, Err(DbError::DeadlockDetected))
                || matches!(r2, Err(DbError::DeadlockDetected)),
            "expected DeadlockDetected in one participant, got r1={r1:?} r2={r2:?}"
        );
    }

    #[test]
    fn coordinator_rejects_commit_to_key_locked_by_another_txn() {
        let storage = storage();
        storage.ensure_partition(1).unwrap();
        let mut locker = storage.begin().unwrap();
        assert!(
            locker
                .lock_key(
                    (1, b"k".to_vec().into()),
                    LockMode::Exclusive,
                    LockWait::NoWait
                )
                .unwrap()
        );

        let mut writer = storage.begin().unwrap();
        writer.put(1, b"k".to_vec(), b"v".to_vec());
        assert!(matches!(
            writer.commit(),
            Err(DbError::SerializationConflict)
        ));

        locker.rollback();
        let mut retry = storage.begin().unwrap();
        retry.put(1, b"k".to_vec(), b"v".to_vec());
        retry.commit().unwrap();
    }
}

// ---------------------------------------------------------------------------
// Merged scan machinery shared by live transactions and frozen read views
// (P3.1.3). The merge logic depends on exactly two inputs — the snapshot Arc
// and the ordered overlay map — so it lives in free functions both sides
// delegate to. Behavioral identity is required: a frozen view captured at a
// transaction's position must scan exactly the rows the transaction would.
// ---------------------------------------------------------------------------

/// Point read through the overlay-then-snapshot resolution order.
pub(crate) fn merged_get(
    snapshot: &Option<Arc<dyn KvSnapshot>>,
    write_buf: &PartitionWriteOverlay,
    partition: PartitionId,
    key: &[u8],
) -> Result<Option<Vec<u8>>, DbError> {
    let _overlay = stage::enter(Stage::Overlay);
    stage::count(Counter::KeyBytes, key.len() as u64);
    if let Some(part) = write_buf.get(&partition)
        && let Some(op) = part.get(key)
    {
        return Ok(match op {
            WriteOp::Put(value) => Some(value.clone()),
            WriteOp::Delete => None,
        });
    }
    snapshot
        .as_ref()
        .expect("transaction snapshot is present before commit")
        .get(partition, key)
}

/// Zero-copy point read invoking `f` with the raw value slice.
pub(crate) fn merged_get_with(
    snapshot: &Option<Arc<dyn KvSnapshot>>,
    write_buf: &PartitionWriteOverlay,
    partition: PartitionId,
    key: &[u8],
    f: &mut dyn FnMut(&[u8]) -> Result<(), DbError>,
) -> Result<bool, DbError> {
    let _overlay = stage::enter(Stage::Overlay);
    stage::count(Counter::KeyBytes, key.len() as u64);
    if let Some(part) = write_buf.get(&partition)
        && let Some(op) = part.get(key)
    {
        return match op {
            WriteOp::Put(value) => {
                f(value)?;
                Ok(true)
            }
            WriteOp::Delete => Ok(false),
        };
    }
    snapshot
        .as_ref()
        .expect("transaction snapshot is present before commit")
        .get_with(partition, key, f)
}

/// Collecting merged ordered scan over `[start, end)`.
pub(crate) fn merged_scan(
    snapshot: &Option<Arc<dyn KvSnapshot>>,
    write_buf: &PartitionWriteOverlay,
    partition: PartitionId,
    start: &[u8],
    end: &[u8],
) -> Result<Vec<KvPair>, DbError> {
    let _overlay = stage::enter(Stage::Overlay);
    if start >= end {
        return Ok(Vec::new());
    }
    let Some(part) = write_buf.get(&partition) else {
        return snapshot
            .as_ref()
            .expect("transaction snapshot is present before commit")
            .scan(partition, start, end)?
            .collect();
    };
    let mut buffered: std::collections::VecDeque<_> = part
        .range::<[u8], _>((
            std::ops::Bound::Included(start),
            std::ops::Bound::Excluded(end),
        ))
        .collect();
    if buffered.is_empty() {
        return snapshot
            .as_ref()
            .expect("transaction snapshot is present before commit")
            .scan(partition, start, end)?
            .collect();
    }
    let mut snapshot_rows: std::collections::VecDeque<KvPair> = snapshot
        .as_ref()
        .expect("transaction snapshot is present before commit")
        .scan(partition, start, end)?
        .collect::<Result<_, _>>()?;

    let mut out = Vec::new();
    while !snapshot_rows.is_empty() || !buffered.is_empty() {
        let Some((buf_key, op)) = buffered.front().copied() else {
            while let Some(row) = snapshot_rows.pop_front() {
                out.push(row);
            }
            break;
        };
        let Some((snap_key, _)) = snapshot_rows.front() else {
            while let Some((buf_key, op)) = buffered.pop_front() {
                if let WriteOp::Put(value) = op {
                    out.push((buf_key.clone(), value.clone()));
                }
            }
            break;
        };
        match buf_key.cmp(snap_key) {
            std::cmp::Ordering::Less => {
                if let WriteOp::Put(value) = op {
                    out.push((buf_key.clone(), value.clone()));
                }
                buffered.pop_front();
            }
            std::cmp::Ordering::Equal => {
                if let WriteOp::Put(value) = op {
                    out.push((buf_key.clone(), value.clone()));
                }
                buffered.pop_front();
                snapshot_rows.pop_front();
            }
            std::cmp::Ordering::Greater => {
                let row = snapshot_rows.pop_front().expect("front checked");
                out.push(row);
            }
        }
    }
    Ok(out)
}

/// Streaming merged scan over the snapshot and the overlay: a peeking sorted
/// merge that emits pairs in order without any temporary result queue.
pub(crate) fn merged_scan_visit(
    snapshot: &Option<Arc<dyn KvSnapshot>>,
    write_buf: &PartitionWriteOverlay,
    partition: PartitionId,
    start: &[u8],
    end: &[u8],
    visitor: &mut crate::kv::Visitor<'_>,
) -> Result<(), DbError> {
    let _overlay = stage::enter(Stage::Overlay);
    if start >= end {
        return Ok(());
    }
    let Some(part) = write_buf.get(&partition) else {
        return snapshot
            .as_ref()
            .expect("transaction snapshot is present before commit")
            .visit(partition, start, end, visitor);
    };
    let mut buffered = part
        .range::<[u8], _>((
            std::ops::Bound::Included(start),
            std::ops::Bound::Excluded(end),
        ))
        .peekable();

    // Empty overlay fast path: pure snapshot streaming.
    if buffered.peek().is_none() {
        return snapshot
            .as_ref()
            .expect("transaction snapshot is present before commit")
            .visit(partition, start, end, visitor);
    }

    let mut stopped = false;
    let mut pending_error: Option<DbError> = None;
    let emit = |key: &[u8],
                value: &[u8],
                visitor: &mut crate::kv::Visitor<'_>,
                stopped: &mut bool,
                pending_error: &mut Option<DbError>| {
        if *stopped || pending_error.is_some() {
            return;
        }
        match visitor(key, value) {
            Ok(crate::kv::Visit::Continue) => {}
            Ok(crate::kv::Visit::Stop) => *stopped = true,
            Err(error) => *pending_error = Some(error),
        }
    };

    // Peeking merge: at each base row, drain overlay entries sorting
    // before it, replace on equality, and suppress tombstones. Overlay
    // entries remaining after the base stream ends drain in order.
    let mut base_visitor =
        |base_key: &[u8], base_value: &[u8]| -> Result<crate::kv::Visit, DbError> {
            while let Some((buf_key, op)) = buffered.peek().copied() {
                if buf_key.as_slice() < base_key {
                    if let WriteOp::Put(value) = op {
                        emit(buf_key, value, visitor, &mut stopped, &mut pending_error);
                    }
                    buffered.next();
                } else {
                    break;
                }
            }
            let mut suppress_base = false;
            if let Some((buf_key, op)) = buffered.peek().copied()
                && buf_key.as_slice() == base_key
            {
                if let WriteOp::Put(value) = op {
                    emit(buf_key, value, visitor, &mut stopped, &mut pending_error);
                }
                buffered.next();
                suppress_base = true;
            }
            if !suppress_base {
                emit(
                    base_key,
                    base_value,
                    visitor,
                    &mut stopped,
                    &mut pending_error,
                );
            }
            if stopped || pending_error.is_some() {
                Ok(crate::kv::Visit::Stop)
            } else {
                Ok(crate::kv::Visit::Continue)
            }
        };

    snapshot
        .as_ref()
        .expect("transaction snapshot is present before commit")
        .visit(partition, start, end, &mut base_visitor)?;

    while !stopped && pending_error.is_none() {
        let Some((buf_key, op)) = buffered.next() else {
            break;
        };
        if let WriteOp::Put(value) = op {
            emit(buf_key, value, visitor, &mut stopped, &mut pending_error);
        }
    }
    if let Some(error) = pending_error {
        return Err(error);
    }
    Ok(())
}

/// Reverse counterpart of [`merged_scan_visit`].
pub(crate) fn merged_scan_visit_reverse(
    snapshot: &Option<Arc<dyn KvSnapshot>>,
    write_buf: &PartitionWriteOverlay,
    partition: PartitionId,
    start: &[u8],
    end: &[u8],
    visitor: &mut crate::kv::Visitor<'_>,
) -> Result<(), DbError> {
    let _overlay = stage::enter(Stage::Overlay);
    if start >= end {
        return Ok(());
    }
    let Some(part) = write_buf.get(&partition) else {
        return snapshot
            .as_ref()
            .expect("transaction snapshot is present before commit")
            .visit_reverse(partition, start, end, visitor);
    };
    let mut buffered = part
        .range::<[u8], _>((
            std::ops::Bound::Included(start),
            std::ops::Bound::Excluded(end),
        ))
        .rev()
        .peekable();

    if buffered.peek().is_none() {
        return snapshot
            .as_ref()
            .expect("transaction snapshot is present before commit")
            .visit_reverse(partition, start, end, visitor);
    }

    let mut stopped = false;
    let mut pending_error: Option<DbError> = None;
    let emit = |key: &[u8],
                value: &[u8],
                visitor: &mut crate::kv::Visitor<'_>,
                stopped: &mut bool,
                pending_error: &mut Option<DbError>| {
        if *stopped || pending_error.is_some() {
            return;
        }
        match visitor(key, value) {
            Ok(crate::kv::Visit::Continue) => {}
            Ok(crate::kv::Visit::Stop) => *stopped = true,
            Err(error) => *pending_error = Some(error),
        }
    };

    // Descending merge: at each base row, overlay entries sorting after
    // it (strictly greater keys) emit first; equality and tombstones
    // resolve exactly as the forward merge resolves them.
    let mut base_visitor =
        |base_key: &[u8], base_value: &[u8]| -> Result<crate::kv::Visit, DbError> {
            while let Some((buf_key, op)) = buffered.peek().copied() {
                if buf_key.as_slice() > base_key {
                    if let WriteOp::Put(value) = op {
                        emit(buf_key, value, visitor, &mut stopped, &mut pending_error);
                    }
                    buffered.next();
                } else {
                    break;
                }
            }
            let mut suppress_base = false;
            if let Some((buf_key, op)) = buffered.peek().copied()
                && buf_key.as_slice() == base_key
            {
                if let WriteOp::Put(value) = op {
                    emit(buf_key, value, visitor, &mut stopped, &mut pending_error);
                }
                buffered.next();
                suppress_base = true;
            }
            if !suppress_base {
                emit(
                    base_key,
                    base_value,
                    visitor,
                    &mut stopped,
                    &mut pending_error,
                );
            }
            if stopped || pending_error.is_some() {
                Ok(crate::kv::Visit::Stop)
            } else {
                Ok(crate::kv::Visit::Continue)
            }
        };
    snapshot
        .as_ref()
        .expect("transaction snapshot is present before commit")
        .visit_reverse(partition, start, end, &mut base_visitor)?;
    for (buf_key, op) in buffered {
        if stopped || pending_error.is_some() {
            break;
        }
        if let WriteOp::Put(value) = op {
            emit(buf_key, value, visitor, &mut stopped, &mut pending_error);
        }
    }
    if let Some(error) = pending_error {
        return Err(error);
    }
    Ok(())
}

/// An owned, frozen read position: the snapshot Arc plus a copy of the
/// transaction overlay captured at one point in time (P3.1.3). Cursors hold
/// this so a later session mutation cannot change rows they have yet to
/// produce; the overlay copy is the spec's "one bounded snapshot copy at
/// cursor open", bounded by the transaction's write volume. The snapshot
/// keeps the underlying storage generation alive for as long as the view
/// exists, exactly as it does for a live transaction.
#[derive(Clone)]
pub struct FrozenReadView {
    snapshot: Option<Arc<dyn KvSnapshot>>,
    overlay: Arc<PartitionWriteOverlay>,
    snapshot_seq: u64,
}

impl FrozenReadView {
    /// About how many keys `[start, end)` holds, without walking them. `None`
    /// when the store cannot tell.
    pub fn estimate_range(
        &self,
        partition: PartitionId,
        start: &[u8],
        end: &[u8],
    ) -> Result<Option<u64>, DbError> {
        /// Uncommitted writes counted before the estimate settles for less.
        const OWN_WRITES: usize = 1 << 16;
        if start >= end {
            return Ok(Some(0));
        }
        let own = self.overlay.get(&partition).map_or(0, |part| {
            part.range::<[u8], _>((
                std::ops::Bound::Included(start),
                std::ops::Bound::Excluded(end),
            ))
            .take(OWN_WRITES)
            .count() as u64
        });
        Ok(match &self.snapshot {
            Some(snapshot) => snapshot
                .estimate_range(partition, start, end)?
                .map(|stored| stored + own),
            None => Some(own),
        })
    }

    /// Count the keys visible in this cut, including this transaction's writes.
    pub fn count_range(
        &self,
        partition: PartitionId,
        start: &[u8],
        end: &[u8],
        cancel: &trixdb_core::cancel::Cancel,
    ) -> Result<u64, DbError> {
        if start >= end {
            cancel.check()?;
            return Ok(0);
        }
        let has_overlay = self.overlay.get(&partition).is_some_and(|part| {
            part.range::<[u8], _>((
                std::ops::Bound::Included(start),
                std::ops::Bound::Excluded(end),
            ))
            .next()
            .is_some()
        });
        if !has_overlay && let Some(snapshot) = &self.snapshot {
            return snapshot.count_range(partition, start, end, cancel);
        }
        let mut count = 0u64;
        self.scan_visit(partition, start, end, &mut |_, _| {
            count += 1;
            if count.is_multiple_of(256) {
                cancel.check()?;
            }
            Ok(crate::kv::Visit::Continue)
        })?;
        cancel.check()?;
        Ok(count)
    }

    /// Freeze a transaction's read position: the same snapshot Arc (no copy)
    /// and the overlay as it is now.
    pub fn capture(txn: &Transaction) -> Self {
        Self {
            snapshot: txn.ctx.snapshot.clone(),
            overlay: Arc::clone(&txn.ctx.write_buf),
            snapshot_seq: txn.ctx.snapshot_seq,
        }
    }

    /// These writes over the committed state `view` reads.
    pub fn over(self, view: &Self) -> Self {
        Self {
            snapshot: view.snapshot.clone(),
            overlay: self.overlay,
            snapshot_seq: view.snapshot_seq,
        }
    }

    /// Wrap an already-captured read-only snapshot with an empty shared overlay.
    pub fn from_snapshot(snapshot: Arc<dyn KvSnapshot>, snapshot_seq: u64) -> Self {
        Self {
            snapshot: Some(snapshot),
            overlay: Arc::clone(empty_write_buf()),
            snapshot_seq,
        }
    }

    /// Whether this statement's overlay contains a write, including a deletion.
    pub fn has_write(&self, partition: PartitionId, key: &[u8]) -> bool {
        self.overlay
            .get(&partition)
            .is_some_and(|part| part.contains_key(key))
    }

    pub fn snapshot_seq(&self) -> u64 {
        self.snapshot_seq
    }

    pub fn get(&self, partition: PartitionId, key: &[u8]) -> Result<Option<Vec<u8>>, DbError> {
        merged_get(&self.snapshot, &self.overlay, partition, key)
    }

    pub fn get_with(
        &self,
        partition: PartitionId,
        key: &[u8],
        f: &mut dyn FnMut(&[u8]) -> Result<(), DbError>,
    ) -> Result<bool, DbError> {
        merged_get_with(&self.snapshot, &self.overlay, partition, key, f)
    }

    pub fn scan(
        &self,
        partition: PartitionId,
        start: &[u8],
        end: &[u8],
    ) -> Result<Vec<KvPair>, DbError> {
        merged_scan(&self.snapshot, &self.overlay, partition, start, end)
    }

    pub fn scan_visit(
        &self,
        partition: PartitionId,
        start: &[u8],
        end: &[u8],
        visitor: &mut crate::kv::Visitor<'_>,
    ) -> Result<(), DbError> {
        merged_scan_visit(
            &self.snapshot,
            &self.overlay,
            partition,
            start,
            end,
            visitor,
        )
    }

    pub fn scan_visit_reverse(
        &self,
        partition: PartitionId,
        start: &[u8],
        end: &[u8],
        visitor: &mut crate::kv::Visitor<'_>,
    ) -> Result<(), DbError> {
        merged_scan_visit_reverse(
            &self.snapshot,
            &self.overlay,
            partition,
            start,
            end,
            visitor,
        )
    }
}
