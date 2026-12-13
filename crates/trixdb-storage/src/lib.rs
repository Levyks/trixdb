//! Ordered key-value storage, MVCC transactions, and group commit.
//!
//! `InMemoryKv` is intended for tests and ephemeral embedded use; `RedbKv`
//! provides persistent per-partition files. SQL sessions never write directly
//! to either backend: they buffer changes in a transaction and physical writes
//! are serialized through the group-commit coordinator.

pub mod key_codec;
mod kv;
pub mod memory_tree;
mod txn;

#[cfg(feature = "fault-injection")]
pub use kv::FaultMode;
pub use kv::FaultPoint;
pub use kv::{
    FORMAT_MARKER_KEY, FORMAT_MARKER_VALUE, InMemoryKv, KvPair, KvSnapshot, MemoryImage, OrderedKv,
    PartitionHandle, PartitionWrites, RedbDurability, RedbKv, WriteOp,
};
pub use txn::{
    CommitCompletion, CommitRequest, ConflictKey, Publication, Savepoint, SavepointKind,
    SavepointUndo, SequenceNumber, StatementFrameToken, Storage, Transaction, TxnContext,
    live_commit_coordinators, run_commit_coordinator,
    CommitMetrics, commit_metrics, reset_commit_metrics,
};
