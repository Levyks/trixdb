//! MySQL information_schema provider â€” the architectural proof that the
//! system relation framework is genuinely reusable (architecture invariant
//! 5). Every row derives from the same canonical catalog the Oracle
//! dictionary reads; nothing MySQL-shaped is stored. This is a proof of
//! reusability, not the start of a MySQL compatibility program: column sets
//! are the load-bearing core of each relation, not the exhaustive MySQL
//! layout, and type-name mapping documents its approximations.
//!
//! Resolution rules (provider-owned, like Oracle's): information_schema
//! relations require explicit `information_schema` qualification â€” an
//! unqualified `TABLES` is a user table, never the dictionary. Matching is
//! on canonical resolution keys (both parts arrive uppercase-folded for
//! unquoted references, which is correct: MySQL information_schema name
//! matching is case-insensitive in practice).

use std::sync::Arc;

use trixdb_catalog::{
    BoundRequest, CatalogState, ConstraintProvenance, DeleteRule, ObjectClass, ObjectRef,
    RelationCursor, RelationHost, RelationRequest, TableDef, ViewDef, VirtualRelation,
};
use trixdb_core::collation::Pad;
use trixdb_core::{
    CharsetId, CollationId, ColumnMeta, DataType, DbError, IntervalUnit, PartitionBoundValue,
    PartitionBounds, PartitionKeyComponent, PartitionKeyFunction, PartitionMeta, PartitionMethod,
    PartitionSpec, Row, Value,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IsTable {
    Schemata,
    Tables,
    Columns,
    Statistics,
    TableConstraints,
    CheckConstraints,
    KeyColumnUsage,
    ReferentialConstraints,
    Views,
    Partitions,
    CharacterSets,
    Collations,
    Keywords,
    SessionVariables,
    GlobalVariables,
    SetupActors,
    SysVersion,
}

fn relation_for_name(name: &str) -> Option<IsTable> {
    match name {
        "SCHEMATA" => Some(IsTable::Schemata),
        "TABLES" => Some(IsTable::Tables),
        "COLUMNS" => Some(IsTable::Columns),
        "STATISTICS" => Some(IsTable::Statistics),
        "TABLE_CONSTRAINTS" => Some(IsTable::TableConstraints),
        "CHECK_CONSTRAINTS" => Some(IsTable::CheckConstraints),
        "KEY_COLUMN_USAGE" => Some(IsTable::KeyColumnUsage),
        "REFERENTIAL_CONSTRAINTS" => Some(IsTable::ReferentialConstraints),
        "VIEWS" => Some(IsTable::Views),
        "PARTITIONS" => Some(IsTable::Partitions),
        "CHARACTER_SETS" => Some(IsTable::CharacterSets),
        "COLLATIONS" => Some(IsTable::Collations),
        "KEYWORDS" => Some(IsTable::Keywords),
        "SESSION_VARIABLES" => Some(IsTable::SessionVariables),
        "GLOBAL_VARIABLES" => Some(IsTable::GlobalVariables),
        "SETUP_ACTORS" => Some(IsTable::SetupActors),
        "VERSION" => Some(IsTable::SysVersion),
        _ => None,
    }
}

fn varchar() -> DataType {
    DataType::Collated {
        max_len: None,
        collation: CollationId::UTF8MB3_GENERAL_CI,
    }
}

fn int() -> DataType {
    DataType::Int64
}

fn meta(name: &str, data_type: DataType) -> ColumnMeta {
    // information_schema column names are canonically uppercase in MySQL
    // result metadata regardless of how the query spelled them.
    ColumnMeta::new(name, data_type, false)
}

fn nullable(name: &str, data_type: DataType) -> ColumnMeta {
    ColumnMeta::new(name, data_type, true)
}

fn schema(table: IsTable) -> Vec<ColumnMeta> {
    match table {
        IsTable::Schemata => vec![
            meta("CATALOG_NAME", varchar()),
            meta("SCHEMA_NAME", varchar()),
            meta("DEFAULT_CHARACTER_SET_NAME", varchar()),
            meta("DEFAULT_COLLATION_NAME", varchar()),
            nullable("SQL_PATH", varchar()),
        ],
        IsTable::Tables => vec![
            meta("TABLE_CATALOG", varchar()),
            meta("TABLE_SCHEMA", varchar()),
            meta("TABLE_NAME", varchar()),
            meta("TABLE_TYPE", varchar()),
            nullable("ENGINE", varchar()),
            nullable("TABLE_ROWS", int()),
            meta("CREATE_TIME", DataType::timestamp()),
            meta("TABLE_COMMENT", varchar()),
        ],
        IsTable::Columns => vec![
            meta("TABLE_CATALOG", varchar()),
            meta("TABLE_SCHEMA", varchar()),
            meta("TABLE_NAME", varchar()),
            nullable("COLUMN_NAME", varchar()),
            meta("ORDINAL_POSITION", int()),
            nullable("COLUMN_DEFAULT", varchar()),
            meta("IS_NULLABLE", varchar()),
            nullable("DATA_TYPE", varchar()),
            nullable("CHARACTER_MAXIMUM_LENGTH", int()),
            nullable("CHARACTER_OCTET_LENGTH", int()),
            nullable("NUMERIC_PRECISION", int()),
            nullable("NUMERIC_SCALE", int()),
            nullable("DATETIME_PRECISION", int()),
            nullable("CHARACTER_SET_NAME", varchar()),
            nullable("COLLATION_NAME", varchar()),
            meta("COLUMN_TYPE", varchar()),
            meta("COLUMN_KEY", varchar()),
            meta("EXTRA", varchar()),
            meta("COLUMN_COMMENT", varchar()),
            meta("GENERATION_EXPRESSION", varchar()),
            nullable("SRS_ID", int()),
        ],
        IsTable::Statistics => vec![
            meta("TABLE_CATALOG", varchar()),
            meta("TABLE_SCHEMA", varchar()),
            meta("TABLE_NAME", varchar()),
            meta("NON_UNIQUE", int()),
            meta("INDEX_SCHEMA", varchar()),
            nullable("INDEX_NAME", varchar()),
            meta("SEQ_IN_INDEX", int()),
            nullable("COLUMN_NAME", varchar()),
            nullable("COLLATION", varchar()),
            nullable("CARDINALITY", int()),
            nullable("SUB_PART", int()),
            nullable("PACKED", varchar()),
            meta("NULLABLE", varchar()),
            meta("INDEX_TYPE", varchar()),
            meta("COMMENT", varchar()),
            meta("INDEX_COMMENT", varchar()),
            meta("IS_VISIBLE", varchar()),
            nullable("EXPRESSION", varchar()),
        ],
        IsTable::TableConstraints => vec![
            meta("CONSTRAINT_CATALOG", varchar()),
            meta("CONSTRAINT_SCHEMA", varchar()),
            nullable("CONSTRAINT_NAME", varchar()),
            meta("TABLE_SCHEMA", varchar()),
            meta("TABLE_NAME", varchar()),
            meta("CONSTRAINT_TYPE", varchar()),
            meta("ENFORCED", varchar()),
        ],
        IsTable::CheckConstraints => vec![
            meta("CONSTRAINT_CATALOG", varchar()),
            meta("CONSTRAINT_SCHEMA", varchar()),
            meta("CONSTRAINT_NAME", varchar()),
            meta("CHECK_CLAUSE", varchar()),
        ],
        IsTable::ReferentialConstraints => vec![
            meta("CONSTRAINT_CATALOG", varchar()),
            meta("CONSTRAINT_SCHEMA", varchar()),
            meta("CONSTRAINT_NAME", varchar()),
            meta("UNIQUE_CONSTRAINT_CATALOG", varchar()),
            meta("UNIQUE_CONSTRAINT_SCHEMA", varchar()),
            nullable("UNIQUE_CONSTRAINT_NAME", varchar()),
            meta("MATCH_OPTION", varchar()),
            meta("UPDATE_RULE", varchar()),
            meta("DELETE_RULE", varchar()),
            meta("TABLE_NAME", varchar()),
            meta("REFERENCED_TABLE_NAME", varchar()),
        ],
        IsTable::KeyColumnUsage => vec![
            meta("CONSTRAINT_CATALOG", varchar()),
            meta("CONSTRAINT_SCHEMA", varchar()),
            nullable("CONSTRAINT_NAME", varchar()),
            meta("TABLE_CATALOG", varchar()),
            meta("TABLE_SCHEMA", varchar()),
            meta("TABLE_NAME", varchar()),
            nullable("COLUMN_NAME", varchar()),
            meta("ORDINAL_POSITION", int()),
            nullable("POSITION_IN_UNIQUE_CONSTRAINT", int()),
            nullable("REFERENCED_TABLE_SCHEMA", varchar()),
            nullable("REFERENCED_TABLE_NAME", varchar()),
            nullable("REFERENCED_COLUMN_NAME", varchar()),
        ],
        IsTable::Views => vec![
            meta("TABLE_CATALOG", varchar()),
            meta("TABLE_SCHEMA", varchar()),
            meta("TABLE_NAME", varchar()),
            nullable("VIEW_DEFINITION", varchar()),
            nullable("CHECK_OPTION", varchar()),
            nullable("IS_UPDATABLE", varchar()),
        ],
        IsTable::Partitions => vec![
            meta("TABLE_CATALOG", varchar()),
            meta("TABLE_SCHEMA", varchar()),
            meta("TABLE_NAME", varchar()),
            nullable("PARTITION_NAME", varchar()),
            nullable("PARTITION_ORDINAL_POSITION", int()),
            nullable("PARTITION_METHOD", varchar()),
            nullable("PARTITION_EXPRESSION", varchar()),
            nullable("PARTITION_DESCRIPTION", varchar()),
        ],
        IsTable::Keywords => vec![meta("WORD", varchar()), meta("RESERVED", int())],
        IsTable::CharacterSets => vec![
            meta("CHARACTER_SET_NAME", varchar()),
            meta("DEFAULT_COLLATE_NAME", varchar()),
            meta("DESCRIPTION", varchar()),
            meta("MAXLEN", int()),
        ],
        IsTable::Collations => vec![
            meta("COLLATION_NAME", varchar()),
            meta("CHARACTER_SET_NAME", varchar()),
            meta("ID", int()),
            meta("IS_DEFAULT", varchar()),
            meta("IS_COMPILED", varchar()),
            meta("SORTLEN", int()),
            meta("PAD_ATTRIBUTE", varchar()),
        ],
        IsTable::SessionVariables | IsTable::GlobalVariables => vec![
            meta("VARIABLE_NAME", varchar()),
            nullable("VARIABLE_VALUE", varchar()),
        ],
        IsTable::SetupActors => vec![
            meta("HOST", varchar()),
            meta("USER", varchar()),
            meta("ROLE", varchar()),
            meta("ENABLED", varchar()),
            meta("HISTORY", varchar()),
        ],
        IsTable::SysVersion => vec![
            meta("sys_version", varchar()),
            meta("mysql_version", varchar()),
        ],
    }
}

/// Canonical-type to MySQL type-name mapping.
fn mysql_type_name(data_type: &DataType) -> &'static str {
    match data_type {
        DataType::Int64 => "bigint",
        DataType::Float64 => "double",
        DataType::Float32 => "float",
        DataType::Decimal { .. } | DataType::BinaryDecimal { .. } => "decimal",
        DataType::Varchar { .. } | DataType::RowId { .. } => "varchar",
        // The Oracle character types under their nearest MySQL names.
        DataType::Text(text) => match text.kind {
            trixdb_core::TextKind::Char | trixdb_core::TextKind::Nchar => "char",
            trixdb_core::TextKind::Long | trixdb_core::TextKind::Nclob => "longtext",
            _ => "varchar",
        },
        // Canonical Timestamp covers MySQL DATETIME(fsp) exactly; Oracle
        // DATE has no MySQL analogue and renders as its closest cousin
        // under cross-dialect inspection â€” never the reverse mapping.
        DataType::Timestamp { .. } | DataType::Date => "datetime",
        DataType::TimestampTz { .. } => "timestamp",
        DataType::Time { .. } => "time",
        // MySQL has no interval columns; a cross-dialect view shows text.
        DataType::IntervalYm { .. } | DataType::IntervalDs { .. } => "varchar",
        DataType::DateOnly => "date",
        DataType::Bytes | DataType::Raw { .. } => "varbinary",
        DataType::Blob | DataType::LongRaw => "longblob",
        DataType::Bool => "tinyint",
        DataType::Json => "json",
        DataType::Uuid => "uuid",
        DataType::Unsigned { bits } => match bits {
            8 => "tinyint",
            16 => "smallint",
            24 => "mediumint",
            32 => "int",
            _ => "bigint",
        },
        DataType::Enum { .. } => "enum",
        DataType::Set { .. } => "set",
        DataType::Collated { .. } => "varchar",
        DataType::Year => "year",
        DataType::Bit { .. } => "bit",
        DataType::Geometry { shape, .. } => shape.name(),
        DataType::TimestampLtz { .. } => "timestamp",
    }
}

