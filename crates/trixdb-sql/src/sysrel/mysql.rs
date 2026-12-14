//! MySQL information_schema provider — the architectural proof that the
//! system relation framework is genuinely reusable (architecture invariant
//! 5). Every row derives from the same canonical catalog the Oracle
//! dictionary reads; nothing MySQL-shaped is stored. This is a proof of
//! reusability, not the start of a MySQL compatibility program: column sets
//! are the load-bearing core of each relation, not the exhaustive MySQL
//! layout, and type-name mapping documents its approximations.
//!
//! Resolution rules (provider-owned, like Oracle's): information_schema
//! relations require explicit `information_schema` qualification — an
//! unqualified `TABLES` is a user table, never the dictionary. Matching is
//! on canonical resolution keys (both parts arrive uppercase-folded for
//! unquoted references, which is correct: MySQL information_schema name
//! matching is case-insensitive in practice).

use std::sync::Arc;

use trixdb_core::{ColumnMeta, DataType, DbError, Row, Value};
use trixdb_storage::Transaction;

use crate::catalog::CatalogState;
use crate::sysrel::{ResolvedSystemRelation, RowStream, ScanContext, SystemRelation, SystemRelationProvider};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IsTable {
    Schemata,
    Tables,
    Columns,
    Statistics,
    TableConstraints,
    KeyColumnUsage,
    Views,
}

fn relation_for_name(name: &str) -> Option<IsTable> {
    match name {
        "SCHEMATA" => Some(IsTable::Schemata),
        "TABLES" => Some(IsTable::Tables),
        "COLUMNS" => Some(IsTable::Columns),
        "STATISTICS" => Some(IsTable::Statistics),
        "TABLE_CONSTRAINTS" => Some(IsTable::TableConstraints),
        "KEY_COLUMN_USAGE" => Some(IsTable::KeyColumnUsage),
        "VIEWS" => Some(IsTable::Views),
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
    // information_schema column names are canonically uppercase in MySQL
    // result metadata regardless of how the query spelled them.
    ColumnMeta::new(name, data_type, true)
}

fn schema(table: IsTable) -> Vec<ColumnMeta> {
    match table {
        IsTable::Schemata => vec![
            meta("CATALOG_NAME", varchar()),
            meta("SCHEMA_NAME", varchar()),
            meta("DEFAULT_CHARACTER_SET_NAME", varchar()),
            meta("DEFAULT_COLLATION_NAME", varchar()),
            meta("SQL_PATH", varchar()),
        ],
        IsTable::Tables => vec![
            meta("TABLE_CATALOG", varchar()),
            meta("TABLE_SCHEMA", varchar()),
            meta("TABLE_NAME", varchar()),
            meta("TABLE_TYPE", varchar()),
            meta("ENGINE", varchar()),
            meta("TABLE_ROWS", int()),
            meta("CREATE_TIME", DataType::timestamp()),
        ],
        IsTable::Columns => vec![
            meta("TABLE_CATALOG", varchar()),
            meta("TABLE_SCHEMA", varchar()),
            meta("TABLE_NAME", varchar()),
            meta("COLUMN_NAME", varchar()),
            meta("ORDINAL_POSITION", int()),
            meta("COLUMN_DEFAULT", varchar()),
            meta("IS_NULLABLE", varchar()),
            meta("DATA_TYPE", varchar()),
            meta("CHARACTER_MAXIMUM_LENGTH", int()),
            meta("NUMERIC_PRECISION", int()),
            meta("NUMERIC_SCALE", int()),
            meta("COLUMN_TYPE", varchar()),
            meta("COLUMN_KEY", varchar()),
            meta("EXTRA", varchar()),
        ],
        IsTable::Statistics => vec![
            meta("TABLE_CATALOG", varchar()),
            meta("TABLE_SCHEMA", varchar()),
            meta("TABLE_NAME", varchar()),
            meta("NON_UNIQUE", int()),
            meta("INDEX_SCHEMA", varchar()),
            meta("INDEX_NAME", varchar()),
            meta("SEQ_IN_INDEX", int()),
            meta("COLUMN_NAME", varchar()),
            meta("COLLATION", varchar()),
            meta("INDEX_TYPE", varchar()),
        ],
        IsTable::TableConstraints => vec![
            meta("CONSTRAINT_CATALOG", varchar()),
            meta("CONSTRAINT_SCHEMA", varchar()),
            meta("CONSTRAINT_NAME", varchar()),
            meta("TABLE_SCHEMA", varchar()),
            meta("TABLE_NAME", varchar()),
            meta("CONSTRAINT_TYPE", varchar()),
        ],
        IsTable::KeyColumnUsage => vec![
            meta("CONSTRAINT_CATALOG", varchar()),
            meta("CONSTRAINT_SCHEMA", varchar()),
            meta("CONSTRAINT_NAME", varchar()),
            meta("TABLE_CATALOG", varchar()),
            meta("TABLE_SCHEMA", varchar()),
            meta("TABLE_NAME", varchar()),
            meta("COLUMN_NAME", varchar()),
            meta("ORDINAL_POSITION", int()),
        ],
        IsTable::Views => vec![
            meta("TABLE_CATALOG", varchar()),
            meta("TABLE_SCHEMA", varchar()),
            meta("TABLE_NAME", varchar()),
            meta("VIEW_DEFINITION", varchar()),
            meta("CHECK_OPTION", varchar()),
            meta("IS_UPDATABLE", varchar()),
        ],
    }
}

/// Canonical-type to MySQL type-name mapping. APPROXIMATION (tracked in
/// A0.5): the canonical catalog does not yet record the declared type text,
/// so Oracle NUMBER and MySQL INT both arrive as canonical integers and the
/// mapping is one-directional. Declared-type preservation is the designed
/// fix, mandated by invariant 2.
fn mysql_type_name(data_type: &DataType) -> &'static str {
    match data_type {
        DataType::Int64 => "bigint",
        DataType::Float64 => "double",
        DataType::Decimal { .. } => "decimal",
        DataType::Varchar { .. } => "varchar",
        // Canonical Timestamp covers MySQL DATETIME(fsp) exactly; Oracle
        // DATE has no MySQL analogue and renders as its closest cousin
        // under cross-dialect inspection — never the reverse mapping.
        DataType::Timestamp { .. } | DataType::Date => "datetime",
        DataType::TimestampTz { .. } => "timestamp",
        DataType::Time { .. } => "time",
        // MySQL has no interval columns; a cross-dialect view shows text.
        DataType::IntervalYm { .. } | DataType::IntervalDs { .. } => "varchar",
        DataType::DateOnly => "date",
        DataType::Bytes => "varbinary",
        DataType::Bool => "tinyint",
    }
}

