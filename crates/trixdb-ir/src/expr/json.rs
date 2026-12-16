//! SQL JSON functions over JSON text: Oracle `JSON_VALUE`, `JSON_QUERY` and
//! `JSON_EXISTS`, MySQL `JSON_EXTRACT`, `JSON_UNQUOTE`, `->` and `->>`.
//!
//! Paths are `$` followed by `.name`, `."quoted name"`, `.*`, `[n]` or `[*]`.

use serde_json::Value as Json;
use trixdb_core::{DbError, FunctionFault, Row, Value};

use super::{ExprKind, ExprList, ExprRef};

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
    /// `?( condition )`: keep the nodes the condition holds for.
    Filter(Box<Cond>),
}

/// A filter condition of a path.
enum Cond {
    Cmp(Operand, CmpOp, Operand),
    And(Box<Cond>, Box<Cond>),
    Or(Box<Cond>, Box<Cond>),
    Not(Box<Cond>),
    Exists(Vec<Step>),
}

enum Operand {
    /// `@` followed by steps, relative to the node under test.
    Path(Vec<Step>),
    Lit(Json),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

fn invalid_path(path: &str) -> DbError {
    DbError::Function(FunctionFault::JsonPath(path.to_string()))
}

fn parse_path(path: &str) -> Result<Vec<Step>, DbError> {
    let rest = path
        .trim()
        .strip_prefix('$')
        .ok_or_else(|| invalid_path(path))?;
    let (steps, rest) = parse_steps(rest, path)?;
    if !rest.trim().is_empty() {
        return Err(invalid_path(path));
    }
    Ok(steps)
}

/// The steps at the start of `rest`, and what follows them.
fn parse_steps<'t>(mut rest: &'t str, path: &'t str) -> Result<(Vec<Step>, &'t str), DbError> {
    let mut steps = Vec::new();
    while !rest.trim_start().is_empty() {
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
                let end = after
                    .find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '$' | '#')))
                    .unwrap_or(after.len());
                let name = &after[..end];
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
        } else if let Some(after) = rest.strip_prefix('?') {
            let after = after
                .trim_start()
                .strip_prefix('(')
                .ok_or_else(|| invalid_path(path))?;
            let mut parser = CondParser { rest: after, path };
            let cond = parser.or()?;
            rest = parser
                .rest
                .trim_start()
                .strip_prefix(')')
                .ok_or_else(|| invalid_path(path))?;
            steps.push(Step::Filter(Box::new(cond)));
        } else {
            break;
        }
    }
    Ok((steps, rest))
}

struct CondParser<'t> {
    rest: &'t str,
    path: &'t str,
}

impl<'t> CondParser<'t> {
    fn eat(&mut self, token: &str) -> bool {
        let trimmed = self.rest.trim_start();
        match trimmed.strip_prefix(token) {
            Some(after) => {
                self.rest = after;
                true
            }
            None => false,
        }
    }

    fn or(&mut self) -> Result<Cond, DbError> {
        let mut left = self.and()?;
        while self.eat("||") {
            left = Cond::Or(Box::new(left), Box::new(self.and()?));
        }
        Ok(left)
    }

    fn and(&mut self) -> Result<Cond, DbError> {
        let mut left = self.unary()?;
        while self.eat("&&") {
            left = Cond::And(Box::new(left), Box::new(self.unary()?));
        }
        Ok(left)
    }

    fn unary(&mut self) -> Result<Cond, DbError> {
        let trimmed = self.rest.trim_start();
        if trimmed.starts_with('!') && !trimmed.starts_with("!=") {
            self.eat("!");
            return Ok(Cond::Not(Box::new(self.unary()?)));
        }
        if self.eat("(") {
            let inner = self.or()?;
            if !self.eat(")") {
                return Err(invalid_path(self.path));
            }
            return Ok(inner);
        }
        if trimmed.len() >= 6
            && trimmed[..6].eq_ignore_ascii_case("exists")
            && trimmed[6..].trim_start().starts_with('(')
        {
            self.rest = trimmed[6..].trim_start();
            self.eat("(");
            let operand = self.operand()?;
            if !self.eat(")") {
                return Err(invalid_path(self.path));
            }
            return match operand {
                Operand::Path(steps) => Ok(Cond::Exists(steps)),
                Operand::Lit(_) => Err(invalid_path(self.path)),
            };
        }
        let left = self.operand()?;
        let op = if self.eat("==") || self.eat("=") && !self.rest.starts_with('=') {
            CmpOp::Eq
        } else if self.eat("!=") || self.eat("<>") {
            CmpOp::Ne
        } else if self.eat("<=") {
            CmpOp::Le
        } else if self.eat(">=") {
            CmpOp::Ge
        } else if self.eat("<") {
            CmpOp::Lt
        } else if self.eat(">") {
            CmpOp::Gt
        } else {
            return match left {
                Operand::Path(steps) => Ok(Cond::Exists(steps)),
                Operand::Lit(_) => Err(invalid_path(self.path)),
            };
        };
        let right = self.operand()?;
        Ok(Cond::Cmp(left, op, right))
    }