/// Precision and scale of a MySQL `DECIMAL` that holds every integer an Oracle
/// `NUMBER` declared this way holds, with as many fraction digits as fit. An
/// unrestricted `NUMBER` has 38 digits with the point anywhere, which no
/// `DECIMAL` covers; 38 integer digits leave 27 of the 65 for the fraction.
fn decimal_digits(precision: Option<u8>, scale: Option<i8>) -> (i64, i64) {
    match (precision.map(i64::from), scale.map(i64::from)) {
        (None, _) => (65, 27),
        // Digits left of the point are rounded away but still counted.
        (Some(precision), Some(scale)) if scale < 0 => (precision - scale, 0),
        (Some(precision), scale) => {
            let scale = scale.unwrap_or(0);
            (precision.max(scale), scale)
        }
    }
}

/// `COLUMN_TYPE`: the declared MySQL type, else the closest to the canonical one.
fn column_type_of(column: &trixdb_catalog::ColumnDef) -> String {
    if column.declared.is_empty() {
        mysql_column_type(&column.data_type)
    } else {
        column.declared.clone()
    }
}

/// `DATA_TYPE`: the declared type without width, modifiers or members.
fn data_type_of(column: &trixdb_catalog::ColumnDef) -> String {
    if column.declared.is_empty() {
        return mysql_type_name(&column.data_type).to_string();
    }
    let base = column.declared.split(['(', ' ']).next().unwrap_or_default();
    base.to_string()
}

fn mysql_column_type(data_type: &DataType) -> String {
    match data_type {
        DataType::Unsigned { .. } => format!("{} unsigned", mysql_type_name(data_type)),
        DataType::Enum { members } => format!(
            "enum({})",
            members
                .iter()
                .map(|member| format!("'{}'", member.replace('\'', "''")))
                .collect::<Vec<_>>()
                .join(",")
        ),
        DataType::Varchar {
            max_len: Some(DataType::CLOB_LENGTH),
        } => "longtext".to_string(),
        DataType::Bit { bits } => format!("bit({bits})"),
        DataType::Collated { max_len: None, .. } => "longtext".to_string(),
        DataType::Varchar { max_len: Some(len) }
        | DataType::Collated {
            max_len: Some(len), ..
        } => format!("varchar({len})"),
        DataType::Varchar { max_len: None } => "varchar(65535)".to_string(),
        DataType::Decimal { precision, scale } => {
            let (precision, scale) = decimal_digits(*precision, *scale);
            format!("decimal({precision},{scale})")
        }
        DataType::Timestamp { precision } if *precision > 0 => format!("datetime({precision})"),
        DataType::TimestampTz { precision } if *precision > 0 => {
            format!("timestamp({precision})")
        }
        DataType::Time { precision } if *precision > 0 => format!("time({precision})"),
        DataType::Bytes => "varbinary(65535)".to_string(),
        other => mysql_type_name(other).to_string(),
    }
}

/// How a database name is shown to MySQL clients: resolution keys are
/// upper-case folded, so names read back in lower case.
fn shown(schema: &str) -> String {
    schema.to_lowercase()
}

fn v(text: impl Into<String>) -> Value {
    Value::Varchar(text.into())
}

fn can_see(host: &dyn RelationHost, class: ObjectClass, id: u32, owner: &str, name: &str) -> bool {
    owner == host.user()
        || host.sees(&ObjectRef {
            class,
            id,
            owner: owner.to_string(),
            name: name.to_string(),
        })
}

fn visible_tables(catalog: &CatalogState, host: &dyn RelationHost) -> Vec<Arc<TableDef>> {
    catalog
        .tables()
        .filter(|t| {
            !catalog.is_session_temporary(t.id)
                && can_see(host, ObjectClass::Table, t.id, &t.schema, &t.name)
        })
        .cloned()
        .collect()
}

fn visible_views(catalog: &CatalogState, host: &dyn RelationHost) -> Vec<Arc<ViewDef>> {
    catalog
        .views()
        .filter(|v| can_see(host, ObjectClass::View, v.id, &v.schema, &v.name))
        .cloned()
        .collect()
}

fn backtick(text: &str) -> String {
    format!("`{}`", text.replace('`', "``"))
}

/// MySQL does not quote simple column or partition names inside the partition
/// clause of SHOW CREATE TABLE, even though table-body names are backticked.
fn bare_identifier(text: &str) -> String {
    let simple = !text.is_empty()
        && !text.as_bytes()[0].is_ascii_digit()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$'));
    if simple {
        text.to_string()
    } else {
        backtick(text)
    }
}

fn implicit_partition_key(catalog: &CatalogState, table: &TableDef) -> bool {
    catalog.table_extras(table.id).is_some_and(|extras| {
        extras
            .options
            .get("MYSQL_IMPLICIT_PARTITION_KEY")
            .is_some_and(|value| value == "YES")
    })
}

fn partition_expression(
    table: &TableDef,
    spec: &PartitionSpec,
    information_schema: bool,
    implicit_key: bool,
) -> Option<String> {
    if let PartitionSpec::Interval { column_idx, .. } = spec {
        let column = table.columns[*column_idx].display_spelling();
        return Some(if information_schema {
            backtick(column)
        } else {
            bare_identifier(column)
        });
    }
    let PartitionSpec::Fixed { method, key, .. } = spec else {
        return None;
    };
    if method.is_key() && implicit_key {
        return None;
    }
    let column = |component: &PartitionKeyComponent| {
        let spelling = table.columns[component.column_idx].display_spelling();
        if information_schema {
            backtick(spelling)
        } else {
            bare_identifier(spelling)
        }
    };
    if method.is_columns() || method.is_key() {
        return Some(key.iter().map(column).collect::<Vec<_>>().join(","));
    }
    let [component] = key.as_slice() else {
        return Some(key.iter().map(column).collect::<Vec<_>>().join(","));
    };
    let column = column(component);
    if component.function == PartitionKeyFunction::None {
        return Some(column);
    }
    let function = component.function.mysql_name();
    let function = if information_schema {
        function.to_string()
    } else {
        function.to_ascii_uppercase()
    };
    Some(format!("{function}({column})"))
}

fn quoted_string(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

fn partition_value_text(value: &Value, column: Option<&trixdb_catalog::ColumnDef>) -> String {
    match value {
        Value::Null => "NULL".into(),
        Value::Bool(value) => {
            if *value {
                "TRUE".into()
            } else {
                "FALSE".into()
            }
        }
        Value::Int64(value) => value.to_string(),
        Value::Float64(value) => value.to_string(),
        Value::Decimal(value) => value.normalize().to_string(),
        Value::Varchar(text) => quoted_string(text),
        Value::Timestamp(micros) => {
            let date_only = matches!(
                column.map(|column| &column.data_type),
                Some(DataType::DateOnly)
            );
            let mut text = if date_only {
                trixdb_core::datetime::date_to_string(*micros)
            } else {
                trixdb_core::datetime::timestamp_to_string(*micros)
            };
            if let Some(prefix) = text.strip_suffix(".000000") {
                text = prefix.to_string();
            }
            quoted_string(&text)
        }
        Value::Bytes(bytes) => {
            let mut hex = String::with_capacity(bytes.len() * 2);
            for byte in bytes {
                hex.push_str(&format!("{byte:02X}"));
            }
            format!("X'{hex}'")
        }
        Value::Uuid(bytes) => quoted_string(&trixdb_core::Uuid::from_bytes(*bytes).to_string()),
        Value::TimestampTz { .. }
        | Value::Time(_)
        | Value::IntervalYm(_)
        | Value::IntervalDs(_) => format!("{value:?}"),
    }
}

fn key_column<'a>(
    table: &'a TableDef,
    key: &[PartitionKeyComponent],
    index: usize,
) -> Option<&'a trixdb_catalog::ColumnDef> {
    key.get(index)
        .and_then(|component| table.columns.get(component.column_idx))
}

