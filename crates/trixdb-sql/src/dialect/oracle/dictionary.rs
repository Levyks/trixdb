//! Oracle data dictionary provider: USER_/ALL_/DBA_ families, DUAL, V$ views.
//!
//! Every Oracle naming rule and row shape lives here: the PUBLIC synonym
//! fallback for unqualified dictionary names, SYS ownership of the
//! dictionary, and the USER_/ALL_/DBA_ visibility split. Privilege decisions,
//! definition validity, trigger headers and partition scans come from the
//! engine through [`RelationHost`]. Row projections derive from the one
//! canonical catalog; nothing Oracle-shaped is stored.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use trixdb_catalog::{
    BoundRequest, CatalogState, ConstraintProvenance, DeleteRule, ForeignKeyDef, ObjectClass,
    ObjectRef, PUBLIC_ID, Privilege, ProgramUnitDef, ProgramUnitKind, RelationCursor, RelationHost,
    RelationRequest, SYS_ID, SequenceDef, SynonymDef, TableDef, ViewDef, VirtualRelation,
    builtin_role_id,
};
use trixdb_core::datetime::timestamp_to_string;
use trixdb_core::{
    ColumnMeta, ConstraintState, DataType, DbError, PartitionBoundValue, PartitionBounds,
    PartitionMeta, PartitionSpec, Row, TextKind, Value,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VirtualTable {
    Dual,
    SessionPrivs,
    SessionRoles,
    AllMviewLogs,
    AllDimensions,
    AllQueueTables,
    AllDbLinks,
    AllContext,
    AllCredentials,

    UserTables,
    AllTables,
    DbaTables,
    UserViews,
    AllViews,
    DbaViews,
    UserTabColumns,
    AllTabColumns,
    DbaTabColumns,
    UserIndexes,
    AllIndexes,
    DbaIndexes,
    UserTabPartitions,
    AllTabPartitions,
    DbaTabPartitions,
    Version,
    VSession,
    VDatabase,
    UserUsers,
    AllUsers,
    DbaUsers,
    UserObjects,
    AllObjects,
    DbaObjects,
    UserSequences,
    AllSequences,
    DbaSequences,
    UserIndColumns,
    AllIndColumns,
    DbaIndColumns,
    UserConstraints,
    AllConstraints,
    DbaConstraints,
    UserConsColumns,
    AllConsColumns,
    DbaConsColumns,
    UserTabCols,
    AllTabCols,
    DbaTabCols,
    UserTypes,
    AllTypes,
    DbaTypes,
    AllTriggerCols,
    UserTabPrivs,
    AllTabPrivs,
    DbaTabPrivs,
    AllProcedures,
    AllArguments,
    UserTabComments,
    AllTabComments,
    DbaTabComments,
    UserColComments,
    AllColComments,
    DbaColComments,
    UserSynonyms,
    AllSynonyms,
    DbaSynonyms,
    UserDependencies,
    AllDependencies,
    DbaDependencies,
    UserTriggers,
    AllTriggers,
    DbaTriggers,
    UserSource,
    AllSource,
    DbaSource,
    NlsSessionParameters,
    GlobalName,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewScope {
    User,
    All,
    Dba,
}

impl VirtualTable {
    fn scope(self) -> ViewScope {
        match self {
            Self::UserTables
            | Self::UserViews
            | Self::UserTabColumns
            | Self::UserIndexes
            | Self::UserTabPartitions
            | Self::UserUsers
            | Self::UserObjects
            | Self::UserSequences
            | Self::UserIndColumns
            | Self::UserConstraints
            | Self::UserConsColumns
            | Self::UserTabCols
            | Self::UserTypes
            | Self::UserTabPrivs
            | Self::UserTabComments
            | Self::UserColComments
            | Self::UserSynonyms
            | Self::UserDependencies
            | Self::UserTriggers
            | Self::UserSource => ViewScope::User,
            Self::DbaTables
            | Self::DbaViews
            | Self::DbaTabColumns
            | Self::DbaIndexes
            | Self::DbaTabPartitions
            | Self::DbaUsers
            | Self::DbaObjects
            | Self::DbaSequences
            | Self::DbaIndColumns
            | Self::DbaConstraints
            | Self::DbaConsColumns
            | Self::DbaTabCols
            | Self::DbaTypes
            | Self::DbaTabPrivs
            | Self::DbaTabComments
            | Self::DbaColComments
            | Self::DbaSynonyms
            | Self::DbaDependencies
            | Self::DbaTriggers
            | Self::DbaSource => ViewScope::Dba,
            _ => ViewScope::All,
        }
    }

    fn includes_owner(self) -> bool {
        matches!(self.scope(), ViewScope::All | ViewScope::Dba)
    }
}

fn virtual_table_for_name(name: &str) -> Option<VirtualTable> {
    match name {
        "DUAL" => Some(VirtualTable::Dual),
        "SESSION_PRIVS" => Some(VirtualTable::SessionPrivs),
        "SESSION_ROLES" => Some(VirtualTable::SessionRoles),
        "ALL_MVIEW_LOGS" => Some(VirtualTable::AllMviewLogs),
        "ALL_DIMENSIONS" => Some(VirtualTable::AllDimensions),
        "ALL_QUEUE_TABLES" => Some(VirtualTable::AllQueueTables),
        "ALL_DB_LINKS" => Some(VirtualTable::AllDbLinks),
        "ALL_CONTEXT" => Some(VirtualTable::AllContext),
        "ALL_CREDENTIALS" => Some(VirtualTable::AllCredentials),

        "USER_TABLES" => Some(VirtualTable::UserTables),
        "ALL_TABLES" => Some(VirtualTable::AllTables),
        "DBA_TABLES" => Some(VirtualTable::DbaTables),
        "USER_VIEWS" => Some(VirtualTable::UserViews),
        "ALL_VIEWS" => Some(VirtualTable::AllViews),
        "DBA_VIEWS" => Some(VirtualTable::DbaViews),
        "USER_TAB_COLUMNS" => Some(VirtualTable::UserTabColumns),
        "ALL_TAB_COLUMNS" => Some(VirtualTable::AllTabColumns),
        "DBA_TAB_COLUMNS" => Some(VirtualTable::DbaTabColumns),
        "USER_INDEXES" => Some(VirtualTable::UserIndexes),
        "ALL_INDEXES" => Some(VirtualTable::AllIndexes),
        "DBA_INDEXES" => Some(VirtualTable::DbaIndexes),
        "USER_TAB_PARTITIONS" => Some(VirtualTable::UserTabPartitions),
        "ALL_TAB_PARTITIONS" => Some(VirtualTable::AllTabPartitions),
        "DBA_TAB_PARTITIONS" => Some(VirtualTable::DbaTabPartitions),
        "V$VERSION" => Some(VirtualTable::Version),
        "V$SESSION" => Some(VirtualTable::VSession),
        "V$DATABASE" => Some(VirtualTable::VDatabase),
        "USER_USERS" => Some(VirtualTable::UserUsers),
        "ALL_USERS" => Some(VirtualTable::AllUsers),
        "DBA_USERS" => Some(VirtualTable::DbaUsers),
        "USER_OBJECTS" => Some(VirtualTable::UserObjects),
        "ALL_OBJECTS" => Some(VirtualTable::AllObjects),
        "DBA_OBJECTS" => Some(VirtualTable::DbaObjects),
        "USER_SEQUENCES" => Some(VirtualTable::UserSequences),
        "ALL_SEQUENCES" => Some(VirtualTable::AllSequences),
        "DBA_SEQUENCES" => Some(VirtualTable::DbaSequences),
        "USER_IND_COLUMNS" => Some(VirtualTable::UserIndColumns),
        "ALL_IND_COLUMNS" => Some(VirtualTable::AllIndColumns),
        "DBA_IND_COLUMNS" => Some(VirtualTable::DbaIndColumns),
        "USER_CONSTRAINTS" => Some(VirtualTable::UserConstraints),
        "ALL_CONSTRAINTS" => Some(VirtualTable::AllConstraints),
        "DBA_CONSTRAINTS" => Some(VirtualTable::DbaConstraints),
        "USER_CONS_COLUMNS" => Some(VirtualTable::UserConsColumns),
        "ALL_CONS_COLUMNS" => Some(VirtualTable::AllConsColumns),
        "DBA_CONS_COLUMNS" => Some(VirtualTable::DbaConsColumns),
        "USER_TAB_COLS" => Some(VirtualTable::UserTabCols),
        "ALL_TAB_COLS" => Some(VirtualTable::AllTabCols),
        "DBA_TAB_COLS" => Some(VirtualTable::DbaTabCols),
        "USER_TYPES" => Some(VirtualTable::UserTypes),
        "ALL_TYPES" => Some(VirtualTable::AllTypes),
        "DBA_TYPES" => Some(VirtualTable::DbaTypes),
        "ALL_TRIGGER_COLS" => Some(VirtualTable::AllTriggerCols),
        "USER_TAB_PRIVS" => Some(VirtualTable::UserTabPrivs),
        "ALL_TAB_PRIVS" => Some(VirtualTable::AllTabPrivs),
        "DBA_TAB_PRIVS" => Some(VirtualTable::DbaTabPrivs),
        "ALL_PROCEDURES" => Some(VirtualTable::AllProcedures),
        "ALL_ARGUMENTS" => Some(VirtualTable::AllArguments),
        "NLS_SESSION_PARAMETERS" => Some(VirtualTable::NlsSessionParameters),
        "GLOBAL_NAME" => Some(VirtualTable::GlobalName),
        "USER_TAB_COMMENTS" => Some(VirtualTable::UserTabComments),
        "ALL_TAB_COMMENTS" => Some(VirtualTable::AllTabComments),
        "DBA_TAB_COMMENTS" => Some(VirtualTable::DbaTabComments),
        "USER_COL_COMMENTS" => Some(VirtualTable::UserColComments),
        "ALL_COL_COMMENTS" => Some(VirtualTable::AllColComments),
        "DBA_COL_COMMENTS" => Some(VirtualTable::DbaColComments),
        "USER_SYNONYMS" => Some(VirtualTable::UserSynonyms),
        "USER_DEPENDENCIES" => Some(VirtualTable::UserDependencies),
        "ALL_DEPENDENCIES" => Some(VirtualTable::AllDependencies),
        "DBA_DEPENDENCIES" => Some(VirtualTable::DbaDependencies),
        "ALL_SYNONYMS" => Some(VirtualTable::AllSynonyms),
        "DBA_SYNONYMS" => Some(VirtualTable::DbaSynonyms),
        "USER_TRIGGERS" => Some(VirtualTable::UserTriggers),
        "ALL_TRIGGERS" => Some(VirtualTable::AllTriggers),
        "DBA_TRIGGERS" => Some(VirtualTable::DbaTriggers),
        "USER_SOURCE" => Some(VirtualTable::UserSource),
        "ALL_SOURCE" => Some(VirtualTable::AllSource),
        "DBA_SOURCE" => Some(VirtualTable::DbaSource),
        _ => None,
    }
}

/// Oracle dictionary DATA_TYPE text: the BARE type name with no precision,
/// scale or length parameters — those live in dedicated columns. Driver
/// DECODE cascades match exact names, so this is load-bearing fidelity.
fn base_type_name(data_type: &DataType) -> String {
    match data_type {
        // Integers of another dialect are exact numbers here.
        DataType::Decimal { .. } | DataType::Int64 | DataType::Unsigned { .. } => "NUMBER".into(),
        DataType::BinaryDecimal { .. } => "FLOAT".into(),
        DataType::Float64 => "BINARY_DOUBLE".into(),
        DataType::Float32 => "BINARY_FLOAT".into(),
        DataType::Varchar {
            max_len: Some(DataType::CLOB_LENGTH),
        } => "CLOB".into(),
        DataType::Varchar { .. } | DataType::Enum { .. } => "VARCHAR2".into(),
        DataType::Text(text) => match text.kind {
            TextKind::Varchar2 => "VARCHAR2",
            TextKind::Char => "CHAR",
            TextKind::Nvarchar2 => "NVARCHAR2",
            TextKind::Nchar => "NCHAR",
            TextKind::Long => "LONG",
            TextKind::Nclob => "NCLOB",
        }
        .into(),
        DataType::Timestamp { precision } => format!("TIMESTAMP({precision})"),
        DataType::TimestampTz { precision } => {
            format!("TIMESTAMP({precision}) WITH TIME ZONE")
        }
        DataType::TimestampLtz { precision } => {
            format!("TIMESTAMP({precision}) WITH LOCAL TIME ZONE")
        }
        DataType::Time { .. } => "TIME".into(),
        DataType::IntervalYm { precision } => {
            format!("INTERVAL YEAR({precision}) TO MONTH")
        }
        DataType::IntervalDs {
            day_precision,
            fraction_precision,
        } => format!("INTERVAL DAY({day_precision}) TO SECOND({fraction_precision})"),
        // DateOnly is MySQL-only by construction; an Oracle session can
        // meet it only through cross-dialect inspection, where DATE is the
        // honest nearest Oracle spelling.
        DataType::Date | DataType::DateOnly => "DATE".into(),
        DataType::Bytes | DataType::Raw { .. } => "RAW".into(),
        DataType::LongRaw => "LONG RAW".into(),
        DataType::Blob => "BLOB".into(),
        DataType::Bool => "BOOLEAN".into(),
        DataType::Json => "JSON".into(),
        DataType::Uuid => "UUID".into(),
        DataType::Collated { max_len: None, .. } => "CLOB".into(),
        DataType::Set { .. } | DataType::Collated { .. } => "VARCHAR2".into(),
        DataType::Year | DataType::Bit { .. } => "NUMBER".into(),
        DataType::Geometry { .. } => "BLOB".into(),
        DataType::RowId { universal } => if *universal { "UROWID" } else { "ROWID" }.into(),
    }
}

/// `DATA_LENGTH`: the bytes the declaration reserves.
fn oracle_data_length(data_type: &DataType) -> i64 {
    match data_type {
        DataType::Varchar {
            max_len: Some(DataType::CLOB_LENGTH) | None,
        } => 4000,
        // A length in characters reserves the widest UTF-8 sequence for each.
        DataType::Varchar { max_len: Some(len) } => i64::from(*len).saturating_mul(4).min(4000),
        DataType::Text(text) => {
            let len = i64::from(text.max_len.unwrap_or(4000));
            match text.kind {
                TextKind::Long => 0,
                TextKind::Nclob => 4000,
                TextKind::Nvarchar2 | TextKind::Nchar => (len * 2).min(4000),
                _ if text.bytes => len,
                _ => (len * 4).min(4000),
            }
        }
        DataType::Float64 => 8,
        DataType::Float32 => 4,
        DataType::Decimal { .. }
        | DataType::BinaryDecimal { .. }
        | DataType::Int64
        | DataType::Unsigned { .. } => 22,
        DataType::Date | DataType::DateOnly => 7,
        DataType::Timestamp { precision } | DataType::TimestampLtz { precision } => {
            if *precision == 0 { 7 } else { 11 }
        }
        DataType::TimestampTz { .. } => 13,
        DataType::Time { .. } => 11,
        DataType::IntervalYm { .. } => 5,
        DataType::IntervalDs { .. } => 11,
        DataType::Raw { max_len } => i64::from(*max_len),
        DataType::LongRaw => 0,
        DataType::Bytes | DataType::Blob => 4000,
        DataType::Bool => 1,
        DataType::Json => 8200,
        DataType::Uuid => 36,
        DataType::Collated {
            max_len: Some(len), ..
        } => i64::from(*len).saturating_mul(4).min(4000),
        DataType::Enum { .. }
        | DataType::Set { .. }
        | DataType::Collated { .. }
        | DataType::Geometry { .. } => 4000,
        DataType::Year | DataType::Bit { .. } => 22,
        DataType::RowId { universal } => {
            if *universal {
                4000
            } else {
                10
            }
        }
    }
}

fn oracle_precision_scale(data_type: &DataType) -> (Value, Value) {
    let int = |value: u8| Value::Int64(i64::from(value));
    match data_type {
        // The ANSI integer spellings declare a scale and no precision.
        DataType::Decimal {
            precision: Some(38),
            scale: Some(0),
        } => (Value::Null, Value::Int64(0)),
        DataType::Decimal { precision, scale } => (
            precision.map_or(Value::Null, int),
            match (scale, precision) {
                (Some(scale), _) => Value::Int64(i64::from(*scale)),
                (None, Some(_)) => Value::Int64(0),
                (None, None) => Value::Null,
            },
        ),
        DataType::BinaryDecimal { bits } => (int(*bits), Value::Null),
        DataType::Timestamp { precision }
        | DataType::TimestampTz { precision }
        | DataType::TimestampLtz { precision } => (Value::Null, int(*precision)),
        DataType::IntervalYm { precision } => (int(*precision), Value::Int64(0)),
        DataType::IntervalDs {
            day_precision,
            fraction_precision,
        } => (int(*day_precision), int(*fraction_precision)),
        _ => (Value::Null, Value::Null),
    }
}

/// `CHAR_LENGTH`: the declared length in its own unit.
fn oracle_char_length(data_type: &DataType) -> Value {
    Value::Int64(match data_type.max_text_len() {
        Some(len) if !data_type.is_character_lob() => i64::from(len),
        _ => 0,
    })
}

/// `CHAR_USED`: whether the length counts bytes or characters.
fn oracle_char_used(data_type: &DataType) -> Value {
    match data_type {
        DataType::Varchar {
            max_len: Some(len), ..
        } if *len != DataType::CLOB_LENGTH => Value::Varchar("C".into()),
        DataType::Text(text) if !matches!(text.kind, TextKind::Long | TextKind::Nclob) => {
            Value::Varchar(if text.bytes { "B" } else { "C" }.into())
        }
        _ => Value::Null,
    }
}

fn varchar() -> DataType {
    DataType::Varchar { max_len: None }
}

fn int() -> DataType {
    DataType::Int64
}

fn meta(name: &str, data_type: DataType) -> ColumnMeta {
    ColumnMeta::new(name, data_type, true)
}

/// Reference-nullability column: Oracle dictionary NOT NULL columns must
/// report nullable=false in describe metadata.
fn meta_nn(name: &str, data_type: DataType) -> ColumnMeta {
    ColumnMeta::new(name, data_type, false)
}

fn date() -> DataType {
    DataType::timestamp()
}

fn virtual_schema(table: VirtualTable) -> Vec<ColumnMeta> {
    let mut cols = virtual_schema_raw(table);
    let not_null = reference_not_null(oracle_view_name(table));
    for column in &mut cols {
        column.nullable = !not_null
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&column.name));
    }
    cols
}

