//! Ordered key-value storage, MVCC transactions, and group commit.
//!
//! `InMemoryKv` is intended for tests and ephemeral embedded use; `RedbKv`
//! provides persistent per-partition files. SQL sessions never write directly
//! to either backend: they buffer changes in a transaction and physical writes
//! are serialized through the group-commit coordinator.

pub mod key_codec;
mod kv;
pub mod memory_tree;
pub mod profile;
mod txn;

#[cfg(all(feature = "redb", feature = "fault-injection"))]
pub use kv::FaultMode;
#[cfg(feature = "redb")]
pub use kv::{FaultPoint, PartitionHandle, RedbKv};
pub use kv::{
    FORMAT_MARKER_KEY, FORMAT_MARKER_VALUE, InMemoryKv, KvPair, KvSnapshot, MemoryImage, OrderedKv,
    PartitionWrites, RedbDurability, Visit, Visitor, WriteOp, is_storage_private_key,
};
pub use txn::{SIGNAL_CHECK, SIGNAL_PUBLISH};
pub use txn::{
    CommitCompletion, CommitMetrics, CommitRequest, CommitWaiter, ConflictKey, FrozenReadView,
    LeaseRegistry, LockMode, LockWait, PartitionWriteOverlay, Publication, Savepoint, SavepointKind,
    SavepointUndo, SequenceNumber, StatementFrameToken, Storage, Transaction, TxnContext,
    TxnLockHandle, commit_metrics, live_commit_coordinators, reset_commit_metrics,
    run_commit_coordinator,
};