fn range_text(
    table: &TableDef,
    key: &[PartitionKeyComponent],
    bounds: &[PartitionBoundValue],
) -> String {
    bounds
        .iter()
        .enumerate()
        .map(|(index, bound)| match bound {
            PartitionBoundValue::MaxValue => "MAXVALUE".into(),
            PartitionBoundValue::Value(value) => {
                partition_value_text(value, key_column(table, key, index))
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}

fn list_tuple_text(table: &TableDef, key: &[PartitionKeyComponent], tuple: &[Value]) -> String {
    let values = tuple
        .iter()
        .enumerate()
        .map(|(index, value)| partition_value_text(value, key_column(table, key, index)))
        .collect::<Vec<_>>()
        .join(",");
    if tuple.len() == 1 {
        values
    } else {
        format!("({values})")
    }
}

fn interval_unit_name(unit: IntervalUnit) -> &'static str {
    match unit {
        IntervalUnit::Hour => "HOUR",
        IntervalUnit::Day => "DAY",
        IntervalUnit::Month => "MONTH",
        IntervalUnit::Year => "YEAR",
    }
}

fn partition_description(
    table: &TableDef,
    spec: &PartitionSpec,
    partition: &PartitionMeta,
) -> Value {
    if let PartitionSpec::Interval { column_idx, .. } = spec {
        return partition
            .timestamp_bounds()
            .map_or(Value::Null, |(_, high)| {
                let column = table.columns.get(*column_idx);
                if column.is_some_and(|column| column.data_type == DataType::Uuid) {
                    return match trixdb_core::uuid_v7::boundary(high, false) {
                        Ok(bytes) => v(partition_value_text(&Value::Uuid(bytes), column)),
                        Err(_) => v("MAXVALUE"),
                    };
                }
                v(partition_value_text(&Value::Timestamp(high), column))
            });
    }
    let PartitionSpec::Fixed { method, key, .. } = spec else {
        return Value::Null;
    };
    match (&method, &partition.bounds) {
        (
            PartitionMethod::Range | PartitionMethod::RangeColumns,
            PartitionBounds::RangeUpper(bounds),
        ) => v(range_text(table, key, bounds)),
        (
            PartitionMethod::List | PartitionMethod::ListColumns,
            PartitionBounds::List { values, default },
        ) => {
            if *default {
                Value::Null
            } else {
                v(values
                    .iter()
                    .map(|tuple| list_tuple_text(table, key, tuple))
                    .collect::<Vec<_>>()
                    .join(","))
            }
        }
        _ => Value::Null,
    }
}

fn partition_metadata_rows(
    tables: &[Arc<TableDef>],
    catalog: &CatalogState,
    host: &dyn RelationHost,
) -> Result<Vec<Row>, DbError> {
    let mut rows = Vec::new();
    for table in tables {
        let base = || {
            vec![
                v("def"),
                v(shown(&table.schema)),
                v(table.display_spelling()),
            ]
        };
        let Some(spec) = &table.partition else {
            let mut row = base();
            row.extend(std::iter::repeat_n(Value::Null, 5));
            rows.push(Row::new(row));
            continue;
        };
        let method_name = spec.method().map_or("RANGE COLUMNS", PartitionMethod::name);
        let expression =
            partition_expression(table, spec, true, implicit_partition_key(catalog, table))
                .map(v)
                .unwrap_or(Value::Null);
        for (position, partition) in host.partitions(table.id)?.into_iter().enumerate() {
            rows.push(Row::new(vec![
                v("def"),
                v(shown(&table.schema)),
                v(table.display_spelling()),
                v(partition.name.clone()),
                Value::Int64(if spec.is_interval() {
                    position as i64 + 1
                } else {
                    i64::from(partition.ordinal) + 1
                }),
                v(method_name),
                expression.clone(),
                partition_description(table, spec, &partition),
            ]));
        }
    }
    Ok(rows)
}

/// Render the fixed partitioning clause in the form SHOW CREATE TABLE uses:
/// after the table options, inside MySQL's 5.1 version guard.
fn partition_show_clause(
    table: &TableDef,
    spec: &PartitionSpec,
    partitions: &[PartitionMeta],
    implicit_key: bool,
) -> Option<String> {
    if let PartitionSpec::Interval {
        column_idx,
        interval_unit,
        interval_count,
        retention,
        transition_bound,
    } = spec
    {
        // Explicit Oracle anchors cannot be represented by this MySQL extension.
        if transition_bound.is_some() {
            return None;
        }
        let column = bare_identifier(table.columns[*column_idx].display_spelling());
        let mut clause = format!(
            "\nPARTITION BY RANGE COLUMNS ({column}) INTERVAL {interval_count} {}",
            interval_unit_name(*interval_unit)
        );
        if let Some((unit, count)) = retention {
            clause.push_str(&format!(" RETENTION {count} {}", interval_unit_name(*unit)));
        }
        return Some(clause);
    }
    let PartitionSpec::Fixed {
        method,
        key,
        partition_count,
        ..
    } = spec
    else {
        return None;
    };
    let expression = partition_expression(table, spec, false, implicit_key);
    let method_text = match expression {
        Some(expression) if method.is_columns() => {
            format!("{}({expression})", method.name())
        }
        Some(expression) => format!("{} ({expression})", method.name()),
        None if method.is_key() => format!("{} ()", method.name()),
        None => return None,
    };
    let mut text = format!("\n/*!50100 PARTITION BY {method_text}");
    if method.is_hash() {
        let generated_names = partitions
            .iter()
            .all(|partition| partition.name == format!("p{}", partition.ordinal));
        if generated_names {
            if *partition_count > 1 {
                text.push_str(&format!("\nPARTITIONS {partition_count}"));
            }
        } else {
            let definitions = partitions
                .iter()
                .map(|partition| {
                    format!(
                        "PARTITION {} ENGINE = InnoDB",
                        bare_identifier(&partition.name)
                    )
                })
                .collect::<Vec<_>>()
                .join(",\n ");
            text.push_str(&format!("\n({definitions})"));
        }
    } else {
        let definitions = partitions
            .iter()
            .map(|partition| {
                let values = match (method, &partition.bounds) {
                    (
                        PartitionMethod::Range | PartitionMethod::RangeColumns,
                        PartitionBounds::RangeUpper(bounds),
                    ) => format!("VALUES LESS THAN ({})", range_text(table, key, bounds)),
                    (
                        PartitionMethod::List | PartitionMethod::ListColumns,
                        PartitionBounds::List { values, default },
                    ) => {
                        if *default {
                            // MySQL list partitioning has no DEFAULT list. This
                            // spelling is unreachable for a MySQL-created table;
                            // it is only a readable fallback for shared catalogs.
                            "VALUES IN (NULL)".to_string()
                        } else {
                            let values = values
                                .iter()
                                .map(|tuple| list_tuple_text(table, key, tuple))
                                .collect::<Vec<_>>()
                                .join(",");
                            format!("VALUES IN ({values})")
                        }
                    }
                    _ => return String::new(),
                };
                format!(
                    "PARTITION {} {values} ENGINE = InnoDB",
                    bare_identifier(&partition.name)
                )
            })
            .collect::<Vec<_>>()
            .join(",\n ");
        text.push_str(&format!("\n({definitions})"));
    }
    text.push_str(" */");
    Some(text)
}

fn visible_schemas(
    catalog: &CatalogState,
    host: &dyn RelationHost,
    session_schema: &str,
) -> Vec<String> {
    let mut schemas: Vec<String> = Vec::new();
    for table in catalog.tables() {
        if catalog.is_session_temporary(table.id) {
            continue;
        }
        if can_see(
            host,
            ObjectClass::Table,
            table.id,
            &table.schema,
            &table.name,
        ) && !schemas.contains(&table.schema)
        {
            schemas.push(table.schema.clone());
        }
    }
    for view in catalog.views() {
        if can_see(host, ObjectClass::View, view.id, &view.schema, &view.name)
            && !schemas.contains(&view.schema)
        {
            schemas.push(view.schema.clone());
        }
    }
    if !schemas.iter().any(|s| s == session_schema) {
        schemas.push(session_schema.to_string());
    }
    schemas.sort();
    schemas
}

/// MySQL exposes literal defaults as values, without SQL string delimiters.
fn column_default(column: &trixdb_catalog::ColumnDef, auto_increment: bool) -> Value {
    if auto_increment {
        return Value::Null;
    }
    let Some(sql) = column.default_sql.as_deref() else {
        return Value::Null;
    };
    if sql.eq_ignore_ascii_case("NULL") {
        return Value::Null;
    }
    if sql.starts_with("'") {
        let dialect = sqlparser::dialect::MySqlDialect {};
        if let Ok(mut parser) = sqlparser::parser::Parser::new(&dialect).try_with_sql(sql) {
            if let Ok(sqlparser::ast::Expr::Value(value)) = parser.parse_expr() {
                if let Some(text) = value.value.into_string() {
                    return v(text);
                }
            }
        }
    }
    v(sql)
}

fn build_column_row(
    schema_name: &str,
    object_spelling: &str,
    column: &trixdb_catalog::ColumnDef,
    ordinal: i64,
    key: &str,
    auto_increment: bool,
    details: Option<(&str, Option<&trixdb_catalog::ColumnExtras>)>,
) -> Row {
    // A declared type says its own digits; another dialect's column shows those
    // of the type it is displayed as.
    let [
        _,
        length,
        octets,
        precision,
        scale,
        temporal,
        _charset,
        _collation,
        _declared,
    ] = if column.declared.is_empty() {
        let mut shown = column.clone();
        shown.declared = mysql_column_type(&column.data_type);
        crate::dialect::mysql::stored::dictionary::type_columns(&shown)
    } else {
        crate::dialect::mysql::stored::dictionary::type_columns(column)
    };
    let (character_set, collation) = match &column.data_type {
        DataType::Collated { collation, .. } => {
            (v(collation.charset().name()), v(collation.name()))
        }
        _ => (Value::Null, Value::Null),
    };
    let (comment, extras) = details.unwrap_or(("", None));
    let generated = extras.and_then(|extra| extra.generated_expr_sql.as_deref());
    let mut extra = Vec::new();
    if auto_increment {
        extra.push("auto_increment".to_string());
    }
    if column.invisible {
        extra.push("INVISIBLE".to_string());
    }
    if generated.is_some() {
        extra.push(
            if extras.is_some_and(|extra| extra.stored) {
                "STORED GENERATED"
            } else {
                "VIRTUAL GENERATED"
            }
            .to_string(),
        );
    } else {
        if column
            .default_sql
            .as_deref()
            .is_some_and(|sql| sql.to_ascii_uppercase().starts_with("CURRENT_TIMESTAMP"))
        {
            extra.push("DEFAULT_GENERATED".to_string());
        }
        if extras.is_some_and(|extra| extra.on_update_now) {
            let precision = match column.data_type {
                DataType::Timestamp { precision } | DataType::TimestampTz { precision }
                    if precision > 0 =>
                {
                    format!("({precision})")
                }
                _ => String::new(),
            };
            extra.push(format!("on update CURRENT_TIMESTAMP{precision}"));
        }
    }
    let srid = match column.data_type {
        DataType::Geometry {
            srid: Some(srid), ..
        } => Value::Int64(i64::from(srid)),
        _ => Value::Null,
    };
    Row::new(vec![
        v("def"),
        v(shown(schema_name)),
        v(object_spelling),
        v(column.display_spelling()),
        Value::Int64(ordinal),
        column_default(column, auto_increment),
        v(if column.nullable { "YES" } else { "NO" }),
        v(data_type_of(column)),
        length,
        octets,
        precision,
        scale,
        temporal,
        character_set,
        collation,
        v(column_type_of(column)),
        v(key),
        v(extra.join(" ")),
        v(comment),
        v(generated.unwrap_or("")),
        srid,
    ])
}

// MySQL always reports the primary index as PRIMARY, even when the
// declaration supplied a constraint symbol.
fn constraint_index_name(index: &trixdb_catalog::IndexDef) -> String {
    if index.is_primary_alias() {
        "PRIMARY".to_string()
    } else if index.spelling.is_empty() {
        index.name.clone()
    } else {
        index.spelling.clone()
    }
}

/// The parent key begins with the referenced columns in declaration order.
/// Prefer a unique key when several indexes cover the same prefix.
fn referenced_index<'a>(
    table: &'a TableDef,
    fk: &trixdb_catalog::ForeignKeyDef,
) -> Option<&'a trixdb_catalog::IndexDef> {
    let mut candidates = table
        .indexes
        .iter()
        .filter(|index| index.starts_with(&fk.parent_columns));
    let first = candidates.next()?;
    if first.unique {
        return Some(first);
    }
    Some(candidates.find(|index| index.unique).unwrap_or(first))
}

struct MysqlCursor {
    table: IsTable,
    tables: Vec<Arc<TableDef>>,
    views: Vec<Arc<ViewDef>>,
    static_rows: std::vec::IntoIter<Row>,
    phase: u8,
    idx: usize,
    sub_idx: usize,
    sub_sub_idx: usize,
    ordinal: i64,
    row_counts: std::collections::BTreeMap<u32, Value>,
    request: BoundRequest,
}

