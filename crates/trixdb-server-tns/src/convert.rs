#[allow(unused_imports)]
use chrono::{DateTime, NaiveDateTime};
use tnswire::backend::{DescribeCaps, RowBatch};
use tnswire::encode;
use tnswire::error::{Error, Result};
use tnswire::wire::{self, BindValue};
use trixdb_core::{DataType, Decimal, TextKind, Value};
use trixdb_sql::BoundParam;

/// The character-set form of national text, which travels as UTF-16 whatever
/// the database character set is.
const NATIONAL_FORM: u8 = 2;

/// Convert one wire bind to an engine parameter carrying the Oracle bind type
/// the engine needs for describe and expression typing.
///
/// tnswire's `BindValue::Temporal` collapses Oracle's 7-byte DATE (type 12)
/// and 11-byte TIMESTAMP (type 180) into the same `TIMESTAMP '...'` text, so
/// the two cannot be distinguished here; a true TIMESTAMP bind with zero
/// fractional seconds would be misclassified if this guessed DATE. The typed
/// DATE bind therefore needs a tnswire contract that preserves the bind type.
pub(crate) fn bind_to_param(bind: &BindValue) -> Result<BoundParam> {
    let (value, data_type) = match bind {
        BindValue::Null => (Value::Null, None),
        BindValue::String(v) => (
            Value::Varchar(v.clone()),
            Some(DataType::Varchar { max_len: None }),
        ),
        BindValue::Number(v) => (
            parse_number(v)?,
            Some(DataType::Decimal {
                precision: None,
                scale: None,
            }),
        ),
        BindValue::Bytes(v) => (Value::Bytes(v.clone()), Some(DataType::Bytes)),
        BindValue::Temporal(v) => parse_temporal(v)?,
        BindValue::Boolean(v) => (Value::Bool(*v), Some(DataType::Bool)),
        BindValue::BinaryDouble(v) => (Value::Float64(*v), Some(DataType::Float64)),
        // REFCURSOR binds are output channels; their execute-time bytes carry
        // no input meaning. Null preserves positional alignment without
        // inventing data — the PL/SQL idiom that produces real cursor results
        // is engine-side work, not bind conversion.
        BindValue::RefCursor => (Value::Null, None),
    };
    Ok(match data_type {
        Some(data_type) => BoundParam::value(value).with_data_type(data_type),
        None => BoundParam::value(value),
    })
}