fn oracle_view_name(table: VirtualTable) -> &'static str {
    match table {
        VirtualTable::Dual => "DUAL",
        VirtualTable::SessionPrivs => "SESSION_PRIVS",
        VirtualTable::SessionRoles => "SESSION_ROLES",
        VirtualTable::AllMviewLogs => "ALL_MVIEW_LOGS",
        VirtualTable::AllDimensions => "ALL_DIMENSIONS",
        VirtualTable::AllQueueTables => "ALL_QUEUE_TABLES",
        VirtualTable::AllDbLinks => "ALL_DB_LINKS",
        VirtualTable::AllContext => "ALL_CONTEXT",
        VirtualTable::AllCredentials => "ALL_CREDENTIALS",

        VirtualTable::UserTables => "USER_TABLES",
        VirtualTable::AllTables => "ALL_TABLES",
        VirtualTable::DbaTables => "DBA_TABLES",
        VirtualTable::UserViews => "USER_VIEWS",
        VirtualTable::AllViews => "ALL_VIEWS",
        VirtualTable::DbaViews => "DBA_VIEWS",
        VirtualTable::UserTabColumns => "USER_TAB_COLUMNS",
        VirtualTable::AllTabColumns => "ALL_TAB_COLUMNS",
        VirtualTable::DbaTabColumns => "DBA_TAB_COLUMNS",
        VirtualTable::UserIndexes => "USER_INDEXES",
        VirtualTable::AllIndexes => "ALL_INDEXES",
        VirtualTable::DbaIndexes => "DBA_INDEXES",
        VirtualTable::UserTabPartitions => "USER_TAB_PARTITIONS",
        VirtualTable::AllTabPartitions => "ALL_TAB_PARTITIONS",
        VirtualTable::DbaTabPartitions => "DBA_TAB_PARTITIONS",
        VirtualTable::Version => "V$VERSION",
        VirtualTable::VSession => "V$SESSION",
        VirtualTable::VDatabase => "V$DATABASE",
        VirtualTable::UserUsers => "USER_USERS",
        VirtualTable::AllUsers => "ALL_USERS",
        VirtualTable::DbaUsers => "DBA_USERS",
        VirtualTable::UserObjects => "USER_OBJECTS",
        VirtualTable::AllObjects => "ALL_OBJECTS",
        VirtualTable::DbaObjects => "DBA_OBJECTS",
        VirtualTable::UserSequences => "USER_SEQUENCES",
        VirtualTable::AllSequences => "ALL_SEQUENCES",
        VirtualTable::DbaSequences => "DBA_SEQUENCES",
        VirtualTable::UserIndColumns => "USER_IND_COLUMNS",
        VirtualTable::AllIndColumns => "ALL_IND_COLUMNS",
        VirtualTable::DbaIndColumns => "DBA_IND_COLUMNS",
        VirtualTable::UserConstraints => "USER_CONSTRAINTS",
        VirtualTable::AllConstraints => "ALL_CONSTRAINTS",
        VirtualTable::DbaConstraints => "DBA_CONSTRAINTS",
        VirtualTable::UserConsColumns => "USER_CONS_COLUMNS",
        VirtualTable::AllConsColumns => "ALL_CONS_COLUMNS",
        VirtualTable::DbaConsColumns => "DBA_CONS_COLUMNS",
        VirtualTable::UserTabCols => "USER_TAB_COLS",
        VirtualTable::AllTabCols => "ALL_TAB_COLS",
        VirtualTable::DbaTabCols => "DBA_TAB_COLS",
        VirtualTable::UserTypes => "USER_TYPES",
        VirtualTable::AllTypes => "ALL_TYPES",
        VirtualTable::DbaTypes => "DBA_TYPES",
        VirtualTable::AllTriggerCols => "ALL_TRIGGER_COLS",
        VirtualTable::UserTabPrivs => "USER_TAB_PRIVS",
        VirtualTable::AllTabPrivs => "ALL_TAB_PRIVS",
        VirtualTable::DbaTabPrivs => "DBA_TAB_PRIVS",
        VirtualTable::AllProcedures => "ALL_PROCEDURES",
        VirtualTable::AllArguments => "ALL_ARGUMENTS",
        VirtualTable::UserTabComments => "USER_TAB_COMMENTS",
        VirtualTable::AllTabComments => "ALL_TAB_COMMENTS",
        VirtualTable::DbaTabComments => "DBA_TAB_COMMENTS",
        VirtualTable::UserColComments => "USER_COL_COMMENTS",
        VirtualTable::AllColComments => "ALL_COL_COMMENTS",
        VirtualTable::DbaColComments => "DBA_COL_COMMENTS",
        VirtualTable::UserSynonyms => "USER_SYNONYMS",
        VirtualTable::AllSynonyms => "ALL_SYNONYMS",
        VirtualTable::DbaSynonyms => "DBA_SYNONYMS",
        VirtualTable::UserDependencies => "USER_DEPENDENCIES",
        VirtualTable::AllDependencies => "ALL_DEPENDENCIES",
        VirtualTable::DbaDependencies => "DBA_DEPENDENCIES",
        VirtualTable::UserTriggers => "USER_TRIGGERS",
        VirtualTable::AllTriggers => "ALL_TRIGGERS",
        VirtualTable::DbaTriggers => "DBA_TRIGGERS",
        VirtualTable::UserSource => "USER_SOURCE",
        VirtualTable::AllSource => "ALL_SOURCE",
        VirtualTable::DbaSource => "DBA_SOURCE",
        VirtualTable::NlsSessionParameters => "NLS_SESSION_PARAMETERS",
        VirtualTable::GlobalName => "GLOBAL_NAME",
    }
}

/// Columns Oracle reports as NOT NULL in these dictionary relations.
fn reference_not_null(view: &str) -> &'static [&'static str] {
    match view {
        "USER_TABLES" => &["TABLE_NAME"],
        "ALL_TABLES" => &["OWNER", "TABLE_NAME"],
        "DBA_TABLES" => &["OWNER", "TABLE_NAME"],
        "USER_VIEWS" => &["VIEW_NAME"],
        "ALL_VIEWS" => &["OWNER", "VIEW_NAME"],
        "DBA_VIEWS" => &["OWNER", "VIEW_NAME"],
        "USER_TAB_COLUMNS" => &["TABLE_NAME", "COLUMN_NAME", "DATA_LENGTH"],
        "ALL_TAB_COLUMNS" => &["OWNER", "TABLE_NAME", "COLUMN_NAME", "DATA_LENGTH"],
        "DBA_TAB_COLUMNS" => &["OWNER", "TABLE_NAME", "COLUMN_NAME", "DATA_LENGTH"],
        "USER_INDEXES" => &["INDEX_NAME", "TABLE_OWNER", "TABLE_NAME"],
        "ALL_INDEXES" => &["OWNER", "INDEX_NAME", "TABLE_OWNER", "TABLE_NAME"],
        "DBA_INDEXES" => &["OWNER", "INDEX_NAME", "TABLE_OWNER", "TABLE_NAME"],
        "USER_TAB_PARTITIONS" => &[],
        "ALL_TAB_PARTITIONS" => &[],
        "DBA_TAB_PARTITIONS" => &[],
        "USER_USERS" => &[
            "USERNAME",
            "USER_ID",
            "ACCOUNT_STATUS",
            "DEFAULT_TABLESPACE",
            "TEMPORARY_TABLESPACE",
            "CREATED",
        ],
        "ALL_USERS" => &["USERNAME", "USER_ID", "CREATED"],
        "DBA_USERS" => &[
            "USERNAME",
            "USER_ID",
            "ACCOUNT_STATUS",
            "DEFAULT_TABLESPACE",
            "TEMPORARY_TABLESPACE",
            "CREATED",
            "PROFILE",
        ],
        "USER_OBJECTS" => &[],
        "ALL_OBJECTS" => &[],
        "DBA_OBJECTS" => &[],
        "USER_SEQUENCES" => &["SEQUENCE_NAME", "INCREMENT_BY", "CACHE_SIZE", "LAST_NUMBER"],
        "ALL_SEQUENCES" => &[
            "SEQUENCE_OWNER",
            "SEQUENCE_NAME",
            "INCREMENT_BY",
            "CACHE_SIZE",
            "LAST_NUMBER",
        ],
        "DBA_SEQUENCES" => &[
            "SEQUENCE_OWNER",
            "SEQUENCE_NAME",
            "INCREMENT_BY",
            "CACHE_SIZE",
            "LAST_NUMBER",
        ],
        "USER_IND_COLUMNS" => &[],
        "ALL_IND_COLUMNS" => &[
            "INDEX_OWNER",
            "INDEX_NAME",
            "TABLE_OWNER",
            "TABLE_NAME",
            "COLUMN_POSITION",
            "COLUMN_LENGTH",
        ],
        "DBA_IND_COLUMNS" => &[
            "INDEX_OWNER",
            "INDEX_NAME",
            "TABLE_OWNER",
            "TABLE_NAME",
            "COLUMN_POSITION",
            "COLUMN_LENGTH",
        ],
        "USER_CONSTRAINTS" => &["CONSTRAINT_NAME", "TABLE_NAME"],
        "ALL_CONSTRAINTS" => &["CONSTRAINT_NAME", "TABLE_NAME"],
        "DBA_CONSTRAINTS" => &["CONSTRAINT_NAME", "TABLE_NAME"],
        "USER_CONS_COLUMNS" => &["OWNER", "CONSTRAINT_NAME", "TABLE_NAME"],
        "ALL_CONS_COLUMNS" => &["OWNER", "CONSTRAINT_NAME", "TABLE_NAME"],
        "DBA_CONS_COLUMNS" => &["OWNER", "CONSTRAINT_NAME", "TABLE_NAME"],
        "USER_TAB_COLS" => &[
            "TABLE_NAME",
            "COLUMN_NAME",
            "DATA_LENGTH",
            "INTERNAL_COLUMN_ID",
        ],
        "ALL_TAB_COLS" => &[
            "OWNER",
            "TABLE_NAME",
            "COLUMN_NAME",
            "DATA_LENGTH",
            "INTERNAL_COLUMN_ID",
        ],
        "DBA_TAB_COLS" => &[
            "OWNER",
            "TABLE_NAME",
            "COLUMN_NAME",
            "DATA_LENGTH",
            "INTERNAL_COLUMN_ID",
        ],
        "USER_TYPES" => &["TYPE_NAME", "TYPE_OID", "TYPEID"],
        "ALL_TYPES" => &["OWNER", "TYPE_NAME", "TYPE_OID", "TYPEID"],
        "DBA_TYPES" => &["OWNER", "TYPE_NAME", "TYPE_OID", "TYPEID"],
        "ALL_TRIGGER_COLS" => &[],
        "USER_TAB_PRIVS" => &[],
        "ALL_TAB_PRIVS" => &[],
        "DBA_TAB_PRIVS" => &[],
        "ALL_PROCEDURES" => &[],
        "ALL_ARGUMENTS" => &["OWNER", "OBJECT_ID", "POSITION", "SEQUENCE", "DATA_LEVEL"],
        "USER_TAB_COMMENTS" => &["TABLE_NAME"],
        "ALL_TAB_COMMENTS" => &["OWNER", "TABLE_NAME"],
        "DBA_TAB_COMMENTS" => &["OWNER", "TABLE_NAME"],
        "USER_COL_COMMENTS" => &["TABLE_NAME", "COLUMN_NAME"],
        "ALL_COL_COMMENTS" => &["OWNER", "TABLE_NAME", "COLUMN_NAME"],
        "DBA_COL_COMMENTS" => &["OWNER", "TABLE_NAME", "COLUMN_NAME"],
        "USER_SYNONYMS" => &["SYNONYM_NAME", "TABLE_NAME"],
        "ALL_SYNONYMS" => &["OWNER", "SYNONYM_NAME", "TABLE_NAME"],
        "DBA_SYNONYMS" => &["OWNER", "SYNONYM_NAME", "TABLE_NAME"],
        "USER_DEPENDENCIES" => &["NAME"],
        "ALL_DEPENDENCIES" => &["OWNER", "NAME"],
        "DBA_DEPENDENCIES" => &["OWNER", "NAME"],
        "USER_TRIGGERS" => &[],
        "ALL_TRIGGERS" => &[],
        "DBA_TRIGGERS" => &[],
        "USER_SOURCE" => &[],
        "ALL_SOURCE" => &[],
        "DBA_SOURCE" => &[],
        "V$SESSION" => &[],
        "V$DATABASE" => &[],
        "V$VERSION" => &[],
        "NLS_SESSION_PARAMETERS" => &[],
        "GLOBAL_NAME" => &[],
        "DUAL" => &[],
        _ => &[],
    }
}

