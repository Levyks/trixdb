//! Row sources for SQL `JSON_TABLE` and `XMLTABLE` table functions.
//!
//! The binder resolves column types and records each path and default as an
//! argument slot; evaluation is synchronous and needs no storage state.

use serde_json::Value as Json;
use trixdb_core::{DataType, DbError, FunctionFault, Row, Value};

use crate::expr::json::find_path;
use crate::value::{coerce_value, value_to_display_string};

#[derive(Debug, Clone, PartialEq)]
pub struct TableFunctionPlan {
    pub kind: TableFunctionKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TableFunctionKind {
    Json(JsonTableFunction),
    Xml(XmlTableFunction),
}

#[derive(Debug, Clone, PartialEq)]
pub struct JsonTableFunction {
    /// Argument index of the JSON document expression.
    pub document_arg: usize,
    pub path: String,
    pub columns: Vec<JsonTableColumnSpec>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum JsonTableColumnSpec {
    Ordinality {
        name: String,
    },
    Path {
        name: String,
        path: String,
        data_type: DataType,
        exists: bool,
        on_empty: JsonFallback,
        on_error: JsonFallback,
    },
    Nested {
        path: String,
        columns: Vec<JsonTableColumnSpec>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum JsonFallback {
    Null,
    Error,
    Default(usize),
}

impl JsonTableFunction {
    pub fn width(&self) -> usize {
        json_columns_width(&self.columns)
    }
}

fn json_columns_width(columns: &[JsonTableColumnSpec]) -> usize {
    columns
        .iter()
        .map(|column| match column {
            JsonTableColumnSpec::Nested { columns, .. } => json_columns_width(columns),
            _ => 1,
        })
        .sum()
}

#[derive(Debug, Clone, PartialEq)]
pub struct XmlTableFunction {
    /// Argument index of the PASSING document expression.
    pub passing_arg: usize,
    /// Argument index of the row XPath expression.
    pub row_path_arg: usize,
    pub columns: Vec<XmlTableColumnSpec>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum XmlTableColumnSpec {
    Ordinality {
        name: String,
    },
    Path {
        name: String,
        path_arg: usize,
        data_type: DataType,
        default_arg: Option<usize>,
        nullable: bool,
    },
}

impl TableFunctionPlan {
    pub fn width(&self) -> usize {
        match &self.kind {
            TableFunctionKind::Json(json) => json.width(),
            TableFunctionKind::Xml(xml) => xml.columns.len(),
        }
    }
}

/// Evaluate one table function over its already-evaluated arguments.
pub fn eval_table_function(
    plan: &TableFunctionPlan,
    args: &[Value],
) -> Result<Vec<Row>, DbError> {
    let rows = match &plan.kind {
        TableFunctionKind::Json(function) => eval_json_table(function, args)?,
        TableFunctionKind::Xml(function) => eval_xml_table(function, args)?,
    };
    Ok(rows.into_iter().map(Row::new).collect())
}

fn text_arg(args: &[Value], index: usize) -> Option<String> {
    match args.get(index)? {
        Value::Null => None,
        Value::Varchar(text) => Some(text.clone()),
        Value::Bytes(bytes) => Some(String::from_utf8_lossy(bytes).into_owned()),
        other => Some(value_to_display_string(other)),
    }
}

fn eval_json_table(
    function: &JsonTableFunction,
    args: &[Value],
) -> Result<Vec<Vec<Value>>, DbError> {
    let Some(document) = text_arg(args, function.document_arg) else {
        return Ok(Vec::new());
    };
    let document: Json = serde_json::from_str(&document)
        .map_err(|_| DbError::Function(FunctionFault::JsonSyntax))?;
    let context = find_path(&document, &function.path)?;
    let width = function.width();
    let mut out = Vec::new();
    for (ordinal, row) in context.into_iter().enumerate() {
        json_table_rows(&function.columns, row, ordinal, args, width, &mut out)?;
    }
    Ok(out)
}

fn json_table_rows(
    columns: &[JsonTableColumnSpec],
    row: &Json,
    ordinal: usize,
    args: &[Value],
    width: usize,
    out: &mut Vec<Vec<Value>>,
) -> Result<(), DbError> {
    let mut base = vec![Value::Null; width];
    let mut nested = Vec::new();
    let mut at = 0usize;
    for column in columns {
        match column {
            JsonTableColumnSpec::Ordinality { .. } => {
                base[at] = Value::Int64(ordinal as i64 + 1);
                at += 1;
            }
            JsonTableColumnSpec::Path {
                name,
                path,
                data_type,
                exists,
                on_empty,
                on_error,
            } => {
                base[at] = json_column_value(
                    name, path, data_type, *exists, on_empty, on_error, row, args,
                )?;
                at += 1;
            }
            JsonTableColumnSpec::Nested { path, columns } => {
                let width = json_columns_width(columns);
                nested.push((at, path.as_str(), columns, width));
                at += width;
            }
        }
    }
    let before = out.len();
    for (at, path, columns, nested_width) in nested {
        let matches = find_path(row, path)?;
        let mut produced = 0usize;
        for (ordinal, nested_row) in matches.into_iter().enumerate() {
            let mut rows = Vec::new();
            json_table_rows(columns, nested_row, ordinal, args, nested_width, &mut rows)?;
            for cells in rows {
                let mut joined = base.clone();
                joined[at..at + nested_width].clone_from_slice(&cells);
                out.push(joined);
                produced += 1;
            }
        }
        if produced == 0 {
            // A nested path with no match still yields its parent row with the
            // nested columns NULL, as a left outer join.
            let mut joined = base.clone();
            joined[at..at + nested_width].fill(Value::Null);
            out.push(joined);
        }
    }
    if out.len() == before {
        out.push(base);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn json_column_value(
    name: &str,
    path: &str,
    data_type: &DataType,
    exists: bool,
    on_empty: &JsonFallback,
    on_error: &JsonFallback,
    row: &Json,
    args: &[Value],
) -> Result<Value, DbError> {
    let matches = find_path(row, path)?;
    if exists {
        let flag = Value::Bool(!matches.is_empty());
        return coerce_value(flag, data_type);
    }
    let default = |fallback: &JsonFallback| -> Result<Value, DbError> {
        match fallback {
            JsonFallback::Null => Ok(Value::Null),
            JsonFallback::Error => Err(DbError::TypeMismatch(format!(
                "JSON_TABLE column '{name}' path '{path}' failed"
            ))),
            JsonFallback::Default(index) => {
                let value = args.get(*index).cloned().unwrap_or(Value::Null);
                coerce_value(value, data_type)
            }
        }
    };
    match matches.as_slice() {
        [] => default(on_empty),
        [Json::Null] => Ok(Value::Null),
        [Json::String(text)] => coerce_value(Value::Varchar(text.clone()), data_type),
        [Json::Number(number)] => {
            coerce_value(Value::Varchar(number.to_string()), data_type)
        }
        [Json::Bool(flag)] => coerce_value(Value::Bool(*flag), data_type),
        [Json::Object(_) | Json::Array(_)] => default(on_error),
        _ => default(on_error),
    }
}

fn eval_xml_table(
    function: &XmlTableFunction,
    args: &[Value],
) -> Result<Vec<Vec<Value>>, DbError> {
    let Some(document) = text_arg(args, function.passing_arg) else {
        return Ok(Vec::new());
    };
    let Some(row_path) = text_arg(args, function.row_path_arg) else {
        return Ok(Vec::new());
    };
    let document = XmlDocument::parse(&document)
        .map_err(|why| DbError::TypeMismatch(format!("XML parsing failed: {why}")))?;
    let selected = xml_select(&document, &row_path, &[0])
        .map_err(|why| DbError::TypeMismatch(format!("XPath error: {why}")))?;
    let mut out = Vec::with_capacity(selected.len());
    for (ordinal, selected_node) in selected.into_iter().enumerate() {
        let XmlFound::Node(node) = selected_node else {
            continue;
        };
        let mut values = Vec::with_capacity(function.columns.len());
        for column in &function.columns {
            let value = match column {
                XmlTableColumnSpec::Ordinality { .. } => Value::Int64(ordinal as i64 + 1),
                XmlTableColumnSpec::Path {
                    name,
                    path_arg,
                    data_type,
                    default_arg,
                    nullable,
                } => {
                    let path = text_arg(args, *path_arg).unwrap_or_else(|| name.clone());
                    let found = xml_select(&document, &path, &[node])
                        .map_err(|why| DbError::TypeMismatch(format!("XPath error: {why}")))?;
                    match found.first() {
                        Some(found) => {
                            let text = document.value_of(found);
                            if text.is_empty() {
                                match default_arg {
                                    Some(index) => coerce_value(
                                        args.get(*index).cloned().unwrap_or(Value::Null),
                                        data_type,
                                    )?,
                                    None => Value::Null,
                                }
                            } else {
                                coerce_value(Value::Varchar(text), data_type)?
                            }
                        }
                        None => {
                            if !nullable {
                                return Err(DbError::NotNullViolation(
                                    trixdb_core::NotNullColumn {
                                        description: format!("XMLTABLE column '{name}'"),
                                        column: Some(name.clone()),
                                    },
                                ));
                            }
                            match default_arg {
                                Some(index) => coerce_value(
                                    args.get(*index).cloned().unwrap_or(Value::Null),
                                    data_type,
                                )?,
                                None => Value::Null,
                            }
                        }
                    }
                }
            };
            values.push(value);
        }
        out.push(values);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Minimal XML DOM and XPath selection for XMLTABLE.
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct XmlNode {
    name: String,
    text: String,
    attributes: Vec<(String, String)>,
    children: Vec<usize>,
}

struct XmlDocument {
    nodes: Vec<XmlNode>,
}

#[derive(Clone, Debug)]
enum XmlFound {
    Node(usize),
    Attribute(String),
}

fn xml_unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

impl XmlDocument {
    fn parse(source: &str) -> Result<Self, String> {
        let root = XmlNode {
            name: String::new(),
            text: String::new(),
            attributes: Vec::new(),
            children: Vec::new(),
        };
        let mut nodes = vec![root];
        let mut open = vec![0usize];
        let mut at = 0usize;
        while at < source.len() {
            let rest = &source[at..];
            let parent = *open.last().unwrap_or(&0);
            if let Some(after) = rest.strip_prefix("<!--") {
                at += 4 + after.find("-->").ok_or("unterminated comment")? + 3;
            } else if let Some(after) = rest.strip_prefix("<![CDATA[") {
                let end = after.find("]]>").ok_or("unterminated CDATA")?;
                let id = nodes.len();
                nodes[parent].children.push(id);
                nodes.push(XmlNode {
                    name: String::new(),
                    text: after[..end].to_string(),
                    attributes: Vec::new(),
                    children: Vec::new(),
                });
                at += 9 + end + 3;
            } else if rest.starts_with("<?") || rest.starts_with("<!") {
                at += rest.find('>').ok_or("unterminated declaration")? + 1;
            } else if let Some(after) = rest.strip_prefix("</") {
                let end = after.find('>').ok_or("unterminated closing tag")?;
                let name = after[..end].trim();
                if open.len() < 2 || nodes[parent].name != name {
                    return Err(format!("mismatched closing tag </{name}>"));
                }
                at += 2 + end + 1;
                open.pop();
            } else if let Some(after) = rest.strip_prefix('<') {
                let len = after
                    .find(|c: char| c.is_whitespace() || matches!(c, '>' | '/'))
                    .ok_or("unterminated start tag")?;
                if len == 0 {
                    return Err("empty tag name".into());
                }
                let name = after[..len].to_string();
                let mut inner = &after[len..];
                let mut attributes = Vec::new();
                let closed = loop {
                    inner = inner.trim_start();
                    if let Some(rest) = inner.strip_prefix("/>") {
                        inner = rest;
                        break true;
                    }
                    if let Some(rest) = inner.strip_prefix('>') {
                        inner = rest;
                        break false;
                    }
                    let (attr, rest) = inner.split_once('=').ok_or("attribute without =")?;
                    let rest = rest.trim_start();
                    let quote = rest
                        .chars()
                        .next()
                        .filter(|c| matches!(c, '"' | '\''))
                        .ok_or("unquoted attribute")?;
                    let end = rest[1..].find(quote).ok_or("unterminated attribute")?;
                    attributes.push((
                        attr.trim().to_string(),
                        xml_unescape(&rest[1..=end]),
                    ));
                    inner = &rest[end + 2..];
                };
                at = source.len() - inner.len();
                let id = nodes.len();
                nodes[parent].children.push(id);
                nodes.push(XmlNode {
                    name,
                    text: String::new(),
                    attributes,
                    children: Vec::new(),
                });
                if !closed {
                    open.push(id);
                }
            } else {
                let end = rest.find('<').unwrap_or(rest.len());
                if !rest[..end].trim().is_empty() {
                    let id = nodes.len();
                    nodes[parent].children.push(id);
                    nodes.push(XmlNode {
                        name: String::new(),
                        text: xml_unescape(&rest[..end]),
                        attributes: Vec::new(),
                        children: Vec::new(),
                    });
                }
                at += end;
            }
        }
        if open.len() > 1 {
            return Err("unclosed element".into());
        }
        Ok(Self { nodes })
    }

    fn text_of(&self, id: usize) -> String {
        let node = &self.nodes[id];
        if node.name.is_empty() {
            return node.text.clone();
        }
        node.children
            .iter()
            .map(|child| self.text_of(*child))
            .collect()
    }

    fn descendants(&self, id: usize, out: &mut Vec<usize>) {
        for child in &self.nodes[id].children {
            out.push(*child);
            self.descendants(*child, out);
        }
    }

    fn value_of(&self, found: &XmlFound) -> String {
        match found {
            XmlFound::Node(id) => self.text_of(*id),
            XmlFound::Attribute(value) => value.clone(),
        }
    }
}

fn xml_select(
    document: &XmlDocument,
    path: &str,
    from: &[usize],
) -> Result<Vec<XmlFound>, String> {
    let path = path.trim();
    if path.is_empty() {
        return Err("empty XPath".into());
    }
    let (mut found, mut rest) = if let Some(rest) = path.strip_prefix("//") {
        let mut nodes = from.to_vec();
        let mut all = Vec::new();
        for id in &nodes {
            document.descendants(*id, &mut all);
        }
        nodes.extend(all);
        (nodes, rest)
    } else if let Some(rest) = path.strip_prefix('/') {
        (vec![0], rest)
    } else if let Some(rest) = path.strip_prefix("./") {
        (from.to_vec(), rest)
    } else if path == "." {
        return Ok(from
            .iter()
            .map(|id| XmlFound::Node(*id))
            .collect());
    } else {
        (from.to_vec(), path)
    };
    rest = rest.trim_start_matches('/');
    while !rest.is_empty() {
        let deep = rest.starts_with("//");
        if deep {
            rest = rest.trim_start_matches('/');
        }
        let end = rest
            .find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '*' | '@' | ':' | '(' | ')') || c == '[' || c == ']' || c == '\'' || c == '"' || c == ' ' || c == '='))
            .unwrap_or(rest.len());
        let step = &rest[..end];
        rest = &rest[end..];
        let mut scope = Vec::new();
        for id in &found {
            if deep {
                document.descendants(*id, &mut scope);
            } else {
                scope.push(*id);
            }
        }
        if let Some(name) = step.strip_prefix('@') {
            let name = name.trim();
            return Ok(scope
                .into_iter()
                .flat_map(|id| {
                    document.nodes[id]
                        .attributes
                        .iter()
                        .filter(|(known, _)| name == "*" || known == name)
                        .map(|(_, value)| XmlFound::Attribute(value.clone()))
                })
                .collect());
        }
        if step == "." || step == "node()" || step == "self::*" {
            found = scope;
            continue;
        }
        let mut next = Vec::new();
        for id in scope {
            if step == "text()" {
                for child in &document.nodes[id].children {
                    if document.nodes[*child].name.is_empty() {
                        next.push(*child);
                    }
                }
            } else {
                for child in &document.nodes[id].children {
                    let node = &document.nodes[*child];
                    if !node.name.is_empty()
                        && (step == "*" || node.name == step)
                    {
                        next.push(*child);
                    }
                }
            }
        }
        while let Some(after) = rest.strip_prefix('[') {
            let end = after.find(']').ok_or("unterminated predicate")?;
            let test = after[..end].trim();
            if let Ok(position) = test.parse::<usize>() {
                next = next
                    .into_iter()
                    .enumerate()
                    .filter_map(|(at, id)| (at + 1 == position).then_some(id))
                    .collect();
            } else if test == "last()" {
                next = next.last().copied().into_iter().collect();
            }
            rest = &after[end + 1..];
        }
        found = next;
    }
    Ok(found.into_iter().map(XmlFound::Node).collect())
}
