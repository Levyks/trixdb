//! Oracle data dictionary provider: USER_/ALL_ families, DUAL, V$VERSION.
//!
//! Every Oracle naming rule lives here and only here — the PUBLIC synonym
//! fallback for unqualified dictionary names, SYS ownership of the
//! dictionary, the USER_/ALL_ visibility split. The generic planner and the
//! framework module contain none of it. Row projections derive from the one
//! canonical catalog; nothing Oracle-shaped is stored.

use std::sync::Arc;

use trixdb_core::{ColumnMeta, DataType, DbError, Row, Value};
use trixdb_storage::Transaction;

use crate::catalog::scan_partitions_visible;
use crate::datetime::timestamp_to_string;
use crate::sysrel::{ResolvedSystemRelation, RowStream, ScanContext, SystemRelation, SystemRelationProvider};
use crate::values::type_name;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VirtualTable {
    Dual,
    UserTables,
    AllTables,
    UserViews,
    AllViews,
    UserTabColumns,
    AllTabColumns,
    UserIndexes,
    AllIndexes,
    UserTabPartitions,
    AllTabPartitions,
    Version,
    UserUsers,
    AllUsers,
    UserObjects,
    AllObjects,
    UserSequences,
    AllSequences,
    UserIndColumns,
    AllIndColumns,
    UserConstraints,
    AllConstraints,
    UserConsColumns,
    AllConsColumns,
    UserTabCols,
    AllTabCols,
    AllTypes,
    AllTriggerCols,
    AllTabPrivs,
    AllProcedures,
    AllArguments,
}

fn virtual_table_for_name(name: &str) -> Option<VirtualTable> {
    match name {
        "DUAL" => Some(VirtualTable::Dual),
        "USER_TABLES" => Some(VirtualTable::UserTables),
        "ALL_TABLES" => Some(VirtualTable::AllTables),
        "USER_VIEWS" => Some(VirtualTable::UserViews),
        "ALL_VIEWS" => Some(VirtualTable::AllViews),
        "USER_TAB_COLUMNS" => Some(VirtualTable::UserTabColumns),
        "ALL_TAB_COLUMNS" => Some(VirtualTable::AllTabColumns),
        "USER_INDEXES" => Some(VirtualTable::UserIndexes),
        "ALL_INDEXES" => Some(VirtualTable::AllIndexes),
        "USER_TAB_PARTITIONS" => Some(VirtualTable::UserTabPartitions),
        "ALL_TAB_PARTITIONS" => Some(VirtualTable::AllTabPartitions),
        "V$VERSION" => Some(VirtualTable::Version),
        "USER_USERS" => Some(VirtualTable::UserUsers),
        "ALL_USERS" => Some(VirtualTable::AllUsers),
        "USER_OBJECTS" => Some(VirtualTable::UserObjects),
        "ALL_OBJECTS" => Some(VirtualTable::AllObjects),
        "USER_SEQUENCES" => Some(VirtualTable::UserSequences),
        "ALL_SEQUENCES" => Some(VirtualTable::AllSequences),
        "USER_IND_COLUMNS" => Some(VirtualTable::UserIndColumns),
        "ALL_IND_COLUMNS" => Some(VirtualTable::AllIndColumns),
        "USER_CONSTRAINTS" => Some(VirtualTable::UserConstraints),
        "ALL_CONSTRAINTS" => Some(VirtualTable::AllConstraints),
        "USER_CONS_COLUMNS" => Some(VirtualTable::UserConsColumns),
        "ALL_CONS_COLUMNS" => Some(VirtualTable::AllConsColumns),
        "USER_TAB_COLS" => Some(VirtualTable::UserTabCols),
        "ALL_TAB_COLS" => Some(VirtualTable::AllTabCols),
        "ALL_TYPES" => Some(VirtualTable::AllTypes),
        "ALL_TRIGGER_COLS" => Some(VirtualTable::AllTriggerCols),
        "ALL_TAB_PRIVS" => Some(VirtualTable::AllTabPrivs),
        "ALL_PROCEDURES" => Some(VirtualTable::AllProcedures),
        "ALL_ARGUMENTS" => Some(VirtualTable::AllArguments),
        _ => None,
    }
}

