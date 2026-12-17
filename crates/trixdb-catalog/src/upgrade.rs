//! Versioned catalog header, documented TLV tag registry, read-only
//! inspection, and copy-based non-destructive upgrade machinery (G11).

use serde::{Deserialize, Serialize};
use trixdb_core::{DbError, PartitionId};
use trixdb_storage::{Storage, Transaction, is_storage_private_key, key_codec};

use crate::catalog::{Catalog, CatalogState};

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
    /// Stable on-disk header layout: major u16 BE, minor u16 BE, required u64 BE.
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(12);
        bytes.extend_from_slice(&self.major.to_be_bytes());
        bytes.extend_from_slice(&self.minor.to_be_bytes());
        bytes.extend_from_slice(&self.required.0.to_be_bytes());
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, DbError> {
        if bytes.len() != 12 {
            return Err(DbError::Storage(
                "corrupt catalog header: expected 12 bytes".into(),
            ));
        }
        Ok(Self {
            major: u16::from_be_bytes([bytes[0], bytes[1]]),
            minor: u16::from_be_bytes([bytes[2], bytes[3]]),
            required: FeatureBits(u64::from_be_bytes(
                bytes[4..12].try_into().unwrap_or([0; 8]),
            )),
        })
    }

    pub fn check_compatible(&self) -> Result<(), DbError> {
        if self.major == 0 {
            return Err(DbError::Storage(
                "catalog major version zero is invalid".into(),
            ));
        }
        if self.major > CATALOG_MAJOR {
            return Err(DbError::Storage(format!(
                "catalog major version {} is newer than supported {}",
                self.major, CATALOG_MAJOR
            )));
        }
        if self.major == CATALOG_MAJOR && self.minor > CATALOG_MINOR {
            return Err(DbError::Storage(format!(
                "catalog minor version {}.{} is newer than supported {}.{}",
                self.major, self.minor, CATALOG_MAJOR, CATALOG_MINOR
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

/// Read and validate the optional catalog header from a transaction. An
/// absent header is the legacy v1 format (readable, upgraded only through an
/// explicit copy operation); a present header must be compatible.
pub fn check_header_in_txn(txn: &Transaction) -> Result<Option<CatalogHeader>, DbError> {
    if txn.get(0, &[tag_registry::META_UPGRADE_PENDING])?.is_some() {
        return Err(DbError::Storage(
            "store is an incomplete catalog upgrade copy; keep using the source and upgrade again"
                .into(),
        ));
    }
    match txn.get(0, &[tag_registry::META_CATALOG_HEADER])? {
        Some(bytes) => {
            let header = CatalogHeader::decode(&bytes)?;
            header.check_compatible()?;
            Ok(Some(header))
        }
        None => Ok(None),
    }
}

/// Stamp the current header on a catalog-defining write if it is absent. This
/// makes newly created stores carry the enforceable new-format marker while
/// leaving read-only legacy inspection untouched.
pub fn stamp_header_in_txn(txn: &mut Transaction) -> Result<(), DbError> {
    if txn.get(0, &[tag_registry::META_CATALOG_HEADER])?.is_none() {
        txn.put(
            0,
            vec![tag_registry::META_CATALOG_HEADER],
            CatalogHeader::default().encode(),
        );
    }
    Ok(())
}

/// One documented stable tag in the persisted format inventory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TagDoc {
    pub tag: u8,
    pub name: &'static str,
    pub note: &'static str,
}

/// Documented metadata key tag registry for partition 0 (G11.A/B).
/// Never reuse a retired tag. `0x0F` and below are reserved for future
/// storage/catalog use; `0x1A` is the storage format-marker key rather than a
/// SQL catalog tag; `0x17` shares its first byte with storage partition
/// lifecycle keys (`[0x17][partition u64]`) but `[0x17]` itself is the header.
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
    /// Present only in a destination whose copy upgrade has not completed.
    pub const META_UPGRADE_PENDING: u8 = 0x23;

    // Storage-owned key_codec prefixes (included for collision audit).
    pub const KEY_TABLE_CATALOG: u8 = 0x10;
    pub const KEY_NAME_INDEX: u8 = 0x11;
    pub const KEY_PARTITION: u8 = 0x12;
    pub const KEY_SEQUENCE_RUNTIME: u8 = 0x13;
    pub const KEY_2PC_WAL: u8 = 0x14;

    // Row/index/guard key kind bytes.
    pub const KIND_ROW: u8 = 0x01;
    pub const KIND_INDEX: u8 = 0x02;
    pub const KIND_PRIMARY_KEY_GUARD: u8 = 0x03;
    pub const KIND_UNIQUE_INDEX_GUARD: u8 = 0x04;

    // Row format versions.
    pub const ROW_FORMAT_V1: u8 = 1;
    pub const ROW_FORMAT_V2: u8 = 2;

    // Catalog object envelope kinds.
    pub const OBJECT_TABLE: u8 = 1;
    pub const OBJECT_VIEW: u8 = 2;
    pub const OBJECT_SEQUENCE: u8 = 3;
    pub const OBJECT_PARTITION_META: u8 = 4;
    pub const OBJECT_TABLE_EXTRAS: u8 = 5;

    // DataType variant tags (catalog_codec).
    pub const DATA_TYPE_DECIMAL: u8 = 1;
    pub const DATA_TYPE_INT64: u8 = 2;
    pub const DATA_TYPE_FLOAT64: u8 = 3;
    pub const DATA_TYPE_VARCHAR: u8 = 4;
    pub const DATA_TYPE_TIMESTAMP: u8 = 5;
    pub const DATA_TYPE_BYTES: u8 = 6;
    pub const DATA_TYPE_BOOL: u8 = 7;
    pub const DATA_TYPE_DATE: u8 = 8;
    pub const DATA_TYPE_DATEONLY: u8 = 9;
    pub const DATA_TYPE_TIMESTAMPTZ: u8 = 10;
    pub const DATA_TYPE_TIME: u8 = 11;
    pub const DATA_TYPE_INTERVAL_YM: u8 = 12;
    pub const DATA_TYPE_INTERVAL_DS: u8 = 13;
    pub const DATA_TYPE_JSON: u8 = 14;
    pub const DATA_TYPE_UUID: u8 = 15;
    pub const DATA_TYPE_UNSIGNED: u8 = 16;
    pub const DATA_TYPE_ENUM: u8 = 17;
    pub const DATA_TYPE_TIMESTAMP_LTZ: u8 = 18;
    pub const DATA_TYPE_BLOB: u8 = 19;

    // In-memory schema generation is deliberately not persisted: catalog
    // generation starts at 0 on reopen and monotonic allocation counter lives
    // in the running engine. The guard-owner header carries reserved table
    // incarnation generation 0 until incarnations land.

    use super::TagDoc;

    pub const METADATA_KEYS: &[TagDoc] = &[
        TagDoc {
            tag: KEY_TABLE_CATALOG,
            name: "key_codec.META_TABLE_CATALOG",
            note: "table catalog payload [0x10][table_id u32]",
        },
        TagDoc {
            tag: KEY_NAME_INDEX,
            name: "key_codec.META_NAME_INDEX",
            note: "name -> id index [0x11][schema][0][name]",
        },
        TagDoc {
            tag: KEY_PARTITION,
            name: "key_codec.META_PARTITION",
            note: "partition metadata [0x12][table_id][partition_id]",
        },
        TagDoc {
            tag: KEY_SEQUENCE_RUNTIME,
            name: "key_codec.META_SEQUENCE",
            note: "sequence runtime value",
        },
        TagDoc {
            tag: KEY_2PC_WAL,
            name: "key_codec.META_2PC_WAL",
            note: "multi-partition roll-forward WAL",
        },
        TagDoc {
            tag: META_COUNTER,
            name: "META_COUNTER",
            note: "id counters [0x15][name]",
        },
        TagDoc {
            tag: META_SEQUENCE_CATALOG,
            name: "META_SEQUENCE_CATALOG",
            note: "sequence definitions",
        },
        TagDoc {
            tag: META_CATALOG_HEADER,
            name: "META_CATALOG_HEADER",
            note: "12-byte CatalogHeader; shares leading byte 0x17 with redb partition lifecycle [0x17][partition u64]",
        },
        TagDoc {
            tag: META_PARTITION_BUCKET,
            name: "META_PARTITION_BUCKET",
            note: "interval partition bucket guard",
        },
        TagDoc {
            tag: META_VIEW_CATALOG,
            name: "META_VIEW_CATALOG",
            note: "view definitions [0x19][view_id]",
        },
        TagDoc {
            tag: META_STORAGE_FORMAT_MARKER,
            name: "kv::FORMAT_MARKER_KEY",
            note: "storage-owned marker key, value b\"TRIXDB\\x01\"",
        },
        TagDoc {
            tag: META_NAMESPACE_CATALOG,
            name: "META_NAMESPACE_CATALOG",
            note: "schema -> stable user id",
        },
        TagDoc {
            tag: META_PRINCIPAL,
            name: "META_PRINCIPAL",
            note: "principal records",
        },
        TagDoc {
            tag: META_GRANT,
            name: "META_GRANT",
            note: "grant records",
        },
        TagDoc {
            tag: META_PASSWORD,
            name: "META_PASSWORD",
            note: "password verifiers",
        },
        TagDoc {
            tag: META_COMMENT_CATALOG,
            name: "META_COMMENT_CATALOG",
            note: "table/column comments",
        },
        TagDoc {
            tag: META_SYNONYM_CATALOG,
            name: "META_SYNONYM_CATALOG",
            note: "synonym targets",
        },
        TagDoc {
            tag: META_TABLE_EXT_CATALOG,
            name: "META_TABLE_EXT_CATALOG",
            note: "table extras [0x21][table_id]",
        },
        TagDoc {
            tag: META_PROGRAM_UNIT_CATALOG,
            name: "META_PROGRAM_UNIT_CATALOG",
            note: "stored program units [0x22][kind][schema][0][name]",
        },
        TagDoc {
            tag: META_UPGRADE_PENDING,
            name: "META_UPGRADE_PENDING",
            note: "incomplete copy-upgrade marker [0x23]",
        },
    ];

    /// Records that are not TLV objects. `tag` is the key prefix.
    pub const RECORD_LAYOUTS: &[TagDoc] = &[
        TagDoc {
            tag: META_NAMESPACE_CATALOG,
            name: "namespace",
            note: "key [0x1B][schema]; value user id u64 BE",
        },
        TagDoc {
            tag: META_PRINCIPAL,
            name: "principal",
            note: "key [0x1C][name]; value [kind 1 user, 2 role][id u64 BE][version u64 BE]; 9-byte legacy value is version 0",
        },
        TagDoc {
            tag: META_GRANT,
            name: "grant",
            note: "key [0x1D][grantee u64][grantor u64][privilege 1 system name, 2 role u64, 3 class action object, 4 owner 0 name]; value [option u8][version u64 BE]; 1-byte legacy value is version 0",
        },
        TagDoc {
            tag: META_PASSWORD,
            name: "password",
            note: "key [0x1E][user id u64 BE]; value postcard PasswordVerifiers",
        },
        TagDoc {
            tag: META_COMMENT_CATALOG,
            name: "comment",
            note: "key [0x1F][1 table, 2 column][schema][0][table]([0][column]); value [0xFF][version u64 BE][text]; bare UTF-8 legacy value is version 0",
        },
        TagDoc {
            tag: META_SYNONYM_CATALOG,
            name: "synonym",
            note: "key [0x20][schema][0][name]; value [target schema][0][target name][0][version u64 BE]; legacy value has no version trailer",
        },
    ];

    pub const VIEW_FIELDS: &[TagDoc] = &[
        TagDoc {
            tag: 1,
            name: "id",
            note: "u32",
        },
        TagDoc {
            tag: 2,
            name: "schema",
            note: "string",
        },
        TagDoc {
            tag: 3,
            name: "name",
            note: "string",
        },
        TagDoc {
            tag: 4,
            name: "query_sql",
            note: "stored query text",
        },
        TagDoc {
            tag: 5,
            name: "columns",
            note: "nested list of ColumnDef",
        },
        TagDoc {
            tag: 6,
            name: "creation",
            note: "CreationContext",
        },
        TagDoc {
            tag: 7,
            name: "spelling",
            note: "declared view spelling",
        },
        TagDoc {
            tag: VIEW_DEFINITION_VERSION,
            name: "definition_version",
            note: "u64; absent = 0",
        },
        TagDoc {
            tag: 9,
            name: "algorithm",
            note: "MySQL ViewAlgorithm tag; absent = Undefined",
        },
        TagDoc {
            tag: 10,
            name: "rights",
            note: "RightsPolicy tag; absent = Definer",
        },
        TagDoc {
            tag: 11,
            name: "check_option",
            note: "MySQL ViewCheckOption tag; absent = None",
        },
        TagDoc {
            tag: 12,
            name: "definer_user",
            note: "MySQL definer account user; absent = schema owner",
        },
        TagDoc {
            tag: 13,
            name: "definer_host",
            note: "MySQL definer account host; absent = %",
        },
        TagDoc {
            tag: 14,
            name: "definer_id",
            note: "u64 principal id; absent = creation owner/embedded",
        },
    ];

    pub const SEQUENCE_FIELDS: &[TagDoc] = &[
        TagDoc {
            tag: 1,
            name: "id",
            note: "u32",
        },
        TagDoc {
            tag: 2,
            name: "schema",
            note: "string",
        },
        TagDoc {
            tag: 3,
            name: "name",
            note: "string",
        },
        TagDoc {
            tag: 4,
            name: "start",
            note: "i64",
        },
        TagDoc {
            tag: 5,
            name: "increment",
            note: "i64",
        },
        TagDoc {
            tag: 6,
            name: "min_value",
            note: "optional i64",
        },
        TagDoc {
            tag: 7,
            name: "max_value",
            note: "optional i64",
        },
        TagDoc {
            tag: 8,
            name: "cycle",
            note: "bool",
        },
        TagDoc {
            tag: SEQUENCE_DEFINITION_VERSION,
            name: "definition_version",
            note: "u64; absent = 0",
        },
    ];

    pub const OBJECT_KINDS: &[TagDoc] = &[
        TagDoc {
            tag: OBJECT_TABLE,
            name: "KIND_TABLE",
            note: "TableDef TLV envelope",
        },
        TagDoc {
            tag: OBJECT_VIEW,
            name: "KIND_VIEW",
            note: "ViewDef TLV envelope",
        },
        TagDoc {
            tag: OBJECT_SEQUENCE,
            name: "KIND_SEQUENCE",
            note: "SequenceDef TLV envelope",
        },
        TagDoc {
            tag: OBJECT_PARTITION_META,
            name: "KIND_PARTITION_META",
            note: "PartitionMeta TLV envelope",
        },
        TagDoc {
            tag: OBJECT_TABLE_EXTRAS,
            name: "KIND_TABLE_EXTRAS",
            note: "TableExtras TLV envelope",
        },
    ];

    pub const COLUMN_FIELDS: &[TagDoc] = &[
        TagDoc {
            tag: 1,
            name: "name",
            note: "canonical lookup name",
        },
        TagDoc {
            tag: 2,
            name: "data_type",
            note: "canonical DataType bytes",
        },
        TagDoc {
            tag: 3,
            name: "nullable",
            note: "bool",
        },
        TagDoc {
            tag: 4,
            name: "hidden",
            note: "bool (rowid/function index)",
        },
        TagDoc {
            tag: 5,
            name: "default_sql",
            note: "stored default text",
        },
        TagDoc {
            tag: 6,
            name: "spelling",
            note: "declared identifier spelling (display only)",
        },
        TagDoc {
            tag: 7,
            name: "declared",
            note: "legacy MySQL COLUMN_TYPE declaration provenance",
        },
        TagDoc {
            tag: 8,
            name: "domain",
            note: "validated typed Domain TLV (new records)",
        },
        TagDoc {
            tag: 9,
            name: "domain_provenance",
            note: "CanonicalType=1, Declaration=2, LegacyUnknown=3",
        },
        TagDoc {
            tag: 10,
            name: "default_creation",
            note: "CreationContext of the default; absent = table creation",
        },
    ];

    pub const CREATION_FIELDS: &[TagDoc] = &[
        TagDoc {
            tag: 1,
            name: "dialect",
            note: "1 Oracle, 2 MySql",
        },
        TagDoc {
            tag: 2,
            name: "schema",
            note: "string",
        },
        TagDoc {
            tag: 3,
            name: "empty_string_as_null",
            note: "bool byte",
        },
        TagDoc {
            tag: 4,
            name: "settings",
            note: "BindSettings; absent = defaults",
        },
        TagDoc {
            tag: 5,
            name: "owner_id",
            note: "u64 principal id; absent = none",
        },
        TagDoc {
            tag: 6,
            name: "strict_vendor",
            note: "byte 1; absent = false",
        },
        TagDoc {
            tag: 7,
            name: "sql_mode",
            note: "u64 MySQL mode bits; absent = the server default",
        },
        TagDoc {
            tag: 8,
            name: "collation",
            note: "u32 MySQL collation of literals; present with sql_mode",
        },
        TagDoc {
            tag: 9,
            name: "client",
            note: "u32 default collation of character_set_client; present with sql_mode",
        },
        TagDoc {
            tag: 10,
            name: "release",
            note: "byte 11; absent = the current release",
        },
    ];

    pub const BIND_SETTINGS_FIELDS: &[TagDoc] = &[
        TagDoc {
            tag: 1,
            name: "date_format",
            note: "optional string",
        },
        TagDoc {
            tag: 2,
            name: "timestamp_format",
            note: "optional string",
        },
        TagDoc {
            tag: 3,
            name: "time_zone_minutes",
            note: "i64",
        },
        TagDoc {
            tag: 4,
            name: "time_zone_region",
            note: "optional string",
        },
    ];

    pub const CHECK_FIELDS: &[TagDoc] = &[
        TagDoc {
            tag: 1,
            name: "name",
            note: "string",
        },
        TagDoc {
            tag: 2,
            name: "expr_sql",
            note: "stored predicate text",
        },
        TagDoc {
            tag: 3,
            name: "creation",
            note: "CreationContext; absent = table creation",
        },
        TagDoc {
            tag: 4,
            name: "enabled",
            note: "bool; absent = enabled",
        },
        TagDoc {
            tag: 5,
            name: "validated",
            note: "bool; absent = validated",
        },
    ];

    pub const COLUMN_EXTRAS_FIELDS: &[TagDoc] = &[
        TagDoc {
            tag: 1,
            name: "name",
            note: "column name",
        },
        TagDoc {
            tag: 2,
            name: "default_on_null",
            note: "bool",
        },
        TagDoc {
            tag: 3,
            name: "generated_expr_sql",
            note: "stored expression text",
        },
        TagDoc {
            tag: 4,
            name: "identity",
            note: "IdentityDef",
        },
        TagDoc {
            tag: 5,
            name: "generated_creation",
            note: "CreationContext; absent = table creation",
        },
    ];

    /// Program unit values are `b"TXPU\x01"` followed by these fields; a value
    /// without the magic is legacy raw source.
    pub const PROGRAM_UNIT_FIELDS: &[TagDoc] = &[
        TagDoc {
            tag: 1,
            name: "creation",
            note: "CreationContext",
        },
        TagDoc {
            tag: 2,
            name: "rights",
            note: "1 Definer, 2 CurrentUser",
        },
        TagDoc {
            tag: 3,
            name: "owner_id",
            note: "u64 principal id; 0 none",
        },
        TagDoc {
            tag: 4,
            name: "source",
            note: "CREATE text",
        },
        TagDoc {
            tag: 5,
            name: "definition_version",
            note: "u64; absent = legacy version 0",
        },
        TagDoc {
            tag: 6,
            name: "references",
            note: "nested list of schema NUL name; absent = none",
        },
    ];

    pub const TABLE_FIELDS: &[TagDoc] = &[
        TagDoc {
            tag: 1,
            name: "id",
            note: "u32",
        },
        TagDoc {
            tag: 2,
            name: "schema",
            note: "string",
        },
        TagDoc {
            tag: 3,
            name: "name",
            note: "string",
        },
        TagDoc {
            tag: 4,
            name: "columns",
            note: "nested list of ColumnDef",
        },
        TagDoc {
            tag: 5,
            name: "primary_key",
            note: "column slots u32 BE list",
        },
        TagDoc {
            tag: 6,
            name: "indexes",
            note: "nested list of IndexDef",
        },
        TagDoc {
            tag: 7,
            name: "partition",
            note: "optional PartitionSpec",
        },
        TagDoc {
            tag: 8,
            name: "creation",
            note: "CreationContext",
        },
        TagDoc {
            tag: 9,
            name: "spelling",
            note: "declared table spelling",
        },
        TagDoc {
            tag: 10,
            name: "checks",
            note: "nested list of CheckDef",
        },
        TagDoc {
            tag: 11,
            name: "foreign_keys",
            note: "nested list of ForeignKeyDef",
        },
        TagDoc {
            tag: 12,
            name: "definition_version",
            note: "u64; absent = legacy version 0",
        },
        TagDoc {
            tag: 13,
            name: "dependencies",
            note: "nested list: 1 kind, 2 name, 3 target id, 4 version",
        },
    ];

    /// Object version fields of the view and sequence envelopes.
    pub const VIEW_DEFINITION_VERSION: u8 = 8;
    pub const SEQUENCE_DEFINITION_VERSION: u8 = 9;

    pub const INDEX_FIELDS: &[TagDoc] = &[
        TagDoc {
            tag: 1,
            name: "id",
            note: "u32",
        },
        TagDoc {
            tag: 2,
            name: "name",
            note: "string",
        },
        TagDoc {
            tag: 3,
            name: "columns",
            note: "nested IndexColumnDef list",
        },
        TagDoc {
            tag: 4,
            name: "unique",
            note: "bool",
        },
        TagDoc {
            tag: 5,
            name: "kind",
            note: "1 PrimaryAlias, 2 Secondary",
        },
        TagDoc {
            tag: 6,
            name: "nulls",
            note: "1 ExemptAllNull, 2 ExemptAnyNull",
        },
        TagDoc {
            tag: 7,
            name: "spelling",
            note: "declared index spelling",
        },
        TagDoc {
            tag: 8,
            name: "constraint",
            note: "1 PrimaryKey, 2 Unique, absent bare index",
        },
        TagDoc {
            tag: 9,
            name: "enabled",
            note: "bool; absent = enabled",
        },
        TagDoc {
            tag: 10,
            name: "validated",
            note: "bool; absent = validated",
        },
    ];

    pub const DATATYPE_TAGS: &[TagDoc] = &[
        TagDoc {
            tag: DATA_TYPE_DECIMAL,
            name: "Decimal",
            note: "optional precision u8, optional scale i8",
        },
        TagDoc {
            tag: DATA_TYPE_INT64,
            name: "Int64",
            note: "empty payload",
        },
        TagDoc {
            tag: DATA_TYPE_FLOAT64,
            name: "Float64",
            note: "empty payload",
        },
        TagDoc {
            tag: DATA_TYPE_VARCHAR,
            name: "Varchar",
            note: "presence + optional max_len u32",
        },
        TagDoc {
            tag: DATA_TYPE_TIMESTAMP,
            name: "Timestamp",
            note: "precision u8 <= 9",
        },
        TagDoc {
            tag: DATA_TYPE_BYTES,
            name: "Bytes",
            note: "empty payload",
        },
        TagDoc {
            tag: DATA_TYPE_BOOL,
            name: "Bool",
            note: "empty payload",
        },
        TagDoc {
            tag: DATA_TYPE_DATE,
            name: "Date",
            note: "Oracle DATE",
        },
        TagDoc {
            tag: DATA_TYPE_DATEONLY,
            name: "DateOnly",
            note: "MySQL DATE",
        },
        TagDoc {
            tag: DATA_TYPE_TIMESTAMPTZ,
            name: "TimestampTz",
            note: "stored offset",
        },
        TagDoc {
            tag: DATA_TYPE_TIME,
            name: "Time",
            note: "precision u8 <= 6",
        },
        TagDoc {
            tag: DATA_TYPE_INTERVAL_YM,
            name: "IntervalYm",
            note: "precision u8",
        },
        TagDoc {
            tag: DATA_TYPE_INTERVAL_DS,
            name: "IntervalDs",
            note: "day_precision u8, fraction_precision u8",
        },
        TagDoc {
            tag: DATA_TYPE_JSON,
            name: "Json",
            note: "empty payload",
        },
        TagDoc {
            tag: DATA_TYPE_UUID,
            name: "Uuid",
            note: "empty payload",
        },
        TagDoc {
            tag: DATA_TYPE_UNSIGNED,
            name: "Unsigned",
            note: "bits u8 in {8,16,24,32,64}",
        },
        TagDoc {
            tag: DATA_TYPE_ENUM,
            name: "Enum",
            note: "length-prefixed UTF-8 members",
        },
        TagDoc {
            tag: DATA_TYPE_TIMESTAMP_LTZ,
            name: "TimestampLtz",
            note: "instant/local zone",
        },
        TagDoc {
            tag: DATA_TYPE_BLOB,
            name: "Blob",
            note: "binary delivered through a LOB locator",
        },
    ];

    pub const ROW_AND_KEY_TAGS: &[TagDoc] = &[
        TagDoc {
            tag: KIND_ROW,
            name: "KIND_ROW",
            note: "row key prefix [table_id][0x01]",
        },
        TagDoc {
            tag: KIND_INDEX,
            name: "KIND_INDEX",
            note: "index key prefix [table_id][0x02][index_id]",
        },
        TagDoc {
            tag: KIND_PRIMARY_KEY_GUARD,
            name: "KIND_PRIMARY_KEY_GUARD",
            note: "partition-zero PK guard",
        },
        TagDoc {
            tag: KIND_UNIQUE_INDEX_GUARD,
            name: "KIND_UNIQUE_INDEX_GUARD",
            note: "partition-zero unique guard",
        },
        TagDoc {
            tag: ROW_FORMAT_V1,
            name: "ROW_FORMAT_V1",
            note: "legacy postcard row payload",
        },
        TagDoc {
            tag: ROW_FORMAT_V2,
            name: "ROW_FORMAT_V2",
            note: "offset-table row payload",
        },
    ];
}

/// Read-only inspection report for an existing database's catalog (G11.C).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogInspection {
    pub header: CatalogHeader,
    pub legacy_v1_format: bool,
    /// The store is the destination of a copy upgrade that never completed.
    pub incomplete_copy: bool,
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
        Some(bytes) => (CatalogHeader::decode(&bytes)?, false),
        None => (
            CatalogHeader {
                major: 1,
                minor: 0,
                required: FeatureBits(0),
            },
            true,
        ),
    };
    let incomplete_copy = txn.get(0, &[tag_registry::META_UPGRADE_PENDING])?.is_some();
    let compatible = !incomplete_copy && header.check_compatible().is_ok();
    // Inspect through an unchecked state decode so an incompatible newer
    // header still yields a report rather than an error.
    let state = Catalog::read_state_for_inspection(&txn)?;
    let mut notes = Vec::new();
    if incomplete_copy {
        notes.push("incomplete upgrade copy; discard it and upgrade the source again".into());
    }
    if legacy_v1_format {
        notes.push(
            "v1 catalog without explicit header; eligible for copy-based upgrade to v2.0".into(),
        );
    }
    if !legacy_v1_format && header.major < CATALOG_MAJOR {
        notes.push(format!(
            "catalog header {}.{} is older than current {}.{}",
            header.major, header.minor, CATALOG_MAJOR, CATALOG_MINOR
        ));
    }
    Ok(CatalogInspection {
        header,
        legacy_v1_format,
        incomplete_copy,
        table_count: state.tables().count(),
        view_count: state.views().count(),
        sequence_count: state.sequences_list().count(),
        program_unit_count: state.program_units().count(),
        principal_count: state.principals().count(),
        compatible,
        notes,
    })
}

fn failed(detail: impl std::fmt::Display) -> DbError {
    DbError::Storage(format!(
        "catalog upgrade failed: {detail}; the source was not modified"
    ))
}

/// A destination writer that commits bounded batches while the copy marker is
/// installed. The destination is private until the complete copy is verified,
/// so intermediate commits cannot expose a partially upgraded database.
pub struct UpgradeWriter<'a> {
    storage: &'a Storage,
    txn: Option<Transaction>,
    pending_bytes: usize,
    limit: usize,
}

