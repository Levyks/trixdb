//! Versioned immutable catalog, persisted definition contexts, and copy-based
//! upgrade machinery (G11, G13).

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use trixdb_core::diagnostic::{Condition, Fault, Phase};
use trixdb_core::domain::Domain;
use trixdb_ir::{ColumnId, DefinitionId, IndexId, PrincipalId, SchemaId, TableId};

/// Current catalog format major/minor version.
pub const CATALOG_MAJOR: u16 = 2;
pub const CATALOG_MINOR: u16 = 0;

/// Bitmask of required format features; older readers refuse unknown bits.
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

/// Versioned header persisted at catalog root.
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
    /// Validate that this binary can safely open a catalog with `self`.
    pub fn check_compatible(&self) -> Result<(), Fault> {
        if self.major > CATALOG_MAJOR {
            return Err(Fault::new(
                Condition::Internal {
                    detail: format!(
                        "catalog major version {} is newer than supported {}",
                        self.major, CATALOG_MAJOR
                    ),
                },
                Phase::Recovery,
            ));
        }
        if self.required.has_unknown_required() {
            return Err(Fault::new(
                Condition::Internal {
                    detail: format!(
                        "catalog requires unknown feature bits: 0x{:x}",
                        self.required.0
                    ),
                },
                Phase::Recovery,
            ));
        }
        Ok(())
    }
}

/// Documented TLV tag registry for catalog records (G11).
pub mod tags {
    pub const HEADER: u8 = 0x01;
    pub const SCHEMA: u8 = 0x02;
    pub const TABLE: u8 = 0x03;
    pub const COLUMN: u8 = 0x04;
    pub const INDEX: u8 = 0x05;
    pub const DEFINITION: u8 = 0x06;
    pub const LEGACY_DECL_STRING: u8 = 0x07;
    pub const PRINCIPAL: u8 = 0x08;
}

/// Per-object version tag for fine-grained plan invalidation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ObjectVersion {
    pub id: u64,
    pub definition: u64,
}

/// How unique indexes treat NULL values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum UniqueNullPolicy {
    /// Standard SQL / Oracle / MySQL: multiple NULLs are distinct.
    NullsDistinct,
    /// Single NULL allowed.
    NullsNotDistinct,
}

/// Provenance of an index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ConstraintOrigin {
    ExplicitIndex,
    PrimaryKey,
    UniqueConstraint,
    ForeignKeySupport,
}

/// Key encoding format version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum KeyFormat {
    OrderedV1,
    OrderedV2Typed,
}

/// Immutable column record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnRecord {
    pub id: ColumnId,
    pub lookup_key: String,
    pub display_name: String,
    pub domain: Domain,
    pub legacy_declaration: Option<String>,
    pub nullable: bool,
    pub default_def: Option<DefinitionId>,
}

/// Immutable index record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexRecord {
    pub id: IndexId,
    pub name: String,
    pub column_ids: Arc<[ColumnId]>,
    pub unique: Option<UniqueNullPolicy>,
    pub provenance: ConstraintOrigin,
    pub key_format: KeyFormat,
}

/// Immutable table record with table-local dependency lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableRecord {
    pub id: TableId,
    pub schema_id: SchemaId,
    pub lookup_key: String,
    pub display_name: String,
    pub version: ObjectVersion,
    pub columns: Arc<[ColumnRecord]>,
    pub indexes: Arc<[IndexRecord]>,
    pub triggers: Arc<[DefinitionId]>,
    pub checks: Arc<[DefinitionId]>,
}

/// Persisted executable definition kind (G13).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DefinitionKind {
    View,
    ColumnDefault,
    GeneratedColumn,
    CheckConstraint,
    ExpressionIndex,
    Procedure,
    Function,
    Package,
    Trigger,
}

/// Rights policy for stored definitions (G13).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RightsPolicy {
    Definer,
    CurrentUser,
}

/// Language profile captured at definition time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LanguageProfile {
    Oracle19c,
    MySql84,
}

