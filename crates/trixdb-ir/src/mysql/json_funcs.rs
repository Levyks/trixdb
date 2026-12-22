//! The JSON functions, and the rows of `JSON_TABLE`.

use std::cmp::Ordering;

use trixdb_core::{CollationId, DbError, Value};

use super::eval::Args;
use super::func::Func;
use super::json::{Index, Json, Leg, Path, invalid_document};
use super::{Class, Env, Level, Ty, compare, error, store};
use crate::json_text::quote;

type Result<T> = std::result::Result<T, DbError>;

fn text_value(json: &Json) -> Value {
    Value::Varchar(json.to_string())
}

/// Document argument `at`; `None` for SQL NULL.
pub(super) fn document(args: &Args<'_>, at: usize, function: &str) -> Result<Option<Json>> {
    let value = args.value(at)?;
    parse_document(&value, &args.ty(at), at + 1, function)
}

fn parse_document(value: &Value, ty: &Ty, argument: usize, function: &str) -> Result<Option<Json>> {
    match (value, ty.class) {
        (Value::Null, _) => Ok(None),
        (Value::Varchar(text), Class::Json) => Json::parse(text)
            .map(Some)
            .map_err(|e| invalid_document(argument, function, &e)),
        (Value::Varchar(text), _) => Json::read(text)
            .map(Some)
            .map_err(|e| invalid_document(argument, function, &e)),
        (Value::Bytes(_), _) => Err(error(
            3144,
            "Cannot create a JSON value from a string with CHARACTER SET 'binary'.",
        )),
        _ => Err(error(
            3146,
            format!(
                "Invalid data type for JSON data in argument {argument} to function {function}; a JSON string or JSON type is required."
            ),
        )),
    }
}

/// An argument taken as a value, not as the text of a document.
fn scalar(args: &Args<'_>, at: usize) -> Result<Json> {
    Json::of(&args.value(at)?, &args.ty(at))
}

fn path(args: &Args<'_>, at: usize) -> Result<Option<Path>> {
    args.text(at)?.map(|text| Path::parse(&text)).transpose()
}

/// A path that names one place.
fn plain_path(args: &Args<'_>, at: usize) -> Result<Option<Path>> {
    let path = path(args, at)?;
    if path.as_ref().is_some_and(Path::is_wild) {
        return Err(error(
            3149,
            "In this situation, path expressions may not contain the * and ** tokens or an array range.",
        ));
    }
    Ok(path)
}

fn wants_all(args: &Args<'_>, at: usize, function: &str) -> Result<Option<bool>> {
    let Some(text) = args.text(at)? else {
        return Ok(None);
    };
    if text.eq_ignore_ascii_case("all") {
        Ok(Some(true))
    } else if text.eq_ignore_ascii_case("one") {
        Ok(Some(false))
    } else {
        Err(error(
            3154,
            format!("The oneOrAll argument to {function} may take these values: 'one' or 'all'."),
        ))
    }
}

/// `JSON_SET`, `JSON_INSERT` and `JSON_REPLACE`.
fn modify(document: &mut Json, path: &Path, value: Json, insert: bool, replace: bool) {
    if let Some(place) = path.find_mut(document) {
        if replace {
            *place = value;
        }
        return;
    }
    if !insert {
        return;
    }
    let Some((parent, leg)) = path.split_last() else {
        return;
    };
    let Some(place) = parent.find_mut(document) else {
        return;
    };
    match (leg, place) {
        (Leg::Member(name), place @ Json::Object(_)) => {
            let Json::Object(mut members) = std::mem::replace(place, Json::Null) else {
                return;
            };
            members.push((name.clone(), value));
            *place = Json::object(members);
        }
        (Leg::Element(index), Json::Array(items)) => {
            if index.from_end {
                items.insert(0, value);
            } else {
                items.push(value);
            }
        }
        (Leg::Element(index), place) => {
            let old = std::mem::replace(place, Json::Null);
            *place = Json::Array(if index.from_end {
                vec![value, old]
            } else {
                vec![old, value]
            });
        }
        _ => {}
    }
}

fn remove(document: &mut Json, path: &Path) {
    let Some((parent, leg)) = path.split_last() else {
        return;
    };
    match (leg, parent.find_mut(document)) {
        (Leg::Member(name), Some(Json::Object(members))) => {
            members.retain(|(known, _)| known != name);
        }
        (Leg::Element(index), Some(Json::Array(items))) => {
            let (at, within) = index.resolve(items.len());
            if within {
                items.remove(at);
            }
        }
        _ => {}
    }
}