fn mysql_column_type(data_type: &DataType) -> String {
    match data_type {
        DataType::Varchar { max_len: Some(len) } => format!("varchar({len})"),
        DataType::Varchar { max_len: None } => "varchar(65535)".to_string(),
        DataType::Decimal { precision, scale } => match (precision, scale) {
            (Some(p), Some(s)) => format!("decimal({p},{s})"),
            (Some(p), None) => format!("decimal({p})"),
            _ => "decimal(10,0)".to_string(),
        },
        DataType::Bytes => "varbinary(65535)".to_string(),
        other => mysql_type_name(other).to_string(),
    }
}

/// Collect the distinct object namespaces visible in the catalog. MySQL
/// schemata are namespaces, NOT users — the canonical catalog already keys
/// objects by namespace without assuming schema-equals-user.
fn distinct_schemas(catalog: &CatalogState) -> Vec<String> {
    let mut schemas: Vec<String> = Vec::new();
    for table in catalog.tables() {
        if !schemas.contains(&table.schema) {
            schemas.push(table.schema.clone());
        }
    }
    for view in catalog.views() {
        if !schemas.contains(&view.schema) {
            schemas.push(view.schema.clone());
        }
    }
    schemas.sort();
    schemas
}

fn v(text: impl Into<String>) -> Value {
    Value::Varchar(text.into())
}