pub(crate) fn bind_to_value(bind: &BindValue) -> Result<Value> {
    bind_to_param(bind).map(|param| param.value)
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

fn parse_temporal(text: &str) -> Result<(Value, Option<DataType>)> {
    let literal = wire::temporal_bind_text(text)?;
    if text.starts_with("TIMESTAMPTZ '") {
        // Oracle's wire form carries the UTC reading followed by the offset,
        // so the fields are not shifted by the offset.
        let dt = DateTime::parse_from_str(literal, "%Y-%m-%d %H:%M:%S%.f %z").map_err(|e| {
            Error::DataConversionError(format!("invalid TIMESTAMPTZ bind {literal:?}: {e}"))
        })?;
        let offset_minutes = i16::try_from(dt.offset().local_minus_utc() / 60)
            .map_err(|_| Error::DataConversionError("time zone offset out of range".into()))?;
        return Ok((
            Value::TimestampTz {
                utc_micros: dt.naive_local().and_utc().timestamp_micros(),
                offset_minutes,
            },
            Some(DataType::TimestampTz { precision: 6 }),
        ));
    }
    let dt = NaiveDateTime::parse_from_str(literal, "%Y-%m-%d %H:%M:%S%.f").map_err(|e| {
        Error::DataConversionError(format!("invalid TIMESTAMP bind {literal:?}: {e}"))
    })?;
    Ok((
        Value::Timestamp(dt.and_utc().timestamp_micros()),
        Some(DataType::Timestamp { precision: 6 }),
    ))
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
        DataType::Float64 => {
            let mut m = tnswire::wire::ColumnMeta::raw(column.name.clone(), 8);
            m.oracle_type = 101;
            m
        }
        DataType::Float32 => {
            let mut m = tnswire::wire::ColumnMeta::raw(column.name.clone(), 4);
            m.oracle_type = 100;
            m
        }
        // A binary precision is announced with the scale `-127`.
        DataType::BinaryDecimal { bits } => {
            tnswire::wire::ColumnMeta::number(column.name.clone(), *bits as i8, -127)
        }
        // NCLOB shares the LOB type code with CLOB; the national character
        // set form is what tells the two apart. The locator transport's
        // payload stays UTF-8 (see `ColumnEncoder`).
        DataType::Text(text) if text.kind == TextKind::Nclob && caps.lob_locators => {
            let mut m = tnswire::wire::ColumnMeta::clob(column.name.clone());
            m.charset_form = NATIONAL_FORM;
            m
        }
        DataType::Text(text) => {
            let mut m = tnswire::wire::ColumnMeta::varchar(
                column.name.clone(),
                text.max_len
                    .map_or(4000, |len| {
                        // A UTF-16 unit takes two bytes.
                        len.saturating_mul(if text.is_national() { 2 } else { 1 })
                    })
                    .clamp(1, 32767),
            );
            m.oracle_type = match text.kind {
                TextKind::Char | TextKind::Nchar => 96,
                TextKind::Long => 8,
                _ => 1,
            };
            if text.is_national() {
                m.charset_form = NATIONAL_FORM;
            }
            m
        }
        DataType::Raw { max_len } => {
            tnswire::wire::ColumnMeta::raw(column.name.clone(), (*max_len).max(1))
        }
        DataType::LongRaw => {
            let mut m = tnswire::wire::ColumnMeta::raw(column.name.clone(), 2000);
            m.oracle_type = 24;
            m
        }
        DataType::RowId { .. } => tnswire::wire::ColumnMeta::varchar(column.name.clone(), 4000),
        DataType::Varchar {
            max_len: Some(DataType::CLOB_LENGTH),
        } if caps.lob_locators => tnswire::wire::ColumnMeta::clob(column.name.clone()),
        DataType::Blob if caps.lob_locators => tnswire::wire::ColumnMeta::blob(column.name.clone()),
        DataType::Varchar { max_len } | DataType::Collated { max_len, .. } => {
            tnswire::wire::ColumnMeta::varchar(
                column.name.clone(),
                max_len.unwrap_or(4000).clamp(1, 4000),
            )
        }
        // Oracle DATE columns describe as type 12 (the 7-byte date form) on
        // every driver generation — that is what ojdbc materializes as
        // java.sql.Timestamp in getObject; type 180 would surface as
        // oracle.sql.TIMESTAMP and break client-side casts.
        DataType::Date => tnswire::wire::ColumnMeta::date(column.name.clone()),
        // DateOnly is MySQL semantics reachable over the Oracle wire only
        // through cross-dialect inspection; type 12 at midnight is the exact
        // representation of the value — no information is lost or invented.
        DataType::DateOnly => tnswire::wire::ColumnMeta::date(column.name.clone()),
        DataType::Timestamp { precision } | DataType::TimestampTz { precision }
            if caps.native_timestamps
                && (!caps.datetime_as_date
                    || matches!(column.data_type, DataType::TimestampTz { .. })) =>
        {
            let scale = if caps.timestamp_scale_zero {
                0
            } else {
                *precision as i8
            };
            let mut meta = tnswire::wire::ColumnMeta::timestamp(column.name.clone(), scale);
            if matches!(column.data_type, DataType::TimestampTz { .. }) {
                meta.oracle_type = 181;
                meta.buffer_size = 13;
                meta.max_size = 13;
            }
            meta
        }
        DataType::Timestamp { .. } | DataType::TimestampTz { .. } => {
            tnswire::wire::ColumnMeta::date(column.name.clone())
        }
        // Oracle has no TIME type; the value travels as text.
        DataType::Time { .. } => tnswire::wire::ColumnMeta::varchar(column.name.clone(), 17),
        DataType::IntervalYm { precision } => {
            interval_meta(&column.name, 182, 5, *precision as i8, 0)
        }
        DataType::IntervalDs {
            day_precision,
            fraction_precision,
        } => interval_meta(
            &column.name,
            183,
            11,
            *day_precision as i8,
            *fraction_precision as i8,
        ),
        DataType::Bytes | DataType::Blob | DataType::Geometry { .. } => {
            tnswire::wire::ColumnMeta::raw(column.name.clone(), 2000)
        }
        DataType::Bool => tnswire::wire::ColumnMeta::number(column.name.clone(), 1, 0),
        DataType::Json => tnswire::wire::ColumnMeta::varchar(column.name.clone(), 4000),
        DataType::Uuid => tnswire::wire::ColumnMeta::varchar(column.name.clone(), 36),
        DataType::Unsigned { .. } | DataType::Bit { .. } | DataType::Year => {
            tnswire::wire::ColumnMeta::number(column.name.clone(), 20, 0)
        }
        DataType::Enum { .. } | DataType::Set { .. } => {
            tnswire::wire::ColumnMeta::varchar(column.name.clone(), 4000)
        }
        // Already converted to the session zone. Oracle's internal type 231
        // is TIMESTAMP WITH LOCAL TIME ZONE; its 11-byte value is the plain
        // timestamp form without an offset.
        DataType::TimestampLtz { precision } => {
            let scale = if caps.timestamp_scale_zero {
                0
            } else {
                *precision as i8
            };
            let mut meta = tnswire::wire::ColumnMeta::timestamp(column.name.clone(), scale);
            meta.oracle_type = 231;
            meta
        }
    };
    meta.nullable = column.nullable;
    meta.position = position as u16;
    meta
}

fn interval_meta(
    name: &str,
    oracle_type: u8,
    size: u32,
    precision: i8,
    scale: i8,
) -> tnswire::wire::ColumnMeta {
    let mut meta = tnswire::wire::ColumnMeta::raw(name.to_string(), size);
    meta.oracle_type = oracle_type;
    meta.precision = precision;
    meta.scale = scale;
    meta
}

/// Encoder compiled once per result column from the descriptor and the
/// capabilities negotiated with the client (G20.B). The wire server validates
/// descriptor/encoder agreement up front and per value instead of guessing a
/// type per row.
#[derive(Debug, Clone)]
pub(crate) struct ColumnEncoder {
    oracle_type: u8,
    oci: bool,
    /// Text goes out as UTF-16, as the descriptor announces it.
    national: bool,
    data_type: DataType,
    heading: String,
}