/// Collect the paths of the strings under `json` that `accept`s hold for.
fn search(
    json: &Json,
    at: &mut Vec<Leg>,
    all: bool,
    accept: &dyn Fn(&str) -> bool,
    found: &mut Vec<String>,
) {
    if !all && !found.is_empty() {
        return;
    }
    match json {
        Json::Str(text) if accept(text) => {
            let path = Path(at.clone()).to_string();
            if !found.contains(&path) {
                found.push(path);
            }
        }
        Json::Array(items) => {
            for (position, item) in items.iter().enumerate() {
                at.push(Leg::Element(Index {
                    at: position as u32,
                    from_end: false,
                }));
                search(item, at, all, accept, found);
                at.pop();
            }
        }
        Json::Object(members) => {
            for (name, value) in members {
                at.push(Leg::Member(name.clone()));
                search(value, at, all, accept, found);
                at.pop();
            }
        }
        _ => {}
    }
}

/// Bytes of the binary form, for `JSON_STORAGE_SIZE`.
fn stored_size(json: &Json, root: bool) -> usize {
    let scalar = |json: &Json| match json {
        Json::Null | Json::Bool(_) => 1,
        Json::Int(v) if i16::try_from(*v).is_ok() => 2,
        Json::Int(v) if i32::try_from(*v).is_ok() => 4,
        Json::UInt(v) if u16::try_from(*v).is_ok() => 2,
        Json::UInt(v) if u32::try_from(*v).is_ok() => 4,
        Json::Int(_) | Json::UInt(_) | Json::Double(_) => 8,
        Json::Str(text) => text.len() + if text.len() < 128 { 1 } else { 2 },
        Json::Decimal(..) => 8,
        Json::Temporal(..) => 10,
        Json::Opaque(_, bytes) => bytes.len() + 2,
        _ => 0,
    };
    // Small integers and literals sit in the entry that names them.
    let inlined = |json: &Json| match json {
        Json::Null | Json::Bool(_) => true,
        Json::Int(v) => i16::try_from(*v).is_ok(),
        Json::UInt(v) => u16::try_from(*v).is_ok(),
        _ => false,
    };
    let body = match json {
        Json::Array(items) => {
            4 + items
                .iter()
                .map(|item| {
                    3 + if inlined(item) {
                        0
                    } else {
                        stored_size(item, false)
                    }
                })
                .sum::<usize>()
        }
        Json::Object(members) => {
            4 + members
                .iter()
                .map(|(name, value)| {
                    4 + name.len()
                        + 3
                        + if inlined(value) {
                            0
                        } else {
                            stored_size(value, false)
                        }
                })
                .sum::<usize>()
        }
        other => scalar(other),
    };
    body + usize::from(root)
}