fn scan_rows(
    table: IsTable,
    catalog: &CatalogState,
    session_schema: &str,
) -> Result<Vec<Row>, DbError> {
    let mut rows = Vec::new();
    match table {
        IsTable::Schemata => {
            let mut schemas = distinct_schemas(catalog);
            // The session schema exists as a namespace even when empty —
            // MySQL shows created databases whether or not they hold tables.
            if !schemas.iter().any(|s| s == session_schema) {
                schemas.push(session_schema.to_string());
                schemas.sort();
            }
            for schema in schemas {
                rows.push(Row::new(vec![
                    v("def"),
                    v(schema),
                    v("utf8mb4"),
                    v("utf8mb4_0900_ai_ci"),
                    Value::Null,
                ]));
            }
        }
        IsTable::Tables => {
            for table in catalog.tables() {
                rows.push(Row::new(vec![
                    v("def"),
                    v(table.schema.clone()),
                    // MySQL representations display the declared spelling —
                    // the canonical key is only a resolution artifact.
                    v(table.display_spelling().to_string()),
                    v("BASE TABLE"),
                    v("TrixDB"),
                    Value::Null,
                    Value::Null,
                ]));
            }
            for view in catalog.views() {
                rows.push(Row::new(vec![
                    v("def"),
                    v(view.schema.clone()),
                    v(view.display_spelling().to_string()),
                    v("VIEW"),
                    Value::Null,
                    Value::Null,
                    Value::Null,
                ]));
            }
        }
        IsTable::Columns => {
            for table in catalog.tables() {
                let pk_columns: Vec<usize> = table.primary_key.clone();
                let mut ordinal = 0i64;
                for (idx, column) in table.columns.iter().filter(|c| !c.hidden).enumerate() {
                    ordinal += 1;
                    let key = if pk_columns.contains(&idx) {
                        "PRI"
                    } else if table.indexes.iter().any(|i| {
                        i.unique && i.columns.len() == 1 && i.columns[0].column_idx == idx
                    }) {
                        "UNI"
                    } else {
                        ""
                    };
                    rows.push(Row::new(vec![
                        v("def"),
                        v(table.schema.clone()),
                        v(table.display_spelling().to_string()),
                        v(column.display_spelling().to_string()),
                        Value::Int64(ordinal),
                        column
                            .default_sql
                            .as_ref()
                            .map(|d| v(d.clone()))
                            .unwrap_or(Value::Null),
                        v(if column.nullable { "YES" } else { "NO" }),
                        v(mysql_type_name(&column.data_type)),
                        match column.data_type {
                            DataType::Varchar { max_len: Some(len) } => Value::Int64(i64::from(len)),
                            _ => Value::Null,
                        },
                        match column.data_type {
                            DataType::Int64 => Value::Int64(19),
                            DataType::Decimal { precision: Some(p), .. } => Value::Int64(i64::from(p)),
                            _ => Value::Null,
                        },
                        match column.data_type {
                            DataType::Decimal { scale: Some(s), .. } => Value::Int64(i64::from(s)),
                            _ => Value::Null,
                        },
                        v(mysql_column_type(&column.data_type)),
                        v(key),
                        v(""),
                    ]));
                }
            }
            // MySQL information_schema.COLUMNS includes view columns. View
            // definitions carry their resolved column list, so the rows are
            // real rather than fabricated — the audit-b10419b gap.
            for view in catalog.views() {
                let mut ordinal = 0i64;
                for column in &view.columns {
                    ordinal += 1;
                    rows.push(Row::new(vec![
                        v("def"),
                        v(view.schema.clone()),
                        v(view.display_spelling().to_string()),
                        v(column.display_spelling().to_string()),
                        Value::Int64(ordinal),
                        column
                            .default_sql
                            .as_ref()
                            .map(|d| v(d.clone()))
                            .unwrap_or(Value::Null),
                        v(if column.nullable { "YES" } else { "NO" }),
                        v(mysql_type_name(&column.data_type)),
                        Value::Null,
                        Value::Null,
                        Value::Null,
                        v(mysql_column_type(&column.data_type)),
                        v(""),
                        v(""),
                    ]));
                }
            }
        }
        IsTable::Statistics => {
            for table in catalog.tables() {
                for index in &table.indexes {
                    for (seq, index_column) in index.columns.iter().enumerate() {
                        let column = &table.columns[index_column.column_idx];
                        rows.push(Row::new(vec![
                            v("def"),
                            v(table.schema.clone()),
                            v(table.display_spelling().to_string()),
                            Value::Int64(if index.unique { 0 } else { 1 }),
                            v(table.schema.clone()),
                            v(if index.spelling.is_empty() {
                                // PRIMARY is MySQL's canonical name for the
                                // primary key index; other synthetic names
                                // surface as their canonical key.
                                if index.is_primary_alias() {
                                    "PRIMARY".to_string()
                                } else {
                                    index.name.clone()
                                }
                            } else {
                                index.spelling.clone()
                            }),
                            Value::Int64(seq as i64 + 1),
                            v(column.display_spelling().to_string()),
                            v(if index_column.desc { "D" } else { "A" }),
                            v("BTREE"),
                        ]));
                    }
                }
            }
        }
        IsTable::TableConstraints => {
            // Same provenance rule as the Oracle dictionary: only indexes
            // backing declared constraints appear — a standalone CREATE
            // UNIQUE INDEX is not a constraint in MySQL either.
            for table in catalog.tables() {
                for index in &table.indexes {
                    let Some(provenance) = index.constraint else {
                        continue;
                    };
                    let constraint_type = match provenance {
                        crate::catalog::ConstraintProvenance::PrimaryKey => "PRIMARY KEY",
                        crate::catalog::ConstraintProvenance::Unique => "UNIQUE",
                    };
                    rows.push(Row::new(vec![
                        v("def"),
                        v(table.schema.clone()),
                        v(if index.is_primary_alias() {
                            "PRIMARY".to_string()
                        } else if index.spelling.is_empty() {
                            index.name.clone()
                        } else {
                            index.spelling.clone()
                        }),
                        v(table.schema.clone()),
                        v(table.display_spelling().to_string()),
                        v(constraint_type),
                    ]));
                }
            }
        }
        IsTable::KeyColumnUsage => {
            for table in catalog.tables() {
                for index in &table.indexes {
                    if index.constraint.is_none() {
                        continue;
                    }
                    for (ordinal, index_column) in index.columns.iter().enumerate() {
                        let column = &table.columns[index_column.column_idx];
                        rows.push(Row::new(vec![
                            v("def"),
                            v(table.schema.clone()),
                            v(if index.is_primary_alias() {
                                "PRIMARY".to_string()
                            } else if index.spelling.is_empty() {
                                index.name.clone()
                            } else {
                                index.spelling.clone()
                            }),
                            v("def"),
                            v(table.schema.clone()),
                            v(table.display_spelling().to_string()),
                            v(column.display_spelling().to_string()),
                            Value::Int64(ordinal as i64 + 1),
                        ]));
                    }
                }
            }
        }
        IsTable::Views => {
            for view in catalog.views() {
                rows.push(Row::new(vec![
                    v("def"),
                    v(view.schema.clone()),
                    v(view.display_spelling().to_string()),
                    v(view.query_sql.clone()),
                    v("NONE"),
                    v("YES"),
                ]));
            }
        }
    }
    Ok(rows)
}

