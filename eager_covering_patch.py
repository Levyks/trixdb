"""Eager-scan covering + flat covering decode plan patch."""

path = "crates/trixdb-sql/src/rowstore.rs"
src = open(path, encoding="utf-8").read()

# --- 1. CoveringLayout: precomputed flat decode slots instead of entry map ---
old = """#[derive(Debug)]
pub struct CoveringLayout {
    /// `(table column index, source)` pairs in arbitrary order — decode
    /// iterates the key in physical order and dispatches through this map.
    #[allow(dead_code)]
    entries: Vec<(usize, CoveringSource)>,
    /// Index column types/directions in key order, copied for decode.
    index_columns: Vec<(trixdb_core::DataType, bool)>,
    /// Primary-key column types in suffix order.
    pk_types: Vec<trixdb_core::DataType>,
    /// Byte length of the index prefix the components follow.
    prefix_len: usize,
}"""
new = """#[derive(Debug)]
pub struct CoveringLayout {
    /// Per index-key position (in key order), the table column that position
    /// decodes into — precomputed so row decode never builds a lookup map
    /// per row (E9c). `None` positions are key components no needed column
    /// uses; they are skipped without decoding.
    index_slot_column: Vec<Option<usize>>,
    /// Per primary-key suffix position (in suffix order), the table column.
    pk_slot_column: Vec<Option<usize>>,
    /// Index column types/directions in key order, copied for decode.
    index_columns: Vec<(trixdb_core::DataType, bool)>,
    /// Primary-key column types in suffix order.
    pk_types: Vec<trixdb_core::DataType>,
    /// Byte length of the index prefix the components follow.
    prefix_len: usize,
}"""
assert src.count(old) == 1, "layout struct"
src = src.replace(old, new)

# --- 2. analyze_covering builds the flat slots ---
old = """    let pk_types = table
        .primary_key
        .iter()
        .map(|position| table.columns[*position].data_type.clone())
        .collect();
    Some(CoveringLayout {
        entries,
        index_columns: index_columns.to_vec(),
        pk_types,
        prefix_len: key_codec::index_prefix(table.id, index.id).len(),
    })
}"""
new = """    let pk_types = table
        .primary_key
        .iter()
        .map(|position| table.columns[*position].data_type.clone())
        .collect();
    let mut index_slot_column = vec![None; index_columns.len()];
    let mut pk_slot_column = vec![None; table.primary_key.len()];
    for (column, source) in entries {
        match source {
            CoveringSource::Index(position) => index_slot_column[position] = Some(column),
            CoveringSource::Pk(position) => pk_slot_column[position] = Some(column),
        }
    }
    Some(CoveringLayout {
        index_slot_column,
        pk_slot_column,
        index_columns: index_columns.to_vec(),
        pk_types,
        prefix_len: key_codec::index_prefix(table.id, index.id).len(),
    })
}"""
assert src.count(old) == 1, "analyze build"
src = src.replace(old, new)

# --- 3. decode_covering_row_impl: flat dispatch, no per-row HashMaps ---
old = """        let mut values = vec![Value::Null; column_count];
        let mut pos = layout.prefix_len;
        // Walk the key in physical order once: index columns in key order,
        // then the primary-key suffix columns in their order. Positions the
        // layout does not need are skipped without decoding.
        let mut wanted: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
        let mut pk_wanted: std::collections::HashMap<usize, usize> =
            std::collections::HashMap::new();
        for (column, source) in &layout.entries {
            match source {
                CoveringSource::Index(position) => {
                    wanted.insert(*position, *column);
                }
                CoveringSource::Pk(position) => {
                    pk_wanted.insert(*position, *column);
                }
            }
        }
        for (position, (data_type, desc)) in layout.index_columns.iter().enumerate() {
            if let Some(column) = wanted.get(&position) {
                let (value, next) = crate::keyutil::decode_canonical_key_component(
                    index_key, pos, data_type, *desc,
                )?;
                values[*column] = value;
                pos = next;
            } else {
                pos = crate::keyutil::decode_canonical_key_component(
                    index_key, pos, data_type, *desc,
                )
                .map(|(_, next)| next)?;
            }
        }
        for (position, data_type) in layout.pk_types.iter().enumerate() {
            // The suffix encodes ascending regardless of index column
            // directions — the pk key order is the row key order.
            if let Some(column) = pk_wanted.get(&position) {
                let (value, next) = crate::keyutil::decode_canonical_key_component(
                    index_key, pos, data_type, false,
                )?;
                values[*column] = value;
                pos = next;
            } else {
                pos = crate::keyutil::decode_canonical_key_component(
                    index_key, pos, data_type, false,
                )
                .map(|(_, next)| next)?;
            }
        }"""
