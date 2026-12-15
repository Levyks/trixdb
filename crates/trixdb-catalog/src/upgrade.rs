//! Versioned catalog header, documented TLV tag registry, read-only
//! inspection, and copy-based non-destructive upgrade machinery (G11).

use serde::{Deserialize, Serialize};
use trixdb_core::DbError;
use trixdb_storage::Storage;

use crate::catalog::Catalog;

/// Current catalog format major/minor version (G11.B).
pub const CATALOG_MAJOR: u16 = 2;
pub const CATALOG_MINOR: u16 = 0;

/// Bitmask of required catalog features; older readers refuse unknown bits.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FeatureBits(pub u64);

impl FeatureBits {
    pub const TYPED_DOMAINS: u64 = 1 << 0;
    pub const DEFINITION_CONTEXTS: u64 = 1 << 1;
    pub const KNOWN_MASK: u64 = Self::TYPED_DOMAINS | Self::DEFINITION_CONTEXTS;

    pub fn has_unknown_required(self) -> bool {
        (self.0 & !Self::KNOWN_MASK) != 0
    }
}

/// Versioned catalog header persisted under partition 0 metadata key `META_CATALOG_HEADER` (G11.A/B).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogHeader {
    pub major: u16,
    pub minor: u16,
    pub required: FeatureBits,
}

impl Default for CatalogHeader {
    fn default() -> Self {
        Self {
            major: CATALOG_MAJOR,
            minor: CATALOG_MINOR,
            required: FeatureBits(FeatureBits::TYPED_DOMAINS | FeatureBits::DEFINITION_CONTEXTS),
        }
    }
}

impl CatalogHeader {
    pub fn check_compatible(&self) -> Result<(), DbError> {
        if self.major > CATALOG_MAJOR {
            return Err(DbError::Storage(format!(
                "catalog major version {} is newer than supported {}",
                self.major, CATALOG_MAJOR
            )));
        }
        if self.required.has_unknown_required() {
            return Err(DbError::Storage(format!(
                "catalog requires unknown feature bits 0x{:x}",
                self.required.0
            )));
        }
        Ok(())
    }
}

/// Documented metadata key tag registry for partition 0 (G11.A/B).
/// Never reuse a retired tag.
pub mod tag_registry {
    pub const META_COUNTER: u8 = 0x15;
    pub const META_SEQUENCE_CATALOG: u8 = 0x16;
    pub const META_CATALOG_HEADER: u8 = 0x17;
    pub const META_PARTITION_BUCKET: u8 = 0x18;
    pub const META_VIEW_CATALOG: u8 = 0x19;
    pub const META_STORAGE_FORMAT_MARKER: u8 = 0x1A;
    pub const META_NAMESPACE_CATALOG: u8 = 0x1B;
    pub const META_PRINCIPAL: u8 = 0x1C;
    pub const META_GRANT: u8 = 0x1D;
    pub const META_PASSWORD: u8 = 0x1E;
    pub const META_COMMENT_CATALOG: u8 = 0x1F;
    pub const META_SYNONYM_CATALOG: u8 = 0x20;
    pub const META_TABLE_EXT_CATALOG: u8 = 0x21;
    pub const META_PROGRAM_UNIT_CATALOG: u8 = 0x22;
}

/// Read-only inspection report for an existing database's catalog (G11.C).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogInspection {
    pub header: CatalogHeader,
    pub legacy_v1_format: bool,
    pub table_count: usize,
    pub view_count: usize,
    pub sequence_count: usize,
    pub program_unit_count: usize,
    pub principal_count: usize,
    pub compatible: bool,
    pub notes: Vec<String>,
}

