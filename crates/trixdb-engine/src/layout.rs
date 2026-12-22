//! Conversion of a database directory between storage layouts.

use std::path::Path;

use trixdb_catalog::Catalog;
use trixdb_core::DbError;
use trixdb_storage::{LayoutMigrationReport, Storage, StorageLayout};

/// Migrate a persistent database directory from its recorded layout into a
/// fresh `dest` in `target_layout`, preserving `source` byte-for-byte.
///
/// The layout copy runs in quarantine/staging and verifies every logical key,
/// value, live partition and drop tombstone, then the engine loads the catalog
/// **inside staging** before the verified store is published once. A catalog
/// failure leaves `dest` absent or untouched; no store is ever published
/// unverified and no destination path is recursively removed after publication.
/// To cut over, close writers, run this function, verify the returned report
/// and open `dest`; to roll back, reopen `source` in its persisted layout.
pub fn migrate_database_layout(
    source: &Path,
    dest: &Path,
    target_layout: StorageLayout,
) -> Result<LayoutMigrationReport, DbError> {
    let Some(source_layout) = trixdb_storage::detect_persistent_layout(source)? else {
        return Err(DbError::Storage(format!(
            "no database at {}",
            source.display()
        )));
    };
    trixdb_storage::migrate_layout_verified(source, dest, source_layout, target_layout, |staged| {
        let (storage, actual) = Storage::open_persistent(
            staged,
            Some(target_layout),
            trixdb_storage::RedbDurability::Immediate,
        )?;
        if actual != target_layout {
            let _ = storage.close();
            return Err(DbError::Storage(format!(
                "staged store reports layout {actual:?}, expected {target_layout:?}"
            )));
        }
        let loaded = Catalog::load(&storage).map(drop);
        let closed = storage.close();
        loaded.and(closed)
    })
}
