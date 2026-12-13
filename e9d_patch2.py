path = "crates/trixdb-sql/src/dml.rs"
src = open(path, encoding="utf-8").read()

# Replace the insert() preamble: validation + table resolution + target
# columns collapse into InsertProgram::compile.
old = """    let storage = env.storage;
    let catalog = env.catalog;
    let live_catalog = env.live_catalog;
    let binds = inputs.values;
    let layout = inputs.layout;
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
    let input_rows = insert_input_rows(
        txn,
        storage,
        catalog,
        config,
        binds,
        layout,
        insert,
        target_columns.len(),
        sequence_currval,
        env.cancel.clone(),
    )
    .await?;"""
new = """    let storage = env.storage;
    let catalog = env.catalog;
    let live_catalog = env.live_catalog;
    let binds = inputs.values;
    let layout = inputs.layout;
    let program = InsertProgram::compile(catalog, config, insert)?;
    let table = std::sync::Arc::clone(&program.table);
    let target_columns = &program.target_columns;
    let input_rows = insert_input_rows(
        txn,
        storage,
        catalog,
        config,
        binds,
        layout,
        insert,
        target_columns.len(),
        sequence_currval,
        env.cancel.clone(),
    )
    .await?;"""
assert src.count(old) == 1, "preamble"
src = src.replace(old, new)

# The row loop: prepare through the compiled program.
old = """        let row = prepare_insert_row(
            storage,
            catalog,
            &table,
            &target_columns,
            &input,
            rowid,
            sequence_currval,
        )
        .await?;"""
new = """        let row = program
            .prepare_row(storage, catalog, &input, rowid, sequence_currval)
            .await?;"""
assert src.count(old) == 1, "prepare call"
src = src.replace(old, new)

open(path, "w", encoding="utf-8", newline="\n").write(src)
print("part 2 done")