new = """        let mut values = vec![Value::Null; column_count];
        let mut pos = layout.prefix_len;
        // Walk the key in physical order once: index columns in key order,
        // then the primary-key suffix columns in their order. Positions the
        // layout does not need are skipped without decoding; dispatch is the
        // precomputed flat slot maps — no per-row lookup construction.
        for (position, (data_type, desc)) in layout.index_columns.iter().enumerate() {
            let (value, next) = crate::keyutil::decode_canonical_key_component(
                index_key, pos, data_type, *desc,
            )?;
            if let Some(column) = layout.index_slot_column[position] {
                values[column] = value;
            }
            pos = next;
        }
        for (position, data_type) in layout.pk_types.iter().enumerate() {
            // The suffix encodes ascending regardless of index column
            // directions — the pk key order is the row key order.
            let (value, next) = crate::keyutil::decode_canonical_key_component(
                index_key, pos, data_type, false,
            )?;
            if let Some(column) = layout.pk_slot_column[position] {
                values[column] = value;
            }
            pos = next;
        }"""
assert src.count(old) == 1, "decode impl"
src = src.replace(old, new)

# --- 4. scan_index_range: covering + streaming, no full-range materialization ---
old = """fn scan_index_range(
    view: &FrozenReadView,
    table: &TableDef,
    partition: PartitionId,
    index: &crate::catalog::IndexDef,
    range: (&[u8], &[u8]),
    read: ScanRead<'_>,
    out: &mut Vec<LocatedRow>,
) -> Result<(), DbError> {
    let index_columns = index
        .columns
        .iter()
        .map(|column| {
            (
                table.columns[column.column_idx].data_type.clone(),
                column.desc,
            )
        })
        .collect::<Vec<_>>();
    let mut examined = 0u64;
    for (key, _) in view.scan(partition, range.0, range.1)? {
        examined += 1;
        if examined.is_multiple_of(256) {
            read.cancel.check()?;
        }
        let suffix = index_key_pk_suffix(&key, table.id, index.id, &index_columns)?;
        let row_key = row_key_for_pk_suffix(table.id, &suffix);
        if let Some(bytes) = view.get(partition, &row_key)? {
            out.push(LocatedRow {
                partition,
                key: row_key,
                values: decode_scanned_row(&bytes, read.needed_columns, read.instr)?,
            });
        }
    }
    Ok(())
}"""
new = """fn scan_index_range(
    view: &FrozenReadView,
    table: &TableDef,
    partition: PartitionId,
    index: &crate::catalog::IndexDef,
    range: (&[u8], &[u8]),
    read: ScanRead<'_>,
    out: &mut Vec<LocatedRow>,
) -> Result<(), DbError> {
    let index_columns = index
        .columns
        .iter()
        .map(|column| {
            (
                table.columns[column.column_idx].data_type.clone(),
                column.desc,
            )
        })
        .collect::<Vec<_>>();
    // Covering reconstruction in the eager path exactly as in the streaming
    // scan (J1): when every needed column decodes from the index key the
    // base-row probe disappears — this path materializes join outer sides,
    // where the probe-per-entry cost dominated the whole join.
    let covering = analyze_covering(
        table,
        index,
        &index_columns,
        read.needed_columns,
        read.output_reachable,
    );
    let column_count = table.columns.len();
    let table_id = table.id;
    let index_id = index.id;
    let needed = read.needed_columns;
    let instr = read.instr;
    let cancel = read.cancel;
    let mut examined = 0u64;
    let mut walk_error: Option<DbError> = None;
    let mut visitor = |key: &[u8], _value: &[u8]| {
        if walk_error.is_some() {
            return Ok(trixdb_storage::Visit::Stop);
        }
        let outcome = (|| -> Result<(), DbError> {
            examined += 1;
            if examined.is_multiple_of(256) {
                cancel.check()?;
            }
            if let Some(layout) = &covering {
                let values = LazyScan::decode_covering_row_impl(
                    layout,
                    column_count,
                    needed,
                    instr,
                    key,
                )?;
                // The row key is derivable but unused by every covering
                // consumer; carrying an empty key matches the row-range
                // scan's treatment of unread keys.
                out.push(LocatedRow {
                    partition,
                    key: Vec::new(),
                    values,
                });
                return Ok(());
            }
            let suffix = index_key_pk_suffix(key, table_id, index_id, &index_columns)?;
            let row_key = row_key_for_pk_suffix(table_id, &suffix);
            if let Some(bytes) = view.get(partition, &row_key)? {
                out.push(LocatedRow {
                    partition,
                    key: row_key,
                    values: decode_scanned_row(&bytes, needed, instr)?,
                });
            }
            Ok(())
        })();
        match outcome {
            Ok(()) => Ok(trixdb_storage::Visit::Continue),
            Err(error) => {
                walk_error = Some(error);
                Ok(trixdb_storage::Visit::Stop)
            }
        }
    };
    view.scan_visit(partition, range.0, range.1, &mut visitor)?;
    if let Some(error) = walk_error {
        return Err(error);
    }
    Ok(())
}"""
assert src.count(old) == 1, "scan_index_range"
src = src.replace(old, new)

