path = "crates/trixdb-sql/src/dml.rs"
src = open(path, encoding="utf-8").read()

# --- Part 1: InsertProgram struct + compile + prepare_row ---
anchor = "fn insert_target_columns("
program = '''/// Compiled immutable insert program (E9d): table resolution, target column
/// layout and per-column default expressions compile once per statement or
/// batch under the table's creation context. Per-row work re-evaluates
/// clocks, sequences and values at the row boundary — compile caching never
/// caches their RESULTS, only the immutable programs.
pub(crate) struct InsertProgram {
    pub(crate) table: std::sync::Arc<TableDef>,
    pub(crate) target_columns: Vec<usize>,
    defaults: Vec<Option<crate::expr::BoundExpr>>,
    pub(crate) needs_rowid: bool,
}

impl InsertProgram {
    pub(crate) fn compile(
        catalog: &crate::catalog::CatalogState,
        config: &SessionConfig,
        insert: &Insert,
    ) -> Result<Self, DbError> {
        if insert.ignore
            || insert.overwrite
            || insert.partitioned.is_some()
            || !insert.after_columns.is_empty()
            || insert.on.is_some()
            || insert.returning.is_some()
            || insert.output.is_some()
            || !insert.assignments.is_empty()
            || insert.replace_into
            || insert.multi_table_insert_type.is_some()
            || !insert.multi_table_into_clauses.is_empty()
            || !insert.multi_table_when_clauses.is_empty()
            || insert.multi_table_else_clause.is_some()
        {
            return Err(DbError::Unsupported(
                "unsupported INSERT form for embedded Oracle v1".into(),
            ));
        }
        let TableObject::TableName(table_name) = &insert.table else {
            return Err(DbError::Unsupported(
                "INSERT into table functions/subqueries is not supported".into(),
            ));
        };
        let parts = object_name_parts(table_name, config)?;
        let (schema, name) = resolve_schema_name(&parts, config);
        if catalog.table(&schema, &name).is_none() && catalog.view(&schema, &name).is_some() {
            return Err(DbError::Unsupported(
                "DML through views is not supported".into(),
            ));
        }
        let table = catalog
            .table(&schema, &name)
            .ok_or_else(|| DbError::TableNotFound(format!("{schema}.{name}")))?;
        let target_columns = insert_target_columns(&table, insert, config)?;
        // Column defaults compile once here: they are stored expressions
        // re-parsed and re-bound under the table's creation context (D3.5),
        // never the caller's session language. Sequence catalog identities
        // resolve once; allocation and evaluation stay per-row.
        let mut defaults = Vec::with_capacity(table.columns.len());
        for column in &table.columns {
            if let Some(default_sql) = &column.default_sql {
                let creation_config = table.creation.binding_config();
                let expr = parse_default_expr(default_sql, &creation_config)?;
                let mut binder =
                    Binder::new(&[], &creation_config, crate::params::BindLayout::empty());
                binder.allow_sequence_refs = true;
                let bound = binder.bind(&expr, &crate::expr::Scope::default())?;
                let bound = crate::seqproj::resolve_dml_sequence_refs(vec![bound], catalog)?
                    .into_iter()
                    .next()
                    .expect("one in one out");
                defaults.push(Some(bound));
            } else {
                defaults.push(None);
            }
        }
        let needs_rowid = table
            .columns
            .iter()
            .any(|column| column.hidden && column.name == "_ROWID");
        Ok(Self {
            table,
            target_columns,
            defaults,
            needs_rowid,
        })
    }

    /// Prepare one physical row from input cells using the compiled default
    /// programs: sequences allocate and expressions evaluate at this row's
    /// boundary, exactly as the uncached path did per row.
    pub(crate) async fn prepare_row(
        &self,
        storage: &Storage,
        catalog: &crate::catalog::CatalogState,
        input: &[InputCell],
        rowid: Option<i64>,
        sequence_currval: &mut crate::seqproj::SequenceCurrval,
    ) -> Result<Vec<Value>, DbError> {
        let table = &self.table;
        if input.len() != self.target_columns.len() {
            return Err(DbError::TypeMismatch(format!(
                "INSERT input has {} values but target expects {}",
                input.len(),
                self.target_columns.len()
            )));
        }
        // Build the assignment map once: every non-hidden column is either
        // supplied or omitted. Defaults apply only to omitted columns and the
        // DEFAULT keyword — never to a supplied NULL (Q2.1).
        let mut assignments: Vec<InputCell> = vec![InputCell::Omitted; table.columns.len()];
        for (column_idx, cell) in self.target_columns.iter().zip(input) {
            assignments[*column_idx] = cell.clone();
        }
        let mut row = vec![Value::Null; table.columns.len()];
        for (index, column) in table.columns.iter().enumerate() {
            if column.hidden {
                continue;
            }
            match &assignments[index] {
                InputCell::Supplied(value) => {
                    row[index] = coerce_value(value.clone(), &column.data_type)?;
                }
                InputCell::Omitted | InputCell::DefaultKeyword => {
                    if let Some(bound) = &self.defaults[index] {
                        let materialized = crate::seqproj::allocate_for_row_exprs(
                            storage,
                            catalog,
                            std::slice::from_ref(bound),
                            sequence_currval,
                        )
                        .await?;
                        let value = materialized
                            .iter()
                            .next()
                            .expect("one in one out")
                            .eval(&Row::new(Vec::new()), None)?;
                        row[index] = coerce_value(value, &column.data_type)?;
                    }
                }
            }
        }
        for (index, column) in table.columns.iter().enumerate() {
            if column.hidden && column.name == "_ROWID" {
                row[index] = Value::Int64(rowid.ok_or_else(|| {
                    DbError::Internal("missing preallocated hidden rowid".into())
                })?);
            }
        }
        validate_not_null(table, &row)?;
        Ok(row)
    }
}

fn insert_target_columns('''
assert src.count(anchor) == 1, "anchor"
src = src.replace(anchor, program, 1)

open(path, "w", encoding="utf-8", newline="\n").write(src)
print("part 1 done")
