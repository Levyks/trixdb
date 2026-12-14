use chrono::{DateTime, NaiveDateTime};
use rust_decimal::Decimal;
use tnswire::backend::DescribeCaps;
use tnswire::encode;
use tnswire::error::{Error, Result};
use tnswire::wire::{self, BindValue};
use trixdb_core::{DataType, Value};

pub(crate) fn bind_to_value(bind: &BindValue) -> Result<Value> {
    match bind {
        BindValue::Null => Ok(Value::Null),
        BindValue::String(v) => Ok(Value::Varchar(v.clone())),
        BindValue::Number(v) => parse_number(v),
        BindValue::Bytes(v) => Ok(Value::Bytes(v.clone())),
        BindValue::Temporal(v) => parse_temporal(v),
        BindValue::Boolean(v) => Ok(Value::Bool(*v)),
        BindValue::BinaryDouble(v) => Ok(Value::Float64(*v)),
        // REFCURSOR binds are output channels; their execute-time bytes carry
        // no input meaning. Null preserves positional alignment without
        // inventing data — the PL/SQL idiom that produces real cursor results
        // is engine-side work, not bind conversion.
        BindValue::RefCursor => Ok(Value::Null),
    }
}

fn parse_number(text: &str) -> Result<Value> {
    if !text.chars().any(|c| matches!(c, '.' | 'e' | 'E'))
        && let Ok(v) = text.parse::<i64>()
    {
        return Ok(Value::Int64(v));
    }
    text.parse::<Decimal>()
        .map(Value::Decimal)
        .map_err(|e| Error::DataConversionError(format!("invalid NUMBER bind {text:?}: {e}")))
}

fn parse_temporal(text: &str) -> Result<Value> {
    let literal = wire::temporal_bind_text(text)?;
    if text.starts_with("TIMESTAMPTZ '") {
        let dt = DateTime::parse_from_str(literal, "%Y-%m-%d %H:%M:%S%.f %z").map_err(|e| {
            Error::DataConversionError(format!("invalid TIMESTAMPTZ bind {literal:?}: {e}"))
        })?;
        return Ok(Value::Timestamp(dt.timestamp_micros()));
    }
    let dt = NaiveDateTime::parse_from_str(literal, "%Y-%m-%d %H:%M:%S%.f").map_err(|e| {
        Error::DataConversionError(format!("invalid TIMESTAMP bind {literal:?}: {e}"))
    })?;
    Ok(Value::Timestamp(dt.and_utc().timestamp_micros()))
}

pub(crate) fn column_meta(
    column: &trixdb_core::ColumnMeta,
    position: usize,
    caps: DescribeCaps,
) -> tnswire::wire::ColumnMeta {
    let mut meta = match &column.data_type {
        DataType::Decimal { precision, scale } => tnswire::wire::ColumnMeta::number(
            column.name.clone(),
            precision.map(|v| v as i8).unwrap_or(38),
            scale.unwrap_or(0),
        ),
        DataType::Int64 => tnswire::wire::ColumnMeta::number(column.name.clone(), 38, 0),
        DataType::Float64 if caps.native_binary_floats => {
            let mut m = tnswire::wire::ColumnMeta::raw(column.name.clone(), 8);
            m.oracle_type = 101;
            m
        }
        DataType::Float64 => tnswire::wire::ColumnMeta::number(column.name.clone(), 38, 15),
        DataType::Varchar { max_len } => tnswire::wire::ColumnMeta::varchar(
            column.name.clone(),
            max_len.unwrap_or(4000).clamp(1, 4000),
        ),
        // Oracle DATE columns describe as type 12 (the 7-byte date form) on
        // every driver generation — that is what ojdbc materializes as
        // java.sql.Timestamp in getObject; type 180 would surface as
        // oracle.sql.TIMESTAMP and break client-side casts.
        DataType::Date => tnswire::wire::ColumnMeta::date(column.name.clone()),
        // DateOnly is MySQL semantics reachable over the Oracle wire only
        // through cross-dialect inspection; type 12 at midnight is the exact
        // representation of the value — no information is lost or invented.
        DataType::DateOnly => tnswire::wire::ColumnMeta::date(column.name.clone()),
        DataType::Timestamp if caps.native_timestamps && !caps.datetime_as_date => {
            let scale = if caps.timestamp_scale_zero { 0 } else { 6 };
            tnswire::wire::ColumnMeta::timestamp(column.name.clone(), scale)
        }
        DataType::Timestamp => tnswire::wire::ColumnMeta::date(column.name.clone()),
        DataType::Bytes => tnswire::wire::ColumnMeta::raw(column.name.clone(), 2000),
        DataType::Bool => tnswire::wire::ColumnMeta::number(column.name.clone(), 1, 0),
    };
    meta.nullable = column.nullable;
    meta.position = position as u16;
    meta
}