fn virtual_schema_raw(table: VirtualTable) -> Vec<ColumnMeta> {
    let all = table.includes_owner();
    match table {
        VirtualTable::Dual => vec![meta("DUMMY", varchar())],
        VirtualTable::SessionPrivs => vec![meta("PRIVILEGE", varchar())],
        VirtualTable::SessionRoles => vec![meta("ROLE", varchar())],
        VirtualTable::AllMviewLogs => vec![
            meta("LOG_OWNER", varchar()),
            meta("MASTER", varchar()),
            meta("LOG_TABLE", varchar()),
            meta("LOG_TRIGGER", varchar()),
            meta("ROWIDS", varchar()),
            meta("PRIMARY_KEY", varchar()),
            meta("OBJECT_ID", varchar()),
            meta("FILTER_COLUMNS", varchar()),
            meta("SEQUENCE", varchar()),
            meta("INCLUDE_NEW_VALUES", varchar()),
            meta("PURGE_ASYNCHRONOUS", varchar()),
            meta("PURGE_DEFERRED", varchar()),
            meta("PURGE_START", DataType::Date),
            meta("PURGE_INTERVAL", varchar()),
            meta("LAST_PURGE_DATE", DataType::Date),
            meta("LAST_PURGE_STATUS", DataType::Int64),
            meta("NUM_ROWS_PURGED", DataType::Int64),
            meta("COMMIT_SCN_BASED", varchar()),
            meta("STAGING_LOG", varchar()),
        ],
        VirtualTable::AllDimensions => vec![
            meta("OWNER", varchar()),
            meta("DIMENSION_NAME", varchar()),
            meta("INVALID", varchar()),
            meta("COMPILE_STATE", varchar()),
            meta("REVISION", DataType::Int64),
        ],
        VirtualTable::AllQueueTables => vec![
            meta("OWNER", varchar()),
            meta("QUEUE_TABLE", varchar()),
            meta("TYPE", varchar()),
            meta("OBJECT_TYPE", varchar()),
            meta("SORT_ORDER", varchar()),
            meta("RECIPIENTS", varchar()),
            meta("MESSAGE_GROUPING", varchar()),
            meta("REPLICATION_MODE", varchar()),
            meta("COMPATIBLE", varchar()),
            meta("PRIMARY_INSTANCE", DataType::Int64),
            meta("SECONDARY_INSTANCE", DataType::Int64),
            meta("OWNER_INSTANCE", DataType::Int64),
            meta("USER_COMMENT", varchar()),
            meta("SECURE", varchar()),
        ],
        VirtualTable::AllDbLinks => vec![
            meta("OWNER", varchar()),
            meta("DB_LINK", varchar()),
            meta("USERNAME", varchar()),
            meta("HOST", varchar()),
            meta("CREATED", DataType::Date),
            meta("HIDDEN", varchar()),
            meta("SHARD_INTERNAL", varchar()),
            meta("VALID", varchar()),
            meta("INTRA_CDB", varchar()),
        ],
        VirtualTable::AllContext => vec![
            meta("NAMESPACE", varchar()),
            meta("SCHEMA", varchar()),
            meta("PACKAGE", varchar()),
        ],
        VirtualTable::AllCredentials => vec![
            meta("OWNER", varchar()),
            meta("CREDENTIAL_NAME", varchar()),
            meta("USERNAME", varchar()),
            meta("WINDOWS_DOMAIN", varchar()),
            meta("COMMENTS", varchar()),
            meta("ENABLED", varchar()),
        ],

        VirtualTable::NlsSessionParameters => {
            vec![meta("PARAMETER", varchar()), meta("VALUE", varchar())]
        }
        VirtualTable::GlobalName => vec![meta("GLOBAL_NAME", varchar())],
        VirtualTable::UserTabComments
        | VirtualTable::AllTabComments
        | VirtualTable::DbaTabComments => {
            owned_columns(all, "OWNER", &["TABLE_NAME", "TABLE_TYPE", "COMMENTS"])
        }
        VirtualTable::UserColComments
        | VirtualTable::AllColComments
        | VirtualTable::DbaColComments => {
            owned_columns(all, "OWNER", &["TABLE_NAME", "COLUMN_NAME", "COMMENTS"])
        }
        VirtualTable::UserSynonyms | VirtualTable::AllSynonyms | VirtualTable::DbaSynonyms => {
            owned_columns(
                all,
                "OWNER",
                &["SYNONYM_NAME", "TABLE_OWNER", "TABLE_NAME", "DB_LINK"],
            )
        }
        VirtualTable::UserDependencies
        | VirtualTable::AllDependencies
        | VirtualTable::DbaDependencies => owned_columns(
            all,
            "OWNER",
            &[
                "NAME",
                "TYPE",
                "REFERENCED_OWNER",
                "REFERENCED_NAME",
                "REFERENCED_TYPE",
            ],
        ),
        VirtualTable::UserTriggers | VirtualTable::AllTriggers | VirtualTable::DbaTriggers => {
            owned_columns(
                all,
                "OWNER",
                &[
                    "TRIGGER_NAME",
                    "TRIGGER_TYPE",
                    "TRIGGERING_EVENT",
                    "TABLE_OWNER",
                    "BASE_OBJECT_TYPE",
                    "TABLE_NAME",
                    "COLUMN_NAME",
                    "REFERENCING_NAMES",
                    "WHEN_CLAUSE",
                    "STATUS",
                    "DESCRIPTION",
                    "ACTION_TYPE",
                    "TRIGGER_BODY",
                    "CROSSEDITION",
                    "BEFORE_STATEMENT",
                    "BEFORE_ROW",
                    "AFTER_ROW",
                    "AFTER_STATEMENT",
                    "INSTEAD_OF_ROW",
                    "FIRE_ONCE",
                    "APPLY_SERVER_ONLY",
                ],
            )
        }
        VirtualTable::UserSource | VirtualTable::AllSource | VirtualTable::DbaSource => {
            let mut cols = owned_columns(all, "OWNER", &["NAME", "TYPE"]);
            cols.push(meta("LINE", int()));
            cols.push(meta("TEXT", varchar()));
            cols
        }
        // NUM_ROWS/BLOCKS are optimizer statistics: this engine gathers
        // none (ANALYZE is a documented no-op), so rows honestly report
        // NULL rather than invented cardinalities.
        VirtualTable::UserTables | VirtualTable::AllTables | VirtualTable::DbaTables => {
            let mut cols = Vec::new();
            if all {
                cols.push(meta("OWNER", varchar()));
            }
            cols.extend([
                meta("TABLE_NAME", varchar()),
                meta("TABLE_TYPE", varchar()),
                meta("NUM_ROWS", int()),
                meta("BLOCKS", int()),
            ]);
            cols
        }
        VirtualTable::UserViews | VirtualTable::AllViews | VirtualTable::DbaViews => {
            let mut cols = Vec::new();
            if all {
                cols.push(meta("OWNER", varchar()));
            }
            cols.extend([meta("VIEW_NAME", varchar()), meta("TEXT", varchar())]);
            cols
        }
        VirtualTable::UserTabColumns
        | VirtualTable::AllTabColumns
        | VirtualTable::DbaTabColumns => {
            let mut cols = Vec::new();
            if all {
                cols.push(meta("OWNER", varchar()));
            }
            cols.extend([
                meta("TABLE_NAME", varchar()),
                meta("COLUMN_NAME", varchar()),
                meta("DATA_TYPE", varchar()),
                meta("DATA_LENGTH", int()),
                meta("NULLABLE", varchar()),
                meta("COLUMN_ID", int()),
                meta("DATA_PRECISION", int()),
                meta("DATA_SCALE", int()),
                meta("CHAR_LENGTH", int()),
                meta("CHAR_USED", varchar()),
                meta("DATA_TYPE_OWNER", varchar()),
                meta("DEFAULT_LENGTH", int()),
                meta("DATA_DEFAULT", varchar()),
            ]);
            cols
        }
        VirtualTable::UserIndexes | VirtualTable::AllIndexes | VirtualTable::DbaIndexes => {
            let mut cols = Vec::new();
            if all {
                cols.push(meta("OWNER", varchar()));
            }
            cols.extend([
                meta("INDEX_NAME", varchar()),
                meta("TABLE_NAME", varchar()),
                meta("UNIQUENESS", varchar()),
                meta("TABLE_OWNER", varchar()),
                meta("DISTINCT_KEYS", int()),
                meta("LEAF_BLOCKS", int()),
                // NULL: there are no domain or function-based indexes.
                meta("ITYP_OWNER", varchar()),
                meta("ITYP_NAME", varchar()),
                meta("PARAMETERS", varchar()),
                meta("FUNCIDX_STATUS", varchar()),
                meta("VISIBILITY", varchar()),
            ]);
            cols
        }
        VirtualTable::UserTabPartitions
        | VirtualTable::AllTabPartitions
        | VirtualTable::DbaTabPartitions => {
            let mut cols = Vec::new();
            if all {
                cols.push(meta("OWNER", varchar()));
            }
            cols.extend([
                meta("TABLE_NAME", varchar()),
                meta("PARTITION_NAME", varchar()),
                meta("PARTITION_POSITION", int()),
                meta(
                    "HIGH_VALUE",
                    DataType::Text(trixdb_core::TextType::new(TextKind::Long, None, false)),
                ),
            ]);
            cols
        }
        VirtualTable::Version => vec![meta("BANNER", varchar())],
        VirtualTable::VSession => vec![
            meta_nn("SID", int()),
            meta_nn("SERIAL#", int()),
            meta("USERNAME", varchar()),
            meta("SCHEMANAME", varchar()),
            meta("STATUS", varchar()),
            meta("TYPE", varchar()),
            meta("PROGRAM", varchar()),
        ],
        VirtualTable::VDatabase => vec![
            meta_nn("DBID", int()),
            meta("NAME", varchar()),
            meta("LOG_MODE", varchar()),
            meta("OPEN_MODE", varchar()),
            meta("DATABASE_ROLE", varchar()),
            meta("PLATFORM_NAME", varchar()),
        ],
        // ALL_TAB_COLS: the ojdbc getColumns relation. Column layout follows
        // the Oracle 19c reference for every column the driver query reads;
        // access is by name so positions beyond the leading set are
        // reference-faithful but not load-bearing.
        VirtualTable::UserTabCols | VirtualTable::AllTabCols | VirtualTable::DbaTabCols => {
            let mut cols = Vec::new();
            if all {
                cols.push(meta_nn("OWNER", varchar()));
            }
            cols.extend([
                meta_nn("TABLE_NAME", varchar()),
                meta_nn("COLUMN_NAME", varchar()),
                meta("DATA_TYPE", varchar()),
                meta("DATA_TYPE_MOD", varchar()),
                meta("DATA_TYPE_OWNER", varchar()),
                meta_nn("DATA_LENGTH", int()),
                meta("DATA_PRECISION", int()),
                meta("DATA_SCALE", int()),
                meta_nn("NULLABLE", varchar()),
                meta("COLUMN_ID", int()),
                meta("DEFAULT_LENGTH", int()),
                meta("DATA_DEFAULT", varchar()),
                meta("CHAR_LENGTH", int()),
                meta_nn("HIDDEN_COLUMN", varchar()),
                meta_nn("VIRTUAL_COLUMN", varchar()),
                meta_nn("USER_GENERATED", varchar()),
                meta_nn("IDENTITY_COLUMN", varchar()),
            ]);
            cols
        }
        VirtualTable::UserTypes | VirtualTable::AllTypes | VirtualTable::DbaTypes => {
            let mut cols = Vec::new();
            if all {
                cols.push(meta_nn("OWNER", varchar()));
            }
            cols.extend([
                meta_nn("TYPE_NAME", varchar()),
                meta_nn("TYPE_OID", DataType::Raw { max_len: 16 }),
                meta("TYPECODE", varchar()),
                meta("ATTRIBUTES", int()),
                meta("METHODS", int()),
                meta("PREDEFINED", varchar()),
                meta("INCOMPLETE", varchar()),
                meta("FINAL", varchar()),
                meta("INSTANTIABLE", varchar()),
                meta("PERSISTABLE", varchar()),
                meta("SUPERTYPE_OWNER", varchar()),
                meta("SUPERTYPE_NAME", varchar()),
                meta("LOCAL_ATTRIBUTES", int()),
                meta("LOCAL_METHODS", int()),
                meta_nn("TYPEID", DataType::Raw { max_len: 16 }),
            ]);
            cols
        }
        // ALL_TRIGGER_COLS: trigger infrastructure does not exist, so the
        // relation is honestly empty — but its reference column layout must
        // resolve because the driver's getVersionColumns join binds against
        // it even when no row can ever qualify.
        VirtualTable::AllTriggerCols => vec![
            meta("TRIGGER_OWNER", varchar()),
            meta("TRIGGER_NAME", varchar()),
            meta("TABLE_OWNER", varchar()),
            meta("TABLE_NAME", varchar()),
            meta("COLUMN_NAME", varchar()),
            meta("COLUMN_LIST", varchar()),
            meta("COLUMN_USAGE", varchar()),
        ],
        VirtualTable::UserTabPrivs | VirtualTable::AllTabPrivs | VirtualTable::DbaTabPrivs => {
            vec![
                meta("GRANTOR", varchar()),
                meta("GRANTEE", varchar()),
                meta("TABLE_SCHEMA", varchar()),
                meta("TABLE_NAME", varchar()),
                meta("PRIVILEGE", varchar()),
                meta("GRANTABLE", varchar()),
            ]
        }
        // ALL_PROCEDURES/ALL_ARGUMENTS: stored procedures do not exist
        // (anonymous blocks are wire-level execution, not cataloged
        // objects), so both relations are honestly empty with reference
        // layouts — the driver's getProcedures union binds against them.
        VirtualTable::AllProcedures => vec![
            meta("OWNER", varchar()),
            meta("OBJECT_NAME", varchar()),
            meta("PROCEDURE_NAME", varchar()),
            meta("OBJECT_ID", int()),
            meta("SUBPROGRAM_ID", int()),
            meta("OVERLOAD", varchar()),
        ],
        VirtualTable::AllArguments => vec![
            meta("OWNER", varchar()),
            meta("OBJECT_NAME", varchar()),
            meta("PACKAGE_NAME", varchar()),
            meta("ARGUMENT_NAME", varchar()),
            meta("IN_OUT", varchar()),
            meta("DATA_LEVEL", int()),
            meta("OBJECT_ID", int()),
            meta("SUBPROGRAM_ID", int()),
        ],
        // ALL_USERS/USER_USERS/DBA_USERS: Oracle 19c reference leading columns.
        // Columns whose infrastructure does not exist (account status detail,
        // tablespaces, creation time) are present with NULL rather than
        // invented values; see COMPATIBILITY.md.
        VirtualTable::UserUsers | VirtualTable::DbaUsers => vec![
            meta_nn("USERNAME", varchar()),
            meta_nn("USER_ID", int()),
            meta_nn("ACCOUNT_STATUS", varchar()),
            meta("LOCK_DATE", date()),
            meta("EXPIRY_DATE", date()),
            meta("DEFAULT_TABLESPACE", varchar()),
            meta("TEMPORARY_TABLESPACE", varchar()),
            meta("CREATED", date()),
        ],
        VirtualTable::AllUsers => vec![
            meta_nn("USERNAME", varchar()),
            meta_nn("USER_ID", int()),
            meta("CREATED", date()),
        ],
        VirtualTable::UserObjects | VirtualTable::AllObjects | VirtualTable::DbaObjects => {
            let mut cols = Vec::new();
            if all {
                cols.push(meta_nn("OWNER", varchar()));
            }
            cols.extend([
                meta("OBJECT_NAME", varchar()),
                meta("SUBOBJECT_NAME", varchar()),
                meta_nn("OBJECT_ID", int()),
                meta("DATA_OBJECT_ID", int()),
                meta("OBJECT_TYPE", varchar()),
                meta("CREATED", date()),
                meta("LAST_DDL_TIME", date()),
                meta("TIMESTAMP", varchar()),
                meta("STATUS", varchar()),
                meta("TEMPORARY", varchar()),
                meta("GENERATED", varchar()),
                meta("SECONDARY", varchar()),
            ]);
            cols
        }
        VirtualTable::UserSequences | VirtualTable::AllSequences | VirtualTable::DbaSequences => {
            let mut cols = Vec::new();
            if all {
                cols.push(meta_nn("SEQUENCE_OWNER", varchar()));
            }
            cols.extend([
                meta_nn("SEQUENCE_NAME", varchar()),
                meta("MIN_VALUE", int()),
                meta("MAX_VALUE", int()),
                meta_nn("INCREMENT_BY", int()),
                meta_nn("CYCLE_FLAG", varchar()),
                meta_nn("ORDER_FLAG", varchar()),
                meta_nn("CACHE_SIZE", int()),
                meta_nn("LAST_NUMBER", int()),
            ]);
            cols
        }
        VirtualTable::UserIndColumns
        | VirtualTable::AllIndColumns
        | VirtualTable::DbaIndColumns => {
            let mut cols = Vec::new();
            if all {
                cols.push(meta_nn("INDEX_OWNER", varchar()));
            }
            cols.push(meta_nn("INDEX_NAME", varchar()));
            if all {
                cols.push(meta_nn("TABLE_OWNER", varchar()));
            }
            cols.extend([
                meta_nn("TABLE_NAME", varchar()),
                meta("COLUMN_NAME", varchar()),
                meta_nn("COLUMN_POSITION", int()),
                meta_nn("COLUMN_LENGTH", int()),
                meta_nn("CHAR_LENGTH", int()),
                meta_nn("DESCEND", varchar()),
            ]);
            cols
        }
        VirtualTable::UserConstraints
        | VirtualTable::AllConstraints
        | VirtualTable::DbaConstraints => {
            let mut cols = Vec::new();
            if all {
                cols.push(meta_nn("OWNER", varchar()));
            }
            cols.extend([
                meta("CONSTRAINT_NAME", varchar()),
                meta("CONSTRAINT_TYPE", varchar()),
                meta_nn("TABLE_NAME", varchar()),
                meta("SEARCH_CONDITION", varchar()),
                meta("R_OWNER", varchar()),
                meta("R_CONSTRAINT_NAME", varchar()),
                meta("DELETE_RULE", varchar()),
                meta("STATUS", varchar()),
                meta("DEFERRABLE", varchar()),
                meta("DEFERRED", varchar()),
                meta("VALIDATED", varchar()),
                meta("GENERATED", varchar()),
                meta("INDEX_NAME", varchar()),
            ]);
            cols
        }
        VirtualTable::UserConsColumns
        | VirtualTable::AllConsColumns
        | VirtualTable::DbaConsColumns => {
            let mut cols = Vec::new();
            if all {
                cols.push(meta_nn("OWNER", varchar()));
            }
            cols.extend([
                meta_nn("CONSTRAINT_NAME", varchar()),
                meta_nn("TABLE_NAME", varchar()),
                meta_nn("COLUMN_NAME", varchar()),
                meta("POSITION", int()),
            ]);
            cols
        }
    }
}