pub(super) fn call(func: Func, args: &Args<'_>) -> Result<Value> {
    use Func::*;
    let flag = |flag: bool| Ok(Value::Bool(flag));
    Ok(match func {
        JsonArray => {
            let items = (0..args.len())
                .map(|at| scalar(args, at))
                .collect::<Result<Vec<_>>>()?;
            text_value(&Json::Array(items))
        }
        JsonObject => {
            let mut members = Vec::new();
            for at in (0..args.len()).step_by(2) {
                let Some(name) = args.text(at)? else {
                    return Err(error(
                        3158,
                        "JSON documents may not contain NULL member names.",
                    ));
                };
                members.push((name, scalar(args, at + 1)?));
            }
            text_value(&Json::object(members))
        }
        JsonQuote => match args.value(0)? {
            Value::Null => Value::Null,
            Value::Varchar(text) if args.ty(0).class != Class::Json => {
                let mut out = String::new();
                quote(&text, &mut out);
                Value::Varchar(out)
            }
            _ => return Err(wrong_argument(1, "json_quote")),
        },
        JsonUnquote => {
            let value = args.value(0)?;
            let ty = args.ty(0);
            match (&value, ty.class) {
                (Value::Null, _) => Value::Null,
                (Value::Varchar(_), Class::Json) => {
                    match parse_document(&value, &ty, 1, "json_unquote")? {
                        Some(json) => Value::Varchar(json.into_text()),
                        None => Value::Null,
                    }
                }
                (Value::Varchar(text), _) => {
                    if text.len() > 1 && text.starts_with('"') && text.ends_with('"') {
                        match Json::read(text) {
                            Ok(json) => Value::Varchar(json.into_text()),
                            Err(e) => return Err(invalid_document(1, "json_unquote", &e)),
                        }
                    } else {
                        value
                    }
                }
                (Value::Bytes(_), _) => value,
                _ => return Err(wrong_argument(1, "json_unquote")),
            }
        }
        JsonExtract => {
            let document = document(args, 0, "json_extract")?;
            let mut paths = Vec::new();
            for at in 1..args.len() {
                match path(args, at)? {
                    Some(path) => paths.push(path),
                    None => return Ok(Value::Null),
                }
            }
            let Some(document) = document else {
                return Ok(Value::Null);
            };
            let found: Vec<&Json> = paths.iter().flat_map(|path| path.find(&document)).collect();
            match found.as_slice() {
                [] => Value::Null,
                [one] if paths.len() == 1 && !paths[0].is_wild() => text_value(one),
                _ => text_value(&Json::Array(found.into_iter().cloned().collect())),
            }
        }
        JsonValid => {
            let value = args.value(0)?;
            match (&value, args.ty(0).class) {
                (Value::Null, _) => Value::Null,
                (_, Class::Json) => Value::Bool(true),
                (Value::Varchar(text), _) => Value::Bool(Json::read(text).is_ok()),
                _ => Value::Bool(false),
            }
        }
        JsonType => match document(args, 0, "json_type")? {
            Some(json) => Value::Varchar(json.type_name().to_string()),
            None => Value::Null,
        },
        JsonDepth => match document(args, 0, "json_depth")? {
            Some(json) => Value::Int64(json.depth() as i64),
            None => Value::Null,
        },
        JsonLength | JsonKeys => {
            let name = if func == JsonLength {
                "json_length"
            } else {
                "json_keys"
            };
            let Some(json) = document(args, 0, name)? else {
                return Ok(Value::Null);
            };
            let place = if args.len() > 1 {
                match plain_path(args, 1)? {
                    Some(path) => path.find_one(&json).cloned(),
                    None => None,
                }
            } else {
                Some(json)
            };
            match (func, place) {
                (JsonLength, Some(json)) => Value::Int64(json.length() as i64),
                (_, Some(Json::Object(members))) => text_value(&Json::Array(
                    members
                        .into_iter()
                        .map(|(name, _)| Json::Str(name))
                        .collect(),
                )),
                _ => Value::Null,
            }
        }
        JsonContains => {
            let (Some(target), Some(candidate)) = (
                document(args, 0, "json_contains")?,
                document(args, 1, "json_contains")?,
            ) else {
                return Ok(Value::Null);
            };
            if args.len() < 3 {
                return flag(target.contains(&candidate));
            }
            match plain_path(args, 2)?
                .as_ref()
                .and_then(|path| path.find_one(&target))
            {
                Some(place) => Value::Bool(place.contains(&candidate)),
                None => Value::Null,
            }
        }
        JsonContainsPath => {
            let document = document(args, 0, "json_contains_path")?;
            let all = wants_all(args, 1, "json_contains_path")?;
            let (Some(document), Some(all)) = (document, all) else {
                return Ok(Value::Null);
            };
            let mut result = all;
            for at in 2..args.len() {
                let Some(path) = path(args, at)? else {
                    return Ok(Value::Null);
                };
                let found = !path.find(&document).is_empty();
                if found != all {
                    result = found;
                    break;
                }
            }
            Value::Bool(result)
        }
        JsonOverlaps => match (
            document(args, 0, "json_overlaps")?,
            document(args, 1, "json_overlaps")?,
        ) {
            (Some(a), Some(b)) => Value::Bool(a.overlaps(&b)),
            _ => Value::Null,
        },
        MemberOf => {
            if args.value(0)?.is_null() {
                return Ok(Value::Null);
            }
            let wanted = scalar(args, 0)?;
            match document(args, 1, "member of")? {
                Some(Json::Array(items)) => Value::Bool(
                    items
                        .iter()
                        .any(|item| item.order(&wanted) == Ordering::Equal),
                ),
                Some(other) => Value::Bool(other.order(&wanted) == Ordering::Equal),
                None => Value::Null,
            }
        }
        JsonSearch => {
            let document = document(args, 0, "json_search")?;
            let all = wants_all(args, 1, "json_search")?;
            let pattern = args.text(2)?;
            let escape = if args.len() > 3 {
                match args.text(3)? {
                    None => '\\',
                    Some(text) => {
                        let mut chars = text.chars();
                        match (chars.next(), chars.next()) {
                            (None, _) => '\\',
                            (Some(c), None) => c,
                            _ => return Err(super::wrong_arguments("ESCAPE")),
                        }
                    }
                }
            } else {
                '\\'
            };
            let (Some(document), Some(all), Some(pattern)) = (document, all, pattern) else {
                return Ok(Value::Null);
            };
            let mut places = vec![(&document, Vec::new())];
            if args.len() > 4 {
                places.clear();
                for at in 4..args.len() {
                    let Some(path) = path(args, at)? else {
                        return Ok(Value::Null);
                    };
                    expand(&document, &path.0, &mut Vec::new(), &mut places);
                }
            }
            let accept =
                |text: &str| compare::like(text, &pattern, Some(escape), CollationId::UTF8MB4_BIN);
            let mut found = Vec::new();
            for (place, mut legs) in places {
                search(place, &mut legs, all, &accept, &mut found);
            }
            match found.len() {
                0 => Value::Null,
                1 => text_value(&Json::Str(found.swap_remove(0))),
                _ => text_value(&Json::Array(found.into_iter().map(Json::Str).collect())),
            }
        }
        JsonSet | JsonInsert | JsonReplace => {
            let name = match func {
                JsonSet => "json_set",
                JsonInsert => "json_insert",
                _ => "json_replace",
            };
            let document = document(args, 0, name)?;
            let mut changes = Vec::new();
            for at in (1..args.len()).step_by(2) {
                match plain_path(args, at)? {
                    Some(path) => changes.push((path, scalar(args, at + 1)?)),
                    None => return Ok(Value::Null),
                }
            }
            let Some(mut document) = document else {
                return Ok(Value::Null);
            };
            for (path, value) in changes {
                modify(
                    &mut document,
                    &path,
                    value,
                    func != JsonReplace,
                    func != JsonInsert,
                );
            }
            text_value(&document)
        }
        JsonRemove => {
            let document = document(args, 0, "json_remove")?;
            let mut paths = Vec::new();
            for at in 1..args.len() {
                match plain_path(args, at)? {
                    Some(path) if path.0.is_empty() => {
                        return Err(error(
                            3153,
                            "The path expression '$' is not allowed in this context.",
                        ));
                    }
                    Some(path) => paths.push(path),
                    None => return Ok(Value::Null),
                }
            }
            let Some(mut document) = document else {
                return Ok(Value::Null);
            };
            for path in &paths {
                remove(&mut document, path);
            }
            text_value(&document)
        }
        JsonArrayAppend | JsonArrayInsert => {
            let append = func == JsonArrayAppend;
            let name = if append {
                "json_array_append"
            } else {
                "json_array_insert"
            };
            let document = document(args, 0, name)?;
            let mut changes = Vec::new();
            for at in (1..args.len()).step_by(2) {
                let Some(path) = plain_path(args, at)? else {
                    return Ok(Value::Null);
                };
                if !append && !matches!(path.0.last(), Some(Leg::Element(_))) {
                    return Err(error(
                        3165,
                        "A path expression is not a path to a cell in an array.",
                    ));
                }
                changes.push((path, scalar(args, at + 1)?));
            }
            let Some(mut document) = document else {
                return Ok(Value::Null);
            };
            for (path, value) in changes {
                if append {
                    if let Some(place) = path.find_mut(&mut document) {
                        let old = std::mem::replace(place, Json::Null);
                        *place = old.merged_item(value);
                    }
                } else if let Some((parent, Leg::Element(index))) = path.split_last()
                    && let Some(Json::Array(items)) = parent.find_mut(&mut document)
                {
                    let (at, within) = index.resolve(items.len());
                    // A place from the end is before the element it names.
                    items.insert(
                        if within || index.from_end {
                            at
                        } else {
                            items.len()
                        },
                        value,
                    );
                }
            }
            text_value(&document)
        }
        JsonMergePreserve | JsonMergePatch => {
            let patch = func == JsonMergePatch;
            let name = if patch {
                "json_merge_patch"
            } else {
                "json_merge_preserve"
            };
            if args.call().name_flag() {
                args.env().warn(
                    1287,
                    "'JSON_MERGE' is deprecated and will be removed in a future release. Please use JSON_MERGE_PRESERVE/JSON_MERGE_PATCH instead",
                )?;
            }
            let mut result = document(args, 0, name)?;
            for at in 1..args.len() {
                let next = document(args, at, name)?;
                result = match (result, next) {
                    (_, None) => None,
                    (Some(old), Some(next)) if patch => Some(old.patched(next)),
                    (Some(old), Some(next)) => Some(old.merged(next)),
                    // A patch that is no object replaces whatever it patches.
                    (None, Some(next)) if patch && !matches!(next, Json::Object(_)) => Some(next),
                    (None, Some(_)) => None,
                };
            }
            result.as_ref().map_or(Value::Null, text_value)
        }
        JsonPretty => match document(args, 0, "json_pretty")? {
            Some(json) => {
                let mut out = String::new();
                json.pretty(0, &mut out);
                Value::Varchar(out)
            }
            None => Value::Null,
        },
        JsonStorageSize => match document(args, 0, "json_storage_size")? {
            Some(json) => Value::Int64(stored_size(&json, true) as i64),
            None => Value::Null,
        },
        JsonStorageFree => match document(args, 0, "json_storage_free")? {
            Some(_) => Value::Int64(0),
            None => Value::Null,
        },
        JsonSchemaValid | JsonSchemaValidationReport => {
            let name = if func == JsonSchemaValid {
                "json_schema_valid"
            } else {
                "json_schema_validation_report"
            };
            let schema = document(args, 0, name)?;
            let document = document(args, 1, name)?;
            let (Some(schema), Some(document)) = (schema, document) else {
                return Ok(Value::Null);
            };
            if !matches!(schema, Json::Object(_)) {
                return Err(error(
                    3853,
                    format!(
                        "Invalid JSON type in argument 1 to function {name}; an object is required."
                    ),
                ));
            }
            let failure = schema_failure(&schema, &schema, &document, "#", "#");
            if func == JsonSchemaValid {
                return flag(failure.is_none());
            }
            text_value(&match failure {
                None => Json::object(vec![("valid".into(), Json::Bool(true))]),
                Some(failure) => Json::object(vec![
                    ("valid".into(), Json::Bool(false)),
                    (
                        "reason".into(),
                        Json::Str(format!(
                            "The JSON document location '{}' failed requirement '{}' at JSON Schema location '{}'",
                            failure.document, failure.keyword, failure.schema
                        )),
                    ),
                    ("schema-location".into(), Json::Str(failure.schema)),
                    ("document-location".into(), Json::Str(failure.document)),
                    (
                        "schema-failed-keyword".into(),
                        Json::Str(failure.keyword.into()),
                    ),
                ]),
            })
        }
        JsonValue => {
            // (document, path, flags, on-empty default, on-error default)
            let Some(document) = document(args, 0, "json_value")? else {
                return Ok(Value::Null);
            };
            let Some(path) = path(args, 1)? else {
                return Ok(Value::Null);
            };
            let flags = args.int(2)?.unwrap_or(0);
            let found = path.find(&document);
            let response = |kind: i128, at: usize, failed: &dyn Fn() -> DbError| -> Result<Value> {
                match kind {
                    0 => Ok(Value::Null),
                    1 => Err(failed()),
                    _ => args.value(at),
                }
            };
            match found.as_slice() {
                [] => response(flags & 3, 3, &|| {
                    error(
                        3966,
                        "No value was found by 'json_value' on the specified path.",
                    )
                })?,
                [one] => match cast_json(one, &args.call().ty, "json_value", args.env()) {
                    Ok(value) => value,
                    Err(failure) => response(flags >> 2 & 3, 4, &|| failure.clone())?,
                },
                _ => response(flags >> 2 & 3, 4, &|| {
                    error(
                        3967,
                        "More than one value was found by 'json_value' on the specified path.",
                    )
                })?,
            }
        }
        CastJson => {
            let value = args.value(0)?;
            let ty = args.ty(0);
            match (&value, ty.class) {
                (Value::Null, _) => Value::Null,
                (Value::Varchar(text), Class::Str) => match Json::read(text) {
                    Ok(json) => text_value(&json),
                    Err(e) => return Err(invalid_document(1, "cast_as_json", &e)),
                },
                _ => text_value(&Json::of(&value, &ty)?),
            }
        }
        _ => {
            return Err(DbError::Internal(format!("{func:?} is no JSON function")));
        }
    })
}