struct IsRelation {
    table: IsTable,
}

impl SystemRelation for IsRelation {
    fn columns(&self) -> Vec<ColumnMeta> {
        schema(self.table)
    }

    fn scan(
        &self,
        ctx: &ScanContext<'_>,
        projection: Option<&[usize]>,
    ) -> Result<RowStream, DbError> {
        let rows = scan_rows(self.table, ctx.catalog, &ctx.session.schema)?;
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

/// The MySQL system relation provider. Resolution requires explicit
/// information_schema qualification — matching real MySQL, where the
/// dictionary lives in its own schema and unqualified names are user
/// objects.
pub struct MySqlSystemRelations;

pub static MYSQL_PROVIDER: MySqlSystemRelations = MySqlSystemRelations;

impl SystemRelationProvider for MySqlSystemRelations {
    fn resolve(
        &self,
        parts: &[String],
        _session: &crate::config::SessionConfig,
    ) -> Option<ResolvedSystemRelation> {
        let name = match parts {
            [schema, name] if schema == "INFORMATION_SCHEMA" => name.clone(),
            _ => return None,
        };
        let table = relation_for_name(&name)?;
        Some(ResolvedSystemRelation {
            relation: Arc::new(IsRelation { table }),
            qualifier: format!("information_schema.{name}"),
        })
    }
}

// Transaction is part of the scan context contract; the proof provider's
// rows derive from the immutable committed catalog state, which is itself
// transaction-consistent. The binding is retained for providers whose
// content depends on uncommitted transactional state.
#[allow(dead_code)]
fn _assert_txn_in_context<'a>(ctx: &ScanContext<'a>) -> &'a Transaction {
    ctx.txn
}