/// Text columns, led by the owner column in the `ALL_`/`DBA_` variants.
fn owned_columns(all: bool, owner: &str, names: &[&str]) -> Vec<ColumnMeta> {
    all.then_some(owner)
        .into_iter()
        .chain(names.iter().copied())
        .map(|name| meta(name, varchar()))
        .collect()
}

// ---------------------------------------------------------------------------
// Visibility and privilege checks
// ---------------------------------------------------------------------------

fn can_see_object(
    scope: ViewScope,
    host: &dyn RelationHost,
    class: ObjectClass,
    id: u32,
    owner: &str,
    name: &str,
) -> bool {
    let user = host.user();
    match scope {
        ViewScope::User => owner == user,
        ViewScope::Dba => true,
        ViewScope::All => {
            owner == user
                || host.sees(&ObjectRef {
                    class,
                    id,
                    owner: owner.to_string(),
                    name: name.to_string(),
                })
        }
    }
}

fn visible_tables(
    catalog: &CatalogState,
    scope: ViewScope,
    host: &dyn RelationHost,
) -> Vec<Arc<TableDef>> {
    catalog
        .tables()
        .filter(|t| can_see_object(scope, host, ObjectClass::Table, t.id, &t.schema, &t.name))
        .cloned()
        .collect()
}

fn visible_views(
    catalog: &CatalogState,
    scope: ViewScope,
    host: &dyn RelationHost,
) -> Vec<Arc<ViewDef>> {
    catalog
        .views()
        .filter(|v| can_see_object(scope, host, ObjectClass::View, v.id, &v.schema, &v.name))
        .cloned()
        .collect()
}

fn visible_sequences(
    catalog: &CatalogState,
    scope: ViewScope,
    host: &dyn RelationHost,
) -> Vec<Arc<SequenceDef>> {
    catalog
        .sequences_list()
        .filter(|s| can_see_object(scope, host, ObjectClass::Sequence, s.id, &s.schema, &s.name))
        .cloned()
        .collect()
}

/// A dictionary row of text values, led by the owner when `all`.
fn owned_row(all: bool, owner: &str, values: [Option<&str>; 3]) -> Row {
    let cells = all.then_some(Some(owner)).into_iter().chain(values);
    Row::new(
        cells
            .map(|value| value.map_or(Value::Null, |text| Value::Varchar(text.to_string())))
            .collect(),
    )
}

/// The view, trigger and routine dependencies the tables record. `USER_`
/// lists the current user's dependent objects, `ALL_` those on visible tables.
fn dependency_rows(
    view: VirtualTable,
    catalog: &CatalogState,
    host: &dyn RelationHost,
) -> Vec<Row> {
    let scope = view.scope();
    let user = host.user();
    let tables: Vec<Arc<TableDef>> = match scope {
        ViewScope::All => visible_tables(catalog, scope, host),
        ViewScope::User | ViewScope::Dba => catalog.tables().cloned().collect(),
    };
    let mut rows = Vec::new();
    for table in tables {
        for edge in table
            .dependencies
            .iter()
            .filter(|edge| edge.kind.is_external())
        {
            let (kind, qualified) = match edge.kind {
                trixdb_catalog::DependencyKind::View => ("VIEW", edge.name.as_str()),
                trixdb_catalog::DependencyKind::Trigger => ("TRIGGER", edge.name.as_str()),
                _ => match edge.name.rsplit_once(' ') {
                    Some(parts) => parts,
                    None => continue,
                },
            };
            let Some((owner, name)) = qualified.split_once('.') else {
                continue;
            };
            if scope == ViewScope::User && owner != user {
                continue;
            }
            let cells = [
                name,
                kind,
                table.schema.as_str(),
                table.name.as_str(),
                "TABLE",
            ];
            rows.push(Row::new(
                view.includes_owner()
                    .then_some(owner)
                    .into_iter()
                    .chain(cells)
                    .map(|text| Value::Varchar(text.to_string()))
                    .collect(),
            ));
        }
    }
    rows
}

/// The stored program units a dictionary scope shows. Execute privileges on
/// routines are not modelled, so a user sees its own and the others'
/// definitions through the `ALL_` and `DBA_` views alike.
fn visible_program_units(
    catalog: &CatalogState,
    scope: ViewScope,
    user: &str,
) -> Vec<Arc<ProgramUnitDef>> {
    let mut units: Vec<_> = catalog
        .program_units()
        .filter(|unit| scope != ViewScope::User || unit.schema == user)
        .cloned()
        .collect();
    units.sort_by(|a, b| (&a.schema, &a.name, a.kind).cmp(&(&b.schema, &b.name, b.kind)));
    units
}

/// `CREATE [OR REPLACE] [EDITIONABLE] <rest>` without the leading words.
fn strip_create(line: &str) -> String {
    let mut words = line.split_whitespace().peekable();
    let mut rest = line;
    for expected in ["CREATE", "OR", "REPLACE", "EDITIONABLE", "NONEDITIONABLE"] {
        if words
            .peek()
            .is_some_and(|word| word.eq_ignore_ascii_case(expected))
        {
            let word = words.next().unwrap_or_default();
            rest = rest.trim_start();
            rest = rest[word.len()..].trim_start();
        }
    }
    rest.to_string()
}

/// The table or view called `name` in `owner`'s schema.
fn relation_ref(catalog: &CatalogState, owner: &str, name: &str) -> Option<ObjectRef> {
    let (class, id) = match catalog.table(owner, name) {
        Some(table) => (ObjectClass::Table, table.id),
        None => (ObjectClass::View, catalog.view(owner, name)?.id),
    };
    Some(ObjectRef {
        class,
        id,
        owner: owner.to_string(),
        name: name.to_string(),
    })
}