fn wrong_argument(argument: usize, function: &str) -> DbError {
    error(
        3064,
        format!("Incorrect type for argument {argument} in function {function}."),
    )
}

impl Json {
    /// This value with `item` behind it, as an array.
    fn merged_item(self, item: Json) -> Self {
        match self {
            Self::Array(mut items) => {
                items.push(item);
                Self::Array(items)
            }
            other => Self::Array(vec![other, item]),
        }
    }
}

/// Every place `legs` name below `json`, each with its own path.
fn expand<'a>(
    json: &'a Json,
    legs: &[Leg],
    at: &mut Vec<Leg>,
    out: &mut Vec<(&'a Json, Vec<Leg>)>,
) {
    let Some((leg, rest)) = legs.split_first() else {
        if !out
            .iter()
            .any(|(known, _)| std::ptr::eq::<Json>(*known, json))
        {
            out.push((json, at.clone()));
        }
        return;
    };
    let mut children: Vec<(&Json, Leg)> = Vec::new();
    match json {
        Json::Array(items) => {
            for (position, item) in items.iter().enumerate() {
                let index = Index {
                    at: position as u32,
                    from_end: false,
                };
                children.push((item, Leg::Element(index)));
            }
        }
        Json::Object(members) => {
            for (name, value) in members {
                children.push((value, Leg::Member(name.clone())));
            }
        }
        _ => {}
    }
    if *leg == Leg::Ellipsis {
        expand(json, rest, at, out);
        for (child, step) in children {
            at.push(step);
            expand(child, legs, at, out);
            at.pop();
        }
        return;
    }
    let chosen = Path(vec![leg.clone()]).find(json);
    for place in chosen {
        match children
            .iter()
            .find(|(child, _)| std::ptr::eq::<Json>(*child, place))
        {
            Some((child, step)) => {
                at.push(step.clone());
                expand(child, rest, at, out);
                at.pop();
            }
            // A scalar standing for the array of itself.
            None => expand(place, rest, at, out),
        }
    }
}