impl ColumnEncoder {
    pub(crate) fn new(column: &trixdb_core::ColumnMeta, caps: DescribeCaps) -> Result<Self> {
        if column.name.len() > 64 * 1024 {
            return Err(Error::DataConversionError(
                "result column heading exceeds the TNS metadata budget".into(),
            ));
        }
        let descriptor = column_meta(column, 1, caps);
        let expected = match &column.data_type {
            DataType::Decimal { .. }
            | DataType::Int64
            | DataType::Bool
            | DataType::Year
            | DataType::Bit { .. }
            | DataType::Unsigned { .. } => 2,
            DataType::Float64 => 101,
            DataType::Float32 => 100,
            DataType::BinaryDecimal { .. } => 2,
            DataType::Text(text) => match text.kind {
                TextKind::Nclob if caps.lob_locators => 112,
                TextKind::Char | TextKind::Nchar => 96,
                TextKind::Long => 8,
                _ => 1,
            },
            DataType::RowId { .. } => 1,
            DataType::Raw { .. } => 23,
            DataType::LongRaw => 24,
            DataType::Varchar {
                max_len: Some(DataType::CLOB_LENGTH),
            } if caps.lob_locators => 112,
            DataType::Blob if caps.lob_locators => 113,
            DataType::Varchar { .. }
            | DataType::Collated { .. }
            | DataType::Json
            | DataType::Uuid
            | DataType::Enum { .. }
            | DataType::Set { .. } => 1,
            DataType::Date | DataType::DateOnly => 12,
            DataType::Timestamp { .. } | DataType::TimestampTz { .. }
                if caps.native_timestamps
                    && (!caps.datetime_as_date
                        || matches!(column.data_type, DataType::TimestampTz { .. })) =>
            {
                if matches!(column.data_type, DataType::TimestampTz { .. }) {
                    181
                } else {
                    180
                }
            }
            DataType::Timestamp { .. } | DataType::TimestampTz { .. } => 12,
            DataType::Time { .. } => 1,
            DataType::IntervalYm { .. } => 182,
            DataType::IntervalDs { .. } => 183,
            DataType::Bytes | DataType::Blob | DataType::Geometry { .. } => 23,
            DataType::TimestampLtz { .. } => 231,
        };
        if descriptor.oracle_type != expected {
            return Err(Error::DataConversionError(format!(
                "descriptor for {} names type {} but the encoder expects {}",
                column.name, descriptor.oracle_type, expected
            )));
        }
        Ok(Self {
            oracle_type: expected,
            oci: caps.oci,
            // LOB locator payloads travel as UTF-8 through tnswire's LOB
            // transport; only the descriptor's character-set form is national.
            national: descriptor.charset_form == NATIONAL_FORM && !matches!(expected, 112 | 113),
            data_type: column.data_type.clone(),
            heading: descriptor.name,
        })
    }

    #[cfg(test)]
    pub(crate) fn oracle_type(&self) -> u8 {
        self.oracle_type
    }

    #[cfg(test)]
    pub(crate) fn heading(&self) -> &str {
        &self.heading
    }

    /// Append `value`, encoded as [`Self::encode`] does, to `batch`. Text and
    /// bytes a database-charset column sends as they are and integers of a
    /// number column are written straight into the batch.
    pub(crate) fn encode_into(&self, value: &Value, batch: &mut RowBatch) -> Result<()> {
        match value {
            Value::Null => batch.push_null(),
            Value::Varchar(text) if self.sends_as_is(value) => batch.push_value(text.as_bytes()),
            Value::Bytes(bytes) if self.sends_as_is(value) => batch.push_value(bytes),
            Value::Int64(number) if self.number_column() => {
                batch.push_with(|out| {
                    wire::encode_oracle_number_i64_into(*number, out);
                    Ok::<_, Error>(())
                })?;
            }
            value => match self.encode(value)? {
                Some(bytes) => batch.push_value(&bytes),
                None => batch.push_null(),
            },
        }
        Ok(())
    }

    /// Whether [`Self::encode`] sends this text or bytes value unchanged.
    fn sends_as_is(&self, value: &Value) -> bool {
        !self.national
            && !matches!(self.oracle_type, 100 | 101)
            && matches!(
                (value, &self.data_type),
                (
                    Value::Varchar(_),
                    DataType::Varchar { .. }
                        | DataType::Text(_)
                        | DataType::RowId { .. }
                        | DataType::Json
                        | DataType::Collated { .. }
                        | DataType::Enum { .. }
                        | DataType::Set { .. },
                ) | (
                    Value::Bytes(_) | Value::Varchar(_),
                    DataType::Bytes
                        | DataType::Blob
                        | DataType::Raw { .. }
                        | DataType::LongRaw
                        | DataType::Geometry { .. },
                )
            )
    }

    /// Whether [`Self::encode`] sends an integer as an Oracle NUMBER.
    fn number_column(&self) -> bool {
        !self.national
            && !matches!(self.oracle_type, 1 | 8 | 96 | 100 | 101)
            && matches!(
                self.data_type,
                DataType::Int64
                    | DataType::Unsigned { .. }
                    | DataType::Decimal { .. }
                    | DataType::BinaryDecimal { .. }
                    | DataType::Year
                    | DataType::Bit { .. }
                    | DataType::Bool
            )
    }

    pub(crate) fn encode(&self, value: &Value) -> Result<Option<Vec<u8>>> {
        let bytes = self.encode_in_database_charset(value)?;
        if !self.national {
            return Ok(bytes);
        }
        bytes
            .map(|bytes| {
                let text = std::str::from_utf8(&bytes).map_err(|_| {
                    Error::DataConversionError(format!(
                        "national column {} holds text that is not UTF-8",
                        self.heading
                    ))
                })?;
                Ok(text.encode_utf16().flat_map(u16::to_be_bytes).collect())
            })
            .transpose()
    }