// ---------------------------------------------------------------------------
// SHOW statements — MySQL meta-grammar executed over canonical catalog state
// ---------------------------------------------------------------------------

/// SQL LIKE matcher for the SHOW filters: `%` any run, `_` one character,
/// everything else literal. Case-insensitive per MySQL SHOW semantics.
fn like_matches(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.to_uppercase().chars().collect();
    let text: Vec<char> = text.to_uppercase().chars().collect();
    fn inner(p: &[char], t: &[char]) -> bool {
        match (p.first(), t.first()) {
            (Some('%'), _) => {
                inner(&p[1..], t) || (!t.is_empty() && inner(p, &t[1..]))
            }
            (Some('_'), Some(_)) => inner(&p[1..], &t[1..]),
            (Some(pc), Some(tc)) => pc == tc && inner(&p[1..], &t[1..]),
            (None, None) => true,
            (None, Some(_)) => false,
            (Some(_), None) => false,
        }
    }
    inner(&pattern, &text)
}

fn like_filter(
    options: &sqlparser::ast::ShowStatementOptions,
) -> Result<Option<String>, DbError> {
    use sqlparser::ast::{ShowStatementFilter, ShowStatementFilterPosition};
    let filter = match &options.filter_position {
        None => return Ok(None),
        Some(ShowStatementFilterPosition::Infix(f))
        | Some(ShowStatementFilterPosition::Suffix(f)) => f,
    };
    match filter {
        ShowStatementFilter::Like(pattern) => Ok(Some(pattern.clone())),
        other => Err(DbError::Unsupported(format!(
            "SHOW filter form `{other}` is not implemented (LIKE is)"
        ))),
    }
}

fn unsupported_show(detail: &str) -> DbError {
    DbError::Unsupported(format!(
        "SHOW form not implemented in the MySQL proof provider: {detail}"
    ))
}

fn show_table_key(
    name: &sqlparser::ast::ObjectName,
) -> String {
    name.0
        .iter()
        .filter_map(|part| part.as_ident())
        .next_back()
        .map(|ident| crate::ident::normalize_ident(ident, crate::config::Dialect::MySql))
        .unwrap_or_default()
}

