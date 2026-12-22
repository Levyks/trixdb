//! Versioned catalog header and the registry of persisted tags.

use serde::{Deserialize, Serialize};
use trixdb_core::DbError;
use trixdb_storage::Transaction;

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

/// Read and validate the catalog header. A store without one has no catalog
/// objects yet: the first write of one stamps it.
pub fn check_header_in_txn(txn: &Transaction) -> Result<Option<CatalogHeader>, DbError> {
    match txn.get(0, &[tag_registry::META_CATALOG_HEADER])? {
        Some(bytes) => {
            let header = CatalogHeader::decode(&bytes)?;
            header.check_compatible()?;
            Ok(Some(header))
        }
        None => Ok(None),
    }
}

/// Stamp the current header on a catalog-defining write if it is absent.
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
    ];
}