impl<'a> UpgradeWriter<'a> {
    /// Default commit batch threshold in encoded key and value bytes.
    pub const DEFAULT_BATCH_BYTES: usize = 1 << 20;

    pub fn new(storage: &'a Storage) -> Result<Self, DbError> {
        Ok(Self {
            storage,
            txn: Some(storage.begin()?),
            pending_bytes: 0,
            limit: Self::DEFAULT_BATCH_BYTES,
        })
    }

    fn txn(&mut self) -> Result<&mut Transaction, DbError> {
        if self.txn.is_none() {
            self.txn = Some(self.storage.begin()?);
        }
        Ok(self.txn.as_mut().expect("transaction opened"))
    }

    pub fn put(
        &mut self,
        partition: PartitionId,
        key: Vec<u8>,
        value: Vec<u8>,
    ) -> Result<(), DbError> {
        self.pending_bytes = self
            .pending_bytes
            .saturating_add(key.len())
            .saturating_add(value.len());
        self.txn()?.put(partition, key, value);
        if self.pending_bytes >= self.limit {
            self.flush()?;
        }
        Ok(())
    }

    pub fn delete(&mut self, partition: PartitionId, key: Vec<u8>) -> Result<(), DbError> {
        self.pending_bytes = self.pending_bytes.saturating_add(key.len());
        self.txn()?.delete(partition, key);
        if self.pending_bytes >= self.limit {
            self.flush()?;
        }
        Ok(())
    }

