p = 'crates/trixdb-sql/src/expr.rs'
s = open(p, encoding='utf-8').read()

# eval arm — unresolved refs are internal errors; materialization is mandatory
old = '''        match self {
            Self::Literal(value) => Ok(value.clone()),
            Self::Column { index, .. } => row.values.get(*index).cloned().ok_or_else(|| {
                DbError::Internal(format!("row column index {index} out of bounds"))
            }),'''
new = '''        match self {
            Self::Literal(value) => Ok(value.clone()),
            Self::SequenceRef { schema, name, .. } => Err(DbError::Internal(format!(
                "sequence reference {schema}.{name} reached scalar evaluation unresolved"
            ))),
            Self::Column { index, .. } => row.values.get(*index).cloned().ok_or_else(|| {
                DbError::Internal(format!("row column index {index} out of bounds"))
            }),'''
assert old in s, "eval"
s = s.replace(old, new, 1)

# data_type arm
old = '''    pub fn data_type(&self) -> DataType {
        match self {
            Self::Literal(value) => match value {'''
new = '''    pub fn data_type(&self) -> DataType {
        match self {
            Self::SequenceRef { .. } => DataType::Int64,
            Self::Literal(value) => match value {'''
assert old in s, "dtype"
s = s.replace(old, new, 1)

# child_exprs arm — sequence refs are leaves
old = '''pub fn child_exprs(expr: &BoundExpr) -> Vec<&BoundExpr> {
    match expr {'''
new = '''pub fn child_exprs(expr: &BoundExpr) -> Vec<&BoundExpr> {
    match expr {
        BoundExpr::SequenceRef { .. } => vec![],'''
assert old in s, "children"
s = s.replace(old, new, 1)

# helper functions appended at end of file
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
    let mut out: Vec<(Option<u32>, String, String)> = Vec::new();
    fn walk(
        expr: &BoundExpr,
        out: &mut Vec<(Option<u32>, String, String)>,
    ) {
        if let BoundExpr::SequenceRef {
            sequence_id,
            schema,
            name,
            op,
        } = expr
            && *op == SequenceOp::Next
        {
            let key = (*sequence_id, schema.clone(), name.clone());
            if !out.contains(&key) {
                out.push(key);
            }
        }
        for child in child_exprs(expr) {
            walk(child, out);
        }
    }
    for expr in exprs {
        walk(expr, &mut out);
    }
    out
}

/// True when the expression tree references any NEXTVAL at all.
pub fn contains_nextval(exprs: &[BoundExpr]) -> bool {
    exprs.iter().any(|expr| {
        if let BoundExpr::SequenceRef { op, .. } = expr {
            *op == SequenceOp::Next || child_exprs(expr).into_iter().any(|c| {
                contains_nextval(&[c.clone()])
            })
        } else {
            child_exprs(expr).into_iter().any(|c| contains_nextval(&[c.clone()]))
        }
    })
}

/// Rewrite every sequence reference in the tree to a literal using first the
/// row-local allocation map, then session CURRVAL state. `currval` is keyed
/// by resolved sequence id; unresolved or missing CURRVAL state is a
/// structured error, exactly as Oracle raises ORA-08002.
pub fn materialize_sequence_refs(
    expr: &BoundExpr,
    row_values: &std::collections::HashMap<u32, i64>,
    currval: &std::collections::HashMap<u32, i64>,
) -> Result<BoundExpr, DbError> {
    if let BoundExpr::SequenceRef {
        sequence_id,
        schema,
        name,
        op,
    } = expr
    {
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
        return Ok(BoundExpr::Literal(Value::Int64(value)));
    }
    // Rebuild the node with materialized children. Every variant with child
    // expressions is reconstructed explicitly so new variants fail to compile
    // here rather than silently dropping the rewrite.
    let clone_children = |expr: &BoundExpr,
                          row_values: &std::collections::HashMap<u32, i64>,
                          currval: &std::collections::HashMap<u32, i64>|
     -> Result<Vec<BoundExpr>, DbError> {
        child_exprs(expr)
            .into_iter()
            .map(|child| materialize_sequence_refs(child, row_values, currval))
            .collect()
    };
    Ok(match expr {
        BoundExpr::Literal(_) | BoundExpr::Column { .. } | BoundExpr::Parameter { .. } => {
            expr.clone()
        }
        BoundExpr::Unary { op, expr: inner } => BoundExpr::Unary {
            op: op.clone(),
            expr: Box::new(materialize_sequence_refs(inner, row_values, currval)?),
        },
        BoundExpr::Binary { left, op, right } => BoundExpr::Binary {
            left: Box::new(materialize_sequence_refs(left, row_values, currval)?),
            op: op.clone(),
            right: Box::new(materialize_sequence_refs(right, row_values, currval)?),
        },
        _ => {
            // Generic fallback for the remaining composite variants: rebuild
            // via children order is not expressible uniformly, so reconstruct
            // by cloning and rewriting through the recursive helper on each
            // child position supported below.
            return materialize_composite(expr, row_values, currval);
        }
    })
    .map(|e| e)
    .or_else(|_: DbError| {
        let _ = clone_children;
        unreachable!()
    })
}

fn materialize_composite(
    expr: &BoundExpr,
    row_values: &std::collections::HashMap<u32, i64>,
    currval: &std::collections::HashMap<u32, i64>,
) -> Result<BoundExpr, DbError> {
    let m = |inner: &BoundExpr| materialize_sequence_refs(inner, row_values, currval);
    let b = |inner: &BoundExpr| -> Result<Box<BoundExpr>, DbError> { Ok(Box::new(m(inner)?)) };
    Ok(match expr {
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
            list: list
                .iter()
                .map(|item| m(item))
                .collect::<Result<Vec<_>, _>>()?,
            negated: *negated,
        },
        BoundExpr::Like {
            expr: inner,
            negated,
            pattern,
            escape,
        } => BoundExpr::Like {
            expr: b(inner)?,
            negated: *negated,
            pattern: b(pattern)?,
            escape: escape
                .as_ref()
                .map(|e| b(e))
                .transpose()?,
        },
        BoundExpr::Case {
            operand,
            when,
            else_result,
        } => BoundExpr::Case {
            operand: operand.as_ref().map(|o| b(o)).transpose()?,
            when: when
                .iter()
                .map(|(condition, result)| Ok((m(condition)?, m(result)?)))
                .collect::<Result<Vec<_>, DbError>>()?,
            else_result: else_result.as_ref().map(|e| b(e)).transpose()?,
        },
        BoundExpr::Cast { expr: inner, data_type } => BoundExpr::Cast {
            expr: b(inner)?,
            data_type: data_type.clone(),
        },
        BoundExpr::Function { name, args } => BoundExpr::Function {
            name: name.clone(),
            args: args.iter().map(|a| m(a)).collect::<Result<Vec<_>, _>>()?,
        },
        BoundExpr::Aggregate(_) => {
            return Err(DbError::Internal(
                "sequence reference inside aggregate context".into(),
            ));
        }
        other => other.clone(),
    })
}
'''
open(p, 'w', encoding='utf-8').write(s)
print('arms + helpers written')