    fn operand(&mut self) -> Result<Operand, DbError> {
        let trimmed = self.rest.trim_start();
        if let Some(after) = trimmed.strip_prefix('@') {
            let (steps, rest) = parse_steps(after, self.path)?;
            self.rest = rest;
            return Ok(Operand::Path(steps));
        }
        if let Some(after) = trimmed.strip_prefix('"') {
            let (text, rest) = after
                .split_once('"')
                .ok_or_else(|| invalid_path(self.path))?;
            self.rest = rest;
            return Ok(Operand::Lit(Json::String(text.to_string())));
        }
        if let Some(after) = trimmed.strip_prefix('\'') {
            let (text, rest) = after
                .split_once('\'')
                .ok_or_else(|| invalid_path(self.path))?;
            self.rest = rest;
            return Ok(Operand::Lit(Json::String(text.to_string())));
        }
        let end = trimmed
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+' | '_')))
            .unwrap_or(trimmed.len());
        let word = &trimmed[..end];
        let lit = match word {
            "true" => Json::Bool(true),
            "false" => Json::Bool(false),
            "null" => Json::Null,
            _ => serde_json::from_str::<Json>(word)
                .ok()
                .filter(Json::is_number)
                .ok_or_else(|| invalid_path(self.path))?,
        };
        self.rest = &trimmed[end..];
        Ok(Operand::Lit(lit))
    }
}

fn holds(cond: &Cond, node: &Json) -> bool {
    match cond {
        Cond::And(a, b) => holds(a, node) && holds(b, node),
        Cond::Or(a, b) => holds(a, node) || holds(b, node),
        Cond::Not(inner) => !holds(inner, node),
        Cond::Exists(steps) => !select(node, steps).is_empty(),
        Cond::Cmp(left, op, right) => {
            let values = |operand: &Operand| -> Vec<Json> {
                match operand {
                    Operand::Path(steps) => select(node, steps).into_iter().cloned().collect(),
                    Operand::Lit(lit) => vec![lit.clone()],
                }
            };
            let (lefts, rights) = (values(left), values(right));
            lefts
                .iter()
                .any(|l| rights.iter().any(|r| compare_json(l, *op, r)))
        }
    }
}