/// A JSON value under a SQL type; an error where it does not fit.
fn cast_json(json: &Json, ty: &Ty, function: &str, env: &Env) -> Result<Value> {
    if *json == Json::Null {
        return Ok(Value::Null);
    }
    if ty.class == Class::Json {
        return Ok(text_value(json));
    }
    // Losing data here is an error, whatever the SQL mode.
    let strict = env.quiet();
    strict.set_strict_write(true);
    let name = match ty.class {
        Class::Int if ty.unsigned => "UNSIGNED",
        Class::Int => "SIGNED",
        Class::Year => "YEAR",
        Class::Float => "FLOAT",
        Class::Double => "DOUBLE",
        Class::Decimal => "DECIMAL",
        Class::Date => "DATE",
        Class::DateTime => "DATETIME",
        Class::Time => "TIME",
        _ => "CHAR",
    };
    let out_of_range = || {
        error(
            1690,
            format!("{name} value is out of range in '{function}'"),
        )
    };
    let (value, from) = match json {
        Json::Array(_) | Json::Object(_) if ty.class != Class::Str => {
            return Err(out_of_range());
        }
        _ => (
            Value::Varchar(json.clone().into_text()),
            Ty::text(u32::MAX, CollationId::UTF8MB4_BIN, 2),
        ),
    };
    store::cast(&value, &from, ty, &strict).map_err(|_| out_of_range())
}