    pub fn get(&self, partition: PartitionId, key: &[u8]) -> Result<Option<Vec<u8>>, DbError> {
        match &self.txn {
            Some(txn) => txn.get(partition, key),
            None => Ok(self.storage.committed_get(partition, key)?.1),
        }
    }

    pub fn contains_key(&self, partition: PartitionId, key: &[u8]) -> Result<bool, DbError> {
        match &self.txn {
            Some(txn) => txn.contains_key(partition, key),
            None => Ok(self.storage.committed_get(partition, key)?.1.is_some()),
        }
    }

    pub fn flush(&mut self) -> Result<(), DbError> {
        if let Some(txn) = self.txn.take() {
            txn.commit()?;
        }
        self.pending_bytes = 0;
        Ok(())
    }
}

/// Half-open key range of every row, index entry or guard derived from a
/// table's rows. These records are rebuilt by the row codec owner rather than
/// copied byte for byte.
struct DerivedRanges {
    ranges: Vec<(Vec<u8>, Vec<u8>)>,
}

impl DerivedRanges {
    fn new(state: &CatalogState, partition: PartitionId) -> Self {
        let mut ranges = Vec::new();
        for table in state.tables() {
            ranges.push((
                key_codec::row_prefix(table.id),
                key_codec::row_prefix_end(table.id),
            ));
            for index in table.physical_indexes() {
                ranges.push(key_codec::index_range(table.id, index.id));
            }
            if partition == 0 {
                ranges.push(prefix_range(table.id, tag_registry::KIND_PRIMARY_KEY_GUARD));
                ranges.push(prefix_range(
                    table.id,
                    tag_registry::KIND_UNIQUE_INDEX_GUARD,
                ));
            }
        }
        ranges.sort_by(|left, right| left.0.cmp(&right.0));
        Self { ranges }
    }