fn compare_json(left: &Json, op: CmpOp, right: &Json) -> bool {
    use std::cmp::Ordering;
    let ordering = match (left, right) {
        (Json::Number(a), Json::Number(b)) => a.as_f64().partial_cmp(&b.as_f64()),
        (Json::String(a), Json::String(b)) => Some(a.cmp(b)),
        (Json::Bool(a), Json::Bool(b)) => Some(a.cmp(b)),
        (Json::Null, Json::Null) => Some(Ordering::Equal),
        _ => None,
    };
    match (ordering, op) {
        (None, CmpOp::Ne) => {
            !matches!((left, right), (Json::Number(_), Json::Number(_)))
                && std::mem::discriminant(left) != std::mem::discriminant(right)
        }
        (None, _) => false,
        (Some(o), CmpOp::Eq) => o == Ordering::Equal,
        (Some(o), CmpOp::Ne) => o != Ordering::Equal,
        (Some(o), CmpOp::Lt) => o == Ordering::Less,
        (Some(o), CmpOp::Le) => o != Ordering::Greater,
        (Some(o), CmpOp::Gt) => o == Ordering::Greater,
        (Some(o), CmpOp::Ge) => o != Ordering::Less,
    }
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
                (Step::Filter(cond), Json::Array(items)) => {
                    next.extend(items.iter().filter(|item| holds(cond, item)));
                }
                (Step::Filter(cond), other) if holds(cond, other) => next.push(other),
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
        .map_err(|_| DbError::Function(FunctionFault::JsonSyntax))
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

/// `JSON_VALUE`, `JSON_QUERY` and `JSON_EXISTS` with their clauses: the third
/// argument is the encoded spec, followed by the `DEFAULT` values it names.
fn eval_spec(
    func: JsonFunc,
    args: ExprList<'_>,
    row: &Row,
    ctx: &crate::EvalCtx<'_>,
) -> Result<Option<Value>, DbError> {
    use crate::json_spec::{Act, Wrapper};
    let Some(ExprKind::Literal(Value::Varchar(encoded))) = args.get(2).map(ExprRef::node) else {
        return Ok(None);
    };
    let Some((wrapper, on_empty, on_error)) = crate::json_spec::decode(encoded) else {
        return Ok(None);
    };
    let mut defaults = args.range(3..).iter();
    let default_empty = (on_empty == Act::Default)
        .then(|| defaults.next())
        .flatten();
    let default_error = (on_error == Act::Default)
        .then(|| defaults.next())
        .flatten();
    let name = match func {
        JsonFunc::Value => "JSON_VALUE",
        JsonFunc::Query => "JSON_QUERY",
        _ => "JSON_EXISTS",
    };
    let fail = |act: Act, default: Option<ExprRef<'_>>, error: DbError| -> Result<Value, DbError> {
        match act {
            Act::Error => Err(error),
            Act::Default => match default {
                Some(expr) => expr.eval_ctx(row, ctx),
                None => Ok(Value::Null),
            },
            Act::EmptyArray if func == JsonFunc::Query => Ok(Value::Varchar("[]".into())),
            Act::EmptyObject if func == JsonFunc::Query => Ok(Value::Varchar("{}".into())),
            Act::True if func == JsonFunc::Exists => Ok(Value::Bool(true)),
            Act::False if func == JsonFunc::Exists => Ok(Value::Bool(false)),
            _ if func == JsonFunc::Exists => Ok(Value::Bool(false)),
            _ => Ok(Value::Null),
        }
    };
    let mut texts = Vec::with_capacity(2);
    for arg in args.range(..2) {
        match arg.eval_ctx(row, ctx)? {
            Value::Null => {
                return Ok(Some(if func == JsonFunc::Exists {
                    Value::Bool(false)
                } else {
                    Value::Null
                }));
            }
            Value::Varchar(text) => texts.push(text),
            Value::Bytes(bytes) => texts.push(String::from_utf8_lossy(&bytes).into_owned()),
            other => texts.push(crate::value::value_to_display_string(&other)),
        }
    }
    let steps = parse_path(&texts[1])?;
    let Ok(doc) = serde_json::from_str::<Json>(&texts[0]) else {
        return fail(
            on_error,
            default_error,
            DbError::Function(FunctionFault::JsonSyntax),
        )
        .map(Some);
    };
    let matches = select(&doc, &steps);
    let value = match func {
        JsonFunc::Exists => Value::Bool(!matches.is_empty()),
        JsonFunc::Value => match matches.as_slice() {
            [] => fail(
                on_empty,
                default_empty,
                DbError::Function(FunctionFault::JsonNoValue(name.to_string())),
            )?,
            [Json::String(s)] => Value::Varchar(s.clone()),
            [Json::Number(n)] => Value::Varchar(n.to_string()),
            [Json::Bool(b)] => Value::Varchar(b.to_string()),
            [Json::Null] => Value::Null,
            [_] => fail(
                on_error,
                default_error,
                DbError::Function(FunctionFault::JsonNonScalar(name.to_string())),
            )?,
            _ => fail(
                on_error,
                default_error,
                DbError::Function(FunctionFault::JsonMultipleValues(name.to_string())),
            )?,
        },
        JsonFunc::Query => {
            let wrap = |items: &[&Json]| {
                Value::Varchar(
                    Json::Array(items.iter().map(|item| (*item).clone()).collect()).to_string(),
                )
            };
            match (wrapper, matches.as_slice()) {
                (Wrapper::Unconditional, items) => wrap(items),
                (Wrapper::Conditional, [one]) => Value::Varchar(one.to_string()),
                (Wrapper::Conditional, items) => wrap(items),
                (_, []) => fail(
                    on_empty,
                    default_empty,
                    DbError::Function(FunctionFault::JsonNoValue(name.to_string())),
                )?,
                (_, [one]) => Value::Varchar(match one {
                    Json::String(text) => text.clone(),
                    other => other.to_string(),
                }),
                _ => fail(
                    on_error,
                    default_error,
                    DbError::Function(FunctionFault::JsonWrapperRequired),
                )?,
            }
        }
        _ => return Ok(None),
    };
    Ok(Some(value))
}

pub(super) fn eval(
    func: JsonFunc,
    args: ExprList<'_>,
    row: &Row,
    ctx: &crate::EvalCtx<'_>,
) -> Result<Value, DbError> {
    if matches!(func, JsonFunc::Value | JsonFunc::Query | JsonFunc::Exists)
        && args.len() > 2
        && let Some(value) = eval_spec(func, args, row, ctx)?
    {
        return Ok(value);
    }
    let mut values = Vec::with_capacity(args.len());
    for arg in args {
        match arg.eval_ctx(row, ctx)? {
            Value::Null => return Ok(Value::Null),
            Value::Varchar(text) => values.push(text),
            Value::Bytes(bytes) => values.push(String::from_utf8_lossy(&bytes).into_owned()),
            other => values.push(crate::value::value_to_display_string(&other)),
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
            // Oracle 23ai returns a lone scalar as it is.
            [Json::String(s)] => text(s.clone()),
            [node @ (Json::Number(_) | Json::Bool(_))] => text(node.to_string()),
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
                    spaced(
                        &Json::Array(matches.into_iter().cloned().collect()),
                        &mut out,
                    );
                }
                text(out)
            }
        }
        JsonFunc::Unquote | JsonFunc::Valid => unreachable!("handled above"),
    })
}