impl MysqlCursor {
    fn open(
        table: IsTable,
        catalog: &CatalogState,
        host: &dyn RelationHost,
        request: BoundRequest,
    ) -> Result<Self, DbError> {
        if request.explain_only() {
            return Ok(Self::empty(table, request));
        }

        let mut tables = Vec::new();
        let mut views = Vec::new();
        let mut static_rows = Vec::new();

        match table {
            IsTable::Schemata => {
                for schema_name in visible_schemas(catalog, host, host.current_schema()) {
                    static_rows.push(Row::new(vec![
                        v("def"),
                        v(shown(&schema_name)),
                        v("utf8mb4"),
                        v("utf8mb4_0900_ai_ci"),
                        Value::Null,
                    ]));
                }
            }
            IsTable::Tables | IsTable::Columns => {
                tables = visible_tables(catalog, host);
                views = visible_views(catalog, host);
                if table == IsTable::Tables && request.admits("TABLE_SCHEMA", "information_schema")
                {
                    for &name in crate::dialect::mysql::relations::VIRTUAL_RELATIONS {
                        if relation_for_name(name).is_some() {
                            static_rows.push(Row::new(vec![
                                v("def"),
                                v("information_schema"),
                                v(name.to_ascii_uppercase()),
                                v("SYSTEM VIEW"),
                                Value::Null,
                                Value::Null,
                                Value::Null,
                                v("SYSTEM VIEW"),
                            ]));
                        }
                    }
                }
            }
            IsTable::Statistics
            | IsTable::TableConstraints
            | IsTable::CheckConstraints
            | IsTable::KeyColumnUsage
            | IsTable::ReferentialConstraints
            | IsTable::Partitions => {
                tables = visible_tables(catalog, host);
            }
            IsTable::Views => {
                views = visible_views(catalog, host);
            }
            IsTable::Keywords => {
                static_rows = crate::dialect::mysql::keywords::KEYWORDS
                    .iter()
                    .map(|&(word, reserved)| {
                        Row::new(vec![v(word), Value::Int64(i64::from(reserved))])
                    })
                    .collect();
            }
            IsTable::CharacterSets => {
                static_rows = CharsetId::all()
                    .filter(|charset| charset.is_supported())
                    .map(|charset| {
                        Row::new(vec![
                            v(charset.name()),
                            v(charset.default_collation().name()),
                            v(charset.description()),
                            Value::Int64(i64::from(charset.max_bytes())),
                        ])
                    })
                    .collect();
            }
            IsTable::Collations => {
                static_rows = CollationId::all()
                    .filter(|collation| collation.is_supported())
                    .map(|collation| {
                        Row::new(vec![
                            v(collation.name()),
                            v(collation.charset().name()),
                            Value::Int64(i64::from(collation.id())),
                            v(if collation.is_default() { "Yes" } else { "" }),
                            v("Yes"),
                            Value::Int64(i64::from(collation.sort_length())),
                            v(match collation.pad() {
                                Pad::Space => "PAD SPACE",
                                Pad::None => "NO PAD",
                            }),
                        ])
                    })
                    .collect();
            }
            IsTable::SessionVariables | IsTable::GlobalVariables => {
                static_rows = host
                    .system_variables(table == IsTable::GlobalVariables)
                    .into_iter()
                    .map(|(name, value)| Row::new(vec![v(name), v(value)]))
                    .collect();
            }
            IsTable::SetupActors => {
                static_rows = vec![Row::new(vec![v("%"), v("%"), v("%"), v("YES"), v("YES")])];
            }
            IsTable::SysVersion => {
                static_rows = vec![Row::new(vec![
                    v("2.1.3"),
                    v(trixdb_compiler_port::policy::MYSQL_SERVER_VERSION),
                ])];
            }
        }

        // Schemas the selection cannot accept are dropped before their rows
        // are built.
        tables.retain(|t| request.admits("TABLE_SCHEMA", &shown(&t.schema)));
        views.retain(|v| request.admits("TABLE_SCHEMA", &shown(&v.schema)));
        if table == IsTable::Partitions {
            static_rows = partition_metadata_rows(&tables, catalog, host)?;
        }
        let mut row_counts = std::collections::BTreeMap::new();
        if table == IsTable::Tables {
            for table in &tables {
                if !request.needs("TABLE_ROWS") {
                    continue;
                }
                if let Some(count) = host.table_row_count(table)? {
                    row_counts.insert(
                        table.id,
                        Value::Int64(i64::try_from(count).unwrap_or(i64::MAX)),
                    );
                }
            }
        }

        Ok(Self {
            table,
            tables,
            views,
            static_rows: static_rows.into_iter(),
            phase: 0,
            idx: 0,
            sub_idx: 0,
            sub_sub_idx: 0,
            row_counts,
            ordinal: 0,
            request,
        })
    }

    fn empty(table: IsTable, request: BoundRequest) -> Self {
        Self {
            table,
            tables: Vec::new(),
            views: Vec::new(),
            static_rows: Vec::new().into_iter(),
            phase: 0,
            idx: 0,
            sub_idx: 0,
            sub_sub_idx: 0,
            row_counts: std::collections::BTreeMap::new(),
            ordinal: 0,
            request,
        }
    }

    fn produce(&mut self, catalog: &CatalogState) -> Option<Row> {
        let row = match self.table {
            IsTable::Schemata
            | IsTable::Partitions
            | IsTable::CharacterSets
            | IsTable::Keywords
            | IsTable::Collations
            | IsTable::SessionVariables
            | IsTable::GlobalVariables
            | IsTable::SetupActors
            | IsTable::SysVersion => self.static_rows.next(),
            IsTable::Tables => {
                if self.phase == 0 {
                    if let Some(table) = self.tables.get(self.idx) {
                        self.idx += 1;
                        let rows = self
                            .row_counts
                            .get(&table.id)
                            .cloned()
                            .unwrap_or(Value::Null);
                        let created = catalog
                            .table_extras(table.id)
                            .map(|extras| extras.created)
                            .filter(|created| *created != 0)
                            .map(|created| {
                                Value::Timestamp(created - created.rem_euclid(1_000_000))
                            })
                            .unwrap_or(Value::Null);
                        return Some(Row::new(vec![
                            v("def"),
                            v(shown(&table.schema)),
                            v(table.display_spelling()),
                            v("BASE TABLE"),
                            v("InnoDB"),
                            rows,
                            created,
                            v(catalog
                                .table_comment(&table.schema, &table.name)
                                .unwrap_or("")),
                        ]));
                    }
                    self.phase = 1;
                    self.idx = 0;
                }
                if self.phase == 1 {
                    if let Some(view) = self.views.get(self.idx) {
                        self.idx += 1;
                        return Some(Row::new(vec![
                            v("def"),
                            v(shown(&view.schema)),
                            v(view.display_spelling()),
                            v("VIEW"),
                            Value::Null,
                            Value::Null,
                            Value::Null,
                            v("VIEW"),
                        ]));
                    }
                    self.phase = 2;
                }
                self.static_rows.next()
            }
            IsTable::Views => {
                let view = self.views.get(self.idx)?;
                self.idx += 1;
                let definition = canonical_view_definition(&view.query_sql, &view.schema, true)
                    .unwrap_or_else(|_| view.query_sql.clone());
                Some(Row::new(vec![
                    v("def"),
                    v(shown(&view.schema)),
                    v(view.display_spelling()),
                    v(definition),
                    v(view.check_option.mysql_name()),
                    v("YES"),
                ]))
            }
            IsTable::Columns => self.next_column(catalog),
            IsTable::Statistics => self.next_statistic(),
            IsTable::TableConstraints => self.next_table_constraint(),
            IsTable::CheckConstraints => self.next_check_constraint(),
            IsTable::KeyColumnUsage => self.next_key_column_usage(catalog),
            IsTable::ReferentialConstraints => self.next_referential_constraint(catalog),
        }?;
        Some(row)
    }

    fn next_column(&mut self, catalog: &CatalogState) -> Option<Row> {
        loop {
            if self.phase == 0 {
                if let Some(table) = self.tables.get(self.idx) {
                    if let Some(column) = table.columns.get(self.sub_idx) {
                        let col_idx = self.sub_idx;
                        self.sub_idx += 1;
                        if column.hidden {
                            continue;
                        }
                        self.ordinal += 1;
                        let key = if table.primary_key.contains(&col_idx) {
                            "PRI"
                        } else if table.indexes.iter().any(|i| {
                            i.unique && i.columns.len() == 1 && i.columns[0].column_idx == col_idx
                        }) {
                            "UNI"
                        } else if table
                            .indexes
                            .iter()
                            .any(|i| i.columns.first().is_some_and(|c| c.column_idx == col_idx))
                        {
                            "MUL"
                        } else {
                            ""
                        };
                        return Some(build_column_row(
                            &table.schema,
                            table.display_spelling(),
                            column,
                            self.ordinal,
                            key,
                            catalog
                                .column_identity(table.id, &column.name)
                                .is_some_and(|id| {
                                    id.generation
                                        == trixdb_catalog::IdentityGeneration::AutoIncrement
                                }),
                            Some((
                                catalog
                                    .column_comment(&table.schema, &table.name, &column.name)
                                    .unwrap_or(""),
                                catalog.column_extras(table.id, &column.name),
                            )),
                        ));
                    }
                    self.idx += 1;
                    self.sub_idx = 0;
                    self.ordinal = 0;
                    continue;
                }
                self.phase = 1;
                self.idx = 0;
                self.sub_idx = 0;
                self.ordinal = 0;
            }
            let view = self.views.get(self.idx)?;
            if let Some(column) = view.columns.get(self.sub_idx) {
                self.sub_idx += 1;
                self.ordinal += 1;
                return Some(build_column_row(
                    &view.schema,
                    view.display_spelling(),
                    column,
                    self.ordinal,
                    "",
                    false,
                    None,
                ));
            }
            self.idx += 1;
            self.sub_idx = 0;
            self.ordinal = 0;
        }
    }

