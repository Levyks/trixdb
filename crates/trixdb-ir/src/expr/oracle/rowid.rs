//! The text form of a row address: the primary-key values of the row, each
//! tagged with its type.

use trixdb_core::{DbError, FunctionFault, Value};

use super::text;
use crate::expr::coerce::value_to_i64;

/// `ROWID` text: the primary-key values, each tagged with its type.
pub(super) fn encode(values: &[Value]) -> Result<Value, DbError> {
    if values.iter().any(Value::is_null) {
        return Ok(Value::Null);
    }
    let mut parts = Vec::with_capacity(values.len());
    for value in values {
        parts.push(match value {
            Value::Int64(n) => format!("i{n}"),
            Value::Decimal(d) => format!("d{d}"),
            Value::Timestamp(t) => format!("t{t}"),
            Value::Varchar(s) => format!(
                "s{}",
                s.bytes().map(|b| format!("{b:02X}")).collect::<String>()
            ),
            other => {
                return Err(DbError::Unsupported(format!(
                    "ROWID over a {other:?} key column"
                )));
            }
        });
    }
    let encoded = format!("AAA{}", parts.join("."));
    // Oracle heap ROWIDs are 18 characters. Pad shorter encodings with a
    // non-key sentinel the decoder strips.
    if encoded.len() < 18 {
        Ok(Value::Varchar(format!(
            "{encoded}{}",
            "+".repeat(18 - encoded.len())
        )))
    } else {
        Ok(Value::Varchar(encoded))
    }
}

pub(super) fn decode(values: &[Value]) -> Result<Value, DbError> {
    let invalid = || DbError::Function(FunctionFault::InvalidRowId);
    if values[0].is_null() {
        return Ok(Value::Null);
    }
    let text = text(&values[0])?;
    let index = usize::try_from(value_to_i64(&values[1], "ROWID")?).map_err(|_| invalid())?;
    let body = text.strip_prefix("AAA").ok_or_else(invalid)?;
    let body = body.trim_end_matches('+');
    let part = body.split('.').nth(index).ok_or_else(invalid)?;
    let (tag, rest) = part.split_at_checked(1).ok_or_else(invalid)?;
    match tag {
        "i" => rest.parse().map(Value::Int64).map_err(|_| invalid()),
        "t" => rest.parse().map(Value::Timestamp).map_err(|_| invalid()),
        "d" => rest.parse().map(Value::Decimal).map_err(|_| invalid()),
        "s" => {
            let bytes: Option<Vec<u8>> = (0..rest.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(rest.get(i..i + 2)?, 16).ok())
                .collect();
            String::from_utf8(bytes.ok_or_else(invalid)?)
                .map(Value::Varchar)
                .map_err(|_| invalid())
        }
        _ => Err(invalid()),
    }
}

pub(super) fn to_char(values: &[Value]) -> Result<Value, DbError> {
    if values[0].is_null() {
        return Ok(Value::Null);
    }
    let text = text(&values[0])?;
    if !text.starts_with("AAA") {
        return Err(DbError::Function(FunctionFault::InvalidRowId));
    }
    Ok(Value::Varchar(text.to_string()))
}