    fn encode_in_database_charset(&self, value: &Value) -> Result<Option<Vec<u8>>> {
        if value.is_null() {
            return Ok(None);
        }
        // Schema inference is not exact for every expression. Character
        // columns carry a number or interval as its text, and a BINARY_DOUBLE
        // slot takes any number as a double.
        if matches!(self.oracle_type, 1 | 8 | 96) {
            let text = match value {
                Value::Bool(v) => Some(i64::from(*v).to_string()),
                Value::Int64(v) => Some(v.to_string()),
                Value::Float64(v) => Some(v.to_string()),
                Value::Decimal(v) => Some(v.to_string()),
                Value::Time(v) if !matches!(self.data_type, DataType::Time { .. }) => {
                    Some(trixdb_core::datetime::time_to_string(*v))
                }
                Value::IntervalYm(v) => Some(trixdb_core::datetime::interval_ym_to_string(*v)),
                Value::IntervalDs(v) => Some(format!(
                    "{}.{:06}",
                    trixdb_core::datetime::interval_ds_to_string(*v),
                    v.unsigned_abs() % 1_000_000
                )),
                _ => None,
            };
            if let Some(text) = text {
                return Ok(Some(text.into_bytes()));
            }
        }
        if let 100 | 101 = self.oracle_type {
            let number = match value {
                Value::Int64(v) => Some(*v as f64),
                Value::Decimal(v) => Some(v.to_f64()),
                _ => None,
            };
            if let Some(number) = number {
                return encode_value(&Value::Float64(number), self.oracle_type, self.oci);
            }
        }
        let agrees = match &self.data_type {
            DataType::Bytes
            | DataType::Blob
            | DataType::Raw { .. }
            | DataType::LongRaw
            | DataType::Geometry { .. } => {
                matches!(value, Value::Bytes(_) | Value::Varchar(_))
            }
            DataType::Varchar { .. }
            | DataType::Text(_)
            | DataType::RowId { .. }
            | DataType::Json
            | DataType::Collated { .. }
            | DataType::Enum { .. }
            | DataType::Set { .. } => {
                matches!(value, Value::Varchar(_))
            }
            DataType::Date
            | DataType::DateOnly
            | DataType::Timestamp { .. }
            | DataType::TimestampTz { .. }
            | DataType::TimestampLtz { .. } => {
                matches!(value, Value::Timestamp(_) | Value::TimestampTz { .. })
            }
            DataType::Time { .. } => matches!(value, Value::Time(_)),
            DataType::IntervalYm { .. } => matches!(value, Value::IntervalYm(_)),
            DataType::Uuid => matches!(value, Value::Uuid(_)),
            DataType::IntervalDs { .. } => matches!(value, Value::IntervalDs(_)),
            DataType::Int64
            | DataType::Unsigned { .. }
            | DataType::Decimal { .. }
            | DataType::BinaryDecimal { .. }
            | DataType::Float64
            | DataType::Float32
            | DataType::Year
            | DataType::Bit { .. }
            | DataType::Bool => matches!(
                value,
                Value::Bool(_) | Value::Int64(_) | Value::Float64(_) | Value::Decimal(_)
            ),
        };
        if !agrees {
            return Err(Error::DataConversionError(format!(
                "value does not match the compiled encoder for {:?} column {}",
                self.data_type, self.heading
            )));
        }
        encode_value(value, self.oracle_type, self.oci)
    }
}