/// Execute one SHOW statement against canonical catalog state. Output shapes
/// are the MySQL presentations — single-purpose result sets, distinct from
/// information_schema relations but derived from the same catalog. Returns
/// `(columns, rows)` for the session layer to wrap in a cursor.
pub fn execute_show(
    statement: &sqlparser::ast::Statement,
    catalog: &CatalogState,
    session_schema: &str,
) -> Result<(Vec<ColumnMeta>, Vec<Row>), DbError> {
    use sqlparser::ast::{ShowCreateObject, Statement};
    match statement {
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
            let filter = like_filter(show_options)?;
            let schema = session_schema.to_string();
            let column_name = format!("Tables_in_{schema}");
            let mut columns = vec![meta(&column_name, varchar())];
            if *full {
                columns.push(meta("Table_type", varchar()));
            }
            let mut rows = Vec::new();
            for table in catalog.tables() {
                if table.schema != schema {
                    continue;
                }
                let name = table.display_spelling().to_string();
                if let Some(pattern) = &filter
                    && !like_matches(pattern, &name)
                {
                    continue;
                }
                let mut values = vec![v(name)];
                if *full {
                    values.push(v("BASE TABLE"));
                }
                rows.push(Row::new(values));
            }
            for view in catalog.views() {
                if view.schema != schema {
                    continue;
                }
                let name = view.display_spelling().to_string();
                if let Some(pattern) = &filter
                    && !like_matches(pattern, &name)
                {
                    continue;
                }
                let mut values = vec![v(name)];
                if *full {
                    values.push(v("VIEW"));
                }
                rows.push(Row::new(values));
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
            if *extended || *full {
                return Err(unsupported_show("EXTENDED/FULL SHOW COLUMNS"));
            }
            let table_name = show_options
                .show_in
                .as_ref()
                .and_then(|show_in| show_in.parent_name.as_ref())
                .map(show_table_key);
            let Some(table_key) = table_name.filter(|key| !key.is_empty()) else {
                return Err(DbError::Syntax("SHOW COLUMNS requires a table name".into()));
            };
            let filter = like_filter(show_options)?;
            let table = catalog
                .table(session_schema, &table_key)
                .ok_or_else(|| DbError::TableNotFound(format!("{session_schema}.{table_key}")))?;
            let columns = vec![
                meta("Field", varchar()),
                meta("Type", varchar()),
                meta("Null", varchar()),
                meta("Key", varchar()),
                meta("Default", varchar()),
                meta("Extra", varchar()),
            ];
            let mut rows = Vec::new();
            for (idx, column) in table.columns.iter().enumerate().filter(|(_, c)| !c.hidden) {
                if let Some(pattern) = &filter
                    && !like_matches(pattern, column.display_spelling())
                {
                    continue;
                }
                let key = if table.primary_key.contains(&idx) {
                    "PRI"
                } else if table.indexes.iter().any(|i| {
                    i.unique && i.columns.len() == 1 && i.columns[0].column_idx == idx
                }) {
                    "UNI"
                } else {
                    ""
                };
                rows.push(Row::new(vec![
                    v(column.display_spelling().to_string()),
                    v(mysql_column_type(&column.data_type)),
                    v(if column.nullable { "YES" } else { "NO" }),
                    v(key),
                    column
                        .default_sql
                        .as_ref()
                        .map(|d| v(d.clone()))
                        .unwrap_or(Value::Null),
                    v(""),
                ]));
            }
            Ok((columns, rows))
        }
        Statement::ShowCreate { obj_type, obj_name } => {
            if *obj_type != ShowCreateObject::Table {
                return Err(unsupported_show("only SHOW CREATE TABLE"));
            }
            let table_key = show_table_key(obj_name);
            let table = catalog
                .table(session_schema, &table_key)
                .ok_or_else(|| DbError::TableNotFound(format!("{session_schema}.{table_key}")))?;
            let columns = vec![meta("Table", varchar()), meta("Create Table", varchar())];
            let mut ddl = format!("CREATE TABLE `{}` (\n", table.display_spelling());
            let mut lines = Vec::new();
            for column in table.columns.iter().filter(|c| !c.hidden) {
                let mut line = format!(
                    "  `{}` {}",
                    column.display_spelling(),
                    mysql_column_type(&column.data_type)
                );
                if !column.nullable {
                    line.push_str(" NOT NULL");
                }
                if let Some(default) = &column.default_sql {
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
            // UNIQUE KEY for unique indexes, KEY for non-unique — declared
            // constraints and bare indexes alike, since index visibility is
            // provenance-independent. The primary-key alias is row-key
            // backed and never a secondary entry.
            for index in &table.indexes {
                if !index.is_physical_secondary() {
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
                let keyword = if index.unique { "UNIQUE KEY" } else { "KEY" };
                // MySQL displays the declared spelling, never the canonical
                // resolution key — exactly why spelling is captured.
                let display = if index.spelling.is_empty() {
                    &index.name
                } else {
                    &index.spelling
                };
                lines.push(format!(
                    "  {} `{}` ({})",
                    keyword,
                    display,
                    cols.join(",")
                ));
            }
            ddl.push_str(&lines.join(",\n"));
            ddl.push_str("\n) ENGINE=TrixDB");
            Ok((
                columns,
                vec![Row::new(vec![
                    v(table.display_spelling().to_string()),
                    v(ddl),
                ])],
            ))
        }
        _ => Err(unsupported_show("unknown SHOW statement")),
    }
}