    fn contains(&self, key: &[u8]) -> bool {
        let next = self
            .ranges
            .partition_point(|(start, _)| start.as_slice() <= key);
        let Some((_, end)) = next.checked_sub(1).and_then(|index| self.ranges.get(index)) else {
            return false;
        };
        key < end.as_slice()
    }
}

fn prefix_range(table_id: u32, kind: u8) -> (Vec<u8>, Vec<u8>) {
    let mut start = Vec::with_capacity(5);
    start.extend_from_slice(&table_id.to_be_bytes());
    start.push(kind);
    let end = key_codec::prefix_successor(&start).unwrap_or_else(|| {
        let mut end = start.clone();
        end.push(0xff);
        end
    });
    (start, end)
}

/// Copy every logical record of `source` into the empty `dest` under the
/// current catalog header, leaving `source` unmodified (G11.C).
///
/// `dest` carries an incomplete-copy marker, refused on open, from before the
/// first record until the single commit that removes it after `verify`
/// succeeds. The copy is written in bounded batches; `rebuild` recreates every
/// row key, index entry and uniqueness guard from validated row payloads;
/// `verify` compares the logical rows and all derived state of the destination
/// against the source before that final commit.
pub fn upgrade_catalog_copy(
    source: &Storage,
    dest: &Storage,
    rebuild: impl FnOnce(
        &CatalogState,
        &Transaction,
        &mut UpgradeWriter<'_>,
        &[PartitionId],
    ) -> Result<(), DbError>,
    verify: impl FnOnce(&CatalogState, &Transaction, &Storage) -> Result<(), DbError>,
) -> Result<CatalogInspection, DbError> {
    if source.same_storage(dest) {
        return Err(failed("the source and destination are the same store"));
    }
    let source_report = inspect_catalog(source)?;
    if !source_report.compatible {
        return Err(failed(format_args!(
            "the source catalog is not readable by this version ({:?})",
            source_report.header
        )));
    }
    let partitions = source.live_partition_ids()?;
    let dropped_partitions = source.dropped_partition_ids()?;
    let src_txn = source.begin()?;
    let state = Catalog::read_state(&src_txn)?;
    verify_references(&state, &src_txn)?;

    // Refuse a destination that already holds data in ANY of its partitions,
    // including partitions absent from the source directory.
    {
        let probe = dest.begin()?;
        for partition in dest.live_partition_ids()? {
            let mut occupied = false;
            probe.for_each_key(partition, &mut |key, _value| {
                occupied |= !is_storage_private_key(partition, key);
                Ok(())
            })?;
            if occupied {
                return Err(failed("the destination is not empty"));
            }
        }
    }

    let pending = vec![tag_registry::META_UPGRADE_PENDING];
    let header_key = [tag_registry::META_CATALOG_HEADER];
    // Records that are content of the source, as opposed to a backend's
    // bookkeeping and the header this upgrade writes itself.
    let logical = |partition: PartitionId, key: &[u8]| {
        !is_storage_private_key(partition, key)
            && !(partition == 0 && (key == header_key || key == pending.as_slice()))
    };

    // Install the incomplete marker before creating any destination state or
    // copying any record, so an interruption at every later boundary leaves a
    // destination that normal open refuses.
    install_pending_marker(dest, &pending)?;
    for partition in &partitions {
        dest.ensure_partition(*partition)?;
    }
    for partition in &dropped_partitions {
        if partitions.contains(partition) {
            return Err(failed(format_args!(
                "partition {partition} is both live and dropped in the source"
            )));
        }
        dest.ensure_partition(*partition)?;
        dest.mark_partition_dropped(*partition)?;
    }

    let mut writer = UpgradeWriter::new(dest)?;
    for partition in &partitions {
        let derived = DerivedRanges::new(&state, *partition);
        src_txn.for_each_key(*partition, &mut |key, value| {
            if logical(*partition, key) && !derived.contains(key) {
                // Catalog object records are rewritten into the current codec
                // rather than copied as legacy bytes, so the destination's
                // versioned header always describes the format it holds.
                let stored = if *partition == 0 {
                    match key.first() {
                        Some(&tag_registry::KEY_TABLE_CATALOG) => {
                            let table = crate::catalog_codec::decode_table_legacy(value)
                                .map_err(|e| failed(format_args!("source table decode: {e}")))?;
                            crate::catalog_codec::encode_table(&table)
                        }
                        Some(&tag_registry::META_VIEW_CATALOG) => {
                            let view = crate::catalog_codec::decode_view(value)
                                .map_err(|e| failed(format_args!("source view decode: {e}")))?;
                            crate::catalog_codec::encode_view(&view)
                        }
                        Some(&tag_registry::META_SEQUENCE_CATALOG) => {
                            let sequence = crate::catalog_codec::decode_sequence(value)
                                .map_err(|e| failed(format_args!("source sequence decode: {e}")))?;
                            crate::catalog_codec::encode_sequence(&sequence)
                        }
                        _ => value.to_vec(),
                    }
                } else {
                    value.to_vec()
                };
                writer.put(*partition, key.to_vec(), stored)?;
            }
            Ok(())
        })?;
    }
    rebuild(&state, &src_txn, &mut writer, &partitions)?;
    writer.flush()?;
    verify(&state, &src_txn, dest)?;

    // Only now, with rows and derived state proved equal, finalize the header
    // and remove the marker in one commit.
    let mut final_txn = dest.begin()?;
    final_txn.delete(0, pending);
    final_txn.put(0, header_key.to_vec(), CatalogHeader::default().encode());
    final_txn.commit()?;

    // Reopen from committed state before reporting success.
    if dest.live_partition_ids()? != partitions
        || dest.dropped_partition_ids()? != dropped_partitions
    {
        return Err(failed(
            "partition lifecycle differs from the source after copy",
        ));
    }
    let committed = Catalog::read_state(&dest.begin()?)?;
    if let Some(kind) = state.contents_difference(&committed) {
        return Err(failed(format_args!("the committed {kind} differ")));
    }
    // Only now, with the copy proved equal, give records without an owner id
    // the real one.
    crate::catalog::assign_missing_owners(dest, &committed)?;
    inspect_catalog(dest)
}

