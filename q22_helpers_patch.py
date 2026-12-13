p = 'crates/trixdb-sql/src/expr.rs'
s = open(p, encoding='utf-8').read()

# discard everything appended after the helpers marker from the previous patch
marker = '\n/// True when the expression tree contains any sequence pseudocolumn reference.'
idx = s.find(marker)
assert idx > 0, "marker"
s = s[:idx]

s += '''
/// True when the expression tree contains any sequence pseudocolumn reference.
pub fn contains_sequence_ref(expr: &BoundExpr) -> bool {
    if matches!(expr, BoundExpr::SequenceRef { .. }) {
        return true;
    }
    child_exprs(expr).into_iter().any(contains_sequence_ref)
}

/// Distinct sequence identities referenced with `NEXTVAL`, in first-use
/// (lexical evaluation) order. Per-row allocation follows this order exactly
/// so duplicate references in one row share a single allocated value (Q2.2).
pub fn nextval_sequences_in_order(exprs: &[BoundExpr]) -> Vec<(Option<u32>, String, String)> {
    fn walk(expr: &BoundExpr, out: &mut Vec<(Option<u32>, String, String)>) {
        if let BoundExpr::SequenceRef {
            sequence_id,
            schema,
            name,
            op,
        } = expr
        {
            if *op == SequenceOp::Next {
                let key = (*sequence_id, schema.clone(), name.clone());
                if !out.contains(&key) {
                    out.push(key);
                }
            }
            return;
        }
        for child in child_exprs(expr) {
            walk(child, out);
        }
    }
    let mut out = Vec::new();
    for expr in exprs {
        walk(expr, &mut out);
    }
    out
}

/// Rewrite every sequence reference in the tree to an Int64 literal using
/// first the row-local allocation map, then session CURRVAL state. `currval`
/// is keyed by resolved sequence id; unresolved ids or missing CURRVAL state
/// are structured errors, exactly as Oracle raises ORA-08002. Aggregates are
/// never rewritten across: a reference inside one is a binding-time bug.
pub fn materialize_sequence_refs(
    expr: &BoundExpr,
    row_values: &std::collections::HashMap<u32, i64>,
    currval: &std::collections::HashMap<u32, i64>,
) -> Result<BoundExpr, DbError> {
    let m = |inner: &BoundExpr| materialize_sequence_refs(inner, row_values, currval);
    let b = |inner: &BoundExpr| -> Result<Box<BoundExpr>, DbError> { Ok(Box::new(m(inner)?)) };
    Ok(match expr {
        BoundExpr::SequenceRef {
            sequence_id,
            schema,
            name,
            op,
        } => {
            let id = sequence_id.ok_or_else(|| {
                DbError::Internal(format!("sequence reference {schema}.{name} never resolved"))
            })?;
            let value = match op {
                SequenceOp::Next => row_values.get(&id).copied().ok_or_else(|| {
                    DbError::Internal(format!(
                        "row-local NEXTVAL allocation missing for sequence {schema}.{name}"
                    ))
                })?,
                SequenceOp::Current => row_values
                    .get(&id)
                    .or_else(|| currval.get(&id))
                    .copied()
                    .ok_or_else(|| {
                        DbError::Constraint(format!(
                            "CURRVAL before NEXTVAL for sequence {schema}.{name}"
                        ))
                    })?,
            };
            BoundExpr::Literal(Value::Int64(value))
        }
        BoundExpr::Literal(_) | BoundExpr::Column { .. } | BoundExpr::AggregateRef(_) => {
            expr.clone()
        }
        BoundExpr::Unary { op, expr: inner } => BoundExpr::Unary {
            op: op.clone(),
            expr: b(inner)?,
        },
        BoundExpr::Binary { left, op, right } => BoundExpr::Binary {
            left: b(left)?,
            op: op.clone(),
            right: b(right)?,
        },
        BoundExpr::IsNull { expr: inner, negated } => BoundExpr::IsNull {
            expr: b(inner)?,
            negated: *negated,
        },
        BoundExpr::IsBool {
            expr: inner,
            value,
            negated,
        } => BoundExpr::IsBool {
            expr: b(inner)?,
            value: *value,
            negated: *negated,
        },
        BoundExpr::Between {
            expr: inner,
            negated,
            low,
            high,
        } => BoundExpr::Between {
            expr: b(inner)?,
            negated: *negated,
            low: b(low)?,
            high: b(high)?,
        },
        BoundExpr::InList {
            expr: inner,
            list,
            negated,
        } => BoundExpr::InList {
            expr: b(inner)?,
            list: list.iter().map(|item| m(item)).collect::<Result<Vec<_>, _>>()?,
            negated: *negated,
        },
        BoundExpr::Like {
            expr: inner,
            negated,
            pattern,
            case_insensitive,
            escape_char,
        } => BoundExpr::Like {
            expr: b(inner)?,
            negated: *negated,
            pattern: b(pattern)?,
            case_insensitive: *case_insensitive,
            escape_char: *escape_char,
        },
        BoundExpr::Scalar { func, args } => BoundExpr::Scalar {
            func: *func,
            args: args.iter().map(|a| m(a)).collect::<Result<Vec<_>, _>>()?,
        },
        BoundExpr::Cast { expr: inner, data_type } => BoundExpr::Cast {
            expr: b(inner)?,
            data_type: data_type.clone(),
        },
        BoundExpr::Case {
            operand,
            conditions,
            else_result,
        } => BoundExpr::Case {
            operand: operand.as_deref().map(m).transpose()?.map(Box::new),
            conditions: conditions
                .iter()
                .map(|(condition, result)| Ok((m(condition)?, m(result)?)))
                .collect::<Result<Vec<(BoundExpr, BoundExpr)>, DbError>>()?,
            else_result: else_result.as_deref().map(m).transpose()?.map(Box::new),
        },
        BoundExpr::Aggregate(spec) => {
            if spec.arg.as_deref().is_some_and(contains_sequence_ref) {
                return Err(DbError::Internal(
                    "sequence reference reached materialization inside an aggregate".into(),
                ));
            }
            BoundExpr::Aggregate(spec.clone())
        }
    })
}
'''
open(p, 'w', encoding='utf-8').write(s)
print('helpers rewritten')