/// Oracle dictionary DATA_TYPE text: the BARE type name with no precision,
/// scale or length parameters — those live in dedicated columns. Driver
/// DECODE cascades match exact names, so this is load-bearing fidelity.
fn base_type_name(data_type: &DataType) -> String {
    match data_type {
        DataType::Decimal { .. } => "NUMBER".into(),
        DataType::Int64 => "INTEGER".into(),
        DataType::Float64 => "BINARY_DOUBLE".into(),
        DataType::Varchar { .. } => "VARCHAR2".into(),
        DataType::Timestamp { precision } => format!("TIMESTAMP({precision})"),
        DataType::TimestampTz { precision } => {
            format!("TIMESTAMP({precision}) WITH TIME ZONE")
        }
        DataType::Time { .. } => "TIME".into(),
        DataType::IntervalYm { precision } => {
            format!("INTERVAL YEAR({precision}) TO MONTH")
        }
        DataType::IntervalDs {
            day_precision,
            fraction_precision,
        } => format!("INTERVAL DAY({day_precision}) TO SECOND({fraction_precision})"),
        DataType::Date => "DATE".into(),
        // DateOnly is MySQL-only by construction; an Oracle session can
        // meet it only through cross-dialect inspection, where DATE is the
        // honest nearest Oracle spelling.
        DataType::DateOnly => "DATE".into(),
        DataType::Bytes => "BLOB".into(),
        DataType::Bool => "BOOLEAN".into(),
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
    match table {
        VirtualTable::Dual => vec![meta("X", varchar())],
        // NUM_ROWS/BLOCKS are optimizer statistics: this engine gathers
        // none (ANALYZE is a documented no-op), so rows honestly report
        // NULL rather than invented cardinalities.
        VirtualTable::UserTables => vec![
            meta("TABLE_NAME", varchar()),
            meta("TABLE_TYPE", varchar()),
            meta("NUM_ROWS", int()),
            meta("BLOCKS", int()),
        ],
        VirtualTable::AllTables => vec![
            meta("OWNER", varchar()),
            meta("TABLE_NAME", varchar()),
            meta("TABLE_TYPE", varchar()),
            meta("NUM_ROWS", int()),
            meta("BLOCKS", int()),
        ],
        VirtualTable::UserViews => {
            vec![meta("VIEW_NAME", varchar()), meta("TEXT", varchar())]
        }
        VirtualTable::AllViews => vec![
            meta("OWNER", varchar()),
            meta("VIEW_NAME", varchar()),
            meta("TEXT", varchar()),
        ],
        VirtualTable::UserTabColumns => vec![
            meta("TABLE_NAME", varchar()),
            meta("COLUMN_NAME", varchar()),
            meta("DATA_TYPE", varchar()),
            meta("DATA_LENGTH", int()),
            meta("NULLABLE", varchar()),
            meta("COLUMN_ID", int()),
            meta("DATA_PRECISION", int()),
            meta("DATA_SCALE", int()),
            meta("CHAR_LENGTH", int()),
            meta("DATA_TYPE_OWNER", varchar()),
        ],
        VirtualTable::AllTabColumns => vec![
            meta("OWNER", varchar()),
            meta("TABLE_NAME", varchar()),
            meta("COLUMN_NAME", varchar()),
            meta("DATA_TYPE", varchar()),
            meta("DATA_LENGTH", int()),
            meta("NULLABLE", varchar()),
            meta("COLUMN_ID", int()),
            meta("DATA_PRECISION", int()),
            meta("DATA_SCALE", int()),
            meta("CHAR_LENGTH", int()),
            meta("DATA_TYPE_OWNER", varchar()),
        ],
        VirtualTable::UserIndexes => vec![
            meta("INDEX_NAME", varchar()),
            meta("TABLE_NAME", varchar()),
            meta("UNIQUENESS", varchar()),
            meta("TABLE_OWNER", varchar()),
            meta("DISTINCT_KEYS", int()),
            meta("LEAF_BLOCKS", int()),
        ],
        VirtualTable::AllIndexes => vec![
            meta("OWNER", varchar()),
            meta("INDEX_NAME", varchar()),
            meta("TABLE_NAME", varchar()),
            meta("UNIQUENESS", varchar()),
            meta("TABLE_OWNER", varchar()),
            meta("DISTINCT_KEYS", int()),
            meta("LEAF_BLOCKS", int()),
        ],
        VirtualTable::UserTabPartitions => vec![
            meta("TABLE_NAME", varchar()),
            meta("PARTITION_NAME", varchar()),
            meta("PARTITION_POSITION", int()),
            meta("HIGH_VALUE", varchar()),
        ],
        VirtualTable::AllTabPartitions => vec![
            meta("OWNER", varchar()),
            meta("TABLE_NAME", varchar()),
            meta("PARTITION_NAME", varchar()),
            meta("PARTITION_POSITION", int()),
            meta("HIGH_VALUE", varchar()),
        ],
        VirtualTable::Version => vec![meta("BANNER", varchar())],
        // ALL_TAB_COLS: the ojdbc getColumns relation. Column layout follows
        // the Oracle 19c reference for every column the driver query reads;
        // access is by name so positions beyond the leading set are
        // reference-faithful but not load-bearing.
        VirtualTable::UserTabCols | VirtualTable::AllTabCols => {
            let all = matches!(table, VirtualTable::AllTabCols);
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
                meta_nn("VIRTUAL_COLUMN", varchar()),
                meta_nn("USER_GENERATED", varchar()),
                meta_nn("IDENTITY_COLUMN", varchar()),
            ]);
            cols
        }
        // ALL_TYPES: user-defined types do not exist in this engine, so the
        // relation is honestly EMPTY — every row the driver might decode
        // through it falls back to the generic jdbc type. Columns match the
        // names the driver subquery reads.
        VirtualTable::AllTypes => vec![
            meta("OWNER", varchar()),
            meta_nn("TYPE_NAME", varchar()),
            meta("TYPECODE", varchar()),
        ],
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
        // ALL_TAB_PRIVS: no privilege system exists; object visibility is
        // universal within the embedded database, so honestly empty rather
        // than invented ALL-grants.
        VirtualTable::AllTabPrivs => vec![
            meta("GRANTOR", varchar()),
            meta("GRANTEE", varchar()),
            meta("TABLE_SCHEMA", varchar()),
            meta("TABLE_NAME", varchar()),
            meta("PRIVILEGE", varchar()),
            meta("GRANTABLE", varchar()),
        ],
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
        // ALL_USERS/USER_USERS: Oracle 19c reference leading columns. Columns
        // whose infrastructure does not exist (account status detail,
        // tablespaces, creation time) are present with NULL rather than
        // invented values; see COMPATIBILITY.md.
        VirtualTable::UserUsers => vec![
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
        VirtualTable::UserObjects => vec![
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
        ],
        VirtualTable::AllObjects => vec![
            meta_nn("OWNER", varchar()),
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
        ],
        VirtualTable::UserSequences => vec![
            meta_nn("SEQUENCE_NAME", varchar()),
            meta("MIN_VALUE", int()),
            meta("MAX_VALUE", int()),
            meta_nn("INCREMENT_BY", int()),
            meta_nn("CYCLE_FLAG", varchar()),
            meta_nn("ORDER_FLAG", varchar()),
            meta_nn("CACHE_SIZE", int()),
            meta_nn("LAST_NUMBER", int()),
        ],
        VirtualTable::AllSequences => vec![
            meta_nn("SEQUENCE_OWNER", varchar()),
            meta_nn("SEQUENCE_NAME", varchar()),
            meta("MIN_VALUE", int()),
            meta("MAX_VALUE", int()),
            meta_nn("INCREMENT_BY", int()),
            meta_nn("CYCLE_FLAG", varchar()),
            meta_nn("ORDER_FLAG", varchar()),
            meta_nn("CACHE_SIZE", int()),
            meta_nn("LAST_NUMBER", int()),
        ],
        VirtualTable::UserIndColumns => vec![
            meta_nn("INDEX_NAME", varchar()),
            meta_nn("TABLE_NAME", varchar()),
            meta("COLUMN_NAME", varchar()),
            meta_nn("COLUMN_POSITION", int()),
            meta_nn("COLUMN_LENGTH", int()),
            meta_nn("CHAR_LENGTH", int()),
            meta_nn("DESCEND", varchar()),
        ],
        VirtualTable::AllIndColumns => vec![
            meta_nn("INDEX_OWNER", varchar()),
            meta_nn("INDEX_NAME", varchar()),
            meta_nn("TABLE_OWNER", varchar()),
            meta_nn("TABLE_NAME", varchar()),
            meta("COLUMN_NAME", varchar()),
            meta_nn("COLUMN_POSITION", int()),
            meta_nn("COLUMN_LENGTH", int()),
            meta_nn("CHAR_LENGTH", int()),
            meta_nn("DESCEND", varchar()),
        ],
        VirtualTable::UserConstraints => vec![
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
        ],
        VirtualTable::AllConstraints => vec![
            meta_nn("OWNER", varchar()),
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
        ],
        VirtualTable::UserConsColumns => vec![
            meta_nn("CONSTRAINT_NAME", varchar()),
            meta_nn("TABLE_NAME", varchar()),
            meta_nn("COLUMN_NAME", varchar()),
            meta("POSITION", int()),
        ],
        VirtualTable::AllConsColumns => vec![
            meta_nn("OWNER", varchar()),
            meta_nn("CONSTRAINT_NAME", varchar()),
            meta_nn("TABLE_NAME", varchar()),
            meta_nn("COLUMN_NAME", varchar()),
            meta("POSITION", int()),
        ],
    }
}

