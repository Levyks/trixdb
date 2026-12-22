//! SQL type conversion and value arithmetic.

use trixdb_core::{DataType, DbError, TextKind, Value};

use trixdb_ir::value::{coerce_value, local_datetime};

pub fn localize(value: Value, target: &DataType, offset_minutes: i16) -> Result<Value, DbError> {
    if offset_minutes == 0
        || !matches!(target, DataType::TimestampLtz { .. })
        || !matches!(value, Value::Timestamp(_) | Value::Varchar(_))
    {
        return Ok(value);
    }
    let local = local_datetime(value, target)?;
    Ok(Value::TimestampTz {
        utc_micros: local - i64::from(offset_minutes) * 60_000_000,
        offset_minutes,
    })
}

/// The one assignment coercion path for every write (literal, bind, default,
/// generated column, CTAS/backfill, trigger NEW, cascade, upsert and ALTER):
/// canonical type conversion first, then the column's pre-resolved
/// [`trixdb_core::Domain`] through [`trixdb_core::CoercionPlan`]. The
/// declaration string supplies diagnostics only and is never re-parsed here
/// (G10.B).
///
/// A statement of a MySQL session converts by MySQL's rules, which need its
/// environment: what does not fit is a warning or an error there.
pub fn coerce_column(
    value: Value,
    column: &trixdb_catalog::ColumnDef,
    mysql: Option<&trixdb_ir::mysql::Env>,
) -> Result<Value, DbError> {
    // A whole number in range is stored as it is.
    if mysql.is_none()
        && let (
            Value::Int64(number),
            DataType::Decimal { precision, scale },
            trixdb_core::Domain::Decimal {
                precision: kept,
                scale: kept_scale,
            },
        ) = (&value, &column.data_type, &column.domain)
        && (precision, scale.map(i16::from)) == (kept, *kept_scale)
        && trixdb_core::numeric::whole_number_fits(*number, *precision, *kept_scale)
    {
        return Ok(value);
    }
    let name = column.display_spelling();
    let foreign = matches!(
        column.data_type,
        // Oracle DATE stores time to seconds. A MySQL session writing an
        // Oracle-owned column must use that domain, not MySQL's calendar DATE.
        DataType::Date
            | DataType::Text(_)
            | DataType::RowId { .. }
            | DataType::BinaryDecimal { .. }
            | DataType::Raw { .. }
            | DataType::LongRaw
    );
    if let Some(env) = mysql.filter(|_| !foreign) {
        let target = trixdb_ir::mysql::Target {
            name,
            data_type: &column.data_type,
            declared: &column.declared,
        };
        return trixdb_ir::mysql::assign(value, &target, env);
    }
    let converted =
        coerce_value(value, &column.data_type).map_err(|error| error.with_column(name))?;
    trixdb_core::CoercionPlan::new(name, &column.domain, &column.declared, false)
        .validate(converted)
}

/// The one representation of a `NUMBER` column value: integers that fit
/// `i64` take the small form, so a value's key bytes determine it exactly.
pub fn type_name(data_type: &DataType) -> String {
    match data_type {
        DataType::Decimal { precision, scale } => match (precision, scale) {
            (Some(p), Some(s)) => format!("NUMBER({p},{s})"),
            (Some(p), None) => format!("NUMBER({p})"),
            _ => "NUMBER".into(),
        },
        DataType::Int64 => "INTEGER".into(),
        DataType::Float64 => "BINARY_DOUBLE".into(),
        DataType::Varchar {
            max_len: Some(DataType::CLOB_LENGTH),
        } => "CLOB".into(),
        DataType::Varchar { max_len } | DataType::Collated { max_len, .. } => {
            max_len.map_or_else(|| "VARCHAR2".into(), |len| format!("VARCHAR2({len})"))
        }
        DataType::Text(text) => {
            let name = match text.kind {
                TextKind::Varchar2 => "VARCHAR2",
                TextKind::Char => "CHAR",
                TextKind::Nvarchar2 => "NVARCHAR2",
                TextKind::Nchar => "NCHAR",
                TextKind::Long => "LONG",
                TextKind::Nclob => "NCLOB",
            };
            text.max_len
                .map_or_else(|| name.into(), |len| format!("{name}({len})"))
        }
        DataType::Float32 => "BINARY_FLOAT".into(),
        DataType::BinaryDecimal { bits } => format!("FLOAT({bits})"),
        DataType::Raw { max_len } => format!("RAW({max_len})"),
        DataType::LongRaw => "LONG RAW".into(),
        DataType::RowId { universal } => if *universal { "UROWID" } else { "ROWID" }.into(),
        DataType::Timestamp { precision } => format!("TIMESTAMP({precision})"),
        DataType::TimestampTz { precision } => {
            format!("TIMESTAMP({precision}) WITH TIME ZONE")
        }
        DataType::Time { precision } => format!("TIME({precision})"),
        DataType::IntervalYm { precision } => {
            format!("INTERVAL YEAR({precision}) TO MONTH")
        }
        DataType::IntervalDs {
            day_precision,
            fraction_precision,
        } => format!("INTERVAL DAY({day_precision}) TO SECOND({fraction_precision})"),
        DataType::Date => "DATE".into(),
        DataType::DateOnly => "DATE".into(),
        DataType::Bytes | DataType::Blob => "BLOB".into(),
        DataType::Bool => "BOOLEAN".into(),
        DataType::Json => "JSON".into(),
        DataType::Uuid => "UUID".into(),
        DataType::Unsigned { bits } => format!("UNSIGNED({bits})"),
        DataType::Enum { .. } => "ENUM".into(),
        DataType::Set { .. } => "SET".into(),
        DataType::Year => "YEAR".into(),
        DataType::Bit { bits } => format!("BIT({bits})"),
        DataType::Geometry { shape, .. } => shape.name().to_uppercase(),
        DataType::TimestampLtz { precision } => {
            format!("TIMESTAMP({precision}) WITH LOCAL TIME ZONE")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use trixdb_core::LengthUnit;

    #[test]
    fn interval_values_respect_column_precisions() {
        let ym = DataType::IntervalYm { precision: 1 };
        assert!(coerce_value(Value::Varchar("9-11".into()), &ym).is_ok());
        assert!(coerce_value(Value::Varchar("10-0".into()), &ym).is_err());
        let ds = DataType::IntervalDs {
            day_precision: 1,
            fraction_precision: 0,
        };
        assert_eq!(
            coerce_value(Value::Varchar("1 00:00:00.5".into()), &ds).unwrap(),
            Value::IntervalDs(86_401_000_000)
        );
        assert!(coerce_value(Value::Varchar("10 00:00".into()), &ds).is_err());
    }

    #[test]
    fn varchar_length_is_enforced() {
        let err = coerce_value(
            Value::Varchar("toolong".into()),
            &DataType::Varchar { max_len: Some(4) },
        )
        .unwrap_err();
        assert!(
            matches!(
                err,
                DbError::ValueTooLong {
                    actual: 7,
                    limit: 4,
                    unit: LengthUnit::Characters,
                    ..
                }
            ),
            "got {err:?}"
        );
    }
}