/// Synonyms the scope shows: a public one is visible to everyone, another
/// when its owner or its target is.
fn visible_synonyms(
    catalog: &CatalogState,
    scope: ViewScope,
    host: &dyn RelationHost,
) -> Vec<Arc<SynonymDef>> {
    let user = host.user();
    let mut synonyms: Vec<_> = catalog
        .synonyms()
        .filter(|synonym| match scope {
            ViewScope::User => synonym.schema == user,
            ViewScope::Dba => true,
            ViewScope::All => {
                synonym.schema == user
                    || synonym.schema == "PUBLIC"
                    || relation_ref(catalog, &synonym.target_schema, &synonym.target_name)
                        .is_none_or(|object| host.sees(&object))
            }
        })
        .cloned()
        .collect();
    synonyms.sort_by(|a, b| (&a.schema, &a.name).cmp(&(&b.schema, &b.name)));
    synonyms
}

// ---------------------------------------------------------------------------
// Shared row constructors (zero duplication between lazy & fallback paths)
// ---------------------------------------------------------------------------

fn partition_key_types(table: &TableDef) -> Vec<&DataType> {
    let Some(spec) = &table.partition else {
        return Vec::new();
    };
    match spec {
        PartitionSpec::Interval { column_idx, .. } => table
            .columns
            .get(*column_idx)
            .map(|column| vec![&column.data_type])
            .unwrap_or_default(),
        PartitionSpec::Fixed { key, .. } => key
            .iter()
            .filter_map(|component| table.columns.get(component.column_idx))
            .map(|column| &column.data_type)
            .collect(),
    }
}

/// Oracle renders positive high-value years through the signed `SYYYY`
/// format, leaving one leading blank for the absent plus sign.
fn signed_timestamp_text(micros: i64) -> String {
    let text = timestamp_to_string(micros);
    if text.starts_with('-') {
        text
    } else {
        format!(" {text}")
    }
}

fn temporal_partition_text(micros: i64, data_type: Option<&DataType>) -> String {
    match data_type {
        Some(DataType::Date | DataType::DateOnly) => format!(
            "TO_DATE('{}', 'SYYYY-MM-DD HH24:MI:SS', 'NLS_CALENDAR=GREGORIAN')",
            signed_timestamp_text(micros)
        ),
        Some(
            DataType::Timestamp { .. }
            | DataType::TimestampTz { .. }
            | DataType::TimestampLtz { .. },
        ) => format!("TIMESTAMP'{}'", signed_timestamp_text(micros)),
        _ => timestamp_to_string(micros),
    }
}

fn partition_value_text(value: &Value, data_type: Option<&DataType>) -> String {
    match value {
        Value::Null => "NULL".into(),
        Value::Bool(value) => {
            if *value {
                "1".into()
            } else {
                "0".into()
            }
        }
        Value::Int64(value) => value.to_string(),
        Value::Decimal(value) => value.to_string(),
        Value::Float64(value) => value.to_string(),
        Value::Varchar(value) => format!("'{}'", value.replace('\'', "''")),
        Value::Timestamp(value) => temporal_partition_text(*value, data_type),
        Value::TimestampTz { utc_micros, .. } => temporal_partition_text(*utc_micros, data_type),
        Value::Bytes(value) => value.iter().map(|byte| format!("{byte:02X}")).collect(),
        Value::Time(value) => value.to_string(),
        Value::IntervalYm(value) => value.to_string(),
        Value::IntervalDs(value) => value.to_string(),
        Value::Uuid(value) => value.iter().map(|byte| format!("{byte:02X}")).collect(),
    }
}

