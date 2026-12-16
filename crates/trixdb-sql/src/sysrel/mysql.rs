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

use crate::catalog::{CatalogState, ConstraintProvenance, DeleteRule, TableDef, ViewDef};
use crate::security::{Access, ObjectClass, ObjectRef};
use crate::sysrel::{
    ResolvedSystemRelation, RowStream, ScanContext, SystemRelation, SystemRelationProvider,
    project_row, scan_access, session_user,
};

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
            meta("REFERENCED_TABLE_SCHEMA", varchar()),
            meta("REFERENCED_TABLE_NAME", varchar()),
            meta("REFERENCED_COLUMN_NAME", varchar()),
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

/// Canonical-type to MySQL type-name mapping.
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
        DataType::Blob => "longblob",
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
        DataType::TimestampLtz { .. } => "timestamp",
    }
}

/// `COLUMN_TYPE`: the declared MySQL type, else the closest to the canonical one.
fn column_type_of(column: &crate::catalog::ColumnDef) -> String {
    if column.declared.is_empty() {
        mysql_column_type(&column.data_type)
    } else {
        column.declared.clone()
    }
}

/// `DATA_TYPE`: the declared type without width, modifiers or members.
fn data_type_of(column: &crate::catalog::ColumnDef) -> String {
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
        DataType::Varchar { max_len: Some(len) } => format!("varchar({len})"),
        DataType::Varchar { max_len: None } => "varchar(65535)".to_string(),
        DataType::Decimal { precision, scale } => match (precision, scale) {
            (Some(p), Some(s)) => format!("decimal({p},{s})"),
            (Some(p), None) => format!("decimal({p})"),
            _ => "decimal(10,0)".to_string(),
        },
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

fn can_see(
    user: &str,
    access: Option<&Access<'_>>,
    class: ObjectClass,
    id: u32,
    owner: &str,
    name: &str,
) -> bool {
    if owner == user {
        return true;
    }
    match access {
        None => true,
        Some(acc) => acc.sees(&ObjectRef {
            class,
            id,
            owner: owner.to_string(),
            name: name.to_string(),
        }),
    }
}

fn visible_tables(
    catalog: &CatalogState,
    user: &str,
    access: Option<&Access<'_>>,
) -> Vec<Arc<TableDef>> {
    catalog
        .tables()
        .filter(|t| can_see(user, access, ObjectClass::Table, t.id, &t.schema, &t.name))
        .cloned()
        .collect()
}

fn visible_views(
    catalog: &CatalogState,
    user: &str,
    access: Option<&Access<'_>>,
) -> Vec<Arc<ViewDef>> {
    catalog
        .views()
        .filter(|v| can_see(user, access, ObjectClass::View, v.id, &v.schema, &v.name))
        .cloned()
        .collect()
}

fn visible_schemas(
    catalog: &CatalogState,
    user: &str,
    session_schema: &str,
    access: Option<&Access<'_>>,
) -> Vec<String> {
    let mut schemas: Vec<String> = Vec::new();
    for table in catalog.tables() {
        if can_see(
            user,
            access,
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
        if can_see(
            user,
            access,
            ObjectClass::View,
            view.id,
            &view.schema,
            &view.name,
        ) && !schemas.contains(&view.schema)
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

fn build_column_row(
    schema_name: &str,
    object_spelling: &str,
    column: &crate::catalog::ColumnDef,
    ordinal: i64,
    key: &str,
) -> Row {
    Row::new(vec![
        v("def"),
        v(shown(schema_name)),
        v(object_spelling),
        v(column.display_spelling()),
        Value::Int64(ordinal),
        column
            .default_sql
            .as_ref()
            .map(|d| v(d.clone()))
            .unwrap_or(Value::Null),
        v(if column.nullable { "YES" } else { "NO" }),
        v(data_type_of(column)),
        match column.data_type {
            DataType::Varchar { max_len: Some(len) } => Value::Int64(i64::from(len)),
            _ => Value::Null,
        },
        match column.data_type {
            DataType::Int64 => Value::Int64(19),
            DataType::Decimal {
                precision: Some(p), ..
            } => Value::Int64(i64::from(p)),
            _ => Value::Null,
        },
        match column.data_type {
            DataType::Decimal { scale: Some(s), .. } => Value::Int64(i64::from(s)),
            _ => Value::Null,
        },
        v(column_type_of(column)),
        v(key),
        v(""),
    ])
}

fn index_display_name(index: &crate::catalog::IndexDef) -> String {
    if index.is_primary_alias() && index.spelling.is_empty() {
        "PRIMARY".to_string()
    } else if index.spelling.is_empty() {
        index.name.clone()
    } else {
        index.spelling.clone()
    }
}

fn constraint_index_name(index: &crate::catalog::IndexDef) -> String {
    if index.is_primary_alias() {
        "PRIMARY".to_string()
    } else if index.spelling.is_empty() {
        index.name.clone()
    } else {
        index.spelling.clone()
    }
}

struct MysqlCursor {
    table: IsTable,
    projection: Option<Vec<usize>>,
    tables: Vec<Arc<TableDef>>,
    views: Vec<Arc<ViewDef>>,
    static_rows: std::vec::IntoIter<Row>,
    phase: u8,
    idx: usize,
    sub_idx: usize,
    sub_sub_idx: usize,
    ordinal: i64,
}

impl MysqlCursor {
    fn open(
        table: IsTable,
        catalog: &CatalogState,
        ctx: &ScanContext<'_>,
        projection: Option<&[usize]>,
    ) -> Result<Self, DbError> {
        let proj = projection.map(|p| p.to_vec());
        if ctx.explain_only {
            return Ok(Self::empty(table, proj));
        }
        let user = session_user(ctx.session);
        let access = scan_access(catalog, &ctx.rights)?;
        let access_ref = access.as_ref();

        let mut tables = Vec::new();
        let mut views = Vec::new();
        let mut static_rows = Vec::new();

        match table {
            IsTable::Schemata => {
                for schema_name in visible_schemas(catalog, user, &ctx.session.schema, access_ref) {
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
                tables = visible_tables(catalog, user, access_ref);
                views = visible_views(catalog, user, access_ref);
            }
            IsTable::Statistics | IsTable::TableConstraints | IsTable::KeyColumnUsage => {
                tables = visible_tables(catalog, user, access_ref);
            }
            IsTable::Views => {
                views = visible_views(catalog, user, access_ref);
            }
        }

        Ok(Self {
            table,
            projection: proj,
            tables,
            views,
            static_rows: static_rows.into_iter(),
            phase: 0,
            idx: 0,
            sub_idx: 0,
            sub_sub_idx: 0,
            ordinal: 0,
        })
    }

    fn empty(table: IsTable, projection: Option<Vec<usize>>) -> Self {
        Self {
            table,
            projection,
            tables: Vec::new(),
            views: Vec::new(),
            static_rows: Vec::new().into_iter(),
            phase: 0,
            idx: 0,
            sub_idx: 0,
            sub_sub_idx: 0,
            ordinal: 0,
        }
    }

    fn project(&self, row: Row) -> Row {
        if self.projection.is_none() {
            row
        } else {
            Row::new(project_row(row.values, self.projection.as_deref()))
        }
    }

    fn next_row(&mut self, catalog: &CatalogState) -> Option<Row> {
        let row = match self.table {
            IsTable::Schemata => self.static_rows.next(),
            IsTable::Tables => {
                if self.phase == 0 {
                    if let Some(table) = self.tables.get(self.idx) {
                        self.idx += 1;
                        return Some(self.project(Row::new(vec![
                            v("def"),
                            v(shown(&table.schema)),
                            v(table.display_spelling()),
                            v("BASE TABLE"),
                            v("TrixDB"),
                            Value::Null,
                            Value::Null,
                        ])));
                    }
                    self.phase = 1;
                    self.idx = 0;
                }
                let view = self.views.get(self.idx)?;
                self.idx += 1;
                Some(Row::new(vec![
                    v("def"),
                    v(shown(&view.schema)),
                    v(view.display_spelling()),
                    v("VIEW"),
                    Value::Null,
                    Value::Null,
                    Value::Null,
                ]))
            }
            IsTable::Views => {
                let view = self.views.get(self.idx)?;
                self.idx += 1;
                Some(Row::new(vec![
                    v("def"),
                    v(shown(&view.schema)),
                    v(view.display_spelling()),
                    v(view.query_sql.clone()),
                    v("NONE"),
                    v("YES"),
                ]))
            }
            IsTable::Columns => self.next_column(),
            IsTable::Statistics => self.next_statistic(),
            IsTable::TableConstraints => self.next_table_constraint(),
            IsTable::KeyColumnUsage => self.next_key_column_usage(catalog),
        }?;
        Some(self.project(row))
    }

    fn next_column(&mut self) -> Option<Row> {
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
                        } else {
                            ""
                        };
                        return Some(build_column_row(
                            &table.schema,
                            table.display_spelling(),
                            column,
                            self.ordinal,
                            key,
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
            return Some(Row::new(vec![
                v("def"),
                v(shown(&table.schema)),
                v(table.display_spelling()),
                Value::Int64(if index.unique { 0 } else { 1 }),
                v(shown(&table.schema)),
                v(index_display_name(index)),
                Value::Int64(seq),
                v(column.display_spelling()),
                v(if index_column.desc { "D" } else { "A" }),
                v("BTREE"),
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
                        let Some(provenance) = index.constraint else {
                            continue;
                        };
                        let constraint_type = match provenance {
                            ConstraintProvenance::PrimaryKey => "PRIMARY KEY",
                            ConstraintProvenance::Unique => "UNIQUE",
                        };
                        return Some(Row::new(vec![
                            v("def"),
                            v(shown(&table.schema)),
                            v(constraint_index_name(index)),
                            v(shown(&table.schema)),
                            v(table.display_spelling()),
                            v(constraint_type),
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
                            v(check.name.clone()),
                            v(shown(&table.schema)),
                            v(table.display_spelling()),
                            v("CHECK"),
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
                            v(fk.name.clone()),
                            v(shown(&table.schema)),
                            v(table.display_spelling()),
                            v("FOREIGN KEY"),
                        ]));
                    }
                    self.idx += 1;
                    self.phase = 0;
                    self.sub_idx = 0;
                }
            }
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
            return Some(Row::new(vec![
                v("def"),
                v(shown(&table.schema)),
                v(fk.name.clone()),
                v("def"),
                v(shown(&table.schema)),
                v(table.display_spelling()),
                v(column.display_spelling()),
                Value::Int64(pos),
                v(shown(&fk.parent_schema)),
                v(parent_table_spelling),
                parent_col_spelling,
            ]));
        }
    }
}

struct MysqlRowStream {
    catalog: Arc<CatalogState>,
    cursor: MysqlCursor,
    cancel: trixdb_core::cancel::Cancel,
    polled: usize,
}

impl Iterator for MysqlRowStream {
    type Item = Result<Row, DbError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.polled.is_multiple_of(256)
            && let Err(error) = self.cancel.check()
        {
            return Some(Err(error));
        }
        self.polled += 1;
        self.cursor.next_row(&self.catalog).map(Ok)
    }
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
        let mut cursor = MysqlCursor::open(self.table, ctx.catalog, ctx, projection)?;
        if ctx.explain_only {
            return Ok(Box::new(std::iter::empty()));
        }
        if let Some(pin) = &ctx.catalog_pin {
            return Ok(Box::new(MysqlRowStream {
                catalog: Arc::clone(pin),
                cursor,
                cancel: ctx.cancel.clone(),
                polled: 0,
            }));
        }
        let mut rows = Vec::new();
        let mut polled = 0usize;
        while let Some(row) = cursor.next_row(ctx.catalog) {
            if polled.is_multiple_of(256) {
                ctx.cancel.check()?;
            }
            polled += 1;
            rows.push(Ok(row));
        }
        Ok(Box::new(rows.into_iter()))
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
        _session: &crate::config::LanguageState,
    ) -> Option<ResolvedSystemRelation> {
        // Qualification and name rules are owned by the MySQL frontend (G14.B/D).
        let name = trixdb_dialect_mysql::relations::resolve_virtual_relation(parts)?;
        let table = relation_for_name(name)?;
        Some(ResolvedSystemRelation {
            relation: Arc::new(IsRelation { table }),
            qualifier: format!("information_schema.{name}"),
        })
    }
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

fn show_table_key(name: &sqlparser::ast::ObjectName) -> String {
    name.0
        .iter()
        .filter_map(|part| part.as_ident())
        .next_back()
        .map(|ident| crate::ident::normalize_ident(ident, trixdb_core::Dialect::MySql))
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
            let column_name = format!("Tables_in_{}", shown(&schema));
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
            let columns = vec![
                meta("Field", varchar()),
                meta("Type", varchar()),
                meta("Null", varchar()),
                meta("Key", varchar()),
                meta("Default", varchar()),
                meta("Extra", varchar()),
            ];
            let mut rows = Vec::new();
            if let Some(table) = catalog.table(session_schema, &table_key) {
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
                        v(column.display_spelling()),
                        v(column_type_of(column)),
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
            } else if let Some(view) = catalog.view(session_schema, &table_key) {
                for column in &view.columns {
                    if let Some(pattern) = &filter
                        && !like_matches(pattern, column.display_spelling())
                    {
                        continue;
                    }
                    rows.push(Row::new(vec![
                        v(column.display_spelling()),
                        v(column_type_of(column)),
                        v(if column.nullable { "YES" } else { "NO" }),
                        v(""),
                        column
                            .default_sql
                            .as_ref()
                            .map(|d| v(d.clone()))
                            .unwrap_or(Value::Null),
                        v(""),
                    ]));
                }
            } else {
                return Err(DbError::TableNotFound(format!(
                    "{session_schema}.{table_key}"
                )));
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
                    column_type_of(column)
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
                let display = if index.spelling.is_empty() {
                    &index.name
                } else {
                    &index.spelling
                };
                lines.push(format!("  {} `{}` ({})", keyword, display, cols.join(",")));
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
                    fk.name,
                    cols.join(","),
                    parent_name,
                    parent_cols.join(","),
                );
                match fk.on_delete {
                    DeleteRule::NoAction => {}
                    DeleteRule::Cascade => line.push_str(" ON DELETE CASCADE"),
                    DeleteRule::SetNull => line.push_str(" ON DELETE SET NULL"),
                }
                lines.push(line);
            }
            for check in &table.checks {
                lines.push(format!("  CONSTRAINT `{}` CHECK ({})", check.name, check.expr_sql));
            }
            ddl.push_str(&lines.join(",\n"));
            ddl.push_str("\n) ENGINE=TrixDB");
            Ok((
                columns,
                vec![Row::new(vec![v(table.display_spelling()), v(ddl)])],
            ))
        }
        _ => Err(unsupported_show("unknown SHOW statement")),
    }
}