struct SchemaFailure {
    keyword: &'static str,
    schema: String,
    document: String,
}

/// The first requirement of `schema` that `document` fails.
fn schema_failure(
    root: &Json,
    schema: &Json,
    document: &Json,
    schema_at: &str,
    document_at: &str,
) -> Option<SchemaFailure> {
    let Json::Object(rules) = schema else {
        return None;
    };
    let rule = |name: &str| super::json::member(rules, name);
    let fail = |keyword: &'static str| {
        Some(SchemaFailure {
            keyword,
            schema: schema_at.to_string(),
            document: document_at.to_string(),
        })
    };
    let holds = |schema: &Json| schema_failure(root, schema, document, "#", "#").is_none();
    if let Some(Json::Str(target)) = rule("$ref") {
        let mut place = root;
        for part in target.strip_prefix("#/")?.split('/') {
            let Json::Object(members) = place else {
                return None;
            };
            place = super::json::member(members, part)?;
        }
        return schema_failure(root, place, document, target, document_at);
    }
    let same = |a: &Json, b: &Json| a.order(b) == Ordering::Equal;
    let number = |json: &Json| match json {
        Json::Int(v) => Some(*v as f64),
        Json::UInt(v) => Some(*v as f64),
        Json::Double(v) => Some(*v),
        Json::Decimal(v, _) => Some(v.to_f64()),
        _ => None,
    };
    let size = |name: &str| rule(name).and_then(number).map(|n| n as usize);
    if let Some(wanted) = rule("type") {
        let is = |name: &Json| {
            let Json::Str(name) = name else {
                return true;
            };
            match name.as_str() {
                "null" => *document == Json::Null,
                "boolean" => matches!(document, Json::Bool(_)),
                "integer" => {
                    matches!(document, Json::Int(_) | Json::UInt(_))
                        || number(document).is_some_and(|n| n.fract() == 0.0)
                }
                "number" => number(document).is_some(),
                "string" => matches!(document, Json::Str(_)),
                "array" => matches!(document, Json::Array(_)),
                "object" => matches!(document, Json::Object(_)),
                _ => true,
            }
        };
        let accepted = match wanted {
            Json::Array(names) => names.iter().any(is),
            one => is(one),
        };
        if !accepted {
            return fail("type");
        }
    }
    if let Some(Json::Array(values)) = rule("enum")
        && !values.iter().any(|value| same(value, document))
    {
        return fail("enum");
    }
    if let Some(Json::Array(all)) = rule("allOf")
        && !all.iter().all(holds)
    {
        return fail("allOf");
    }
    if let Some(Json::Array(any)) = rule("anyOf")
        && !any.iter().any(holds)
    {
        return fail("anyOf");
    }
    if let Some(Json::Array(one)) = rule("oneOf")
        && one.iter().filter(|schema| holds(schema)).count() != 1
    {
        return fail("oneOf");
    }
    if let Some(not) = rule("not")
        && holds(not)
    {
        return fail("not");
    }
    if let Some(n) = number(document) {
        let exclusive = |name: &str| matches!(rule(name), Some(Json::Bool(true)));
        if let Some(limit) = rule("minimum").and_then(number)
            && (n < limit || exclusive("exclusiveMinimum") && n == limit)
        {
            return fail("minimum");
        }
        if let Some(limit) = rule("maximum").and_then(number)
            && (n > limit || exclusive("exclusiveMaximum") && n == limit)
        {
            return fail("maximum");
        }
        if let Some(of) = rule("multipleOf").and_then(number)
            && (n / of).fract() != 0.0
        {
            return fail("multipleOf");
        }
    }
    match document {
        Json::Str(text) => {
            let len = text.chars().count();
            if size("minLength").is_some_and(|limit| len < limit) {
                return fail("minLength");
            }
            if size("maxLength").is_some_and(|limit| len > limit) {
                return fail("maxLength");
            }
            if let Some(Json::Str(pattern)) = rule("pattern")
                && let Ok(pattern) = super::regex::compile(pattern, false, "")
                && !pattern.is_match(text)
            {
                return fail("pattern");
            }
        }
        Json::Array(items) => {
            if size("minItems").is_some_and(|limit| items.len() < limit) {
                return fail("minItems");
            }
            if size("maxItems").is_some_and(|limit| items.len() > limit) {
                return fail("maxItems");
            }
            if let Some(Json::Bool(true)) = rule("uniqueItems")
                && items
                    .iter()
                    .enumerate()
                    .any(|(at, item)| items[..at].iter().any(|other| same(item, other)))
            {
                return fail("uniqueItems");
            }
            match rule("items") {
                Some(schema @ Json::Object(_)) => {
                    for (at, item) in items.iter().enumerate() {
                        let failure = schema_failure(
                            root,
                            schema,
                            item,
                            &format!("{schema_at}/items"),
                            &format!("{document_at}/{at}"),
                        );
                        if failure.is_some() {
                            return failure;
                        }
                    }
                }
                Some(Json::Array(schemas)) => {
                    for (at, (item, schema)) in items.iter().zip(schemas).enumerate() {
                        let failure = schema_failure(
                            root,
                            schema,
                            item,
                            &format!("{schema_at}/items/{at}"),
                            &format!("{document_at}/{at}"),
                        );
                        if failure.is_some() {
                            return failure;
                        }
                    }
                    if items.len() > schemas.len()
                        && rule("additionalItems") == Some(&Json::Bool(false))
                    {
                        return fail("additionalItems");
                    }
                }
                _ => {}
            }
        }
        Json::Object(members) => {
            if size("minProperties").is_some_and(|limit| members.len() < limit) {
                return fail("minProperties");
            }
            if size("maxProperties").is_some_and(|limit| members.len() > limit) {
                return fail("maxProperties");
            }
            if let Some(Json::Array(names)) = rule("required")
                && names.iter().any(|name| {
                    matches!(name, Json::Str(name) if super::json::member(members, name).is_none())
                })
            {
                return fail("required");
            }
            let properties = match rule("properties") {
                Some(Json::Object(properties)) => properties.as_slice(),
                _ => &[],
            };
            let patterns: Vec<_> = match rule("patternProperties") {
                Some(Json::Object(patterns)) => patterns
                    .iter()
                    .filter_map(|(pattern, schema)| {
                        Some((super::regex::compile(pattern, false, "").ok()?, schema))
                    })
                    .collect(),
                _ => Vec::new(),
            };
            for (name, value) in members {
                let at = format!("{document_at}/{name}");
                let mut known = false;
                if let Some(schema) = super::json::member(properties, name) {
                    known = true;
                    let failure = schema_failure(
                        root,
                        schema,
                        value,
                        &format!("{schema_at}/properties/{name}"),
                        &at,
                    );
                    if failure.is_some() {
                        return failure;
                    }
                }
                for (pattern, schema) in &patterns {
                    if pattern.is_match(name) {
                        known = true;
                        let failure = schema_failure(
                            root,
                            schema,
                            value,
                            &format!("{schema_at}/patternProperties"),
                            &at,
                        );
                        if failure.is_some() {
                            return failure;
                        }
                    }
                }
                if !known {
                    match rule("additionalProperties") {
                        Some(Json::Bool(false)) => return fail("additionalProperties"),
                        Some(schema @ Json::Object(_)) => {
                            let failure = schema_failure(
                                root,
                                schema,
                                value,
                                &format!("{schema_at}/additionalProperties"),
                                &at,
                            );
                            if failure.is_some() {
                                return failure;
                            }
                        }
                        _ => {}
                    }
                }
            }
            if let Some(Json::Object(dependencies)) = rule("dependencies") {
                for (name, wanted) in dependencies {
                    if super::json::member(members, name).is_none() {
                        continue;
                    }
                    let met = match wanted {
                        Json::Array(names) => names.iter().all(|name| {
                            matches!(name, Json::Str(name) if super::json::member(members, name).is_some())
                        }),
                        schema => holds(schema),
                    };
                    if !met {
                        return fail("dependencies");
                    }
                }
            }
        }
        _ => {}
    }
    None
}