# --- 5. ScanRead gains output_reachable ---
old = """struct ScanRead<'a> {
    needed_columns: Option<&'a [bool]>,
    instr: Option<&'a PlanInstrumentation>,
    cancel: &'a crate::cancel::Cancel,
}"""
new = """struct ScanRead<'a> {
    needed_columns: Option<&'a [bool]>,
    instr: Option<&'a PlanInstrumentation>,
    cancel: &'a crate::cancel::Cancel,
    output_reachable: Option<&'a [bool]>,
}"""
assert src.count(old) == 1, "scanread struct"
src = src.replace(old, new)

# --- 6. scan_table_rows_projected signature + scan arm threading ---
old = """pub fn scan_table_rows_projected(
    view: &FrozenReadView,
    table: &TableDef,
    partitions: &[PartitionMeta],
    predicate: Option<&BoundExpr>,
    needed_columns: Option<&[bool]>,
    instr: Option<&PlanInstrumentation>,
    cancel: &crate::cancel::Cancel,
) -> Result<Vec<LocatedRow>, DbError> {"""
new = """pub fn scan_table_rows_projected(
    view: &FrozenReadView,
    table: &TableDef,
    partitions: &[PartitionMeta],
    predicate: Option<&BoundExpr>,
    needed_columns: Option<&[bool]>,
    instr: Option<&PlanInstrumentation>,
    cancel: &crate::cancel::Cancel,
) -> Result<Vec<LocatedRow>, DbError> {
    scan_table_rows_reachable(
        view,
        table,
        partitions,
        predicate,
        needed_columns,
        instr,
        cancel,
        None,
    )
}

/// [`scan_table_rows_projected`] with the planner's output-reachability
/// mask: columns the query never consumes outside comparison positions may
/// reconstruct canonically, which is what allows covering decimal keys.
#[allow(clippy::too_many_arguments)]
pub fn scan_table_rows_reachable(
    view: &FrozenReadView,
    table: &TableDef,
    partitions: &[PartitionMeta],
    predicate: Option<&BoundExpr>,
    needed_columns: Option<&[bool]>,
    instr: Option<&PlanInstrumentation>,
    cancel: &crate::cancel::Cancel,
    output_reachable: Option<&[bool]>,
) -> Result<Vec<LocatedRow>, DbError> {"""
assert src.count(old) == 1, "signature split"
src = src.replace(old, new)

open(path, "w", encoding="utf-8", newline="\n").write(src)
print("rowstore edits applied")