fn install_pending_marker(dest: &Storage, pending: &[u8]) -> Result<(), DbError> {
    let mut marker = dest.begin()?;
    marker.put(0, pending.to_vec(), Vec::new());
    marker.commit()?;
    Ok(())
}

/// Check that catalog records refer only to objects the catalog holds.
fn verify_references(state: &CatalogState, txn: &Transaction) -> Result<(), DbError> {
    use crate::principal::{BUILTIN_ROLES, ObjectClass, PUBLIC_ID, Privilege, SYS_ID};
    use trixdb_storage::key_codec;

    let name_index = |schema: &str, name: &str, id: u32| -> Result<(), DbError> {
        let stored = txn.get(0, &key_codec::meta_name_index_key(schema, name))?;
        if stored.as_deref() != Some(id.to_be_bytes().as_slice()) {
            return Err(failed(format_args!(
                "the name index of {schema}.{name} does not point at object {id}"
            )));
        }
        Ok(())
    };
    for table in state.tables() {
        name_index(&table.schema, &table.name, table.id)?;
        for key in &table.foreign_keys {
            let parent = state.table(&key.parent_schema, &key.parent_table);
            if parent.is_none_or(|parent| {
                key.parent_columns
                    .iter()
                    .any(|slot| *slot >= parent.columns.len())
            }) {
                return Err(failed(format_args!(
                    "foreign key {} refers to a missing parent",
                    key.name
                )));
            }
        }
    }
    for view in state.views() {
        name_index(&view.schema, &view.name, view.id)?;
    }
    for sequence in state.sequences_list() {
        crate::catalog::read_sequence_state(txn, sequence.id)?;
    }
    for (key, _) in crate::catalog::scan_prefix(txn, 0, &[tag_registry::KEY_PARTITION])? {
        let table = key
            .get(1..5)
            .and_then(|bytes| bytes.try_into().ok())
            .map(u32::from_be_bytes);
        if table.and_then(|id| state.table_by_id(id)).is_none() {
            return Err(failed("partition metadata belongs to no table"));
        }
    }
    for (key, _) in crate::catalog::scan_prefix(txn, 0, &[tag_registry::META_TABLE_EXT_CATALOG])? {
        let table = key
            .get(1..5)
            .and_then(|bytes| bytes.try_into().ok())
            .map(u32::from_be_bytes)
            .and_then(|id| state.table_by_id(id))
            .ok_or_else(|| failed("table extras belong to no table"))?;
        let Some(extras) = state.table_extras(table.id) else {
            continue;
        };
        for identity in extras.columns.values().filter_map(|c| c.identity.as_ref()) {
            if state
                .sequence(&identity.sequence_schema, &identity.sequence_name)
                .is_none()
            {
                return Err(failed(format_args!(
                    "identity sequence {} is missing",
                    identity.sequence_name
                )));
            }
        }
    }
    let mut holders: std::collections::BTreeSet<u64> = [PUBLIC_ID, SYS_ID].into_iter().collect();
    holders.extend(BUILTIN_ROLES.iter().map(|(_, id)| *id));
    holders.extend(state.principals().map(|(_, principal)| principal.id));
    holders.extend(state.namespaces().into_iter().map(|(_, id)| id));
    for (grant, _) in state.grants() {
        let target_known = match &grant.privilege {
            Privilege::Role(role) => holders.contains(role),
            Privilege::Object { class, object, .. } => match class {
                ObjectClass::Table => state.table_by_id(*object).is_some(),
                ObjectClass::View => state.views().any(|view| view.id == *object),
                ObjectClass::Sequence => state.sequences_list().any(|s| s.id == *object),
            },
            Privilege::System(_) | Privilege::Execute { .. } => true,
        };
        if !target_known || !holders.contains(&grant.grantee) || !holders.contains(&grant.grantor) {
            return Err(failed(format_args!(
                "a grant refers to a missing principal or object: {grant:?}"
            )));
        }
    }
    Ok(())
}