pub(crate) fn encode_value(value: &Value, oracle_type: u8, oci: bool) -> Result<Option<Vec<u8>>> {
    if value.is_null() {
        return Ok(None);
    }
    let bytes = match (value, oracle_type) {
        (Value::Varchar(v), _) => v.clone().into_bytes(),
        (Value::Uuid(id), _) => trixdb_core::Uuid::from_bytes(*id).to_string().into_bytes(),
        (Value::Bytes(v), _) => v.clone(),
        (Value::Bool(v), _) => wire::encode_oracle_number_i64(i64::from(*v)),
        (Value::Int64(v), _) => wire::encode_oracle_number_i64(*v),
        (Value::Decimal(v), _) => wire::encode_oracle_number_decimal(&v.to_string())?,
        (Value::Float64(v), 101) => encode::encode_binary_double(*v).to_vec(),
        (Value::Float64(v), 100) => encode::encode_binary_float(*v as f32).to_vec(),
        (Value::Float64(v), _) => encode_f64_as_number(*v)?,
        (Value::Timestamp(v), 12) => encode::encode_oracle_date(timestamp_naive(*v)?),
        (Value::Timestamp(v), 181) => {
            encode::encode_oracle_timestamp_tz(timestamp_naive(*v)?, (0, 0), oci)
        }
        (Value::Timestamp(v), _) => encode::encode_oracle_timestamp(timestamp_naive(*v)?, None),
        (
            Value::TimestampTz {
                utc_micros,
                offset_minutes,
            },
            181,
        ) => {
            // Oracle offsets range from -12:00 through +14:00; reject values
            // outside that range before encoding so the biased hour byte can
            // never overflow.
            if !(-12 * 60..=14 * 60).contains(offset_minutes) {
                return Err(Error::DataConversionError(format!(
                    "time zone offset out of range: {offset_minutes} minutes"
                )));
            }
            encode::encode_oracle_timestamp_tz(
                timestamp_naive(*utc_micros)?,
                ((offset_minutes / 60) as i8, (offset_minutes % 60) as i8),
                oci,
            )
        }
        // A client that cannot receive the zone sees the local reading.
        (
            Value::TimestampTz {
                utc_micros,
                offset_minutes,
            },
            oracle_type,
        ) => {
            let local = utc_micros.saturating_add(i64::from(*offset_minutes) * 60_000_000);
            let local = timestamp_naive(local)?;
            if oracle_type == 12 {
                encode::encode_oracle_date(local)
            } else {
                encode::encode_oracle_timestamp(local, None)
            }
        }
        (Value::Time(v), _) => trixdb_core::datetime::time_to_string(*v).into_bytes(),
        (Value::IntervalYm(v), _) => encode::encode_interval_year_to_month(*v),
        (Value::IntervalDs(v), _) => encode::encode_interval_day_to_second(0, 0, *v),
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

/// The Oracle protocol error for a condition raised while executing.
pub(crate) fn db_error(error: trixdb_core::DbError) -> Error {
    db_fault(error, trixdb_core::FaultContext::default())
}

/// The Oracle protocol error for a condition surfaced in `context`. The
/// number and text come from the Oracle renderer; nothing here chooses them.
pub(crate) fn db_fault(error: trixdb_core::DbError, context: trixdb_core::FaultContext) -> Error {
    let diagnostic = trixdb_sql::oracle::diagnose(&error, &context, &Default::default());
    Error::Ora {
        code: diagnostic.code,
        message: diagnostic.text,
        position: None,
    }
}

/// An error mapper for one request phase.
pub(crate) fn in_phase(phase: trixdb_core::Phase) -> impl Fn(trixdb_core::DbError) -> Error + Copy {
    move |error| db_fault(error, trixdb_core::FaultContext::in_phase(phase))
}

/// The Oracle protocol error for a failed batch. Number and text come from the
/// Oracle renderer with the failing row in the fault context.
///
/// tnswire's `Error::Ora` has no field for the batch-error row offset, so the
/// zero-based row is appended to the rendered text until the contract gains
/// one (needed hook: `Error::Ora { batch_row: Option<u32> }` mapped to the
/// batch-error offset of the response).
pub(crate) fn batch_failure_error(failure: &trixdb_engine::cursor::BatchFailure) -> Error {
    let fault = failure.fault();
    let diagnostic = trixdb_sql::oracle::render(&fault, &Default::default());
    Error::Ora {
        code: diagnostic.code,
        message: format!("{} (batch row {})", diagnostic.text, failure.row),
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
    fn timestamp_date_mapping_preserves_seconds_and_timezone_types() {
        let native = DescribeCaps {
            native_timestamps: true,
            ..DescribeCaps::LENIENT
        };
        let mapped = DescribeCaps {
            datetime_as_date: true,
            ..native
        };
        let timestamp =
            trixdb_core::ColumnMeta::new("ts", DataType::Timestamp { precision: 6 }, true);
        let zoned =
            trixdb_core::ColumnMeta::new("tz", DataType::TimestampTz { precision: 6 }, true);
        assert_eq!(column_meta(&timestamp, 1, native).oracle_type, 180);
        assert_eq!(column_meta(&timestamp, 1, mapped).oracle_type, 12);
        assert_eq!(column_meta(&zoned, 1, mapped).oracle_type, 181);
        let encoder = ColumnEncoder::new(&timestamp, mapped).unwrap();
        assert_eq!(
            encoder
                .encode(&Value::Timestamp(1_999_999))
                .unwrap()
                .unwrap(),
            [119, 170, 1, 1, 1, 1, 2]
        );
        assert_eq!(
            ColumnEncoder::new(&zoned, mapped).unwrap().oracle_type(),
            181
        );
    }

    #[test]
    fn timestamptz_binds_and_encodes_utc_fields_with_offset() {
        let value = bind_to_value(&BindValue::Temporal(
            "TIMESTAMPTZ '1970-01-01 00:00:01 -03:30'".into(),
        ))
        .unwrap();
        assert_eq!(
            value,
            Value::TimestampTz {
                utc_micros: 1_000_000,
                offset_minutes: -210
            }
        );
        let wire = encode_value(&value, 181, false).unwrap().unwrap();
        // Century/year 119/170, 00:00:01 UTC, then hour -3 and minute -30.
        assert_eq!(wire, [119, 170, 1, 1, 1, 1, 2, 0, 0, 0, 0, 17, 30]);
    }

    // A client decodes a column by the character-set form of its descriptor.
    #[test]
    fn national_text_is_sent_in_the_charset_it_is_described_with() {
        use trixdb_core::TextType;
        let caps = DescribeCaps {
            lob_locators: true,
            ..DescribeCaps::LENIENT
        };
        let column = |kind| {
            let data_type = DataType::Text(TextType::new(kind, Some(3), false));
            trixdb_core::ColumnMeta::new("c", data_type, true)
        };
        let text = Value::Varchar("a\u{e9}".into());
        for kind in [TextKind::Nvarchar2, TextKind::Nchar] {
            let column = column(kind);
            let described = column_meta(&column, 1, caps);
            assert_eq!(described.charset_form, 2);
            assert_eq!(described.max_size, 6);
            let encoder = ColumnEncoder::new(&column, caps).unwrap();
            assert_eq!(encoder.encode(&text).unwrap().unwrap(), [0, b'a', 0, 0xe9]);
        }
        for kind in [TextKind::Varchar2, TextKind::Char] {
            let column = column(kind);
            assert_eq!(column_meta(&column, 1, caps).charset_form, 1, "{kind:?}");
            let encoder = ColumnEncoder::new(&column, caps).unwrap();
            let sent = encoder.encode(&text).unwrap().unwrap();
            assert_eq!(sent, "a\u{e9}".as_bytes(), "{kind:?}");
        }
        // NCLOB is distinguished from CLOB by the descriptor's national form,
        // while the LOB transport itself serves UTF-8 bytes.
        let nclob = column(TextKind::Nclob);
        let described = column_meta(&nclob, 1, caps);
        assert_eq!(described.oracle_type, 112);
        assert_eq!(described.charset_form, 2);
        let encoder = ColumnEncoder::new(&nclob, caps).unwrap();
        assert_eq!(encoder.oracle_type(), 112);
        assert_eq!(
            encoder.encode(&text).unwrap().unwrap(),
            "a\u{e9}".as_bytes()
        );
    }

    #[test]
    fn jdbc_describes_native_floats_intervals_and_local_timestamps() {
        use trixdb_core::TextType;
        let caps = DescribeCaps::for_client(true, true, false, false);
        let meta = |data_type| trixdb_core::ColumnMeta::new("c", data_type, true);
        let round_trip = |column: &trixdb_core::ColumnMeta, value: Value, oracle_type: u8| {
            let described = column_meta(column, 1, caps);
            assert_eq!(described.oracle_type, oracle_type);
            let encoder = ColumnEncoder::new(column, caps).unwrap();
            assert_eq!(encoder.oracle_type(), oracle_type);
            encoder.encode(&value).unwrap().unwrap()
        };

        let float = round_trip(&meta(DataType::Float32), Value::Float64(1.5), 100);
        assert_eq!(float, encode::encode_binary_float(1.5));
        let double = round_trip(&meta(DataType::Float64), Value::Float64(1.5), 101);
        assert_eq!(double, encode::encode_binary_double(1.5));

        let ym = round_trip(
            &meta(DataType::IntervalYm { precision: 2 }),
            Value::IntervalYm(18),
            182,
        );
        assert_eq!(ym, encode::encode_interval_year_to_month(18));
        let ds = round_trip(
            &meta(DataType::IntervalDs {
                day_precision: 4,
                fraction_precision: 6,
            }),
            Value::IntervalDs(90_000_000),
            183,
        );
        assert_eq!(ds.len(), 11);

        let micros = 1_709_212_455_000_000;
        let ltz = round_trip(
            &meta(DataType::TimestampLtz { precision: 6 }),
            Value::Timestamp(micros),
            231,
        );
        assert_eq!(
            ltz,
            encode::encode_oracle_timestamp(timestamp_naive(micros).unwrap(), None)
        );

        // Text NCHAR still carries UTF-16 under the same caps.
        let nchar = meta(DataType::Text(TextType::new(
            TextKind::Nchar,
            Some(3),
            false,
        )));
        assert_eq!(column_meta(&nchar, 1, caps).charset_form, 2);
    }

    #[test]
    fn number_binds_declare_decimal_and_temporal_binds_declare_their_family() {
        let number = bind_to_param(&BindValue::Number("42".into())).unwrap();
        assert_eq!(number.value, Value::Int64(42));
        assert_eq!(
            number.data_type,
            Some(DataType::Decimal {
                precision: None,
                scale: None,
            })
        );
        let fraction = bind_to_param(&BindValue::Number("4.2".into())).unwrap();
        assert!(matches!(fraction.value, Value::Decimal(_)));
        assert_eq!(fraction.data_type, number.data_type);
        let string = bind_to_param(&BindValue::String("x".into())).unwrap();
        assert_eq!(string.data_type, Some(DataType::Varchar { max_len: None }));
        // tnswire's TIMESTAMP literal is the only temporal family channel it
        // provides; DATE cannot be recovered from it.
        let timestamp = bind_to_param(&BindValue::Temporal(
            "TIMESTAMP '2024-02-29 13:14:15'".into(),
        ))
        .unwrap();
        assert_eq!(
            timestamp.data_type,
            Some(DataType::Timestamp { precision: 6 })
        );
        let zoned = bind_to_param(&BindValue::Temporal(
            "TIMESTAMPTZ '2024-02-29 13:14:15 +00:00'".into(),
        ))
        .unwrap();
        assert_eq!(
            zoned.data_type,
            Some(DataType::TimestampTz { precision: 6 })
        );
        assert!(bind_to_param(&BindValue::Null).unwrap().data_type.is_none());
    }

    #[test]
    fn number_binds_keep_every_digit() {
        let text = "-12345678901234567890.123456789012345678";
        let value = bind_to_value(&BindValue::Number(text.into())).unwrap();
        let wire = encode_value(&value, 2, false).unwrap().unwrap();
        assert_eq!(wire, wire::encode_oracle_number_decimal(text).unwrap());
        assert!(matches!(value, Value::Decimal(d) if d.to_string() == text));
        assert!(
            bind_to_value(&BindValue::Number(
                "1.0000000000000000000000000000000000000001".into()
            ))
            .is_err()
        );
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

    #[test]
    fn compiled_encoder_preserves_long_heading_embedded_nul_and_null() {
        let heading = format!("heading_{}", "x".repeat(300));
        let meta = trixdb_core::ColumnMeta::new(
            heading.clone(),
            DataType::Varchar { max_len: None },
            true,
        );
        let encoder = ColumnEncoder::new(&meta, DescribeCaps::LENIENT).unwrap();
        assert_eq!(encoder.heading(), heading);
        assert_eq!(encoder.oracle_type(), 1);
        assert_eq!(encoder.encode(&Value::Null).unwrap(), None);
        assert_eq!(
            encoder
                .encode(&Value::Varchar("a\0b".into()))
                .unwrap()
                .unwrap(),
            b"a\0b"
        );
        assert!(encoder.encode(&Value::Bytes(vec![1, 2])).is_err());
        let too_long = trixdb_core::ColumnMeta::new(
            "x".repeat(64 * 1024 + 1),
            DataType::Varchar { max_len: None },
            true,
        );
        assert!(ColumnEncoder::new(&too_long, DescribeCaps::LENIENT).is_err());
    }

    #[test]
    fn compiled_encoder_converts_loosely_inferred_values() {
        let text = trixdb_core::ColumnMeta::new("t", DataType::Varchar { max_len: None }, true);
        let text = ColumnEncoder::new(&text, DescribeCaps::LENIENT).unwrap();
        assert_eq!(text.encode(&Value::Int64(42)).unwrap().unwrap(), b"42");
        let double = trixdb_core::ColumnMeta::new("d", DataType::Float64, true);
        let caps = DescribeCaps {
            native_binary_floats: true,
            ..DescribeCaps::LENIENT
        };
        let double = ColumnEncoder::new(&double, caps).unwrap();
        assert_eq!(
            double.encode(&Value::Int64(2)).unwrap(),
            encode_value(&Value::Float64(2.0), 101, false).unwrap()
        );
    }

    #[test]
    fn compiled_encoder_agrees_on_timezones_and_exact_numeric() {
        let tz_meta =
            trixdb_core::ColumnMeta::new("tz", DataType::TimestampTz { precision: 6 }, true);
        let native = DescribeCaps {
            native_timestamps: true,
            ..DescribeCaps::LENIENT
        };
        let tz_native = ColumnEncoder::new(&tz_meta, native).unwrap();
        assert_eq!(tz_native.oracle_type(), 181);
        let value = Value::TimestampTz {
            utc_micros: 1_000_000,
            offset_minutes: -210,
        };
        assert_eq!(
            tz_native.encode(&value).unwrap(),
            encode_value(&value, 181, native.oci).unwrap()
        );
        let tz_lenient = ColumnEncoder::new(&tz_meta, DescribeCaps::LENIENT).unwrap();
        assert_eq!(tz_lenient.oracle_type(), 12);
        assert_eq!(
            tz_lenient.encode(&value).unwrap(),
            encode_value(&value, 12, false).unwrap()
        );

        let decimal_meta = trixdb_core::ColumnMeta::new(
            "n",
            DataType::Decimal {
                precision: Some(38),
                scale: Some(18),
            },
            false,
        );
        let decimal_encoder = ColumnEncoder::new(&decimal_meta, DescribeCaps::LENIENT).unwrap();
        let text = "-12345678901234567890.123456789012345678";
        let decimal = Value::Decimal(text.parse().unwrap());
        assert_eq!(
            decimal_encoder.encode(&decimal).unwrap().unwrap(),
            wire::encode_oracle_number_decimal(text).unwrap()
        );
        let numeric = Value::Time(1);
        assert!(decimal_encoder.encode(&numeric).is_err());
    }
}

#[cfg(test)]
mod fuzz_tests {
    use super::*;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    const SEED: u64 = 0x3c6e_f372_fe94_f82b;
    const ORACLE_TYPES: [u8; 11] = [1, 2, 12, 23, 100, 101, 180, 181, 182, 183, 112];

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn text(&mut self, alphabet: &[char], max: usize) -> String {
            let len = (self.next() as usize) % (max + 1);
            (0..len)
                .map(|_| alphabet[(self.next() as usize) % alphabet.len()])
                .collect()
        }

        fn value(&mut self) -> Value {
            match self.next() % 13 {
                0 => Value::Null,
                1 => Value::Bool(self.next() & 1 == 0),
                2 => Value::Int64(match self.next() % 4 {
                    0 => i64::MIN,
                    1 => i64::MAX,
                    2 => 0,
                    _ => self.next() as i64,
                }),
                3 => Value::Float64(f64::from_bits(match self.next() % 4 {
                    0 => f64::NAN.to_bits(),
                    1 => f64::INFINITY.to_bits(),
                    2 => (-0.0f64).to_bits(),
                    _ => self.next(),
                })),
                4 => Value::Decimal(
                    [
                        "0",
                        "-1",
                        "1.5",
                        "99999999999999999999999999999999999999",
                        "1E-130",
                    ][self.next() as usize % 5]
                        .parse()
                        .unwrap(),
                ),
                5 => Value::Varchar(match self.next() % 4 {
                    0 => String::new(),
                    1 => "a\0b".into(),
                    2 => "é😀".repeat(20),
                    _ => format!("v{}", self.next()),
                }),
                6 => Value::Timestamp(self.next() as i64),
                7 => Value::Bytes(vec![(self.next() >> 24) as u8; self.next() as usize % 24]),
                8 => Value::TimestampTz {
                    utc_micros: self.next() as i64,
                    offset_minutes: self.next() as i16,
                },
                9 => Value::Time(self.next() as i64),
                10 => Value::IntervalYm(self.next() as i32),
                11 => Value::IntervalDs(self.next() as i64),
                _ => Value::Null,
            }
        }
    }

    fn no_panic<T>(what: &str, input: &str, f: impl FnOnce() -> T) {
        let result = catch_unwind(AssertUnwindSafe(f));
        assert!(
            result.is_ok(),
            "{what} panicked for malformed input {input:?}"
        );
    }

    #[test]
    fn bind_decoders_and_value_encoders_never_panic_on_fuzzed_input() {
        let alphabet: Vec<char> = "0123456789+-.eE:' TZ_abcNAN,é\0".chars().collect();
        let mut rng = Rng(SEED);
        for _ in 0..2000 {
            let number = rng.text(&alphabet, 48);
            let temporal = rng.text(&alphabet, 64);
            let bytes = {
                let len = (rng.next() as usize) % 17;
                (0..len)
                    .map(|_| (rng.next() >> 24) as u8)
                    .collect::<Vec<_>>()
            };
            let binds = [
                BindValue::Number(number.clone()),
                BindValue::Temporal(temporal.clone()),
                BindValue::Temporal(format!("TIMESTAMP '{temporal}'")),
                BindValue::Temporal(format!("TIMESTAMPTZ '{temporal}'")),
                BindValue::Bytes(bytes.clone()),
                BindValue::String(number.clone()),
                BindValue::Boolean(rng.next() & 1 == 0),
                BindValue::BinaryDouble(f64::from_bits(rng.next())),
                BindValue::Null,
                BindValue::RefCursor,
            ];
            for bind in &binds {
                let label = format!("{bind:?}");
                no_panic("bind_to_value", &label, || {
                    let _ = bind_to_value(bind);
                });
                no_panic("bind_to_value+encode", &label, || {
                    if let Ok(value) = bind_to_value(bind) {
                        for oracle_type in ORACLE_TYPES {
                            for oci in [false, true] {
                                let _ = encode_value(&value, oracle_type, oci);
                            }
                        }
                    }
                });
            }
            let value = rng.value();
            let label = format!("{value:?}");
            no_panic("encode_value", &label, || {
                for oracle_type in ORACLE_TYPES {
                    for oci in [false, true] {
                        let _ = encode_value(&value, oracle_type, oci);
                    }
                }
            });
            no_panic("encode_value+from_value", &label, || {
                for oracle_type in ORACLE_TYPES {
                    for oci in [false, true] {
                        let _ = encode_value(&value, oracle_type, oci);
                    }
                }
            });
        }

        // Fixed minimized malformed bind cases.
        for bad in [
            BindValue::Number("1e9999".into()),
            BindValue::Number("not a number".into()),
            BindValue::Temporal("garbage".into()),
            BindValue::Temporal("TIMESTAMP '2024-13-40 99:99:99'".into()),
            BindValue::Temporal("TIMESTAMPTZ '1970-01-01 00:00:01 +99:99'".into()),
        ] {
            assert!(bind_to_value(&bad).is_err(), "{bad:?}");
        }
        assert_eq!(
            bind_to_value(&BindValue::Temporal(
                "TIMESTAMP '1970-01-01 00:00:01.000001'".into()
            ))
            .unwrap(),
            Value::Timestamp(1_000_001)
        );
        // Minimized overflow regression: an out-of-range TZ hour byte used to
        // overflow while encoding TIMESTAMP WITH TIME ZONE.
        for offset_minutes in [i16::MIN, i16::MAX, 14 * 60 + 1, -12 * 60 - 1] {
            let value = Value::TimestampTz {
                utc_micros: 0,
                offset_minutes,
            };
            assert!(encode_value(&value, 181, false).is_err());
            assert!(encode_value(&value, 181, true).is_err());
        }
    }

    #[test]
    fn compiled_encoders_never_panic_on_fuzzed_values() {
        use trixdb_core::DataType;
        let types = [
            DataType::Decimal {
                precision: None,
                scale: None,
            },
            DataType::Decimal {
                precision: Some(38),
                scale: Some(18),
            },
            DataType::Int64,
            DataType::Unsigned { bits: 8 },
            DataType::Unsigned { bits: 64 },
            DataType::Float64,
            DataType::Bool,
            DataType::Varchar { max_len: None },
            DataType::Varchar { max_len: Some(4) },
            DataType::Varchar {
                max_len: Some(DataType::CLOB_LENGTH),
            },
            DataType::Bytes,
            DataType::Blob,
            DataType::Date,
            DataType::DateOnly,
            DataType::Timestamp { precision: 6 },
            DataType::TimestampTz { precision: 6 },
            DataType::TimestampLtz { precision: 6 },
            DataType::Time { precision: 6 },
            DataType::IntervalYm { precision: 2 },
            DataType::IntervalDs {
                day_precision: 4,
                fraction_precision: 6,
            },
            DataType::Json,
            DataType::Uuid,
            DataType::Enum {
                members: vec!["a".into()],
            },
        ];
        let native = DescribeCaps {
            native_binary_floats: true,
            native_timestamps: true,
            native_intervals: true,
            lob_locators: true,
            ..DescribeCaps::LENIENT
        };
        let caps = [DescribeCaps::LENIENT, native];
        let mut rng = Rng(SEED ^ 0xa54f_f53a_5f1d_36f1);
        for ty in &types {
            let meta = trixdb_core::ColumnMeta::new("c", ty.clone(), true);
            for cap in caps {
                let Ok(encoder) = ColumnEncoder::new(&meta, cap) else {
                    continue;
                };
                for _ in 0..80 {
                    let value = rng.value();
                    let label = format!("{value:?}");
                    no_panic("ColumnEncoder::encode", &label, || {
                        let _ = encoder.encode(&value);
                    });
                }
            }
        }
    }
}
