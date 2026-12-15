//! SQL JSON functions over JSON text: Oracle `JSON_VALUE`, `JSON_QUERY` and
//! `JSON_EXISTS`, MySQL `JSON_EXTRACT`, `JSON_UNQUOTE`, `->` and `->>`.
//!
//! Paths are `$` followed by `.name`, `."quoted name"`, `.*`, `[n]` or `[*]`.

use serde_json::Value as Json;
use trixdb_core::{DbError, Row, Value};

use super::BoundExpr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsonFunc {
    /// (doc, path): one scalar as text, NULL otherwise.
    Value,
    /// (doc, path): one object or array as compact text, NULL otherwise.
    Query,
    Exists,
    /// (doc, path, ...): the matches as JSON text.
    Extract,
    Unquote,
    Valid,
}

enum Step {
    Member(String),
    AnyMember,
    Element(usize),
    AnyElement,
}

fn invalid_path(path: &str) -> DbError {
    DbError::Oracle {
        code: 40442,
        message: format!("JSON path expression syntax error: {path}"),
    }
}

fn parse_path(path: &str) -> Result<Vec<Step>, DbError> {
    let mut rest = path
        .trim()
        .strip_prefix('$')
        .ok_or_else(|| invalid_path(path))?;
    let mut steps = Vec::new();
    while !rest.is_empty() {
        rest = rest.trim_start();
        if let Some(after) = rest.strip_prefix('.') {
            let after = after.trim_start();
            if let Some(after) = after.strip_prefix('*') {
                steps.push(Step::AnyMember);
                rest = after;
            } else if let Some(after) = after.strip_prefix('"') {
                let (name, after) = after.split_once('"').ok_or_else(|| invalid_path(path))?;
                steps.push(Step::Member(name.to_string()));
                rest = after;
            } else {
                let end = after.find(['.', '[']).unwrap_or(after.len());
                let name = after[..end].trim_end();
                if name.is_empty() {
                    return Err(invalid_path(path));
                }
                steps.push(Step::Member(name.to_string()));
                rest = &after[end..];
            }
        } else if let Some(after) = rest.strip_prefix('[') {
            let (index, after) = after.split_once(']').ok_or_else(|| invalid_path(path))?;
            let index = index.trim();
            steps.push(if index == "*" {
                Step::AnyElement
            } else {
                Step::Element(index.parse().map_err(|_| invalid_path(path))?)
            });
            rest = after;
        } else {
            return Err(invalid_path(path));
        }
    }
    Ok(steps)
}

fn select<'a>(doc: &'a Json, steps: &[Step]) -> Vec<&'a Json> {
    let mut current = vec![doc];
    for step in steps {
        let mut next = Vec::new();
        for node in current {
            match (step, node) {
                (Step::Member(name), Json::Object(map)) => next.extend(map.get(name)),
                (Step::AnyMember, Json::Object(map)) => next.extend(map.values()),
                (Step::Element(at), Json::Array(items)) => next.extend(items.get(*at)),
                // A non-array is an array of itself.
                (Step::Element(0), other) => next.push(other),
                (Step::AnyElement, Json::Array(items)) => next.extend(items),
                _ => {}
            }
        }
        current = next;
    }
    current
}

/// Parse and re-render a document in compact form, keeping member order and
/// number digits.
pub(crate) fn canonical(text: &str) -> Result<String, DbError> {
    serde_json::from_str::<Json>(text)
        .map(|doc| doc.to_string())
        .map_err(|_| DbError::Oracle {
            code: 40441,
            message: "JSON syntax error".into(),
        })
}

/// MySQL renders a space after every `:` and `,`.
fn spaced(doc: &Json, out: &mut String) {
    match doc {
        Json::Object(map) => {
            out.push('{');
            for (i, (name, value)) in map.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&Json::from(name.as_str()).to_string());
                out.push_str(": ");
                spaced(value, out);
            }
            out.push('}');
        }
        Json::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                spaced(item, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

fn unquote(text: &str) -> String {
    if text.len() >= 2
        && text.starts_with('"')
        && let Ok(Json::String(plain)) = serde_json::from_str::<Json>(text)
    {
        return plain;
    }
    text.to_string()
}

pub(super) fn eval(
    func: JsonFunc,
    args: &[BoundExpr],
    row: &Row,
    aggregate_values: Option<&[Value]>,
) -> Result<Value, DbError> {
    let mut values = Vec::with_capacity(args.len());
    for arg in args {
        match arg.eval(row, aggregate_values)? {
            Value::Null => return Ok(Value::Null),
            Value::Varchar(text) => values.push(text),
            Value::Bytes(bytes) => values.push(String::from_utf8_lossy(&bytes).into_owned()),
            other => values.push(crate::values::value_to_display_string(&other)),
        }
    }
    let text = |s: String| Value::Varchar(s);
    if func == JsonFunc::Unquote {
        return Ok(text(unquote(&values[0])));
    }
    let doc = serde_json::from_str::<Json>(&values[0]);
    if func == JsonFunc::Valid {
        return Ok(Value::Int64(i64::from(doc.is_ok())));
    }
    let doc = match doc {
        Ok(doc) => doc,
        // Oracle's default is NULL ON ERROR (FALSE ON ERROR for EXISTS).
        Err(_) => match func {
            JsonFunc::Exists => return Ok(Value::Bool(false)),
            JsonFunc::Extract => {
                return Err(DbError::TypeMismatch("invalid JSON text".into()));
            }
            _ => return Ok(Value::Null),
        },
    };
    let mut matches = Vec::new();
    let mut wildcard = false;
    for path in &values[1..] {
        let steps = parse_path(path)?;
        wildcard |= steps
            .iter()
            .any(|s| matches!(s, Step::AnyMember | Step::AnyElement));
        matches.extend(select(&doc, &steps));
    }
    Ok(match func {
        JsonFunc::Exists => Value::Bool(!matches.is_empty()),
        JsonFunc::Value => match matches.as_slice() {
            [Json::String(s)] => text(s.clone()),
            [Json::Number(n)] => text(n.to_string()),
            [Json::Bool(b)] => text(b.to_string()),
            _ => Value::Null,
        },
        JsonFunc::Query => match matches.as_slice() {
            [node @ (Json::Object(_) | Json::Array(_))] => text(node.to_string()),
            _ => Value::Null,
        },
        JsonFunc::Extract => {
            if matches.is_empty() {
                Value::Null
            } else {
                let mut out = String::new();
                if values.len() == 2 && !wildcard {
                    spaced(matches[0], &mut out);
                } else {
                    spaced(&Json::Array(matches.into_iter().cloned().collect()), &mut out);
                }
                text(out)
            }
        }
        JsonFunc::Unquote | JsonFunc::Valid => unreachable!("handled above"),
    })
}
