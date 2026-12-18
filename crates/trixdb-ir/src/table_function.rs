//! Row-source evaluation for Oracle `JSON_TABLE`.
//!
//! This is separate from the MySQL `json_table` primitive because the
//! vendors do not share conversion or error-number contracts. The common JSON
//! path language lives in `expr::json`; this module owns Oracle's row shape,
//! fallback and `DataType` coercion behavior.
//!
//! The binder resolves column types and records constant defaults as argument
//! slots. Paths are SQL text in the plan so a cached program stays independent
//! of one execution; they are compiled once when the function opens, not once
//! per row. Evaluation is synchronous and needs no storage state.

use serde_json::Value as Json;
use trixdb_core::{DataType, DbError, FunctionFault, Row, Value};

use crate::expr::json::{JsonPath, compile_path, select_path};
use crate::value::{coerce_value, value_to_display_string};

#[derive(Debug, Clone, PartialEq)]
pub struct TableFunctionPlan {
    pub kind: TableFunctionKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TableFunctionKind {
    Json(JsonTableFunction),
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

impl TableFunctionPlan {
    pub fn width(&self) -> usize {
        match &self.kind {
            TableFunctionKind::Json(json) => json.width(),
        }
    }
}

/// Validate a literal path while binding, so a malformed path is a statement
/// error instead of a data error repeated for every row.
pub fn validate_json_path(path: &str) -> Result<(), DbError> {
    compile_path(path).map(|_| ())
}

/// Evaluate one table function over its already-evaluated arguments.
pub fn eval_table_function(
    plan: &TableFunctionPlan,
    args: &[Value],
) -> Result<Vec<Row>, DbError> {
    let rows = match &plan.kind {
        TableFunctionKind::Json(function) => eval_json_table(function, args)?,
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

enum CompiledColumn {
    Ordinality,
    Path {
        name: String,
        path: JsonPath,
        data_type: DataType,
        exists: bool,
        on_empty: JsonFallback,
        on_error: JsonFallback,
    },
    Nested {
        path: JsonPath,
        columns: Vec<CompiledColumn>,
        width: usize,
    },
}

fn compile_columns(columns: &[JsonTableColumnSpec]) -> Result<Vec<CompiledColumn>, DbError> {
    columns
        .iter()
        .map(|column| {
            Ok(match column {
                JsonTableColumnSpec::Ordinality { .. } => CompiledColumn::Ordinality,
                JsonTableColumnSpec::Path {
                    name,
                    path,
                    data_type,
                    exists,
                    on_empty,
                    on_error,
                } => CompiledColumn::Path {
                    name: name.clone(),
                    path: compile_path(path)?,
                    data_type: data_type.clone(),
                    exists: *exists,
                    on_empty: on_empty.clone(),
                    on_error: on_error.clone(),
                },
                JsonTableColumnSpec::Nested { path, columns } => {
                    let columns = compile_columns(columns)?;
                    CompiledColumn::Nested {
                        path: compile_path(path)?,
                        width: compiled_columns_width(&columns),
                        columns,
                    }
                }
            })
        })
        .collect()
}

fn compiled_columns_width(columns: &[CompiledColumn]) -> usize {
    columns
        .iter()
        .map(|column| match column {
            CompiledColumn::Nested { width, .. } => *width,
            _ => 1,
        })
        .sum()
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
    let row_path = compile_path(&function.path)?;
    let columns = compile_columns(&function.columns)?;
    let width = compiled_columns_width(&columns);
    let mut out = Vec::new();
    for (ordinal, row) in select_path(&document, &row_path).into_iter().enumerate() {
        json_table_rows(&columns, row, ordinal, args, width, &mut out)?;
    }
    Ok(out)
}

/// Append the rows one parent context produces. Oracle defines sibling nested
/// column clauses as a union join: every child contributes its rows with the
/// other sibling columns NULL. Only when that union is empty does the outer
/// join supply the one all-NULL child row.
fn json_table_rows(
    columns: &[CompiledColumn],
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
            CompiledColumn::Ordinality => {
                base[at] = Value::Int64(ordinal as i64 + 1);
                at += 1;
            }
            CompiledColumn::Path {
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
            CompiledColumn::Nested {
                path,
                columns,
                width,
            } => {
                nested.push((at, path, columns, *width));
                at += *width;
            }
        }
    }

    let mut produced = Vec::new();
    for (at, path, columns, nested_width) in nested {
        for (ordinal, nested_row) in select_path(row, path).into_iter().enumerate() {
            let mut child_rows = Vec::new();
            json_table_rows(
                columns,
                nested_row,
                ordinal,
                args,
                nested_width,
                &mut child_rows,
            )?;
            for cells in child_rows {
                let mut joined = base.clone();
                joined[at..at + nested_width].clone_from_slice(&cells);
                produced.push(joined);
            }
        }
    }
    if produced.is_empty() {
        out.push(base);
    } else {
        out.extend(produced);
    }
    Ok(())
}

fn fallback_value(
    fallback: &JsonFallback,
    args: &[Value],
    data_type: &DataType,
    failure: DbError,
) -> Result<Value, DbError> {
    match fallback {
        JsonFallback::Null => Ok(Value::Null),
        JsonFallback::Error => Err(failure),
        JsonFallback::Default(index) => {
            let value = args.get(*index).cloned().unwrap_or(Value::Null);
            coerce_value(value, data_type)
        }
    }
}

fn path_failure(name: &str) -> DbError {
    DbError::TypeMismatch(format!("JSON_TABLE column '{name}' failed"))
}

fn scalar_json_value(json: &Json) -> Option<Value> {
    match json {
        Json::Null => Some(Value::Null),
        Json::String(text) => Some(Value::Varchar(text.clone())),
        Json::Number(number) => {
            if let Some(number) = number.as_i64() {
                Some(Value::Int64(number))
            } else if let Some(number) = number.as_u64().and_then(|number| i64::try_from(number).ok()) {
                Some(Value::Int64(number))
            } else if let Ok(number) = number.to_string().parse::<trixdb_core::Number>() {
                Some(Value::Decimal(number))
            } else {
                number.as_f64().map(Value::Float64)
            }
        }
        Json::Bool(flag) => Some(Value::Bool(*flag)),
        Json::Object(_) | Json::Array(_) => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn json_column_value(
    name: &str,
    path: &JsonPath,
    data_type: &DataType,
    exists: bool,
    on_empty: &JsonFallback,
    on_error: &JsonFallback,
    row: &Json,
    args: &[Value],
) -> Result<Value, DbError> {
    let matches = select_path(row, path);
    if exists {
        return coerce_value(Value::Int64(i64::from(!matches.is_empty())), data_type);
    }
    match matches.as_slice() {
        [] => fallback_value(
            on_empty,
            args,
            data_type,
            path_failure(name),
        ),
        [one] => {
            let Some(value) = scalar_json_value(one) else {
                return fallback_value(
                    on_error,
                    args,
                    data_type,
                    path_failure(name),
                );
            };
            if value.is_null() {
                return Ok(Value::Null);
            }
            match coerce_value(value, data_type) {
                Ok(value) => Ok(value),
                Err(failure) => fallback_value(on_error, args, data_type, failure),
            }
        }
        _ => fallback_value(
            on_error,
            args,
            data_type,
            path_failure(name),
        ),
    }
}
