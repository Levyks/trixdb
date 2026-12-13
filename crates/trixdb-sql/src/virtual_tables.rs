//! Oracle-compatible virtual catalog tables backed directly by catalog state.

use trixdb_core::{ColumnMeta, DataType, DbError, Row, Value};
use trixdb_storage::Transaction;

use crate::catalog::scan_partitions_visible;
use crate::datetime::timestamp_to_string;
use crate::values::type_name;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VirtualTable {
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
}

pub fn virtual_table_for_name(name: &str) -> Option<VirtualTable> {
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
        _ => None,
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

pub fn virtual_schema(table: VirtualTable) -> Vec<ColumnMeta> {
    match table {
        VirtualTable::Dual => vec![meta("X", varchar())],
        VirtualTable::UserTables => {
            vec![meta("TABLE_NAME", varchar()), meta("TABLE_TYPE", varchar())]
        }
        VirtualTable::AllTables => vec![
            meta("OWNER", varchar()),
            meta("TABLE_NAME", varchar()),
            meta("TABLE_TYPE", varchar()),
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
        ],
        VirtualTable::AllTabColumns => vec![
            meta("OWNER", varchar()),
            meta("TABLE_NAME", varchar()),
            meta("COLUMN_NAME", varchar()),
            meta("DATA_TYPE", varchar()),
            meta("DATA_LENGTH", int()),
            meta("NULLABLE", varchar()),
            meta("COLUMN_ID", int()),
        ],
        VirtualTable::UserIndexes => vec![
            meta("INDEX_NAME", varchar()),
            meta("TABLE_NAME", varchar()),
            meta("UNIQUENESS", varchar()),
        ],
        VirtualTable::AllIndexes => vec![
            meta("OWNER", varchar()),
            meta("INDEX_NAME", varchar()),
            meta("TABLE_NAME", varchar()),
            meta("UNIQUENESS", varchar()),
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
    }
}

pub fn scan_virtual_table(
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
                        DataType::Timestamp => 11,
                        DataType::Bool => 1,
                        _ => 22,
                    };
                    let nullable = if column.nullable { "Y" } else { "N" };
                    let mut values = Vec::new();
                    if all {
                        values.push(Value::Varchar(table_def.schema.clone()));
                    }
                    values.extend([
                        Value::Varchar(table_def.name.clone()),
                        Value::Varchar(column.name.clone()),
                        Value::Varchar(type_name(&column.data_type)),
                        Value::Int64(data_len),
                        Value::Varchar(nullable.into()),
                        Value::Int64(column_id),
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
                        DataType::Timestamp => 11,
                        DataType::Bool => 1,
                        _ => 22,
                    };
                    let nullable = if column.nullable { "Y" } else { "N" };
                    let mut values = Vec::new();
                    if all {
                        values.push(Value::Varchar(view_def.schema.clone()));
                    }
                    values.extend([
                        Value::Varchar(view_def.name.clone()),
                        Value::Varchar(column.name.clone()),
                        Value::Varchar(type_name(&column.data_type)),
                        Value::Int64(data_len),
                        Value::Varchar(nullable.into()),
                        Value::Int64(position as i64 + 1),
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
                    ]);
                    rows.push(Row::new(values));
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