/// Oracle's dictionary `HIGH_VALUE` rendering for one physical partition.
/// Bounds are rendered in the type of their partitioning key component:
/// Oracle exposes DATE through its canonical `TO_DATE` call, TIMESTAMP as a
/// timestamp literal, strings quoted, list `DEFAULT` uppercase, and hash
/// partitions as a genuine NULL high value.
fn partition_high_value(table: &TableDef, partition: &PartitionMeta) -> Value {
    let key_types = partition_key_types(table);
    let type_at = |index: usize| key_types.get(index).copied();
    match &partition.bounds {
        PartitionBounds::Timestamp { high_bound, .. } => {
            if key_types.first().is_some_and(|ty| **ty == DataType::Uuid) {
                return Value::Varchar(
                    if trixdb_core::uuid_v7::boundary(*high_bound, false).is_ok() {
                        format!(
                            "UUID_V7_MIN(TIMESTAMP'{}')",
                            signed_timestamp_text(*high_bound)
                        )
                    } else {
                        "MAXVALUE".into()
                    },
                );
            }
            Value::Varchar(temporal_partition_text(
                *high_bound,
                key_types.first().copied(),
            ))
        }
        PartitionBounds::RangeUpper(values) => Value::Varchar(
            values
                .iter()
                .enumerate()
                .map(|(index, value)| match value {
                    PartitionBoundValue::Value(value) => {
                        partition_value_text(value, type_at(index))
                    }
                    PartitionBoundValue::MaxValue => "MAXVALUE".into(),
                })
                .collect::<Vec<_>>()
                .join(", "),
        ),
        PartitionBounds::List { values, default } => {
            if *default {
                Value::Varchar("DEFAULT".into())
            } else {
                Value::Varchar(
                    values
                        .iter()
                        .map(|tuple| {
                            if tuple.len() == 1 {
                                partition_value_text(&tuple[0], type_at(0))
                            } else {
                                format!(
                                    "( {} )",
                                    tuple
                                        .iter()
                                        .enumerate()
                                        .map(|(index, value)| partition_value_text(
                                            value,
                                            type_at(index)
                                        ))
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                )
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(", "),
                )
            }
        }
        PartitionBounds::Hash { .. } => Value::Null,
    }
}

fn build_tab_column_row(
    all: bool,
    owner: &str,
    object_name: &str,
    column: &trixdb_catalog::ColumnDef,
    column_id: i64,
) -> Row {
    let (precision, scale) = oracle_precision_scale(&column.data_type);
    let data_len = oracle_data_length(&column.data_type);
    let char_len = oracle_char_length(&column.data_type);
    let (default_len, default_text) = match column.default_sql.as_deref() {
        Some(text) => (
            Value::Int64(text.len() as i64),
            Value::Varchar(text.to_string()),
        ),
        None => (Value::Null, Value::Null),
    };
    let mut values = Vec::with_capacity(if all { 14 } else { 13 });
    if all {
        values.push(Value::Varchar(owner.to_string()));
    }
    values.extend([
        Value::Varchar(object_name.to_string()),
        Value::Varchar(column.name.clone()),
        Value::Varchar(base_type_name(&column.data_type)),
        Value::Int64(data_len),
        Value::Varchar(if column.nullable { "Y" } else { "N" }.into()),
        if column.invisible {
            Value::Null
        } else {
            Value::Int64(column_id)
        },
        precision,
        scale,
        char_len,
        oracle_char_used(&column.data_type),
        Value::Null,
        default_len,
        default_text,
    ]);
    Row::new(values)
}

fn build_tab_col_row(
    identity: bool,
    all: bool,
    owner: &str,
    object_name: &str,
    column: &trixdb_catalog::ColumnDef,
    column_id: i64,
) -> Row {
    let (precision, scale) = oracle_precision_scale(&column.data_type);
    let data_len = oracle_data_length(&column.data_type);
    let char_len = oracle_char_length(&column.data_type);
    let (default_len, default_text) = match &column.default_sql {
        Some(text) => (
            Value::Int64(text.len() as i64),
            Value::Varchar(text.clone()),
        ),
        None => (Value::Null, Value::Null),
    };
    let nullable = if column.nullable { "Y" } else { "N" };
    let user_generated = if column.hidden { "NO" } else { "YES" };
    let mut values = Vec::with_capacity(if all { 18 } else { 17 });
    if all {
        values.push(Value::Varchar(owner.to_string()));
    }
    values.extend([
        Value::Varchar(object_name.to_string()),
        Value::Varchar(column.name.clone()),
        Value::Varchar(base_type_name(&column.data_type)),
        Value::Null,
        Value::Null,
        Value::Int64(data_len),
        precision,
        scale,
        Value::Varchar(nullable.into()),
        if column.hidden || column.invisible {
            Value::Null
        } else {
            Value::Int64(column_id)
        },
        default_len,
        default_text,
        char_len,
        Value::Varchar(
            if column.hidden || column.invisible {
                "YES"
            } else {
                "NO"
            }
            .into(),
        ),
        Value::Varchar("NO".into()),
        Value::Varchar(user_generated.into()),
        Value::Varchar(if identity { "YES" } else { "NO" }.into()),
    ]);
    Row::new(values)
}

fn build_object_row(
    all: bool,
    owner: &str,
    name: &str,
    object_id: i64,
    object_type: &str,
    valid: bool,
) -> Row {
    let mut values = Vec::with_capacity(if all { 13 } else { 12 });
    if all {
        values.push(Value::Varchar(owner.to_string()));
    }
    values.extend([
        Value::Varchar(name.to_string()),
        Value::Null,
        Value::Int64(object_id),
        Value::Null,
        Value::Varchar(object_type.to_string()),
        Value::Null,
        Value::Null,
        Value::Null,
        Value::Varchar(if valid { "VALID" } else { "INVALID" }.into()),
        Value::Varchar("N".into()),
        Value::Varchar("N".into()),
        Value::Varchar("N".into()),
    ]);
    Row::new(values)
}

#[allow(clippy::too_many_arguments)]
fn build_constraint_row(
    all: bool,
    owner: &str,
    name: &str,
    constraint_type: &str,
    table_name: &str,
    search_condition: Value,
    r_owner: Value,
    r_constraint_name: Value,
    delete_rule: Value,
    index_name: Value,
    state: ConstraintState,
) -> Row {
    let generated = if name.starts_with("SYS_C") {
        "GENERATED NAME"
    } else {
        "USER NAME"
    };
    let mut values = Vec::with_capacity(if all { 14 } else { 13 });
    if all {
        values.push(Value::Varchar(owner.to_string()));
    }
    values.extend([
        Value::Varchar(name.to_string()),
        Value::Varchar(constraint_type.to_string()),
        Value::Varchar(table_name.to_string()),
        search_condition,
        r_owner,
        r_constraint_name,
        delete_rule,
        Value::Varchar(if state.enabled { "ENABLED" } else { "DISABLED" }.into()),
        Value::Varchar(
            if state.deferrable {
                "DEFERRABLE"
            } else {
                "NOT DEFERRABLE"
            }
            .into(),
        ),
        Value::Varchar(
            if state.deferred {
                "DEFERRED"
            } else {
                "IMMEDIATE"
            }
            .into(),
        ),
        Value::Varchar(
            if state.enabled && state.validated {
                "VALIDATED"
            } else {
                "NOT VALIDATED"
            }
            .into(),
        ),
        Value::Varchar(generated.into()),
        index_name,
    ]);
    Row::new(values)
}

fn build_cons_column_row(
    all: bool,
    owner: &str,
    constraint_name: &str,
    table_name: &str,
    column_name: &str,
    position: Value,
) -> Row {
    let mut values = Vec::with_capacity(if all { 5 } else { 4 });
    if all {
        values.push(Value::Varchar(owner.to_string()));
    }
    values.extend([
        Value::Varchar(constraint_name.to_string()),
        Value::Varchar(table_name.to_string()),
        Value::Varchar(column_name.to_string()),
        position,
    ]);
    Row::new(values)
}

fn parent_constraint_name(catalog: &CatalogState, fk: &ForeignKeyDef) -> Option<String> {
    let parent = catalog.table(&fk.parent_schema, &fk.parent_table)?;
    let mut unique_match = None;
    for index in &parent.indexes {
        if index.constraint.is_none() {
            continue;
        }
        let cols_match = index.columns.len() == fk.parent_columns.len()
            && index
                .columns
                .iter()
                .zip(&fk.parent_columns)
                .all(|(a, &b)| a.column_idx == b);
        if cols_match {
            if index.constraint == Some(ConstraintProvenance::PrimaryKey) {
                return Some(index.name.clone());
            }
            if unique_match.is_none() {
                unique_match = Some(index.name.clone());
            }
        }
    }
    unique_match
}

fn non_pk_not_null_columns(table_def: &TableDef) -> Vec<(usize, String)> {
    table_def
        .columns
        .iter()
        .enumerate()
        .filter(|(_, col)| !col.hidden && col.declares_not_null())
        .map(|(idx, col)| (idx, col.name.clone()))
        .collect()
}

fn resolve_principal_name(catalog: &CatalogState, id: u64) -> String {
    if id == SYS_ID {
        return "SYS".to_string();
    }
    if id == PUBLIC_ID {
        return "PUBLIC".to_string();
    }
    for builtin in ["DBA", "CONNECT", "RESOURCE"] {
        if builtin_role_id(builtin) == Some(id) {
            return builtin.to_string();
        }
    }
    catalog
        .principals()
        .find(|(_, p)| p.id == id)
        .map(|(name, _)| name.to_string())
        .or_else(|| {
            catalog
                .namespaces()
                .into_iter()
                .find(|(_, ns_id)| *ns_id == id)
                .map(|(name, _)| name)
        })
        .unwrap_or_else(|| format!("ID_{id}"))
}

fn resolve_grant_object(
    catalog: &CatalogState,
    class: ObjectClass,
    object: u32,
) -> Option<(String, String)> {
    match class {
        ObjectClass::Table => catalog
            .tables()
            .find(|t| t.id == object)
            .map(|t| (t.schema.clone(), t.name.clone())),
        ObjectClass::View => catalog
            .views()
            .find(|v| v.id == object)
            .map(|v| (v.schema.clone(), v.name.clone())),
        ObjectClass::Sequence => catalog
            .sequences_list()
            .find(|s| s.id == object)
            .map(|s| (s.schema.clone(), s.name.clone())),
    }
}

// ---------------------------------------------------------------------------
// Lazy snapshot-backed cursor
// ---------------------------------------------------------------------------

struct OracleCursor {
    table: VirtualTable,
    tables: Vec<Arc<TableDef>>,
    views: Vec<Arc<ViewDef>>,
    sequences: Vec<Arc<SequenceDef>>,
    partitions: Vec<(Arc<TableDef>, Vec<PartitionMeta>)>,
    /// Views of this scan with a reference that no longer resolves.
    invalid_views: HashSet<u32>,
    static_rows: std::vec::IntoIter<Row>,
    phase: u8,
    idx: usize,
    sub_idx: usize,
    sub_sub_idx: usize,
    visible_col_id: i64,
    not_null_cols: Vec<(usize, String)>,
    /// Columns of each check constraint, by table id and constraint position.
    check_columns: HashMap<(u32, usize), Vec<String>>,
    request: BoundRequest,
}

impl OracleCursor {
    fn open(
        table: VirtualTable,
        catalog: &CatalogState,
        host: &dyn RelationHost,
        request: BoundRequest,
    ) -> Result<Self, DbError> {
        let user = host.user();
        let subject = host.subject();
        let scope = table.scope();
        if scope == ViewScope::Dba && subject.is_some_and(|subject| !subject.is_dba) {
            return Err(DbError::InsufficientPrivileges(
                "DBA privilege required to query DBA_ dictionary views".into(),
            ));
        }

        if request.explain_only() {
            return Ok(Self::empty(table, request));
        }

        let mut tables = Vec::new();
        let mut views = Vec::new();
        let mut sequences = Vec::new();
        let mut partitions = Vec::new();
        let mut static_rows = Vec::new();
        let mut invalid_views = HashSet::new();

        match table {
            VirtualTable::AllMviewLogs
            | VirtualTable::AllDimensions
            | VirtualTable::AllQueueTables
            | VirtualTable::AllDbLinks
            | VirtualTable::AllContext
            | VirtualTable::AllCredentials => {}
            VirtualTable::SessionPrivs => {
                let mut privileges = BTreeSet::new();
                if let Some(subject) = subject {
                    for (grant, _) in catalog.grants() {
                        if subject.holders.contains(&grant.grantee)
                            && let Privilege::System(name) = &grant.privilege
                        {
                            privileges.insert(name.clone());
                        }
                    }
                    if subject.holders.contains(&trixdb_catalog::CONNECT_ID) {
                        privileges.insert("CREATE SESSION".into());
                    }
                    if subject.holders.contains(&trixdb_catalog::RESOURCE_ID) {
                        privileges.extend(["CREATE TABLE".into(), "CREATE SEQUENCE".into()]);
                    }
                    if subject.is_dba {
                        privileges.extend(
                            trixdb_catalog::SYSTEM_PRIVILEGES
                                .iter()
                                .map(|s| (*s).to_owned()),
                        );
                    }
                } else {
                    privileges.extend(
                        trixdb_catalog::SYSTEM_PRIVILEGES
                            .iter()
                            .map(|s| (*s).to_owned()),
                    );
                }
                for name in privileges {
                    static_rows.push(Row::new(vec![Value::Varchar(name)]));
                }
            }
            VirtualTable::SessionRoles => {
                let mut roles = BTreeSet::new();
                if let Some(subject) = subject {
                    for (name, id) in trixdb_catalog::BUILTIN_ROLES {
                        if subject.holders.contains(&id) {
                            roles.insert(name.to_owned());
                        }
                    }
                    for (name, principal) in catalog.principals() {
                        if principal.kind == trixdb_catalog::PrincipalKind::Role
                            && subject.holders.contains(&principal.id)
                        {
                            roles.insert(name.to_owned());
                        }
                    }
                }
                for name in roles {
                    static_rows.push(Row::new(vec![Value::Varchar(name)]));
                }
            }
            VirtualTable::Dual => {
                static_rows.push(Row::new(vec![Value::Varchar("X".into())]));
            }
            VirtualTable::NlsSessionParameters => {
                // Only the settings this engine honors.
                for (name, value) in [
                    (
                        "NLS_DATE_FORMAT",
                        host.date_format().unwrap_or("YYYY-MM-DD HH24:MI:SS"),
                    ),
                    (
                        "NLS_LANGUAGE",
                        session_param(host, "NLS_LANGUAGE", "AMERICAN"),
                    ),
                    (
                        "NLS_TERRITORY",
                        session_param(host, "NLS_TERRITORY", "AMERICA"),
                    ),
                    ("NLS_CURRENCY", session_param(host, "NLS_CURRENCY", "$")),
                    (
                        "NLS_NUMERIC_CHARACTERS",
                        session_param(host, "NLS_NUMERIC_CHARACTERS", ".,"),
                    ),
                    ("NLS_SORT", session_param(host, "NLS_SORT", "BINARY")),
                    ("NLS_COMP", session_param(host, "NLS_COMP", "BINARY")),
                    (
                        "NLS_CALENDAR",
                        session_param(host, "NLS_CALENDAR", "GREGORIAN"),
                    ),
                    (
                        "NLS_LENGTH_SEMANTICS",
                        session_param(host, "NLS_LENGTH_SEMANTICS", "BYTE"),
                    ),
                    (
                        "NLS_TIMESTAMP_FORMAT",
                        host.timestamp_format()
                            .unwrap_or("YYYY-MM-DD HH24:MI:SS.FF"),
                    ),
                ] {
                    static_rows.push(Row::new(vec![
                        Value::Varchar(name.into()),
                        Value::Varchar(value.into()),
                    ]));
                }
            }
            VirtualTable::GlobalName => {
                // The same name V$DATABASE reports.
                static_rows.push(Row::new(vec![Value::Varchar("TRIXDB".into())]));
            }
            VirtualTable::Version => {
                static_rows.push(Row::new(vec![Value::Varchar(
                    "TrixDB 0.1 - Oracle-compatible embedded SQL engine".into(),
                )]));
            }
            VirtualTable::VSession => {
                static_rows.push(Row::new(vec![
                    Value::Int64(1),
                    Value::Int64(1),
                    Value::Varchar(user.to_string()),
                    Value::Varchar(host.current_schema().to_string()),
                    Value::Varchar("ACTIVE".into()),
                    Value::Varchar("USER".into()),
                    Value::Varchar("trixdb".into()),
                ]));
            }
            VirtualTable::VDatabase => {
                static_rows.push(Row::new(vec![
                    Value::Int64(1),
                    Value::Varchar("TRIXDB".into()),
                    Value::Varchar("NOARCHIVELOG".into()),
                    Value::Varchar("READ WRITE".into()),
                    Value::Varchar("PRIMARY".into()),
                    Value::Varchar(std::env::consts::OS.into()),
                ]));
            }
            VirtualTable::UserUsers | VirtualTable::AllUsers | VirtualTable::DbaUsers => {
                for (name, user_id) in catalog.namespaces() {
                    let user_id = user_id as i64;
                    match table {
                        VirtualTable::AllUsers => {
                            static_rows.push(Row::new(vec![
                                Value::Varchar(name),
                                Value::Int64(user_id),
                                Value::Null,
                            ]));
                        }
                        VirtualTable::DbaUsers => {
                            static_rows.push(Row::new(vec![
                                Value::Varchar(name),
                                Value::Int64(user_id),
                                Value::Varchar("OPEN".into()),
                                Value::Null,
                                Value::Null,
                                Value::Null,
                                Value::Null,
                                Value::Null,
                            ]));
                        }
                        VirtualTable::UserUsers => {
                            if name == user {
                                static_rows.push(Row::new(vec![
                                    Value::Varchar(name),
                                    Value::Int64(user_id),
                                    Value::Varchar("OPEN".into()),
                                    Value::Null,
                                    Value::Null,
                                    Value::Null,
                                    Value::Null,
                                    Value::Null,
                                ]));
                            }
                        }
                        _ => unreachable!(),
                    }
                }
            }
            VirtualTable::UserTabPrivs | VirtualTable::AllTabPrivs | VirtualTable::DbaTabPrivs => {
                let holders: Option<&BTreeSet<u64>> = subject.map(|subject| subject.holders);
                let user_id = subject.map(|subject| subject.id);
                let is_dba = subject.is_some_and(|subject| subject.is_dba);
                for (grant, grant_option) in catalog.grants() {
                    let Privilege::Object {
                        class,
                        object,
                        action,
                    } = grant.privilege
                    else {
                        continue;
                    };
                    let Some((owner, obj_name)) = resolve_grant_object(catalog, class, object)
                    else {
                        continue;
                    };
                    let visible = match scope {
                        ViewScope::Dba => true,
                        ViewScope::All => {
                            if let Some(holders) = holders {
                                is_dba
                                    || owner == user
                                    || holders.contains(&grant.grantee)
                                    || user_id.is_some_and(|id| grant.grantor == id)
                            } else {
                                true
                            }
                        }
                        ViewScope::User => {
                            owner == user
                                || user_id
                                    .is_some_and(|id| grant.grantee == id || grant.grantor == id)
                        }
                    };
                    if !visible {
                        continue;
                    }
                    static_rows.push(Row::new(vec![
                        Value::Varchar(resolve_principal_name(catalog, grant.grantor)),
                        Value::Varchar(resolve_principal_name(catalog, grant.grantee)),
                        Value::Varchar(owner),
                        Value::Varchar(obj_name),
                        Value::Varchar(action.name().to_string()),
                        Value::Varchar(if grant_option { "YES" } else { "NO" }.into()),
                    ]));
                }
            }
            VirtualTable::AllTriggerCols | VirtualTable::AllArguments => {}
            VirtualTable::UserTypes | VirtualTable::AllTypes | VirtualTable::DbaTypes => {
                let all = table.includes_owner();
                for unit in visible_program_units(catalog, scope, user)
                    .iter()
                    .filter(|unit| unit.kind == ProgramUnitKind::Type)
                {
                    let header =
                        crate::dialect::oracle::ddl::parse_oracle_type_header(&unit.source).ok();
                    let (typecode, attributes) = match header {
                        Some(crate::dialect::oracle::ddl::OracleTypeHeader {
                            kind: crate::dialect::oracle::ddl::OracleTypeKind::Object,
                            attributes,
                        }) => ("OBJECT", attributes as i64),
                        Some(_) => ("COLLECTION", 0),
                        None => ("OBJECT", 0),
                    };
                    let mut values = Vec::new();
                    if all {
                        values.push(Value::Varchar(unit.schema.clone()));
                    }
                    values.extend([
                        Value::Varchar(unit.name.clone()),
                        Value::Null,
                        Value::Varchar(typecode.into()),
                        Value::Int64(attributes),
                        Value::Int64(0),
                        Value::Varchar("NO".into()),
                        Value::Varchar("NO".into()),
                        Value::Varchar("YES".into()),
                        Value::Varchar("YES".into()),
                        Value::Varchar("YES".into()),
                        Value::Null,
                        Value::Null,
                        Value::Null,
                        Value::Null,
                        Value::Null,
                    ]);
                    static_rows.push(Row::new(values));
                }
            }
            VirtualTable::AllProcedures => {
                for (index, unit) in visible_program_units(catalog, scope, user)
                    .iter()
                    .filter(|unit| {
                        matches!(
                            unit.kind,
                            ProgramUnitKind::Procedure | ProgramUnitKind::Function
                        )
                    })
                    .enumerate()
                {
                    static_rows.push(Row::new(vec![
                        Value::Varchar(unit.schema.clone()),
                        Value::Varchar(unit.name.clone()),
                        Value::Null,
                        Value::Int64((6i64 << 48) | index as i64),
                        Value::Int64(1),
                        Value::Null,
                    ]));
                }
            }
            VirtualTable::UserTriggers | VirtualTable::AllTriggers | VirtualTable::DbaTriggers => {
                let all = table.includes_owner();
                for unit in visible_program_units(catalog, scope, user)
                    .iter()
                    .filter(|unit| unit.kind == ProgramUnitKind::Trigger)
                {
                    let Some(header) = host.trigger_summary(unit) else {
                        continue;
                    };
                    let (table_owner, table_name) = match header.table.as_slice() {
                        [name] => (unit.creation.schema.clone(), name.clone()),
                        [owner, name] => (owner.clone(), name.clone()),
                        _ => continue,
                    };
                    let on_view = catalog.view(&table_owner, &table_name).is_some();
                    let timing = header.timing;
                    let level = if header.instead_of {
                        ""
                    } else if header.for_each_row {
                        " EACH ROW"
                    } else {
                        " STATEMENT"
                    };
                    let trigger_type = if header.compound {
                        "COMPOUND".to_string()
                    } else {
                        format!("{timing}{level}")
                    };
                    let events = header.events.join(" OR ");
                    let referencing = format!(
                        "REFERENCING NEW AS {} OLD AS {}",
                        header.new_alias, header.old_alias
                    );
                    let mut values = Vec::new();
                    if all {
                        values.push(Value::Varchar(unit.schema.clone()));
                    }
                    values.extend([
                        Value::Varchar(unit.name.clone()),
                        Value::Varchar(trigger_type),
                        Value::Varchar(events.clone()),
                        Value::Varchar(table_owner),
                        Value::Varchar(if on_view { "VIEW" } else { "TABLE" }.into()),
                        Value::Varchar(table_name.clone()),
                        Value::Null,
                        Value::Varchar(referencing),
                        header.when.clone().map_or(Value::Null, Value::Varchar),
                        Value::Varchar(if unit.attributes.disabled {
                            "DISABLED".into()
                        } else {
                            "ENABLED".into()
                        }),
                        Value::Varchar(if header.compound {
                            format!("{} FOR {} ON {} ", unit.name, events, table_name)
                        } else {
                            format!("{} {timing} {events}", unit.name)
                        }),
                        Value::Varchar("PL/SQL     ".into()),
                        Value::Varchar(header.body.clone()),
                        Value::Varchar("NO".into()),
                        Value::Varchar(if header.before_statement { "YES" } else { "NO" }.into()),
                        Value::Varchar(if header.before_row { "YES" } else { "NO" }.into()),
                        Value::Varchar(if header.after_row { "YES" } else { "NO" }.into()),
                        Value::Varchar(if header.after_statement { "YES" } else { "NO" }.into()),
                        Value::Varchar("NO".into()),
                        Value::Varchar(if header.fire_once { "YES" } else { "NO" }.into()),
                        Value::Varchar("NO".into()),
                    ]);
                    static_rows.push(Row::new(values));
                }
            }
            VirtualTable::UserSource | VirtualTable::AllSource | VirtualTable::DbaSource => {
                let all = table.includes_owner();
                for unit in visible_program_units(catalog, scope, user) {
                    for (index, line) in unit.source.lines().enumerate() {
                        let mut values = Vec::new();
                        if all {
                            values.push(Value::Varchar(unit.schema.clone()));
                        }
                        // The stored text is the full `CREATE` statement; the
                        // dictionary shows it without the `CREATE [OR REPLACE]`.
                        let text = if index == 0 {
                            strip_create(line)
                        } else {
                            line.to_string()
                        };
                        values.extend([
                            Value::Varchar(unit.name.clone()),
                            Value::Varchar(unit.kind.object_type().into()),
                            Value::Int64(index as i64 + 1),
                            Value::Varchar(format!("{text}\n")),
                        ]);
                        static_rows.push(Row::new(values));
                    }
                }
            }
            VirtualTable::UserTabComments
            | VirtualTable::AllTabComments
            | VirtualTable::DbaTabComments => {
                let all = table.includes_owner();
                let relations = visible_tables(catalog, scope, host)
                    .into_iter()
                    .map(|t| (t.schema.clone(), t.name.clone(), "TABLE"))
                    .chain(
                        visible_views(catalog, scope, host)
                            .into_iter()
                            .map(|v| (v.schema.clone(), v.name.clone(), "VIEW")),
                    );
                for (owner, name, kind) in relations {
                    static_rows.push(owned_row(
                        all,
                        &owner,
                        [
                            Some(&name),
                            Some(kind),
                            catalog.table_comment(&owner, &name),
                        ],
                    ));
                }
            }
            VirtualTable::UserColComments
            | VirtualTable::AllColComments
            | VirtualTable::DbaColComments => {
                let all = table.includes_owner();
                let mut add = |owner: &str, name: &str, column: &str| {
                    static_rows.push(owned_row(
                        all,
                        owner,
                        [
                            Some(name),
                            Some(column),
                            catalog.column_comment(owner, name, column),
                        ],
                    ));
                };
                for t in visible_tables(catalog, scope, host) {
                    for column in t.columns.iter().filter(|column| !column.hidden) {
                        add(&t.schema, &t.name, &column.name);
                    }
                }
                for v in visible_views(catalog, scope, host) {
                    for column in &v.columns {
                        add(&v.schema, &v.name, &column.name);
                    }
                }
            }
            VirtualTable::UserSynonyms | VirtualTable::AllSynonyms | VirtualTable::DbaSynonyms => {
                let all = table.includes_owner();
                for synonym in visible_synonyms(catalog, scope, host) {
                    let mut row = owned_row(
                        all,
                        &synonym.schema,
                        [
                            Some(&synonym.name),
                            Some(&synonym.target_schema),
                            Some(&synonym.target_name),
                        ],
                    );
                    row.values.push(Value::Null);
                    static_rows.push(row);
                }
            }
            VirtualTable::UserDependencies
            | VirtualTable::AllDependencies
            | VirtualTable::DbaDependencies => {
                static_rows.extend(dependency_rows(table, catalog, host));
            }
            VirtualTable::UserTables
            | VirtualTable::AllTables
            | VirtualTable::DbaTables
            | VirtualTable::UserIndexes
            | VirtualTable::AllIndexes
            | VirtualTable::DbaIndexes
            | VirtualTable::UserIndColumns
            | VirtualTable::AllIndColumns
            | VirtualTable::DbaIndColumns
            | VirtualTable::UserConstraints
            | VirtualTable::AllConstraints
            | VirtualTable::DbaConstraints
            | VirtualTable::UserConsColumns
            | VirtualTable::AllConsColumns
            | VirtualTable::DbaConsColumns => {
                tables = visible_tables(catalog, scope, host);
            }
            VirtualTable::UserViews | VirtualTable::AllViews | VirtualTable::DbaViews => {
                views = visible_views(catalog, scope, host);
            }
            VirtualTable::UserTabColumns
            | VirtualTable::AllTabColumns
            | VirtualTable::DbaTabColumns
            | VirtualTable::UserTabCols
            | VirtualTable::AllTabCols
            | VirtualTable::DbaTabCols => {
                tables = visible_tables(catalog, scope, host);
                views = visible_views(catalog, scope, host);
            }
            VirtualTable::UserObjects | VirtualTable::AllObjects | VirtualTable::DbaObjects => {
                tables = visible_tables(catalog, scope, host);
                views = visible_views(catalog, scope, host);
                sequences = visible_sequences(catalog, scope, host);
                invalid_views.extend(
                    views
                        .iter()
                        .filter(|view| request.needs("STATUS") && !host.view_is_valid(view))
                        .map(|view| view.id),
                );
                // Emitted after the other object kinds.
                let all = table.includes_owner();
                for (index, synonym) in visible_synonyms(catalog, scope, host).iter().enumerate() {
                    static_rows.push(build_object_row(
                        all,
                        &synonym.schema,
                        &synonym.name,
                        (5i64 << 48) | index as i64,
                        "SYNONYM",
                        true,
                    ));
                }
                for (index, unit) in visible_program_units(catalog, scope, user)
                    .iter()
                    .enumerate()
                {
                    static_rows.push(build_object_row(
                        all,
                        &unit.schema,
                        &unit.name,
                        (6i64 << 48) | index as i64,
                        unit.kind.object_type(),
                        !request.needs("STATUS") || host.unit_is_valid(unit),
                    ));
                }
            }
            VirtualTable::UserSequences
            | VirtualTable::AllSequences
            | VirtualTable::DbaSequences => {
                sequences = visible_sequences(catalog, scope, host);
            }
            VirtualTable::UserTabPartitions
            | VirtualTable::AllTabPartitions
            | VirtualTable::DbaTabPartitions => {
                for table_def in visible_tables(catalog, scope, host) {
                    if table_def.partition.is_none() {
                        continue;
                    }
                    if !request.admits("TABLE_NAME", &table_def.name)
                        || !request.admits("OWNER", &table_def.schema)
                    {
                        continue;
                    }
                    let parts = host.partitions(table_def.id)?;
                    partitions.push((table_def, parts));
                }
            }
        }

        // Objects the selection cannot accept are dropped before anything is
        // derived from them. `*_OBJECTS` numbers its rows by position, so its
        // tables, views and sequences are filtered row by row instead.
        if !matches!(
            table,
            VirtualTable::UserObjects | VirtualTable::AllObjects | VirtualTable::DbaObjects
        ) {
            tables.retain(|t| {
                request.admits("TABLE_NAME", &t.name) && request.admits("OWNER", &t.schema)
            });
            views.retain(|v| {
                request.admits("TABLE_NAME", &v.name)
                    && request.admits("VIEW_NAME", &v.name)
                    && request.admits("OWNER", &v.schema)
            });
            sequences.retain(|s| {
                request.admits("SEQUENCE_NAME", &s.name) && request.admits("OWNER", &s.schema)
            });
        }

        let mut check_columns = HashMap::new();
        if matches!(
            table,
            VirtualTable::UserConsColumns
                | VirtualTable::AllConsColumns
                | VirtualTable::DbaConsColumns
        ) {
            for t in &tables {
                for (position, check) in t.checks.iter().enumerate() {
                    check_columns.insert((t.id, position), host.check_columns(t, check));
                }
            }
        }

        let not_null_cols = tables
            .first()
            .filter(|_| {
                matches!(
                    table,
                    VirtualTable::UserConstraints
                        | VirtualTable::AllConstraints
                        | VirtualTable::DbaConstraints
                        | VirtualTable::UserConsColumns
                        | VirtualTable::AllConsColumns
                        | VirtualTable::DbaConsColumns
                )
            })
            .map(|t| non_pk_not_null_columns(t))
            .unwrap_or_default();

        Ok(Self {
            table,
            tables,
            views,
            sequences,
            partitions,
            invalid_views,
            static_rows: static_rows.into_iter(),
            phase: 0,
            idx: 0,
            sub_idx: 0,
            sub_sub_idx: 0,
            visible_col_id: 0,
            not_null_cols,
            check_columns,
            request,
        })
    }

    fn empty(table: VirtualTable, request: BoundRequest) -> Self {
        Self {
            table,
            tables: Vec::new(),
            views: Vec::new(),
            sequences: Vec::new(),
            partitions: Vec::new(),
            invalid_views: HashSet::new(),
            static_rows: Vec::new().into_iter(),
            phase: 0,
            idx: 0,
            sub_idx: 0,
            sub_sub_idx: 0,
            visible_col_id: 0,
            not_null_cols: Vec::new(),
            check_columns: HashMap::new(),
            request,
        }
    }

    fn produce(&mut self, catalog: &CatalogState) -> Option<Row> {
        let all = self.table.includes_owner();
        let row = match self.table {
            VirtualTable::Dual
            | VirtualTable::SessionPrivs
            | VirtualTable::SessionRoles
            | VirtualTable::AllMviewLogs
            | VirtualTable::AllDimensions
            | VirtualTable::AllQueueTables
            | VirtualTable::AllDbLinks
            | VirtualTable::AllContext
            | VirtualTable::AllCredentials
            | VirtualTable::Version
            | VirtualTable::VSession
            | VirtualTable::VDatabase
            | VirtualTable::UserUsers
            | VirtualTable::AllUsers
            | VirtualTable::DbaUsers
            | VirtualTable::UserTabPrivs
            | VirtualTable::AllTabPrivs
            | VirtualTable::DbaTabPrivs
            | VirtualTable::UserTypes
            | VirtualTable::AllTypes
            | VirtualTable::DbaTypes
            | VirtualTable::AllTriggerCols
            | VirtualTable::AllProcedures
            | VirtualTable::AllArguments
            | VirtualTable::UserTriggers
            | VirtualTable::AllTriggers
            | VirtualTable::DbaTriggers
            | VirtualTable::UserSource
            | VirtualTable::AllSource
            | VirtualTable::DbaSource
            | VirtualTable::UserTabComments
            | VirtualTable::AllTabComments
            | VirtualTable::DbaTabComments
            | VirtualTable::UserColComments
            | VirtualTable::AllColComments
            | VirtualTable::DbaColComments
            | VirtualTable::UserSynonyms
            | VirtualTable::AllSynonyms
            | VirtualTable::DbaSynonyms
            | VirtualTable::UserDependencies
            | VirtualTable::AllDependencies
            | VirtualTable::DbaDependencies
            | VirtualTable::NlsSessionParameters
            | VirtualTable::GlobalName => self.static_rows.next(),
            VirtualTable::UserTables | VirtualTable::AllTables | VirtualTable::DbaTables => {
                let t = self.tables.get(self.idx)?;
                self.idx += 1;
                let mut values = Vec::with_capacity(if all { 5 } else { 4 });
                if all {
                    values.push(Value::Varchar(t.schema.clone()));
                }
                values.extend([
                    Value::Varchar(t.name.clone()),
                    Value::Varchar("TABLE".into()),
                    Value::Null,
                    Value::Null,
                ]);
                Some(Row::new(values))
            }
            VirtualTable::UserViews | VirtualTable::AllViews | VirtualTable::DbaViews => {
                let v = self.views.get(self.idx)?;
                self.idx += 1;
                let mut values = Vec::with_capacity(if all { 3 } else { 2 });
                if all {
                    values.push(Value::Varchar(v.schema.clone()));
                }
                values.push(Value::Varchar(v.name.clone()));
                values.push(Value::Varchar(v.query_sql.clone()));
                Some(Row::new(values))
            }
            VirtualTable::UserTabColumns
            | VirtualTable::AllTabColumns
            | VirtualTable::DbaTabColumns => self.next_tab_column(all),
            VirtualTable::UserTabCols | VirtualTable::AllTabCols | VirtualTable::DbaTabCols => {
                self.next_tab_col(all, catalog)
            }
            VirtualTable::UserIndexes | VirtualTable::AllIndexes | VirtualTable::DbaIndexes => {
                loop {
                    let t = self.tables.get(self.idx)?;
                    if let Some(index) = t.indexes.get(self.sub_idx) {
                        self.sub_idx += 1;
                        let mut values = Vec::with_capacity(if all { 12 } else { 11 });
                        if all {
                            values.push(Value::Varchar(t.schema.clone()));
                        }
                        values.extend([
                            Value::Varchar(index.name.clone()),
                            Value::Varchar(t.name.clone()),
                            Value::Varchar(
                                if index.unique { "UNIQUE" } else { "NONUNIQUE" }.into(),
                            ),
                            Value::Varchar(t.schema.clone()),
                            Value::Null,
                            Value::Null,
                            Value::Null,
                            Value::Null,
                            Value::Null,
                            Value::Null,
                            Value::Varchar("VISIBLE".into()),
                        ]);
                        return Some(Row::new(values));
                    }
                    self.idx += 1;
                    self.sub_idx = 0;
                }
            }
            VirtualTable::UserIndColumns
            | VirtualTable::AllIndColumns
            | VirtualTable::DbaIndColumns => loop {
                let t = self.tables.get(self.idx)?;
                let Some(index) = t.indexes.get(self.sub_idx) else {
                    self.idx += 1;
                    self.sub_idx = 0;
                    self.sub_sub_idx = 0;
                    continue;
                };
                let Some(index_column) = index.columns.get(self.sub_sub_idx) else {
                    self.sub_idx += 1;
                    self.sub_sub_idx = 0;
                    continue;
                };
                let pos = self.sub_sub_idx as i64 + 1;
                self.sub_sub_idx += 1;
                let Some(column) = t.columns.get(index_column.column_idx) else {
                    continue;
                };
                let data_len = oracle_data_length(&column.data_type);
                let mut values = Vec::with_capacity(if all { 9 } else { 7 });
                if all {
                    values.push(Value::Varchar(t.schema.clone()));
                }
                values.push(Value::Varchar(index.name.clone()));
                if all {
                    values.push(Value::Varchar(t.schema.clone()));
                }
                values.extend([
                    Value::Varchar(t.name.clone()),
                    Value::Varchar(column.name.clone()),
                    Value::Int64(pos),
                    Value::Int64(data_len),
                    Value::Int64(match column.data_type {
                        DataType::Varchar { .. } => data_len,
                        _ => 0,
                    }),
                    Value::Varchar(if index_column.desc { "DESC" } else { "ASC" }.into()),
                ]);
                return Some(Row::new(values));
            },
            VirtualTable::UserObjects | VirtualTable::AllObjects | VirtualTable::DbaObjects => {
                self.next_object(all)
            }
            VirtualTable::UserSequences
            | VirtualTable::AllSequences
            | VirtualTable::DbaSequences => {
                let seq = self.sequences.get(self.idx)?;
                self.idx += 1;
                let mut values = Vec::with_capacity(if all { 9 } else { 8 });
                if all {
                    values.push(Value::Varchar(seq.schema.clone()));
                }
                values.extend([
                    Value::Varchar(seq.name.clone()),
                    seq.min_value.map(Value::Int64).unwrap_or(Value::Null),
                    seq.max_value.map(Value::Int64).unwrap_or(Value::Null),
                    Value::Int64(seq.increment),
                    Value::Varchar(if seq.cycle { "Y" } else { "N" }.into()),
                    Value::Varchar("N".into()),
                    Value::Int64(0),
                    Value::Null,
                ]);
                Some(Row::new(values))
            }
            VirtualTable::UserConstraints
            | VirtualTable::AllConstraints
            | VirtualTable::DbaConstraints => self.next_constraint(all, catalog),
            VirtualTable::UserConsColumns
            | VirtualTable::AllConsColumns
            | VirtualTable::DbaConsColumns => self.next_cons_column(all),
            VirtualTable::UserTabPartitions
            | VirtualTable::AllTabPartitions
            | VirtualTable::DbaTabPartitions => loop {
                let (table, parts) = self.partitions.get(self.idx)?;
                let Some(part) = parts.get(self.sub_idx) else {
                    self.idx += 1;
                    self.sub_idx = 0;
                    continue;
                };
                let pos = self.sub_idx as i64 + 1;
                self.sub_idx += 1;
                let mut values = Vec::with_capacity(if all { 5 } else { 4 });
                if all {
                    values.push(Value::Varchar(table.schema.clone()));
                }
                values.extend([
                    Value::Varchar(table.name.clone()),
                    Value::Varchar(part.name.clone()),
                    Value::Int64(pos),
                    partition_high_value(table, part),
                ]);
                return Some(Row::new(values));
            },
        }?;
        Some(row)
    }

    fn next_tab_column(&mut self, all: bool) -> Option<Row> {
        loop {
            if self.phase == 0 {
                if let Some(t) = self.tables.get(self.idx) {
                    if let Some(col) = t.columns.get(self.sub_idx) {
                        self.sub_idx += 1;
                        if col.hidden {
                            continue;
                        }
                        if !col.invisible {
                            self.visible_col_id += 1;
                        }
                        return Some(build_tab_column_row(
                            all,
                            &t.schema,
                            &t.name,
                            col,
                            self.visible_col_id,
                        ));
                    }
                    self.idx += 1;
                    self.sub_idx = 0;
                    self.visible_col_id = 0;
                    continue;
                }
                self.phase = 1;
                self.idx = 0;
                self.sub_idx = 0;
            }
            let v = self.views.get(self.idx)?;
            if let Some(col) = v.columns.get(self.sub_idx) {
                let col_id = self.sub_idx as i64 + 1;
                self.sub_idx += 1;
                return Some(build_tab_column_row(all, &v.schema, &v.name, col, col_id));
            }
            self.idx += 1;
            self.sub_idx = 0;
        }
    }

    fn next_tab_col(&mut self, all: bool, catalog: &CatalogState) -> Option<Row> {
        loop {
            if self.phase == 0 {
                if let Some(t) = self.tables.get(self.idx) {
                    if let Some(col) = t.columns.get(self.sub_idx) {
                        self.sub_idx += 1;
                        // `_ROWID` is TrixDB's heap implementation detail, not
                        // a user column Oracle exposes through TAB_COLS.
                        if col.name == "_ROWID" {
                            continue;
                        }
                        if !col.hidden && !col.invisible {
                            self.visible_col_id += 1;
                        }
                        return Some(build_tab_col_row(
                            catalog.column_identity(t.id, &col.name).is_some(),
                            all,
                            &t.schema,
                            &t.name,
                            col,
                            self.visible_col_id,
                        ));
                    }
                    self.idx += 1;
                    self.sub_idx = 0;
                    self.visible_col_id = 0;
                    continue;
                }
                self.phase = 1;
                self.idx = 0;
                self.sub_idx = 0;
            }
            let v = self.views.get(self.idx)?;
            if let Some(col) = v.columns.get(self.sub_idx) {
                let col_id = self.sub_idx as i64 + 1;
                self.sub_idx += 1;
                return Some(build_tab_col_row(
                    false, all, &v.schema, &v.name, col, col_id,
                ));
            }
            self.idx += 1;
            self.sub_idx = 0;
        }
    }

    fn next_object(&mut self, all: bool) -> Option<Row> {
        loop {
            if self.phase == 0 {
                if let Some(t) = self.tables.get(self.idx) {
                    let table_id = i64::from(t.id);
                    if self.sub_idx == 0 {
                        self.sub_idx = 1;
                        return Some(build_object_row(
                            all,
                            &t.schema,
                            &t.name,
                            (1i64 << 48) | table_id,
                            "TABLE",
                            true,
                        ));
                    }
                    if let Some(index) = t.indexes.get(self.sub_idx - 1) {
                        self.sub_idx += 1;
                        return Some(build_object_row(
                            all,
                            &t.schema,
                            &index.name,
                            (2i64 << 48) | (table_id << 24) | i64::from(index.id),
                            "INDEX",
                            true,
                        ));
                    }
                    self.idx += 1;
                    self.sub_idx = 0;
                    continue;
                }
                self.phase = 1;
                self.idx = 0;
            }
            if self.phase == 1 {
                if let Some(v) = self.views.get(self.idx) {
                    self.idx += 1;
                    return Some(build_object_row(
                        all,
                        &v.schema,
                        &v.name,
                        (3i64 << 48) | i64::from(v.id),
                        "VIEW",
                        !self.invalid_views.contains(&v.id),
                    ));
                }
                self.phase = 2;
                self.idx = 0;
            }
            let Some(seq) = self.sequences.get(self.idx) else {
                return self.static_rows.next();
            };
            self.idx += 1;
            return Some(build_object_row(
                all,
                &seq.schema,
                &seq.name,
                (4i64 << 48) | i64::from(seq.id),
                "SEQUENCE",
                true,
            ));
        }
    }

    fn advance_constraint_table(&mut self) {
        self.idx += 1;
        self.phase = 0;
        self.sub_idx = 0;
        self.sub_sub_idx = 0;
        self.not_null_cols = self
            .tables
            .get(self.idx)
            .map(|t| non_pk_not_null_columns(t))
            .unwrap_or_default();
    }

    fn next_constraint(&mut self, all: bool, catalog: &CatalogState) -> Option<Row> {
        loop {
            let t = self.tables.get(self.idx)?;
            match self.phase {
                0 => {
                    if let Some(index) = t.indexes.get(self.sub_idx) {
                        self.sub_idx += 1;
                        let Some(provenance) = index.constraint else {
                            continue;
                        };
                        let constraint_type = match provenance {
                            ConstraintProvenance::PrimaryKey => "P",
                            ConstraintProvenance::Unique => "U",
                        };
                        return Some(build_constraint_row(
                            all,
                            &t.schema,
                            &index.name,
                            constraint_type,
                            &t.name,
                            Value::Null,
                            Value::Null,
                            Value::Null,
                            Value::Null,
                            Value::Varchar(index.name.clone()),
                            index.state,
                        ));
                    }
                    self.phase = 1;
                    self.sub_idx = 0;
                }
                1 => {
                    if let Some(check) = t.checks.get(self.sub_idx) {
                        self.sub_idx += 1;
                        return Some(build_constraint_row(
                            all,
                            &t.schema,
                            &check.name,
                            "C",
                            &t.name,
                            Value::Varchar(check.expr_sql.clone()),
                            Value::Null,
                            Value::Null,
                            Value::Null,
                            Value::Null,
                            check.state,
                        ));
                    }
                    self.phase = 2;
                    self.sub_idx = 0;
                }
                2 => {
                    if let Some((col_idx, col_name)) = self.not_null_cols.get(self.sub_idx) {
                        let name = format!("SYS_C{}_NN{}", t.id, col_idx);
                        let cond = format!("\"{col_name}\" IS NOT NULL");
                        self.sub_idx += 1;
                        return Some(build_constraint_row(
                            all,
                            &t.schema,
                            &name,
                            "C",
                            &t.name,
                            Value::Varchar(cond),
                            Value::Null,
                            Value::Null,
                            Value::Null,
                            Value::Null,
                            ConstraintState::ENABLED_VALIDATED,
                        ));
                    }
                    self.phase = 3;
                    self.sub_idx = 0;
                }
                _ => {
                    if let Some(fk) = t.foreign_keys.get(self.sub_idx) {
                        self.sub_idx += 1;
                        let r_constraint_name = parent_constraint_name(catalog, fk)
                            .map(Value::Varchar)
                            .unwrap_or(Value::Null);
                        let delete_rule = match fk.on_delete {
                            DeleteRule::NoAction => "NO ACTION",
                            DeleteRule::Cascade => "CASCADE",
                            DeleteRule::SetNull => "SET NULL",
                            DeleteRule::Restrict => "RESTRICT",
                        };
                        return Some(build_constraint_row(
                            all,
                            &t.schema,
                            &fk.name,
                            "R",
                            &t.name,
                            Value::Null,
                            Value::Varchar(fk.parent_schema.clone()),
                            r_constraint_name,
                            Value::Varchar(delete_rule.into()),
                            Value::Null,
                            fk.state,
                        ));
                    }
                    self.advance_constraint_table();
                }
            }
        }
    }

    fn next_cons_column(&mut self, all: bool) -> Option<Row> {
        loop {
            let t = self.tables.get(self.idx)?;
            match self.phase {
                0 => {
                    let Some(index) = t.indexes.get(self.sub_idx) else {
                        self.phase = 1;
                        self.sub_idx = 0;
                        self.sub_sub_idx = 0;
                        continue;
                    };
                    if index.constraint.is_none() {
                        self.sub_idx += 1;
                        self.sub_sub_idx = 0;
                        continue;
                    }
                    let Some(index_column) = index.columns.get(self.sub_sub_idx) else {
                        self.sub_idx += 1;
                        self.sub_sub_idx = 0;
                        continue;
                    };
                    let pos = self.sub_sub_idx as i64 + 1;
                    self.sub_sub_idx += 1;
                    let Some(column) = t.columns.get(index_column.column_idx) else {
                        continue;
                    };
                    return Some(build_cons_column_row(
                        all,
                        &t.schema,
                        &index.name,
                        &t.name,
                        &column.name,
                        Value::Int64(pos),
                    ));
                }
                1 => {
                    let Some(check) = t.checks.get(self.sub_idx) else {
                        self.phase = 2;
                        self.sub_idx = 0;
                        self.sub_sub_idx = 0;
                        continue;
                    };
                    let columns = self.check_columns.get(&(t.id, self.sub_idx));
                    let Some(col_name) = columns.and_then(|c| c.get(self.sub_sub_idx)) else {
                        self.sub_idx += 1;
                        self.sub_sub_idx = 0;
                        continue;
                    };
                    self.sub_sub_idx += 1;
                    return Some(build_cons_column_row(
                        all,
                        &t.schema,
                        &check.name,
                        &t.name,
                        col_name,
                        Value::Null,
                    ));
                }
                2 => {
                    if let Some((col_idx, col_name)) = self.not_null_cols.get(self.sub_idx) {
                        let name = format!("SYS_C{}_NN{}", t.id, col_idx);
                        self.sub_idx += 1;
                        return Some(build_cons_column_row(
                            all,
                            &t.schema,
                            &name,
                            &t.name,
                            col_name,
                            Value::Null,
                        ));
                    }
                    self.phase = 3;
                    self.sub_idx = 0;
                    self.sub_sub_idx = 0;
                }
                _ => {
                    let Some(fk) = t.foreign_keys.get(self.sub_idx) else {
                        self.advance_constraint_table();
                        continue;
                    };
                    let Some(&col_idx) = fk.columns.get(self.sub_sub_idx) else {
                        self.sub_idx += 1;
                        self.sub_sub_idx = 0;
                        continue;
                    };
                    let pos = self.sub_sub_idx as i64 + 1;
                    self.sub_sub_idx += 1;
                    let Some(column) = t.columns.get(col_idx) else {
                        continue;
                    };
                    return Some(build_cons_column_row(
                        all,
                        &t.schema,
                        &fk.name,
                        &t.name,
                        &column.name,
                        Value::Int64(pos),
                    ));
                }
            }
        }
    }
}

impl RelationCursor for OracleCursor {
    fn next_row(&mut self, catalog: &CatalogState) -> Option<Row> {
        loop {
            let row = self.produce(catalog)?;
            if let Some(row) = self.request.apply(row) {
                return Some(row);
            }
        }
    }
}

struct OracleRelation {
    table: VirtualTable,
}

impl VirtualRelation for OracleRelation {
    fn columns(&self) -> Vec<ColumnMeta> {
        virtual_schema(self.table)
    }

    fn open(
        &self,
        catalog: &CatalogState,
        host: &dyn RelationHost,
        request: RelationRequest,
    ) -> Result<Box<dyn RelationCursor>, DbError> {
        let request = request.bind(&virtual_schema(self.table));
        Ok(Box::new(OracleCursor::open(
            self.table, catalog, host, request,
        )?))
    }
}

/// The dictionary relation the normalized name `parts` resolve to. An unqualified name resolves through the PUBLIC synonym:
/// reaching this fallback means no user object shadowed it. `SYS.` resolves
/// directly and no other qualification resolves.
pub fn relation(parts: &[String]) -> Option<Box<dyn VirtualRelation>> {
    let name = crate::dialect::oracle::relations::resolve_virtual_relation(parts)?;
    let table = virtual_table_for_name(name)?;
    Some(Box::new(OracleRelation { table }))
}

/// The recorded value of an `ALTER SESSION SET` parameter, else its default.
fn session_param<'a>(host: &'a dyn RelationHost, name: &str, default: &'a str) -> &'a str {
    host.display_parameter(name).unwrap_or(default)
}
