import io

path = "crates/trixdb-sql/src/executor.rs"
src = open(path, encoding="utf-8").read()

# 1. Add a column-index walker helper near the key helpers.
anchor = "fn key_rows_equal(a: &[Value], b: &[Value], domains: &[Option<NumericDomain>]) -> bool {"
helper = """/// Collect every input-column index an expression tree references. Used to
/// retain only the representative-row columns grouping output actually
/// reads; `AggregateRef` ordinals are not input columns and are skipped.
pub(crate) fn collect_expr_columns(expr: &BoundExpr, out: &mut Vec<usize>) {
    match expr {
        BoundExpr::Column { index, .. } => out.push(*index),
        BoundExpr::Unary { expr, .. } => collect_expr_columns(expr, out),
        BoundExpr::Binary { left, right, .. } => {
            collect_expr_columns(left, out);
            collect_expr_columns(right, out);
        }
        BoundExpr::IsNull { expr, .. } | BoundExpr::IsBool { expr, .. } => {
            collect_expr_columns(expr, out)
        }
        BoundExpr::Between {
            expr, low, high, ..
        } => {
            collect_expr_columns(expr, out);
            collect_expr_columns(low, out);
            collect_expr_columns(high, out);
        }
        BoundExpr::InList { expr, list, .. } => {
            collect_expr_columns(expr, out);
            for item in list {
                collect_expr_columns(item, out);
            }
        }
        BoundExpr::Like { expr, pattern, .. } => {
            collect_expr_columns(expr, out);
            collect_expr_columns(pattern, out);
        }
        BoundExpr::Scalar { args, .. } => {
            for arg in args {
                collect_expr_columns(arg, out);
            }
        }
        BoundExpr::Cast { expr, .. } => collect_expr_columns(expr, out),
        BoundExpr::Case {
            operand,
            conditions,
            else_result,
        } => {
            if let Some(operand) = operand {
                collect_expr_columns(operand, out);
            }
            for (condition, result) in conditions {
                collect_expr_columns(condition, out);
                collect_expr_columns(result, out);
            }
            if let Some(else_result) = else_result {
                collect_expr_columns(else_result, out);
            }
        }
        BoundExpr::Literal(_)
        | BoundExpr::SequenceRef { .. }
        | BoundExpr::Aggregate(_)
        | BoundExpr::AggregateRef(_) => {}
    }
}

fn key_rows_equal(a: &[Value], b: &[Value], domains: &[Option<NumericDomain>]) -> bool {"""
assert src.count(anchor) == 1, "anchor"
src = src.replace(anchor, helper)

# 2. Rewrite the grouped loop inside initialize().
old_loop = """        let mut groups: Vec<(Vec<Value>, Row, Vec<AggState>)> = Vec::new();
        let mut hash_table: HashMap<u64, Vec<usize>> = HashMap::new();
        let mut row_count = 0usize;
        while let Some(row) = input.next_row()? {
            row_count += 1;
            self.limits
                .account_row(row_count as u64, &row, "hash aggregate")?;
            let mut key = Vec::with_capacity(self.group_exprs.len());
            for expression in &self.group_exprs {
                key.push(expression.eval(&row, None)?);
            }
            let key = coerce_key_row(&key, &self.key_domains)?;
            let hash = hash_key_row(&key, &self.key_domains);
            let group_index = hash_table.get(&hash).and_then(|candidates| {
                candidates.iter().copied().find(|index| {
                    groups.get(*index).is_some_and(|(existing, _, _)| {
                        key_rows_equal(existing, &key, &self.key_domains)
                    })
                })
            });
            let index = match group_index {
                Some(index) => index,
                None => {
                    let index = groups.len();
                    groups.push((
                        key,
                        row.clone(),
                        self.aggregates.iter().map(AggState::new).collect(),
                    ));
                    hash_table.entry(hash).or_default().push(index);
                    index
                }
            };
            let (_, _, states) = &mut groups[index];
            for (state, spec) in states.iter_mut().zip(&self.aggregates) {
                state.update(spec, &row)?;
            }
        }
"""