/// What `JSON_TABLE` does for a column whose path finds nothing, or something
/// that does not fit.
#[derive(Debug, Clone, PartialEq)]
pub enum Fallback {
    Null,
    Error,
    Default(String),
}

/// A column of `JSON_TABLE`.
#[derive(Debug, Clone, PartialEq)]
pub enum JsonTableColumn {
    Ordinality,
    Path {
        name: String,
        path: Path,
        ty: Ty,
        /// Whether only the existence of the path is asked for.
        exists: bool,
        on_empty: Fallback,
        on_error: Fallback,
    },
    Nested(JsonTablePlan),
}

#[derive(Debug, Clone, PartialEq)]
pub struct JsonTablePlan {
    pub path: Path,
    pub columns: Vec<JsonTableColumn>,
}

impl JsonTablePlan {
    /// Output columns, those of nested paths included.
    pub fn width(&self) -> usize {
        self.columns
            .iter()
            .map(|column| match column {
                JsonTableColumn::Nested(plan) => plan.width(),
                _ => 1,
            })
            .sum()
    }

    fn rows(&self, context: &Json, env: &Env, out: &mut Vec<Vec<Value>>) -> Result<()> {
        for (ordinal, row) in self.path.find(context).into_iter().enumerate() {
            let mut base = vec![Value::Null; self.width()];
            let mut nested = Vec::new();
            let mut at = 0;
            for column in &self.columns {
                match column {
                    JsonTableColumn::Ordinality => base[at] = Value::Int64(ordinal as i64 + 1),
                    JsonTableColumn::Path { .. } => base[at] = column.read(row, env)?,
                    JsonTableColumn::Nested(plan) => {
                        nested.push((at, plan));
                        at += plan.width();
                        continue;
                    }
                }
                at += 1;
            }
            let before = out.len();
            // Sibling nested paths take turns, the others being NULL.
            for (at, plan) in nested {
                let mut rows = Vec::new();
                plan.rows(row, env, &mut rows)?;
                for cells in rows {
                    let mut joined = base.clone();
                    joined[at..at + cells.len()].clone_from_slice(&cells);
                    out.push(joined);
                }
            }
            if out.len() == before {
                out.push(base);
            }
        }
        Ok(())
    }
}