    fn next_statistic(&mut self) -> Option<Row> {
        loop {
            let table = self.tables.get(self.idx)?;
            let Some(index) = table.indexes.get(self.sub_idx) else {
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
            let seq = self.sub_sub_idx as i64 + 1;
            self.sub_sub_idx += 1;
            let column = &table.columns[index_column.column_idx];
            let fulltext = index.is_fulltext();
            return Some(Row::new(vec![
                v("def"),
                v(shown(&table.schema)),
                v(table.display_spelling()),
                Value::Int64(if index.unique { 0 } else { 1 }),
                v(shown(&table.schema)),
                v(constraint_index_name(index)),
                Value::Int64(seq),
                v(column.display_spelling()),
                if fulltext {
                    Value::Null
                } else {
                    v(if index_column.desc { "D" } else { "A" })
                },
                Value::Null,
                if index.attributes.spatial {
                    Value::Int64(32)
                } else {
                    index_column
                        .prefix
                        .map(|p| Value::Int64(i64::from(p)))
                        .unwrap_or(Value::Null)
                },
                Value::Null,
                v(if column.nullable { "YES" } else { "" }),
                v(if index.attributes.spatial {
                    "SPATIAL"
                } else if fulltext {
                    "FULLTEXT"
                } else {
                    "BTREE"
                }),
                v(""),
                v(&index.attributes.comment),
                v(if index.attributes.invisible {
                    "NO"
                } else {
                    "YES"
                }),
                Value::Null,
            ]));
        }
    }

    fn next_check_constraint(&mut self) -> Option<Row> {
        loop {
            let table = self.tables.get(self.idx)?;
            let Some(check) = table.checks.get(self.sub_idx) else {
                self.idx += 1;
                self.sub_idx = 0;
                continue;
            };
            self.sub_idx += 1;
            return Some(Row::new(vec![
                v("def"),
                v(shown(&table.schema)),
                v(check.display_spelling()),
                v(&check.expr_sql),
            ]));
        }
    }

    fn next_table_constraint(&mut self) -> Option<Row> {
        loop {
            let table = self.tables.get(self.idx)?;
            match self.phase {
                0 => {
                    if let Some(index) = table.indexes.get(self.sub_idx) {
                        self.sub_idx += 1;
                        let constraint_type = match index.constraint {
                            Some(ConstraintProvenance::PrimaryKey) => "PRIMARY KEY",
                            Some(ConstraintProvenance::Unique) => "UNIQUE",
                            None if index.unique && index.state.enabled => "UNIQUE",
                            None => continue,
                        };
                        return Some(Row::new(vec![
                            v("def"),
                            v(shown(&table.schema)),
                            v(constraint_index_name(index)),
                            v(shown(&table.schema)),
                            v(table.display_spelling()),
                            v(constraint_type),
                            v("YES"),
                        ]));
                    }
                    self.phase = 1;
                    self.sub_idx = 0;
                }
                1 => {
                    if let Some(check) = table.checks.get(self.sub_idx) {
                        self.sub_idx += 1;
                        return Some(Row::new(vec![
                            v("def"),
                            v(shown(&table.schema)),
                            v(check.display_spelling()),
                            v(shown(&table.schema)),
                            v(table.display_spelling()),
                            v("CHECK"),
                            v("YES"),
                        ]));
                    }
                    self.phase = 2;
                    self.sub_idx = 0;
                }
                _ => {
                    if let Some(fk) = table.foreign_keys.get(self.sub_idx) {
                        self.sub_idx += 1;
                        return Some(Row::new(vec![
                            v("def"),
                            v(shown(&table.schema)),
                            v(fk.display_spelling()),
                            v(shown(&table.schema)),
                            v(table.display_spelling()),
                            v("FOREIGN KEY"),
                            v("YES"),
                        ]));
                    }
                    self.idx += 1;
                    self.phase = 0;
                    self.sub_idx = 0;
                }
            }
        }
    }

    fn next_referential_constraint(&mut self, catalog: &CatalogState) -> Option<Row> {
        fn rule(rule: DeleteRule) -> &'static str {
            match rule {
                DeleteRule::NoAction => "NO ACTION",
                DeleteRule::Restrict => "RESTRICT",
                DeleteRule::Cascade => "CASCADE",
                DeleteRule::SetNull => "SET NULL",
            }
        }
        loop {
            let table = self.tables.get(self.idx)?;
            let Some(fk) = table.foreign_keys.get(self.sub_idx) else {
                self.idx += 1;
                self.sub_idx = 0;
                continue;
            };
            self.sub_idx += 1;
            let parent = catalog.table(&fk.parent_schema, &fk.parent_table);
            let unique_name = parent
                .as_deref()
                .and_then(|parent| referenced_index(parent, fk))
                .map(constraint_index_name);
            let parent_name = parent
                .as_ref()
                .map(|p| p.display_spelling())
                .unwrap_or(&fk.parent_table);
            return Some(Row::new(vec![
                v("def"),
                v(shown(&table.schema)),
                v(fk.display_spelling()),
                v("def"),
                v(shown(&fk.parent_schema)),
                unique_name.map(v).unwrap_or(Value::Null),
                v("NONE"),
                v(rule(fk.on_update)),
                v(rule(fk.on_delete)),
                v(table.display_spelling()),
                v(parent_name),
            ]));
        }
    }

    fn next_key_column_usage(&mut self, catalog: &CatalogState) -> Option<Row> {
        loop {
            let table = self.tables.get(self.idx)?;
            if self.phase == 0 {
                let Some(index) = table.indexes.get(self.sub_idx) else {
                    self.phase = 1;
                    self.sub_idx = 0;
                    self.sub_sub_idx = 0;
                    continue;
                };
                if index.constraint.is_none() && !(index.unique && index.state.enabled) {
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
                let column = &table.columns[index_column.column_idx];
                return Some(Row::new(vec![
                    v("def"),
                    v(shown(&table.schema)),
                    v(constraint_index_name(index)),
                    v("def"),
                    v(shown(&table.schema)),
                    v(table.display_spelling()),
                    v(column.display_spelling()),
                    Value::Int64(pos),
                    Value::Null,
                    Value::Null,
                    Value::Null,
                    Value::Null,
                ]));
            }
            let Some(fk) = table.foreign_keys.get(self.sub_idx) else {
                self.idx += 1;
                self.phase = 0;
                self.sub_idx = 0;
                self.sub_sub_idx = 0;
                continue;
            };
            let Some(&col_idx) = fk.columns.get(self.sub_sub_idx) else {
                self.sub_idx += 1;
                self.sub_sub_idx = 0;
                continue;
            };
            let pos = self.sub_sub_idx as i64 + 1;
            let parent_col_idx = fk.parent_columns.get(self.sub_sub_idx).copied();
            self.sub_sub_idx += 1;
            let column = &table.columns[col_idx];
            let parent = catalog.table(&fk.parent_schema, &fk.parent_table);
            let parent_table_spelling = parent
                .as_ref()
                .map(|p| p.display_spelling().to_string())
                .unwrap_or_else(|| fk.parent_table.clone());
            let parent_col_spelling = parent
                .as_ref()
                .zip(parent_col_idx)
                .and_then(|(p, idx)| p.columns.get(idx))
                .map(|c| v(c.display_spelling()))
                .unwrap_or(Value::Null);
            let parent_position = parent
                .as_deref()
                .and_then(|parent| referenced_index(parent, fk))
                .zip(parent_col_idx)
                .and_then(|(index, column)| {
                    index
                        .columns
                        .iter()
                        .position(|part| part.column_idx == column)
                })
                .map(|position| Value::Int64(position as i64 + 1))
                .unwrap_or(Value::Null);
            return Some(Row::new(vec![
                v("def"),
                v(shown(&table.schema)),
                v(fk.display_spelling()),
                v("def"),
                v(shown(&table.schema)),
                v(table.display_spelling()),
                v(column.display_spelling()),
                Value::Int64(pos),
                parent_position,
                v(shown(&fk.parent_schema)),
                v(parent_table_spelling),
                parent_col_spelling,
            ]));
        }
    }
}

impl RelationCursor for MysqlCursor {
    fn next_row(&mut self, catalog: &CatalogState) -> Option<Row> {
        loop {
            let row = self.produce(catalog)?;
            if let Some(row) = self.request.apply(row) {
                return Some(row);
            }
        }
    }
}

struct IsRelation {
    table: IsTable,
}

impl VirtualRelation for IsRelation {
    fn columns(&self) -> Vec<ColumnMeta> {
        schema(self.table)
    }

    fn open(
        &self,
        catalog: &CatalogState,
        host: &dyn RelationHost,
        request: RelationRequest,
    ) -> Result<Box<dyn RelationCursor>, DbError> {
        let request = request.bind(&schema(self.table));
        Ok(Box::new(MysqlCursor::open(
            self.table, catalog, host, request,
        )?))
    }
}

/// The `information_schema` relation the normalized name `parts` resolve to. The dictionary lives in its own schema, so an
/// unqualified name is a user object.
pub fn relation(parts: &[String]) -> Option<Box<dyn VirtualRelation>> {
    let name = crate::dialect::mysql::relations::resolve_virtual_relation(parts)?;
    if let Some(units) = crate::dialect::mysql::stored::dictionary::Units::named(name) {
        return Some(Box::new(crate::dialect::mysql::stored::dictionary::UnitRelation(units)));
    }
    let table = relation_for_name(name)?;
    Some(Box::new(IsRelation { table }))
}

// ---------------------------------------------------------------------------
// SHOW statements â€” MySQL meta-grammar executed over canonical catalog state
// ---------------------------------------------------------------------------

/// SQL LIKE matcher for the SHOW filters: `%` any run, `_` one character,
/// everything else literal. Case-insensitive per MySQL SHOW semantics.
fn like_matches(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.to_uppercase().chars().collect();
    let text: Vec<char> = text.to_uppercase().chars().collect();
    fn inner(p: &[char], t: &[char]) -> bool {
        match (p.first(), t.first()) {
            (Some('%'), _) => inner(&p[1..], t) || (!t.is_empty() && inner(p, &t[1..])),
            (Some('_'), Some(_)) => inner(&p[1..], &t[1..]),
            (Some(pc), Some(tc)) => pc == tc && inner(&p[1..], &t[1..]),
            (None, None) => true,
            (None, Some(_)) => false,
            (Some(_), None) => false,
        }
    }
    inner(&pattern, &text)
}

fn show_filter(
    options: &sqlparser::ast::ShowStatementOptions,
) -> Result<Option<ShowFilter>, DbError> {
    use sqlparser::ast::ShowStatementFilterPosition;
    let filter = match &options.filter_position {
        None => return Ok(None),
        Some(ShowStatementFilterPosition::Infix(f))
        | Some(ShowStatementFilterPosition::Suffix(f)) => f,
    };
    filter_from_ast(filter)
}

pub fn filter_from_ast(
    filter: &sqlparser::ast::ShowStatementFilter,
) -> Result<Option<ShowFilter>, DbError> {
    use sqlparser::ast::ShowStatementFilter;
    match filter {
        ShowStatementFilter::Like(pattern) => Ok(Some(ShowFilter::Like(pattern.clone()))),
        ShowStatementFilter::Where(expr) => Ok(Some(ShowFilter::Where(Box::new(expr.clone())))),
        other => Err(DbError::Unsupported(format!(
            "SHOW filter form `{other}` is not implemented"
        ))),
    }
}

#[derive(Debug, Clone)]
pub enum ShowFilter {
    Like(String),
    Where(Box<sqlparser::ast::Expr>),
}

/// The SHOW forms outside sqlparser's tree.
#[derive(Debug, Clone)]
pub enum ShowCommand {
    Index {
        table: String,
    },
    CreateDatabase {
        name: String,
    },
    CreateView {
        name: String,
    },
    Engines,
    TableStatus {
        schema: Option<String>,
        filter: Option<ShowFilter>,
    },
    Status {
        global: bool,
        filter: Option<ShowFilter>,
    },
    Grants,
}

impl ShowFilter {
    fn like_pattern(&self) -> Option<&str> {
        match self {
            Self::Like(pattern) => Some(pattern),
            Self::Where(_) => None,
        }
    }

