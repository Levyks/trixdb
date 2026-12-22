//! Ordered key-value storage, MVCC transactions, and group commit.
//!
//! `InMemoryKv` is intended for tests and ephemeral embedded use; `RedbKv`
//! provides persistent per-partition files. SQL sessions never write directly
//! to either backend: they buffer changes in a transaction and physical writes
//! are serialized through the group-commit coordinator.

pub mod key_codec;
mod kv;
#[cfg(feature = "redb")]
mod layout_migration;
pub mod memory_tree;
pub mod profile;
#[cfg(feature = "redb")]
mod redb_file;
pub mod row_codec;
#[cfg(feature = "redb")]
mod single_file;
mod txn;

#[cfg(all(feature = "redb", feature = "fault-injection"))]
pub use kv::FaultMode;
pub use kv::{
    DEFAULT_PAGE_CACHE_BYTES, DEFAULT_PERSISTENT_LAYOUT, FORMAT_MARKER_KEY, FORMAT_MARKER_VALUE,
    InMemoryKv, KvPair, KvSnapshot, MemoryImage, OrderedKv, PartitionWrites, PhysicalUsage,
    RedbDurability, StorageLayout, StoreOptions, Visit, Visitor, WriteOp, is_storage_private_key,
};
#[cfg(feature = "redb")]
pub use kv::{FaultPoint, PartitionHandle, RedbKv};
#[cfg(feature = "redb")]
pub use layout_migration::{
    LAYOUT_MIGRATION_MAX_BATCH_BYTES, LAYOUT_MIGRATION_MAX_BATCH_KEYS, LayoutMigrationReport,
    detect_persistent_layout, migrate_layout, migrate_layout_verified, open_persistent_layout,
    open_persistent_layout_with_options, open_persistent_with_default,
};
#[cfg(all(feature = "redb", feature = "fault-injection"))]
pub use layout_migration::{MigrationFaultPoint, migrate_layout_with_fault};
#[cfg(all(feature = "redb", feature = "grouped-layouts"))]
pub use single_file::GroupedRedbKv;
#[cfg(feature = "redb")]
pub use single_file::SingleFileRedbKv;
pub use txn::{
    CommitCompletion, CommitMetrics, CommitRequest, CommitWaiter, ConflictKey, FrozenReadView,
    LeaseRegistry, LockMode, LockWait, PartitionWriteOverlay, Publication, Savepoint,
    SavepointKind, SequenceNumber, StatementFrameToken, Storage, Transaction, TxnContext,
    TxnLockHandle, commit_metrics, live_commit_coordinators, reset_commit_metrics,
    run_commit_coordinator,
};
pub use txn::{LOGICAL_LOCK, SIGNAL_PUBLISH};