impl JsonTableColumn {
    fn read(&self, row: &Json, env: &Env) -> Result<Value> {
        let Self::Path {
            name,
            path,
            ty,
            exists,
            on_empty,
            on_error,
        } = self
        else {
            return Ok(Value::Null);
        };
        let found = path.find(row);
        if *exists {
            let flag = Value::Int64(i64::from(!found.is_empty()));
            return store::cast(&flag, &Ty::INT, ty, env);
        }
        let fall_back = |fallback: &Fallback, failure: DbError| match fallback {
            Fallback::Null => Ok(Value::Null),
            Fallback::Error => Err(failure),
            Fallback::Default(text) => match Json::read(text) {
                Ok(json) => cast_json(&json, ty, "json_table", env)
                    .map_err(|_| error(1067, format!("Invalid default value for '{name}'"))),
                Err(_) => Err(error(1067, format!("Invalid default value for '{name}'"))),
            },
        };
        match found.as_slice() {
            [] => fall_back(
                on_empty,
                error(
                    3665,
                    format!("Missing value for JSON_TABLE column '{name}'"),
                ),
            ),
            [one] => {
                if !one.is_scalar() && ty.class != Class::Json {
                    return fall_back(
                        on_error,
                        error(
                            3666,
                            format!(
                                "Can't store an array or an object in the scalar column '{name}' of JSON_TABLE function"
                            ),
                        ),
                    );
                }
                cast_json(one, ty, "json_table", env).or_else(|_| {
                    fall_back(
                        on_error,
                        error(
                            3156,
                            format!(
                                "Invalid JSON value for CAST to {} from column {name} at row 1",
                                cast_name(ty)
                            ),
                        ),
                    )
                })
            }
            many if ty.class == Class::Json => Ok(text_value(&Json::Array(
                many.iter().map(|json| (*json).clone()).collect(),
            ))),
            _ => fall_back(
                on_error,
                error(
                    3666,
                    format!(
                        "Can't store an array or an object in the scalar column '{name}' of JSON_TABLE function"
                    ),
                ),
            ),
        }
    }
}

fn cast_name(ty: &Ty) -> &'static str {
    match ty.class {
        Class::Int | Class::Year | Class::Bit => "INTEGER",
        Class::Decimal => "DECIMAL",
        Class::Float | Class::Double => "DOUBLE",
        Class::Date | Class::DateTime => "DATETIME",
        Class::Time => "TIME",
        _ => "CHAR",
    }
}

/// The rows of `JSON_TABLE` over one document value.
pub fn json_table(
    value: &Value,
    ty: &Ty,
    plan: &JsonTablePlan,
    env: &Env,
) -> Result<Vec<Vec<Value>>> {
    let mut out = Vec::new();
    if let Some(document) = parse_document(value, ty, 1, "json_table")? {
        plan.rows(&document, env, &mut out)?;
    }
    let _ = Level::Note;
    Ok(out)
}