    fn matches(
        &self,
        columns: &[ColumnMeta],
        row: &Row,
        like_column: &str,
    ) -> Result<bool, DbError> {
        match self {
            Self::Like(pattern) => {
                let Some(at) = columns
                    .iter()
                    .position(|c| c.name.eq_ignore_ascii_case(like_column))
                else {
                    return Ok(false);
                };
                let text = match row.values.get(at) {
                    Some(Value::Varchar(text)) => text.as_str(),
                    _ => "",
                };
                Ok(like_matches(pattern, text))
            }
            Self::Where(expr) => eval_show_expr(expr, columns, row),
        }
    }
}

fn show_value(
    expr: &sqlparser::ast::Expr,
    columns: &[ColumnMeta],
    row: &Row,
) -> Result<Value, DbError> {
    use sqlparser::ast::{Expr, Value as AstValue};
    Ok(match expr {
        Expr::Identifier(ident) => {
            let name = ident.value.trim_matches('`');
            columns
                .iter()
                .position(|c| c.name.eq_ignore_ascii_case(name))
                .and_then(|at| row.values.get(at).cloned())
                .unwrap_or(Value::Null)
        }
        Expr::CompoundIdentifier(parts) => {
            let name = parts.last().map_or("", |part| part.value.as_str());
            columns
                .iter()
                .position(|c| c.name.eq_ignore_ascii_case(name))
                .and_then(|at| row.values.get(at).cloned())
                .unwrap_or(Value::Null)
        }
        Expr::Value(value) => match &value.value {
            AstValue::SingleQuotedString(text) | AstValue::DoubleQuotedString(text) => {
                Value::Varchar(text.clone())
            }
            AstValue::Number(number, _) => number
                .parse::<i64>()
                .map(Value::Int64)
                .unwrap_or(Value::Null),
            AstValue::SingleQuotedByteStringLiteral(text) => Value::Varchar(text.clone()),
            AstValue::Null => Value::Null,
            _ => Value::Null,
        },
        _ => Value::Null,
    })
}

fn truth_of(value: &Value) -> bool {
    match value {
        Value::Bool(flag) => *flag,
        Value::Int64(number) => *number != 0,
        Value::Varchar(text) => !text.is_empty(),
        _ => false,
    }
}

fn compare_show(left: &Value, right: &Value) -> std::cmp::Ordering {
    match (left, right) {
        (Value::Int64(a), Value::Int64(b)) => a.cmp(b),
        (Value::Null, Value::Null) => std::cmp::Ordering::Equal,
        (Value::Null, _) => std::cmp::Ordering::Less,
        (_, Value::Null) => std::cmp::Ordering::Greater,
        (a, b) => trixdb_ir::value::value_to_display_string(a)
            .to_lowercase()
            .cmp(&trixdb_ir::value::value_to_display_string(b).to_lowercase()),
    }
}

fn eval_show_expr(
    expr: &sqlparser::ast::Expr,
    columns: &[ColumnMeta],
    row: &Row,
) -> Result<bool, DbError> {
    use sqlparser::ast::{BinaryOperator, Expr, UnaryOperator};
    Ok(match expr {
        Expr::Nested(inner) => eval_show_expr(inner, columns, row)?,
        Expr::UnaryOp {
            op: UnaryOperator::Not,
            expr,
        } => !eval_show_expr(expr, columns, row)?,
        Expr::IsNull(inner) => matches!(show_value(inner, columns, row)?, Value::Null),
        Expr::IsNotNull(inner) => !matches!(show_value(inner, columns, row)?, Value::Null),
        Expr::Like {
            negated,
            expr,
            pattern,
            ..
        } => {
            let text = show_value(expr, columns, row)?;
            let pattern = show_value(pattern, columns, row)?;
            let matched = match (text, pattern) {
                (Value::Varchar(text), Value::Varchar(pattern)) => like_matches(&pattern, &text),
                _ => false,
            };
            matched != *negated
        }
        Expr::BinaryOp { left, op, right } => match op {
            BinaryOperator::And => {
                eval_show_expr(left, columns, row)? && eval_show_expr(right, columns, row)?
            }
            BinaryOperator::Or => {
                eval_show_expr(left, columns, row)? || eval_show_expr(right, columns, row)?
            }
            _ => {
                let a = show_value(left, columns, row)?;
                let b = show_value(right, columns, row)?;
                let ord = compare_show(&a, &b);
                match op {
                    BinaryOperator::Eq => ord.is_eq(),
                    BinaryOperator::NotEq => ord.is_ne(),
                    BinaryOperator::Lt => ord.is_lt(),
                    BinaryOperator::LtEq => ord.is_le(),
                    BinaryOperator::Gt => ord.is_gt(),
                    BinaryOperator::GtEq => ord.is_ge(),
                    _ => {
                        return Err(DbError::Unsupported(format!(
                            "SHOW WHERE expression `{expr}`"
                        )));
                    }
                }
            }
        },
        Expr::Identifier(_) | Expr::CompoundIdentifier(_) | Expr::Value(_) => {
            truth_of(&show_value(expr, columns, row)?)
        }
        other => {
            return Err(DbError::Unsupported(format!(
                "SHOW WHERE expression `{other}`"
            )));
        }
    })
}

fn unsupported_show(detail: &str) -> DbError {
    DbError::Unsupported(format!(
        "SHOW form not implemented in the MySQL provider: {detail}"
    ))
}

fn show_name_parts(name: &sqlparser::ast::ObjectName) -> Vec<String> {
    name.0
        .iter()
        .filter_map(|part| part.as_ident())
        .map(crate::dialect::mysql::naming::normalize_ident)
        .collect()
}

fn show_table_key(name: &sqlparser::ast::ObjectName, current_schema: &str) -> (String, String) {
    match show_name_parts(name).as_slice() {
        [schema, table] => (schema.clone(), table.clone()),
        [table] => (current_schema.to_string(), table.clone()),
        _ => (current_schema.to_string(), String::new()),
    }
}

/// Execute one SHOW statement against canonical catalog state. Output shapes
/// are the MySQL presentations â€” single-purpose result sets, distinct from
/// information_schema relations but derived from the same catalog. Returns
/// `(columns, rows)` for the session layer to wrap in a cursor.
pub fn execute_show(
    statement: &sqlparser::ast::Statement,
    catalog: &CatalogState,
    host: &dyn RelationHost,
) -> Result<(Vec<ColumnMeta>, Vec<Row>), DbError> {
    use sqlparser::ast::{ShowCreateObject, Statement};
    let session_schema = host.current_schema();
    match statement {
        Statement::ShowStatus { filter, global, .. } => {
            let filter = match filter {
                Some(filter) => filter_from_ast(filter)?,
                None => None,
            };
            execute_show_command(
                &ShowCommand::Status {
                    global: *global,
                    filter,
                },
                catalog,
                host,
            )
        }
        Statement::ShowTables {
            terse,
            history,
            extended,
            full,
            external,
            show_options,
        } => {
            if *terse || *history || *extended || *external {
                return Err(unsupported_show("TERSE/HISTORY/EXTENDED/EXTERNAL options"));
            }
            let filter = show_filter(show_options)?;
            let schema = show_options
                .show_in
                .as_ref()
                .and_then(|show| show.parent_name.as_ref())
                .and_then(|name| show_name_parts(name).into_iter().next())
                .unwrap_or_else(|| session_schema.to_string());
            let column_name = match filter.as_ref().and_then(ShowFilter::like_pattern) {
                Some(pattern) => format!("Tables_in_{} ({pattern})", shown(&schema)),
                None => format!("Tables_in_{}", shown(&schema)),
            };
            let mut columns = vec![meta(&column_name, varchar())];
            if *full {
                columns.push(meta("Table_type", varchar()));
            }
            let mut rows = Vec::new();
            for table in visible_tables(catalog, host) {
                if table.schema != schema {
                    continue;
                }
                let name = table.display_spelling().to_string();
                let mut values = vec![v(name)];
                if *full {
                    values.push(v("BASE TABLE"));
                }
                let row = Row::new(values);
                if let Some(filter) = &filter
                    && !filter.matches(&columns, &row, &column_name)?
                {
                    continue;
                }
                rows.push(row);
            }
            for view in visible_views(catalog, host) {
                if view.schema != schema {
                    continue;
                }
                let name = view.display_spelling().to_string();
                let mut values = vec![v(name)];
                if *full {
                    values.push(v("VIEW"));
                }
                let row = Row::new(values);
                if let Some(filter) = &filter
                    && !filter.matches(&columns, &row, &column_name)?
                {
                    continue;
                }
                rows.push(row);
            }
            rows.sort_by(|a, b| {
                a.values[0]
                    .cmp_sql(&b.values[0])
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            Ok((columns, rows))
        }
        Statement::ShowColumns {
            extended,
            full,
            show_options,
        } => {
            if *extended {
                return Err(unsupported_show("EXTENDED SHOW COLUMNS"));
            }
            let table_name = show_options
                .show_in
                .as_ref()
                .and_then(|show_in| show_in.parent_name.as_ref())
                .map(|name| show_table_key(name, session_schema));
            let Some((table_schema, table_key)) = table_name.filter(|(_, key)| !key.is_empty()) else {
                return Err(DbError::Syntax("SHOW COLUMNS requires a table name".into()));
            };
            let filter = show_filter(show_options)?;
            let mut columns = vec![nullable("Field", varchar()), meta("Type", varchar())];
            if *full {
                columns.push(nullable("Collation", varchar()));
            }
            columns.extend([
                meta("Null", varchar()),
                meta("Key", varchar()),
                nullable("Default", varchar()),
                nullable("Extra", varchar()),
            ]);
            if *full {
                columns.extend([
                    nullable("Privileges", varchar()),
                    meta("Comment", varchar()),
                ]);
            }
            let mut rows = Vec::new();
            let visible_table = catalog.table(&table_schema, &table_key).filter(|table| {
                can_see(
                    host,
                    ObjectClass::Table,
                    table.id,
                    &table.schema,
                    &table.name,
                )
            });
            let visible_view = catalog
                .view(&table_schema, &table_key)
                .filter(|view| can_see(host, ObjectClass::View, view.id, &view.schema, &view.name));
            if let Some(table) = visible_table {
                for (idx, column) in table.columns.iter().enumerate().filter(|(_, c)| !c.hidden) {
                    let key =
                        if table.primary_key.contains(&idx) {
                            "PRI"
                        } else if table.indexes.iter().any(|i| {
                            i.unique && i.columns.first().is_some_and(|c| c.column_idx == idx)
                        }) {
                            "UNI"
                        } else if table
                            .indexes
                            .iter()
                            .any(|i| i.columns.first().is_some_and(|c| c.column_idx == idx))
                        {
                            "MUL"
                        } else {
                            ""
                        };
                    let auto = catalog
                        .column_identity(table.id, &column.name)
                        .is_some_and(|id| {
                            id.generation == trixdb_catalog::IdentityGeneration::AutoIncrement
                        });
                    let mut values = vec![v(column.display_spelling()), v(column_type_of(column))];
                    if *full {
                        let collation = match &column.data_type {
                            DataType::Collated { collation, .. } => v(collation.name()),
                            _ => Value::Null,
                        };
                        values.push(collation);
                    }
                    values.extend([
                        v(if column.nullable { "YES" } else { "NO" }),
                        v(key),
                        column_default(column, auto),
                        v(if auto { "auto_increment" } else { "" }),
                    ]);
                    if *full {
                        values.extend([v("select,insert,update,references"), v("")]);
                    }
                    let row = Row::new(values);
                    if let Some(filter) = &filter
                        && !filter.matches(&columns, &row, "Field")?
                    {
                        continue;
                    }
                    rows.push(row);
                }
            } else if let Some(view) = visible_view {
                for column in &view.columns {
                    let mut values = vec![v(column.display_spelling()), v(column_type_of(column))];
                    if *full {
                        let collation = match &column.data_type {
                            DataType::Collated { collation, .. } => v(collation.name()),
                            _ => Value::Null,
                        };
                        values.push(collation);
                    }
                    values.extend([
                        v(if column.nullable { "YES" } else { "NO" }),
                        v(""),
                        column
                            .default_sql
                            .as_ref()
                            .map(|d| v(d.clone()))
                            .unwrap_or(Value::Null),
                        v(""),
                    ]);
                    if *full {
                        values.extend([v("select,insert,update,references"), v("")]);
                    }
                    let row = Row::new(values);
                    if let Some(filter) = &filter
                        && !filter.matches(&columns, &row, "Field")?
                    {
                        continue;
                    }
                    rows.push(row);
                }
            } else {
                return Err(DbError::TableNotFound(format!(
                    "{table_schema}.{table_key}"
                )));
            }
            Ok((columns, rows))
        }
        Statement::ShowCreate { obj_type, obj_name } => {
            if *obj_type != ShowCreateObject::Table {
                return Err(unsupported_show("only SHOW CREATE TABLE"));
            }
            let (table_schema, table_key) = show_table_key(obj_name, session_schema);
            let table = catalog
                .table(&table_schema, &table_key)
                .filter(|table| {
                    can_see(
                        host,
                        ObjectClass::Table,
                        table.id,
                        &table.schema,
                        &table.name,
                    )
                })
                .ok_or_else(|| DbError::TableNotFound(format!("{table_schema}.{table_key}")))?;
            let columns = vec![meta("Table", varchar()), meta("Create Table", varchar())];
            let temporary = if catalog.is_session_temporary(table.id) {
                "TEMPORARY "
            } else {
                ""
            };
            let mut ddl = format!("CREATE {temporary}TABLE `{}` (\n", table.display_spelling());
            let mut lines = Vec::new();
            for (idx, column) in table.columns.iter().enumerate().filter(|(_, c)| !c.hidden) {
                let mut line = format!(
                    "  `{}` {}",
                    column.display_spelling(),
                    column_type_of(column).to_lowercase()
                );
                if !column.nullable || table.refuses_null(idx) {
                    line.push_str(" NOT NULL");
                }
                let auto = catalog
                    .column_identity(table.id, &column.name)
                    .is_some_and(|id| {
                        id.generation == trixdb_catalog::IdentityGeneration::AutoIncrement
                    });
                // Identity allocation uses an internal sequence default. Render
                // the MySQL declaration so the DDL can be replayed.
                if auto {
                    line.push_str(" AUTO_INCREMENT");
                } else if let Some(default) = &column.default_sql {
                    line.push_str(" DEFAULT ");
                    line.push_str(default);
                }
                lines.push(line);
            }
            if !table.primary_key.is_empty() {
                let pk_cols: Vec<String> = table
                    .primary_key
                    .iter()
                    .filter(|&&idx| !table.columns[idx].hidden)
                    .map(|&idx| format!("`{}`", table.columns[idx].display_spelling()))
                    .collect();
                if !pk_cols.is_empty() {
                    lines.push(format!("  PRIMARY KEY ({})", pk_cols.join(",")));
                }
            }
            // Secondary indexes render exactly as MySQL reports them:
            // UNIQUE KEY for unique indexes, KEY for non-unique - declared
            // constraints and bare indexes alike, since index visibility is
            // provenance-independent. FULLTEXT indexes render with their own
            // keyword. The primary-key alias is row-key backed and never a
            // secondary entry.
            for index in &table.indexes {
                if !index.is_physical_secondary() && !index.is_fulltext() {
                    continue;
                }
                let cols: Vec<String> = index
                    .columns
                    .iter()
                    .map(|index_column| {
                        format!(
                            "`{}`",
                            table.columns[index_column.column_idx].display_spelling()
                        )
                    })
                    .collect();
                let keyword = if index.is_fulltext() {
                    "FULLTEXT KEY"
                } else if index.attributes.spatial {
                    "SPATIAL KEY"
                } else if index.unique {
                    "UNIQUE KEY"
                } else {
                    "KEY"
                };
                let display = if index.spelling.is_empty() {
                    &index.name
                } else {
                    &index.spelling
                };
                let mut line = format!("  {} `{}` ({})", keyword, display, cols.join(","));
                if index.attributes.invisible {
                    line.push_str(" /*!80000 INVISIBLE */");
                }
                lines.push(line);
            }
            for fk in &table.foreign_keys {
                let cols: Vec<String> = fk
                    .columns
                    .iter()
                    .map(|&idx| format!("`{}`", table.columns[idx].display_spelling()))
                    .collect();
                let parent = catalog.table(&fk.parent_schema, &fk.parent_table);
                let parent_name = parent
                    .as_ref()
                    .map(|p| p.display_spelling().to_string())
                    .unwrap_or_else(|| fk.parent_table.clone());
                let parent_cols: Vec<String> = fk
                    .parent_columns
                    .iter()
                    .map(|&idx| {
                        let col = parent
                            .as_ref()
                            .and_then(|p| p.columns.get(idx))
                            .map(|c| c.display_spelling())
                            .unwrap_or("");
                        format!("`{col}`")
                    })
                    .collect();
                let mut line = format!(
                    "  CONSTRAINT `{}` FOREIGN KEY ({}) REFERENCES `{}` ({})",
                    fk.display_spelling(),
                    cols.join(","),
                    parent_name,
                    parent_cols.join(","),
                );
                match fk.on_delete {
                    DeleteRule::NoAction => {}
                    DeleteRule::Cascade => line.push_str(" ON DELETE CASCADE"),
                    DeleteRule::SetNull => line.push_str(" ON DELETE SET NULL"),
                    DeleteRule::Restrict => line.push_str(" ON DELETE RESTRICT"),
                }
                match fk.on_update {
                    DeleteRule::NoAction => {}
                    DeleteRule::Cascade => line.push_str(" ON UPDATE CASCADE"),
                    DeleteRule::SetNull => line.push_str(" ON UPDATE SET NULL"),
                    DeleteRule::Restrict => line.push_str(" ON UPDATE RESTRICT"),
                }
                lines.push(line);
            }
            for check in &table.checks {
                lines.push(format!(
                    "  CONSTRAINT `{}` CHECK ({})",
                    check.display_spelling(),
                    check.expr_sql
                ));
            }
            ddl.push_str(&lines.join(",\n"));
            ddl.push_str("\n) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci");
            if let Some(spec) = &table.partition {
                let partitions = host.partitions(table.id)?;
                if let Some(clause) = partition_show_clause(
                    &table,
                    spec,
                    &partitions,
                    implicit_partition_key(catalog, &table),
                ) {
                    ddl.push_str(&clause);
                }
            }
            Ok((
                columns,
                vec![Row::new(vec![v(table.display_spelling()), v(ddl)])],
            ))
        }
        _ => Err(unsupported_show("unknown SHOW statement")),
    }
}

/// Execute one SHOW command outside sqlparser's tree.
pub fn execute_show_command(
    command: &ShowCommand,
    catalog: &CatalogState,
    host: &dyn RelationHost,
) -> Result<(Vec<ColumnMeta>, Vec<Row>), DbError> {
    let session_schema = host.current_schema();
    match command {
        ShowCommand::Engines => {
            let columns = vec![
                meta("Engine", varchar()),
                meta("Support", varchar()),
                meta("Comment", varchar()),
                nullable("Transactions", varchar()),
                nullable("XA", varchar()),
                nullable("Savepoints", varchar()),
            ];
            let rows = ENGINES
                .iter()
                .map(|(engine, support, comment, tx, xa, save)| {
                    Row::new(vec![
                        v(*engine),
                        v(*support),
                        v(*comment),
                        tx.map(v).unwrap_or(Value::Null),
                        xa.map(v).unwrap_or(Value::Null),
                        save.map(v).unwrap_or(Value::Null),
                    ])
                })
                .collect();
            Ok((columns, rows))
        }
        ShowCommand::Index { table } => {
            let table_key = table.to_uppercase();
            let found = catalog
                .table(session_schema, &table_key)
                .filter(|table| {
                    can_see(
                        host,
                        ObjectClass::Table,
                        table.id,
                        &table.schema,
                        &table.name,
                    )
                })
                .ok_or_else(|| DbError::TableNotFound(format!("{session_schema}.{table_key}")))?;
            let columns = vec![
                meta("Table", varchar()),
                meta("Non_unique", int()),
                nullable("Key_name", varchar()),
                meta("Seq_in_index", int()),
                nullable("Column_name", varchar()),
                nullable("Collation", varchar()),
                nullable("Cardinality", int()),
                nullable("Sub_part", int()),
                nullable("Packed", varchar()),
                meta("Null", varchar()),
                meta("Index_type", varchar()),
                meta("Comment", varchar()),
                meta("Index_comment", varchar()),
                meta("Visible", varchar()),
                nullable("Expression", varchar()),
            ];
            let cardinality = host
                .table_row_count(&found)?
                .map(|rows| Value::Int64(i64::try_from(rows).unwrap_or(i64::MAX)))
                .unwrap_or(Value::Null);
            let mut rows = Vec::new();
            for index in &found.indexes {
                for (seq, index_column) in index.columns.iter().enumerate() {
                    let column = &found.columns[index_column.column_idx];
                    let fulltext = index.is_fulltext();
                    rows.push(Row::new(vec![
                        v(found.display_spelling()),
                        Value::Int64(if index.unique { 0 } else { 1 }),
                        v(constraint_index_name(index)),
                        Value::Int64(seq as i64 + 1),
                        v(column.display_spelling()),
                        if fulltext {
                            Value::Null
                        } else {
                            v(if index_column.desc { "D" } else { "A" })
                        },
                        cardinality.clone(),
                        if index.attributes.spatial {
                            Value::Int64(32)
                        } else {
                            index_column
                                .prefix
                                .map(|p| Value::Int64(i64::from(p)))
                                .unwrap_or(Value::Null)
                        },
                        Value::Null,
                        v(if column.nullable { "YES" } else { "" }),
                        v(if index.attributes.spatial {
                            "SPATIAL"
                        } else if fulltext {
                            "FULLTEXT"
                        } else {
                            "BTREE"
                        }),
                        v(""),
                        v(""),
                        v(if index.attributes.invisible {
                            "NO"
                        } else {
                            "YES"
                        }),
                        Value::Null,
                    ]));
                }
            }
            Ok((columns, rows))
        }
        ShowCommand::CreateDatabase { name } => {
            let lower = name.to_lowercase();
            if !catalog
                .namespaces()
                .iter()
                .any(|(schema, _)| schema.eq_ignore_ascii_case(name))
                && !matches!(lower.as_str(), "information_schema" | "default")
            {
                return Err(DbError::UnknownSchema(name.clone()));
            }
            let columns = vec![
                meta("Database", varchar()),
                meta("Create Database", varchar()),
            ];
            let ddl = format!(
                "CREATE DATABASE `{lower}` /*!40100 DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci */ /*!80016 DEFAULT ENCRYPTION='N' */"
            );
            Ok((columns, vec![Row::new(vec![v(lower), v(ddl)])]))
        }
        ShowCommand::Grants => {
            let user = host.user().to_lowercase();
            let heading = format!("Grants for {user}@%");
            let columns = vec![meta(&heading, varchar())];
            let grant = format!(
                "GRANT SELECT, INSERT, UPDATE, DELETE, CREATE, DROP, RELOAD, SHUTDOWN, PROCESS, FILE, REFERENCES, INDEX, ALTER, SHOW DATABASES, SUPER, CREATE TEMPORARY TABLES, LOCK TABLES, EXECUTE, REPLICATION SLAVE, REPLICATION CLIENT, CREATE VIEW, SHOW VIEW, CREATE ROUTINE, ALTER ROUTINE, CREATE USER, EVENT, TRIGGER, CREATE TABLESPACE, CREATE ROLE, DROP ROLE ON *.* TO `{user}`@`%`"
            );
            let dynamic = format!(
                "GRANT ALLOW_NONEXISTENT_DEFINER,APPLICATION_PASSWORD_ADMIN,AUDIT_ABORT_EXEMPT,AUDIT_ADMIN,AUTHENTICATION_POLICY_ADMIN,BACKUP_ADMIN,BINLOG_ADMIN,BINLOG_ENCRYPTION_ADMIN,CLONE_ADMIN,CONNECTION_ADMIN,ENCRYPTION_KEY_ADMIN,FIREWALL_EXEMPT,FLUSH_OPTIMIZER_COSTS,FLUSH_PRIVILEGES,FLUSH_STATUS,FLUSH_TABLES,FLUSH_USER_RESOURCES,GROUP_REPLICATION_ADMIN,GROUP_REPLICATION_STREAM,INNODB_REDO_LOG_ARCHIVE,INNODB_REDO_LOG_ENABLE,OPTIMIZE_LOCAL_TABLE,PASSWORDLESS_USER_ADMIN,PERSIST_RO_VARIABLES_ADMIN,REPLICATION_APPLIER,REPLICATION_SLAVE_ADMIN,RESOURCE_GROUP_ADMIN,RESOURCE_GROUP_USER,ROLE_ADMIN,SENSITIVE_VARIABLES_OBSERVER,SERVICE_CONNECTION_ADMIN,SESSION_VARIABLES_ADMIN,SET_ANY_DEFINER,SHOW_ROUTINE,SYSTEM_USER,SYSTEM_VARIABLES_ADMIN,TABLE_ENCRYPTION_ADMIN,TELEMETRY_LOG_ADMIN,TRANSACTION_GTID_TAG,XA_RECOVER_ADMIN ON *.* TO `{user}`@`%`"
            );
            Ok((
                columns,
                vec![Row::new(vec![v(grant)]), Row::new(vec![v(dynamic)])],
            ))
        }
        ShowCommand::Status { global: _, filter } => {
            let columns = vec![
                meta("Variable_name", varchar()),
                nullable("Value", varchar()),
            ];
            let elapsed = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let rows = vec![Row::new(vec![v("Uptime"), v(elapsed.to_string())])];
            let rows = match filter {
                Some(filter) => rows
                    .into_iter()
                    .filter_map(
                        |row| match filter.matches(&columns, &row, "Variable_name") {
                            Ok(true) => Some(Ok(row)),
                            Ok(false) => None,
                            Err(error) => Some(Err(error)),
                        },
                    )
                    .collect::<Result<Vec<_>, _>>()?,
                None => rows,
            };
            Ok((columns, rows))
        }
        ShowCommand::CreateView { name } => {
            let key = name.to_uppercase();
            let view = catalog
                .view(session_schema, &key)
                .filter(|view| can_see(host, ObjectClass::View, view.id, &view.schema, &view.name))
                .ok_or_else(|| DbError::TableNotFound(format!("{session_schema}.{key}")))?;
            let columns = vec![
                meta("View", varchar()),
                meta("Create View", varchar()),
                meta("character_set_client", varchar()),
                meta("collation_connection", varchar()),
            ];
            let definition = canonical_view_definition(&view.query_sql, &view.schema, false)?;
            let definer_user = if view.definer_user.is_empty() {
                host.user().to_lowercase()
            } else {
                view.definer_user.to_lowercase()
            };
            let security = match view.rights {
                trixdb_catalog::RightsPolicy::Definer => "DEFINER",
                trixdb_catalog::RightsPolicy::CurrentUser => "INVOKER",
            };
            let check = match view.check_option {
                trixdb_catalog::ViewCheckOption::None => String::new(),
                trixdb_catalog::ViewCheckOption::Cascaded => {
                    " WITH CASCADED CHECK OPTION".to_string()
                }
                trixdb_catalog::ViewCheckOption::Local => " WITH LOCAL CHECK OPTION".to_string(),
            };
            let ddl = format!(
                "CREATE ALGORITHM={} DEFINER=`{}`@`{}` SQL SECURITY {} VIEW `{}` AS {}{}",
                view.algorithm.mysql_name(),
                definer_user,
                view.definer_host_name().to_lowercase(),
                security,
                view.display_spelling(),
                definition,
                check
            );
            Ok((
                columns,
                vec![Row::new(vec![
                    v(view.display_spelling()),
                    v(ddl),
                    v("utf8mb4"),
                    v("utf8mb4_general_ci"),
                ])],
            ))
        }
        ShowCommand::TableStatus { schema, filter } => {
            let schema_key = schema
                .clone()
                .unwrap_or_else(|| session_schema.to_string())
                .to_uppercase();
            let columns = table_status_columns();
            let mut rows = Vec::new();
            for table in visible_tables(catalog, host) {
                if table.schema != schema_key {
                    continue;
                }
                let name = table.display_spelling().to_string();
                let rows_count = host.table_row_count(&table)?;
                let row = table_status_row(catalog, &table, name, rows_count);
                if let Some(filter) = filter
                    && !filter.matches(&columns, &row, "Name")?
                {
                    continue;
                }
                rows.push(row);
            }
            Ok((columns, rows))
        }
    }
}

/// ENGINE, SUPPORT, COMMENT, TRANSACTIONS, XA and SAVEPOINTS.
type EngineRow = (
    &'static str,
    &'static str,
    &'static str,
    Option<&'static str>,
    Option<&'static str>,
    Option<&'static str>,
);

#[rustfmt::skip]
const ENGINES: &[EngineRow] = &[
    ("ndbcluster", "NO", "Clustered, fault-tolerant tables", None, None, None),
    ("MEMORY", "YES", "Hash based, stored in memory, useful for temporary tables", Some("NO"), Some("NO"), Some("NO")),
    ("InnoDB", "DEFAULT", "Supports transactions, row-level locking, and foreign keys", Some("YES"), Some("YES"), Some("YES")),
    ("PERFORMANCE_SCHEMA", "YES", "Performance Schema", Some("NO"), Some("NO"), Some("NO")),
    ("MyISAM", "YES", "MyISAM storage engine", Some("NO"), Some("NO"), Some("NO")),
    ("FEDERATED", "NO", "Federated MySQL storage engine", None, None, None),
    ("ndbinfo", "NO", "MySQL Cluster system information storage engine", None, None, None),
    ("MRG_MYISAM", "YES", "Collection of identical MyISAM tables", Some("NO"), Some("NO"), Some("NO")),
    ("BLACKHOLE", "YES", "/dev/null storage engine (anything you write to it disappears)", Some("NO"), Some("NO"), Some("NO")),
    ("CSV", "YES", "CSV storage engine", Some("NO"), Some("NO"), Some("NO")),
    ("ARCHIVE", "YES", "Archive storage engine", Some("NO"), Some("NO"), Some("NO")),
];

fn table_status_columns() -> Vec<ColumnMeta> {
    vec![
        meta("Name", varchar()),
        nullable("Engine", varchar()),
        nullable("Version", int()),
        nullable("Row_format", varchar()),
        nullable("Rows", int()),
        nullable("Avg_row_length", int()),
        nullable("Data_length", int()),
        nullable("Max_data_length", int()),
        nullable("Index_length", int()),
        nullable("Data_free", int()),
        nullable("Auto_increment", int()),
        meta("Create_time", DataType::timestamp()),
        nullable("Update_time", DataType::timestamp()),
        nullable("Check_time", DataType::timestamp()),
        nullable("Collation", varchar()),
        nullable("Checksum", int()),
        nullable("Create_options", varchar()),
        nullable("Comment", DataType::Varchar { max_len: None }),
    ]
}

fn table_status_row(
    catalog: &CatalogState,
    table: &TableDef,
    name: String,
    rows_count: Option<u64>,
) -> Row {
    let rows_value = rows_count.map(|rows| i64::try_from(rows).unwrap_or(i64::MAX));
    let data_length = 16384i64;
    let avg = rows_value
        .filter(|rows| *rows > 0)
        .map(|rows| data_length / rows)
        .unwrap_or(0);
    let index_length = if table
        .indexes
        .iter()
        .any(|index| index.is_physical_secondary())
    {
        16384
    } else {
        0
    };
    let created = catalog
        .table_extras(table.id)
        .map(|extras| extras.created)
        .filter(|created| *created != 0)
        .map(|created| Value::Timestamp(created - created.rem_euclid(1_000_000)))
        .unwrap_or(Value::Timestamp(0));
    Row::new(vec![
        v(name),
        v("InnoDB"),
        Value::Int64(10),
        v("Dynamic"),
        rows_value.map(Value::Int64).unwrap_or(Value::Null),
        Value::Int64(avg),
        Value::Int64(data_length),
        Value::Int64(0),
        Value::Int64(index_length),
        Value::Int64(0),
        Value::Null,
        created.clone(),
        created,
        Value::Null,
        v("utf8mb4_0900_ai_ci"),
        Value::Null,
        v(""),
        v(""),
    ])
}

/// The normalized definition MySQL reports for a simple view.
pub fn canonical_view_definition(
    sql: &str,
    schema: &str,
    include_schema: bool,
) -> Result<String, DbError> {
    let grammar = crate::dialect::mysql::lexical::grammar(trixdb_core::SqlModes::DEFAULT);
    let mut statements = sqlparser::parser::Parser::parse_sql(grammar, sql)
        .map_err(|error| DbError::Syntax(error.to_string()))?;
    let Some(sqlparser::ast::Statement::Query(query)) = statements.pop() else {
        return Ok(sql.trim().to_string());
    };
    let sqlparser::ast::SetExpr::Select(select) = query.body.as_ref() else {
        return Ok(sql.trim().to_string());
    };
    let Some(sqlparser::ast::TableWithJoins { relation, joins }) = select.from.first() else {
        return Ok(sql.trim().to_string());
    };
    if !joins.is_empty() || select.from.len() != 1 {
        return Ok(sql.trim().to_string());
    }
    let sqlparser::ast::TableFactor::Table { name, .. } = relation else {
        return Ok(sql.trim().to_string());
    };
    let table = name
        .0
        .last()
        .and_then(|part| part.as_ident())
        .map(|ident| ident.value.clone())
        .unwrap_or_default();
    let prefix = if include_schema {
        format!("`{}`.`{table}`", schema.to_lowercase())
    } else {
        format!("`{table}`")
    };
    fn render_expr(expr: &sqlparser::ast::Expr, prefix: &str) -> String {
        use sqlparser::ast::{BinaryOperator, Expr, Value as AstValue};
        let qualify = |ident: &sqlparser::ast::Ident| format!("{prefix}.`{}`", ident.value);
        match expr {
            Expr::Identifier(ident) => qualify(ident),
            Expr::CompoundIdentifier(parts) => match parts.last() {
                Some(last) => qualify(last),
                None => expr.to_string(),
            },
            Expr::Value(value) => match &value.value {
                AstValue::SingleQuotedString(text) | AstValue::DoubleQuotedString(text) => {
                    format!("'{}'", text.replace('\'', "''"))
                }
                other => other.to_string(),
            },
            Expr::Nested(inner) if !matches!(inner.as_ref(), Expr::BinaryOp { .. }) => {
                format!("({})", render_expr(inner, prefix))
            }
            Expr::Nested(inner) => render_expr(inner, prefix),
            Expr::BinaryOp { left, op, right } => {
                let operator = match op {
                    BinaryOperator::Eq => "=",
                    BinaryOperator::NotEq => "<>",
                    BinaryOperator::Lt => "<",
                    BinaryOperator::LtEq => "<=",
                    BinaryOperator::Gt => ">",
                    BinaryOperator::GtEq => ">=",
                    BinaryOperator::And => "and",
                    BinaryOperator::Or => "or",
                    other => return format!("({left} {other} {right})"),
                };
                format!(
                    "({} {operator} {})",
                    render_expr(left, prefix),
                    render_expr(right, prefix)
                )
            }
            _ => expr.to_string(),
        }
    }
    let items: Vec<String> = select
        .projection
        .iter()
        .map(|item| {
            use sqlparser::ast::{Expr, SelectItem};
            let (expr, alias) = match item {
                SelectItem::UnnamedExpr(expr) => (expr, None),
                SelectItem::ExprWithAlias { expr, alias } => (expr, Some(alias.value.clone())),
                other => return other.to_string(),
            };
            let heading = alias.unwrap_or_else(|| match expr {
                Expr::Identifier(ident) => ident.value.clone(),
                Expr::CompoundIdentifier(parts) => parts
                    .last()
                    .map(|ident| ident.value.clone())
                    .unwrap_or_default(),
                other => other.to_string(),
            });
            format!("{} AS `{heading}`", render_expr(expr, &prefix))
        })
        .collect();
    let mut out = format!("select {} from {prefix}", items.join(","));
    if let Some(selection) = &select.selection {
        out.push_str(" where ");
        out.push_str(&render_expr(selection, &prefix));
    }
    Ok(out)
}