new_loop = """        // Retention mask: the representative row survives only for output and
        // HAVING evaluation, so positions neither references are stored as
        // NULL — same width (positional evaluation), no payload retention.
        let mut referenced: Vec<usize> = Vec::new();
        for expression in &self.output_exprs {
            collect_expr_columns(expression, &mut referenced);
        }
        if let Some(having) = &self.having {
            collect_expr_columns(having, &mut referenced);
        }
        let mut retention_mask = vec![false; self.input_width];
        let mut mask_applicable = true;
        for index in &referenced {
            if *index < self.input_width {
                retention_mask[*index] = true;
            } else {
                mask_applicable = false;
            }
        }
        if retention_mask.iter().all(|kept| *kept) {
            mask_applicable = false;
        }
        let retention_mask = &retention_mask;
        let mask_row = |row: &Row| -> Row {
            if !mask_applicable {
                return row.clone();
            }
            Row::new(
                row.values
                    .iter()
                    .zip(retention_mask.iter())
                    .map(|(value, kept)| {
                        if *kept {
                            value.clone()
                        } else {
                            Value::Null
                        }
                    })
                    .collect(),
            )
        };

        let mut groups: Vec<(Vec<Value>, Row, Vec<AggState>)> = Vec::new();
        // Single exact-integer key specialization: typed map plus a separate
        // NULL slot, no per-row key vector, coercion or Value hashing (P3.2).
        let single_int_key = self.group_exprs.len() == 1
            && self.key_domains[0] == Some(NumericDomain::Int);
        let mut int_map: HashMap<i64, usize> = HashMap::new();
        let mut int_null_group: Option<usize> = None;
        let mut hash_table: HashMap<u64, Vec<usize>> = HashMap::new();
        let mut row_count = 0usize;
        let group_exprs = &self.group_exprs;
        let key_domains = &self.key_domains;
        let aggregates = &self.aggregates;
        let limits = &mut self.limits;
        let mut key_scratch: Vec<Value> = Vec::with_capacity(group_exprs.len());
        input.drain(&mut |row| {
            row_count += 1;
            limits.account_row(row_count as u64, row, "hash aggregate")?;
            let index = if single_int_key {
                let value = group_exprs[0].eval(row, None)?;
                let int_key = match value {
                    Value::Int64(key) => Some(key),
                    Value::Null => None,
                    other => {
                        return Err(DbError::TypeMismatch(format!(
                            "comparison domain integer input got {other:?}"
                        )))
                    }
                };
                match int_key {
                    Some(key) => match int_map.get(&key) {
                        Some(index) => *index,
                        None => {
                            let index = groups.len();
                            groups.push((
                                vec![Value::Int64(key)],
                                mask_row(row),
                                aggregates.iter().map(AggState::new).collect(),
                            ));
                            int_map.insert(key, index);
                            index
                        }
                    },
                    None => match int_null_group {
                        Some(index) => index,
                        None => {
                            let index = groups.len();
                            groups.push((
                                vec![Value::Null],
                                mask_row(row),
                                aggregates.iter().map(AggState::new).collect(),
                            ));
                            int_null_group = Some(index);
                            index
                        }
                    },
                }
            } else {
                key_scratch.clear();
                for expression in group_exprs {
                    key_scratch.push(expression.eval(row, None)?);
                }
                let key = coerce_key_row(&key_scratch, key_domains)?;
                let hash = hash_key_row(&key, key_domains);
                let group_index = hash_table.get(&hash).and_then(|candidates| {
                    candidates.iter().copied().find(|index| {
                        groups
                            .get(*index)
                            .is_some_and(|(existing, _, _)| key_rows_equal(existing, &key, key_domains))
                    })
                });
                match group_index {
                    Some(index) => index,
                    None => {
                        let index = groups.len();
                        groups.push((
                            key,
                            mask_row(row),
                            aggregates.iter().map(AggState::new).collect(),
                        ));
                        hash_table.entry(hash).or_default().push(index);
                        index
                    }
                }
            };
            let (_, _, states) = &mut groups[index];
            for (state, spec) in states.iter_mut().zip(aggregates) {
                state.update(spec, row)?;
            }
            Ok(())
        })?;
"""

assert src.count(old_loop) == 1, "loop"
src = src.replace(old_loop, new_loop)

open(path, "w", encoding="utf-8", newline="\n").write(src)
print("patched")