/// Inspect a [`Storage`] catalog without writing or mutating any data (G11.C).
pub fn inspect_catalog(storage: &Storage) -> Result<CatalogInspection, DbError> {
    let txn = storage.begin()?;
    let (header, legacy_v1_format) = match txn.get(0, &[tag_registry::META_CATALOG_HEADER])? {
        Some(bytes) if bytes.len() == 12 => {
            let major = u16::from_be_bytes([bytes[0], bytes[1]]);
            let minor = u16::from_be_bytes([bytes[2], bytes[3]]);
            let required = FeatureBits(u64::from_be_bytes(
                bytes[4..12].try_into().unwrap_or([0; 8]),
            ));
            (CatalogHeader { major, minor, required }, false)
        }
        Some(_) => {
            return Err(DbError::Storage(
                "corrupt catalog header: expected 12 bytes".into(),
            ));
        }
        None => (
            CatalogHeader {
                major: 1,
                minor: 0,
                required: FeatureBits(0),
            },
            true,
        ),
    };
    let compatible = header.check_compatible().is_ok();
    let catalog = Catalog::load(storage)?;
    let state = catalog.pin();
    let mut notes = Vec::new();
    if legacy_v1_format {
        notes.push("v1 catalog without explicit header; eligible for copy-based upgrade to v2.0".into());
    }
    Ok(CatalogInspection {
        header,
        legacy_v1_format,
        table_count: state.tables().count(),
        view_count: state.views().count(),
        sequence_count: state.sequences().count(),
        program_unit_count: state.program_units().count(),
        principal_count: state.principals().count(),
        compatible,
        notes,
    })
}

/// Copy-based non-destructive catalog upgrade from `source` to a fresh `dest`
/// [`Storage`]: copies all partition-0 metadata and user row/index partitions,
/// writes the v2 `CatalogHeader`, re-decodes and validates `dest`, and leaves
/// `source` completely untouched (G11.C).
pub fn upgrade_catalog_copy(source: &Storage, dest: &Storage) -> Result<CatalogInspection, DbError> {
    let source_report = inspect_catalog(source)?;
    if !source_report.compatible {
        return Err(DbError::Storage(format!(
            "cannot upgrade incompatible catalog {:?}",
            source_report.header
        )));
    }
    let partitions = source.live_partition_ids()?;
    let src_txn = source.begin()?;
    // Refuse a destination that already holds data. The copy publishes only
    // by committing; dropping this transaction leaves both stores unchanged.
    {
        let probe = dest.begin()?;
        for partition in &partitions {
            let mut occupied = false;
            probe.for_each_key(*partition, &mut |_key, _value| {
                occupied = true;
                Ok(())
            })?;
            if occupied {
                return Err(DbError::Storage(
                    "catalog upgrade requires an empty destination; source was not modified".into(),
                ));
            }
        }
    }
    let mut dst_txn = dest.begin()?;
    let mut copied = std::collections::BTreeMap::<trixdb_core::PartitionId, u64>::new();
    for partition in &partitions {
        dest.ensure_partition(*partition)?;
        let mut count = 0u64;
        src_txn.for_each_key(*partition, &mut |key, value| {
            dst_txn.put(*partition, key.to_vec(), value.to_vec());
            count += 1;
            Ok(())
        })?;
        copied.insert(*partition, count);
    }
    let header = CatalogHeader::default();
    let mut hdr_bytes = Vec::with_capacity(12);
    hdr_bytes.extend_from_slice(&header.major.to_be_bytes());
    hdr_bytes.extend_from_slice(&header.minor.to_be_bytes());
    hdr_bytes.extend_from_slice(&header.required.0.to_be_bytes());
    dst_txn.put(0, vec![tag_registry::META_CATALOG_HEADER], hdr_bytes);
    for (partition, expected) in &copied {
        let mut seen = 0u64;
        dst_txn.for_each_key(*partition, &mut |_key, _value| {
            seen += 1;
            Ok(())
        })?;
        // The header key is already present in a v1/v2 partition-zero copy,
        // so stamping it does not change the key count. A missing header adds one.
        let header_added = *partition == 0 && seen == expected + 1;
        if seen != *expected && !header_added {
            return Err(DbError::Storage(format!(
                "catalog upgrade copied {expected} keys in partition {partition} but read back {seen}; destination not published"
            )));
        }
    }
    let decoded = Catalog::read_state(&dst_txn)?;
    if decoded.tables().count() != source_report.table_count
        || decoded.views().count() != source_report.view_count
        || decoded.sequences().count() != source_report.sequence_count
        || decoded.principals().count() != source_report.principal_count
        || decoded.program_units().count() != source_report.program_unit_count
    {
        return Err(DbError::Storage(
            "catalog upgrade object counts do not match the source; destination not published"
                .into(),
        ));
    }
    dst_txn.commit()?;
    inspect_catalog(dest)
}