/// Creation-time binding settings persisted with a definition (no secrets or txn options).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindSettings {
    pub empty_string_is_null: bool,
    pub date_format: String,
    pub sql_modes: u64,
}

/// Dependency edge recorded on a stored definition.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Dependency {
    pub target_id: u64,
    pub target_version: u64,
}

/// Persisted executable definition context (G13).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Definition {
    pub id: DefinitionId,
    pub kind: DefinitionKind,
    pub source: Arc<str>,
    pub language: LanguageProfile,
    pub schema: SchemaId,
    pub creation_settings: BindSettings,
    pub rights: RightsPolicy,
    pub owner: PrincipalId,
    pub references: Arc<[Dependency]>,
}

/// Immutable catalog snapshot shared across sessions and memory forks.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CatalogSnapshot {
    pub header: CatalogHeader,
    pub generation: u64,
    pub tables: BTreeMap<TableId, TableRecord>,
    pub definitions: BTreeMap<DefinitionId, Definition>,
}

impl CatalogSnapshot {
    pub fn table(&self, id: TableId) -> Option<&TableRecord> {
        self.tables.get(&id)
    }

    pub fn definition(&self, id: DefinitionId) -> Option<&Definition> {
        self.definitions.get(&id)
    }

    pub fn encode(&self) -> Result<Vec<u8>, Fault> {
        postcard::to_allocvec(self).map_err(|e| {
            Fault::new(
                Condition::Internal {
                    detail: format!("catalog encode error: {e}"),
                },
                Phase::Commit,
            )
        })
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, Fault> {
        let snapshot: Self = postcard::from_bytes(bytes).map_err(|e| {
            Fault::new(
                Condition::Internal {
                    detail: format!("catalog decode error: {e}"),
                },
                Phase::Recovery,
            )
        })?;
        snapshot.header.check_compatible()?;
        Ok(snapshot)
    }
}

/// Read-only inspection report for a catalog file (G11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogInspection {
    pub header: CatalogHeader,
    pub table_count: usize,
    pub definition_count: usize,
    pub compatible: bool,
    pub notes: Vec<String>,
}

/// Inspect a serialized catalog snapshot without mutating it.
pub fn inspect_catalog(bytes: &[u8]) -> Result<CatalogInspection, Fault> {
    let snapshot: CatalogSnapshot = postcard::from_bytes(bytes).map_err(|e| {
        Fault::new(
            Condition::Internal {
                detail: format!("malformed catalog bytes: {e}"),
            },
            Phase::Recovery,
        )
    })?;
    let compatible = snapshot.header.check_compatible().is_ok();
    let mut notes = Vec::new();
    if snapshot.header.major < CATALOG_MAJOR {
        notes.push(format!(
            "catalog major {} can be upgraded to {} via copy-based upgrade",
            snapshot.header.major, CATALOG_MAJOR
        ));
    }
    Ok(CatalogInspection {
        header: snapshot.header,
        table_count: snapshot.tables.len(),
        definition_count: snapshot.definitions.len(),
        compatible,
        notes,
    })
}

/// Copy-based non-destructive catalog upgrade: decodes `source`, validates
/// referential links, upgrades header to current version, and returns encoded
/// bytes for the new destination without modifying `source`.
pub fn upgrade_catalog(source_bytes: &[u8]) -> Result<Vec<u8>, Fault> {
    let mut snapshot = CatalogSnapshot::decode(source_bytes)?;
    for table in snapshot.tables.values() {
        for def_id in table.triggers.iter().chain(table.checks.iter()) {
            if !snapshot.definitions.contains_key(def_id) {
                return Err(Fault::new(
                    Condition::Internal {
                        detail: format!(
                            "referential integrity failure: table {} references missing definition {}",
                            table.id, def_id
                        ),
                    },
                    Phase::Recovery,
                ));
            }
        }
    }
    snapshot.header = CatalogHeader::default();
    snapshot.encode()
}