pub(crate) fn encode_value(value: &Value, oracle_type: u8, oci: bool) -> Result<Option<Vec<u8>>> {
    if value.is_null() {
        return Ok(None);
    }
    let bytes = match (value, oracle_type) {
        (Value::Varchar(v), _) => v.clone().into_bytes(),
        (Value::Bytes(v), _) => v.clone(),
        (Value::Bool(v), _) => wire::encode_oracle_number_i64(i64::from(*v)),
        (Value::Int64(v), _) => wire::encode_oracle_number_i64(*v),
        (Value::Decimal(v), _) => wire::encode_oracle_number_decimal(&v.to_string())?,
        (Value::Float64(v), 101) => encode::encode_binary_double(*v).to_vec(),
        (Value::Float64(v), _) => encode_f64_as_number(*v)?,
        (Value::Timestamp(v), 12) => encode::encode_oracle_date(timestamp_naive(*v)?),
        (Value::Timestamp(v), 181) => {
            encode::encode_oracle_timestamp_tz(timestamp_naive(*v)?, (0, 0), oci)
        }
        (Value::Timestamp(v), _) => encode::encode_oracle_timestamp(timestamp_naive(*v)?, None),
        (Value::Null, _) => unreachable!(),
    };
    Ok(Some(bytes))
}

fn encode_f64_as_number(value: f64) -> Result<Vec<u8>> {
    if !value.is_finite() {
        return Err(Error::DataConversionError(format!(
            "cannot encode non-finite BINARY_DOUBLE {value} as Oracle NUMBER"
        )));
    }
    // `f64::to_string` never uses exponent notation in Rust, so large finite
    // values become very long fixed-point strings. Oracle NUMBER is a
    // significant-decimal-digit format; feed the encoder scientific notation
    // instead so the exponent stays explicit and at most the double's short
    // round-trip mantissa is encoded.
    wire::encode_oracle_number_decimal(&format!("{value:e}"))
}

fn timestamp_naive(micros: i64) -> Result<NaiveDateTime> {
    DateTime::from_timestamp_micros(micros)
        .map(|dt| dt.naive_utc())
        .ok_or_else(|| Error::DataConversionError(format!("timestamp out of range: {micros}us")))
}

pub(crate) fn db_error(error: trixdb_core::DbError) -> Error {
    Error::Ora {
        code: trixdb_core::codes::oracle(&error),
        message: error.to_string(),
        position: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temporal_bind_decodes_to_unix_micros() {
        let value = bind_to_value(&BindValue::Temporal(
            "TIMESTAMP '1970-01-01 00:00:01.000001'".into(),
        ))
        .unwrap();
        assert_eq!(value, Value::Timestamp(1_000_001));
    }

    #[test]
    fn number_binds_choose_int_fast_path() {
        assert_eq!(
            bind_to_value(&BindValue::Number("42".into())).unwrap(),
            Value::Int64(42)
        );
        assert!(matches!(
            bind_to_value(&BindValue::Number("4.2".into())).unwrap(),
            Value::Decimal(_)
        ));
    }

    #[test]
    fn float64_number_fallback_uses_exponent_notation() {
        let value = 1.2345678901234567e120_f64;
        let fixed = value.to_string();
        assert!(!fixed.contains(['e', 'E']));
        assert!(fixed.len() > 40);

        let scientific = format!("{value:e}");
        assert!(scientific.contains('e'));
        let expected = wire::encode_oracle_number_decimal(&scientific).unwrap();
        let actual = encode_value(&Value::Float64(value), 2, false)
            .unwrap()
            .unwrap();
        assert_eq!(actual, expected);
    }

    #[test]
    fn float64_number_fallback_rejects_non_finite_values() {
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let error = encode_value(&Value::Float64(value), 2, false).unwrap_err();
            assert!(
                matches!(error, Error::DataConversionError(_)),
                "unexpected error for {value}: {error}"
            );
            assert!(
                error.to_string().contains("non-finite BINARY_DOUBLE"),
                "unexpected error message for {value}: {error}"
            );
        }
    }

    #[test]
    fn float64_number_fallback_reports_oracle_number_range() {
        let error = encode_value(&Value::Float64(f64::MAX), 2, false).unwrap_err();
        assert!(
            error.to_string().contains("NUMBER out of Oracle range"),
            "unexpected error message: {error}"
        );
    }
}