fn scan_relation_rows(
    table: VirtualTable,
    catalog: &crate::catalog::CatalogState,
    session_schema: &str,
    txn: &Transaction,
) -> Result<Vec<Row>, DbError> {
    let mut rows = Vec::new();
    match table {
        VirtualTable::Dual => rows.push(Row::new(vec![Value::Varchar("X".into())])),
        VirtualTable::Version => rows.push(Row::new(vec![Value::Varchar(
            "TrixDB 0.1 - Oracle-compatible embedded SQL engine".into(),
        )])),
        VirtualTable::UserTables | VirtualTable::AllTables => {
            let all = table == VirtualTable::AllTables;
            for table_def in catalog.tables() {
                if !all && table_def.schema != session_schema {
                    continue;
                }
                let mut values = Vec::new();
                if all {
                    values.push(Value::Varchar(table_def.schema.clone()));
                }
                values.push(Value::Varchar(table_def.name.clone()));
                values.push(Value::Varchar("TABLE".into()));
                values.push(Value::Null);
                values.push(Value::Null);
                rows.push(Row::new(values));
            }
        }
        VirtualTable::UserViews | VirtualTable::AllViews => {
            let all = table == VirtualTable::AllViews;
            for view_def in catalog.views() {
                if !all && view_def.schema != session_schema {
                    continue;
                }
                let mut values = Vec::new();
                if all {
                    values.push(Value::Varchar(view_def.schema.clone()));
                }
                values.push(Value::Varchar(view_def.name.clone()));
                values.push(Value::Varchar(view_def.query_sql.clone()));
                rows.push(Row::new(values));
            }
        }
        VirtualTable::UserTabColumns | VirtualTable::AllTabColumns => {
            let all = table == VirtualTable::AllTabColumns;
            for table_def in catalog.tables() {
                if !all && table_def.schema != session_schema {
                    continue;
                }
                let mut column_id = 0i64;
                for column in table_def.columns.iter().filter(|column| !column.hidden) {
                    column_id += 1;
                    let data_len = match column.data_type {
                        DataType::Varchar { max_len: Some(len) } => i64::from(len),
                        DataType::Int64 => 19,
                        DataType::Timestamp { .. } => 11,
                        DataType::Bool => 1,
                        _ => 22,
                    };
                    let nullable = if column.nullable { "Y" } else { "N" };
                    let mut values = Vec::new();
                    if all {
                        values.push(Value::Varchar(table_def.schema.clone()));
                    }
                    let (precision, scale) = match column.data_type {
                        DataType::Decimal { precision, scale } => (
                            precision.map_or(Value::Null, |p| Value::Int64(i64::from(p))),
                            scale.map_or(Value::Null, |s| Value::Int64(i64::from(s))),
                        ),
                        _ => (Value::Null, Value::Null),
                    };
                    let char_len = match column.data_type {
                        DataType::Varchar { max_len: Some(len) } => Value::Int64(i64::from(len)),
                        DataType::Varchar { max_len: None } => Value::Null,
                        _ => Value::Int64(0),
                    };
                    values.extend([
                        Value::Varchar(table_def.name.clone()),
                        Value::Varchar(column.name.clone()),
                        Value::Varchar(type_name(&column.data_type)),
                        Value::Int64(data_len),
                        Value::Varchar(nullable.into()),
                        Value::Int64(column_id),
                        precision,
                        scale,
                        char_len,
                        Value::Null,
                    ]);
                    rows.push(Row::new(values));
                }
            }
            for view_def in catalog.views() {
                if !all && view_def.schema != session_schema {
                    continue;
                }
                for (position, column) in view_def.columns.iter().enumerate() {
                    let data_len = match column.data_type {
                        DataType::Varchar { max_len: Some(len) } => i64::from(len),
                        DataType::Int64 => 19,
                        DataType::Timestamp { .. } => 11,
                        DataType::Bool => 1,
                        _ => 22,
                    };
                    let nullable = if column.nullable { "Y" } else { "N" };
                    let mut values = Vec::new();
                    if all {
                        values.push(Value::Varchar(view_def.schema.clone()));
                    }
                    let char_len = match column.data_type {
                        DataType::Varchar { max_len: Some(len) } => Value::Int64(i64::from(len)),
                        DataType::Varchar { max_len: None } => Value::Null,
                        _ => Value::Int64(0),
                    };
                    values.extend([
                        Value::Varchar(view_def.name.clone()),
                        Value::Varchar(column.name.clone()),
                        Value::Varchar(type_name(&column.data_type)),
                        Value::Int64(data_len),
                        Value::Varchar(nullable.into()),
                        Value::Int64(position as i64 + 1),
                        Value::Null,
                        Value::Null,
                        char_len,
                        Value::Null,
                    ]);
                    rows.push(Row::new(values));
                }
            }
        }
        VirtualTable::UserIndexes | VirtualTable::AllIndexes => {
            let all = table == VirtualTable::AllIndexes;
            for table_def in catalog.tables() {
                if !all && table_def.schema != session_schema {
                    continue;
                }
                for index in &table_def.indexes {
                    let mut values = Vec::new();
                    if all {
                        values.push(Value::Varchar(table_def.schema.clone()));
                    }
                    values.extend([
                        Value::Varchar(index.name.clone()),
                        Value::Varchar(table_def.name.clone()),
                        Value::Varchar(if index.unique { "UNIQUE" } else { "NONUNIQUE" }.into()),
                        Value::Varchar(table_def.schema.clone()),
                        Value::Null,
                        Value::Null,
                    ]);
                    rows.push(Row::new(values));
                }
            }
        }
        VirtualTable::UserTabCols | VirtualTable::AllTabCols => {
            let all = table == VirtualTable::AllTabCols;
            let emit = |owner: &str,
                            object_name: &str,
                            column: &crate::catalog::ColumnDef,
                            column_id: i64,
                            rows: &mut Vec<Row>| {
                let (precision, scale) = match column.data_type {
                    DataType::Decimal { precision, scale } => (
                        precision.map_or(Value::Null, |p| Value::Int64(i64::from(p))),
                        scale.map_or(Value::Null, |s| Value::Int64(i64::from(s))),
                    ),
                    _ => (Value::Null, Value::Null),
                };
                let data_len = match column.data_type {
                    DataType::Varchar { max_len: Some(len) } => i64::from(len),
                    DataType::Int64 => 19,
                    DataType::Timestamp { .. } => 11,
                    DataType::Bool => 1,
                    _ => 22,
                };
                let char_len = match column.data_type {
                    DataType::Varchar { max_len: Some(len) } => Value::Int64(i64::from(len)),
                    DataType::Varchar { max_len: None } => Value::Null,
                    _ => Value::Int64(0),
                };
                let (default_len, default_text) = match &column.default_sql {
                    Some(text) => (
                        Value::Int64(text.len() as i64),
                        Value::Varchar(text.clone()),
                    ),
                    None => (Value::Null, Value::Null),
                };
                let nullable = if column.nullable { "Y" } else { "N" };
                // Hidden columns (the synthetic _ROWID) are not user
                // generated; everything visible is. Virtual generated
                // columns do not exist in this engine — an honest constant.
                let user_generated = if column.hidden { "NO" } else { "YES" };
                let mut values = Vec::new();
                if all {
                    values.push(Value::Varchar(owner.to_string()));
                }
                values.extend([
                    Value::Varchar(object_name.to_string()),
                    Value::Varchar(column.name.clone()),
                    // Oracle DATA_TYPE is the BARE type name — precision,
                    // scale and length live in their own columns. The driver
                    // DECODEs exact type names, so parameters must not leak.
                    Value::Varchar(base_type_name(&column.data_type)),
                    Value::Null, // DATA_TYPE_MOD
                    Value::Null, // DATA_TYPE_OWNER — no user-defined types
                    Value::Int64(data_len),
                    precision,
                    scale,
                    Value::Varchar(nullable.into()),
                    if column.hidden {
                        Value::Null
                    } else {
                        Value::Int64(column_id)
                    },
                    default_len,
                    default_text,
                    char_len,
                    Value::Varchar("NO".into()),
                    Value::Varchar(user_generated.into()),
                    // IDENTITY columns (GENERATED AS IDENTITY) do not exist
                    // in this engine — an honest constant, like VIRTUAL.
                    Value::Varchar("NO".into()),
                ]);
                rows.push(Row::new(values));
            };
            for table_def in catalog.tables() {
                if !all && table_def.schema != session_schema {
                    continue;
                }
                let mut column_id = 0i64;
                for column in &table_def.columns {
                    if !column.hidden {
                        column_id += 1;
                    }
                    emit(
                        &table_def.schema,
                        &table_def.name,
                        column,
                        column_id,
                        &mut rows,
                    );
                }
            }
            for view_def in catalog.views() {
                if !all && view_def.schema != session_schema {
                    continue;
                }
                for (position, column) in view_def.columns.iter().enumerate() {
                    // View columns carry no defaults/spelling beyond what the
                    // catalog records; hidden never applies to view columns.
                    let synthetic = crate::catalog::ColumnDef {
                        name: column.name.clone(),
                        data_type: column.data_type.clone(),
                        nullable: column.nullable,
                        hidden: false,
                        default_sql: None,
                        spelling: String::new(),
                    };
                    emit(
                        &view_def.schema,
                        &view_def.name,
                        &synthetic,
                        position as i64 + 1,
                        &mut rows,
                    );
                }
            }
        }
        VirtualTable::AllTypes => {
            // Honestly empty: no user-defined type feature exists. The
            // driver's ALL_TYPES subquery decodes to its generic fallback.
        }
        VirtualTable::AllTriggerCols => {
            // Honestly empty: triggers do not exist.
        }
        VirtualTable::AllTabPrivs => {
            // Honestly empty: no privilege system exists; visibility is
            // universal rather than grant-tracked.
        }
        VirtualTable::AllProcedures | VirtualTable::AllArguments => {
            // Honestly empty: no stored-procedure feature exists.
        }
        VirtualTable::UserUsers | VirtualTable::AllUsers => {
            // Stable registered identities: user ids come from the
            // persisted namespace registry, allocated once in registration
            // order and never renumbered — creating a new schema can never
            // shift an existing user's id (audit-b10419b repair). Every
            // executing session registers its schema before its first
            // statement, and object-creating DDL registers the target schema
            // atomically, so the registry is always complete for visible
            // objects. A catalog pin older than a registration may not show
            // the newest user yet — consistent with transaction-pin
            // semantics everywhere else in the dictionary.
            for (name, user_id) in catalog.namespaces() {
                let user_id = user_id as i64;
                if table == VirtualTable::AllUsers {
                    rows.push(Row::new(vec![
                        Value::Varchar(name.clone()),
                        Value::Int64(user_id),
                        Value::Null,
                    ]));
                } else if name == session_schema {
                    // USER_USERS: the connected session user only.
                    rows.push(Row::new(vec![
                        Value::Varchar(name.clone()),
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
        }
        VirtualTable::UserObjects | VirtualTable::AllObjects => {
            let all = table == VirtualTable::AllObjects;
            // Oracle OBJECT_ID is unique database-wide, but storage counters
            // are per object type (and index ids are per table). The
            // dictionary therefore emits a tagged composite: type tag in the
            // high bits, scoped ids below. Encoding is deterministic and
            // stable across DDL — never renumbered, never invented.
            //   TABLE:    1<<48 | table_id
            //   INDEX:    2<<48 | table_id<<24 | index_id
            //   VIEW:     3<<48 | view_id
            //   SEQUENCE: 4<<48 | sequence_id
            let emit = |owner: &str,
                            name: &str,
                            object_id: i64,
                            object_type: &str,
                            rows: &mut Vec<Row>| {
                if !all && owner != session_schema {
                    return;
                }
                let mut values = Vec::new();
                if all {
                    values.push(Value::Varchar(owner.to_string()));
                }
                values.extend([
                    Value::Varchar(name.to_string()),
                    Value::Null,
                    Value::Int64(object_id),
                    Value::Null,
                    Value::Varchar(object_type.to_string()),
                    // CREATED/LAST_DDL_TIME/TIMESTAMP: the catalog does not
                    // yet persist DDL timestamps (catalog extension tracked
                    // in review/oracle/PROGRESS.md); NULL, never invented.
                    Value::Null,
                    Value::Null,
                    Value::Null,
                    // Objects present in the committed catalog are valid and
                    // non-temporary/non-generated by construction.
                    Value::Varchar("VALID".into()),
                    Value::Varchar("N".into()),
                    Value::Varchar("N".into()),
                    Value::Varchar("N".into()),
                ]);
                rows.push(Row::new(values));
            };
            for table_def in catalog.tables() {
                let table_id = i64::from(table_def.id);
                emit(
                    &table_def.schema,
                    &table_def.name,
                    (1i64 << 48) | table_id,
                    "TABLE",
                    &mut rows,
                );
                for index in &table_def.indexes {
                    emit(
                        &table_def.schema,
                        &index.name,
                        (2i64 << 48) | (table_id << 24) | i64::from(index.id),
                        "INDEX",
                        &mut rows,
                    );
                }
            }
            for view_def in catalog.views() {
                emit(
                    &view_def.schema,
                    &view_def.name,
                    (3i64 << 48) | i64::from(view_def.id),
                    "VIEW",
                    &mut rows,
                );
            }
            for seq in catalog.sequences_list() {
                emit(
                    &seq.schema,
                    &seq.name,
                    (4i64 << 48) | i64::from(seq.id),
                    "SEQUENCE",
                    &mut rows,
                );
            }
        }
        VirtualTable::UserSequences | VirtualTable::AllSequences => {
            let all = table == VirtualTable::AllSequences;
            for seq in catalog.sequences_list() {
                if !all && seq.schema != session_schema {
                    continue;
                }
                let mut values = Vec::new();
                if all {
                    values.push(Value::Varchar(seq.schema.clone()));
                }
                values.extend([
                    Value::Varchar(seq.name.clone()),
                    seq.min_value.map(Value::Int64).unwrap_or(Value::Null),
                    seq.max_value.map(Value::Int64).unwrap_or(Value::Null),
                    Value::Int64(seq.increment),
                    Value::Varchar(if seq.cycle { "Y" } else { "N" }.into()),
                    // ORDER_FLAG: no ordering-guarantee infrastructure — 'N'
                    // is the honest sequence behavior. CACHE_SIZE is 0: no
                    // caching layer exists.
                    Value::Varchar("N".into()),
                    Value::Int64(0),
                    // LAST_NUMBER is runtime sequence state, not catalog
                    // state; exposing it requires the sequence store and is
                    // tracked in review/oracle/PROGRESS.md.
                    Value::Null,
                ]);
                rows.push(Row::new(values));
            }
        }
        VirtualTable::UserIndColumns | VirtualTable::AllIndColumns => {
            let all = table == VirtualTable::AllIndColumns;
            for table_def in catalog.tables() {
                if !all && table_def.schema != session_schema {
                    continue;
                }
                for index in &table_def.indexes {
                    for (position, index_column) in index.columns.iter().enumerate() {
                        let Some(column) = table_def.columns.get(index_column.column_idx) else {
                            continue;
                        };
                        let data_len = match column.data_type {
                            DataType::Varchar { max_len: Some(len) } => i64::from(len),
                            DataType::Int64 => 19,
                            DataType::Timestamp { .. } => 11,
                            DataType::Bool => 1,
                            _ => 22,
                        };
                        let mut values = Vec::new();
                        if all {
                            values.push(Value::Varchar(table_def.schema.clone()));
                        }
                        values.push(Value::Varchar(index.name.clone()));
                        if all {
                            values.push(Value::Varchar(table_def.schema.clone()));
                        }
                        values.extend([
                            Value::Varchar(table_def.name.clone()),
                            Value::Varchar(column.name.clone()),
                            Value::Int64(position as i64 + 1),
                            Value::Int64(data_len),
                            Value::Int64(match column.data_type {
                                DataType::Varchar { .. } => data_len,
                                _ => 0,
                            }),
                            Value::Varchar(if index_column.desc { "DESC" } else { "ASC" }.into()),
                        ]);
                        rows.push(Row::new(values));
                    }
                }
            }
        }
        VirtualTable::UserConstraints | VirtualTable::AllConstraints => {
            // Constraint visibility is provenance-driven: only indexes that
            // back declared constraints appear here. A standalone CREATE
            // UNIQUE INDEX enforces uniqueness but is not a constraint —
            // Oracle-verified behavior (audit-b10419b repair: bare unique
            // indexes must not invent 'U' rows). Enforcement is total and
            // immediate — STATUS/DEFERRABLE/VALIDATED below are not
            // decorative, they are the engine's only behavior.
            let all = table == VirtualTable::AllConstraints;
            for table_def in catalog.tables() {
                if !all && table_def.schema != session_schema {
                    continue;
                }
                for index in &table_def.indexes {
                    let Some(provenance) = index.constraint else {
                        continue;
                    };
                    let constraint_type = match provenance {
                        crate::catalog::ConstraintProvenance::PrimaryKey => "P",
                        crate::catalog::ConstraintProvenance::Unique => "U",
                    };
                    let generated = if index.name.starts_with("SYS_C") {
                        "GENERATED NAME"
                    } else {
                        "USER NAME"
                    };
                    let mut values = Vec::new();
                    if all {
                        values.push(Value::Varchar(table_def.schema.clone()));
                    }
                    values.extend([
                        Value::Varchar(index.name.clone()),
                        Value::Varchar(constraint_type.into()),
                        Value::Varchar(table_def.name.clone()),
                        Value::Null,
                        Value::Null,
                        Value::Null,
                        Value::Null,
                        Value::Varchar("ENABLED".into()),
                        Value::Varchar("NOT DEFERRABLE".into()),
                        Value::Varchar("IMMEDIATE".into()),
                        Value::Varchar("VALIDATED".into()),
                        Value::Varchar(generated.into()),
                        Value::Varchar(index.name.clone()),
                    ]);
                    rows.push(Row::new(values));
                }
            }
        }
        VirtualTable::UserConsColumns | VirtualTable::AllConsColumns => {
            let all = table == VirtualTable::AllConsColumns;
            for table_def in catalog.tables() {
                if !all && table_def.schema != session_schema {
                    continue;
                }
                for index in &table_def.indexes {
                    if index.constraint.is_none() {
                        continue;
                    }
                    for (position, index_column) in index.columns.iter().enumerate() {
                        let Some(column) = table_def.columns.get(index_column.column_idx) else {
                            continue;
                        };
                        let mut values = Vec::new();
                        if all {
                            values.push(Value::Varchar(table_def.schema.clone()));
                        }
                        values.extend([
                            Value::Varchar(index.name.clone()),
                            Value::Varchar(table_def.name.clone()),
                            Value::Varchar(column.name.clone()),
                            Value::Int64(position as i64 + 1),
                        ]);
                        rows.push(Row::new(values));
                    }
                }
            }
        }
        VirtualTable::UserTabPartitions | VirtualTable::AllTabPartitions => {
            let all = table == VirtualTable::AllTabPartitions;
            for table_def in catalog.tables() {
                if table_def.partition.is_none() || (!all && table_def.schema != session_schema) {
                    continue;
                }
                for (position, part) in scan_partitions_visible(txn, catalog, table_def.id)?
                    .iter()
                    .enumerate()
                {
                    let mut values = Vec::new();
                    if all {
                        values.push(Value::Varchar(table_def.schema.clone()));
                    }
                    values.extend([
                        Value::Varchar(table_def.name.clone()),
                        Value::Varchar(part.name.clone()),
                        Value::Int64(position as i64 + 1),
                        Value::Varchar(timestamp_to_string(part.high_bound)),
                    ]);
                    rows.push(Row::new(values));
                }
            }
        }
    }
    Ok(rows)
}


/// One Oracle dictionary relation behind the framework trait. Scanning
/// delegates to the catalog-derived row production above; projections are
/// applied at output-row construction.
struct OracleRelation {
    table: VirtualTable,
}

impl SystemRelation for OracleRelation {
    fn columns(&self) -> Vec<ColumnMeta> {
        virtual_schema(self.table)
    }

    fn scan(
        &self,
        ctx: &ScanContext<'_>,
        projection: Option<&[usize]>,
    ) -> Result<RowStream, DbError> {
        let rows = scan_relation_rows(self.table, ctx.catalog, &ctx.session.schema, ctx.txn)?;
        let projected: Vec<Result<Row, DbError>> = rows
            .into_iter()
            .map(|row| {
                let values = crate::sysrel::project_row(row.values, projection);
                Ok(Row::new(values))
            })
            .collect();
        Ok(Box::new(projected.into_iter()))
    }
}

/// The Oracle system relation provider. Resolution rules (architecture
/// invariant 1, provider-owned):
/// - an unqualified dictionary name resolves through the PUBLIC synonym —
///   reaching this fallback at all means no user object shadowed it;
/// - SYS-qualified references resolve directly because SYS owns the
///   dictionary;
/// - any other explicit qualification does not resolve.
pub struct OracleSystemRelations;

pub static ORACLE_PROVIDER: OracleSystemRelations = OracleSystemRelations;

impl SystemRelationProvider for OracleSystemRelations {
    fn resolve(
        &self,
        parts: &[String],
        _session: &crate::config::SessionConfig,
    ) -> Option<ResolvedSystemRelation> {
        let name = match parts {
            [name] => name.clone(),
            [schema, name] if schema == "SYS" => name.clone(),
            _ => return None,
        };
        let table = virtual_table_for_name(&name)?;
        Some(ResolvedSystemRelation {
            relation: Arc::new(OracleRelation { table }),
            qualifier: name,
        })
    }
}
