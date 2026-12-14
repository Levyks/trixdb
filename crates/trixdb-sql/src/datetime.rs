//! UTC timestamp parsing and formatting helpers.

use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use trixdb_core::DbError;

pub fn now_micros() -> i64 {
    Utc::now().timestamp_micros()
}

pub fn timestamp_to_string(micros: i64) -> String {
    DateTime::from_timestamp_micros(micros).map_or_else(
        || format!("{micros}us"),
        |dt| dt.format("%Y-%m-%d %H:%M:%S%.f").to_string(),
    )
}

/// Convert a parsed datetime to epoch microseconds, rejecting nonzero
/// sub-microsecond input. The engine domain is microseconds; chrono parses
/// fractional digits beyond the sixth into nanoseconds that plain
/// `timestamp_micros()` would silently truncate — a lossy conversion that
/// can change keys and equality (finding D). Zero excess digits (trailing
/// zeros) are exact and accepted.
fn micros_exact(dt: chrono::NaiveDateTime, original: &str) -> Result<i64, DbError> {
    let utc = dt.and_utc();
    if !utc.timestamp_subsec_nanos().is_multiple_of(1000) {
        return Err(DbError::TypeMismatch(format!(
            "timestamp `{original}` has nonzero fractional digits beyond microsecond precision"
        )));
    }
    Ok(utc.timestamp_micros())
}

/// Parse the ISO-ish timestamp forms accepted implicitly by the engine.
pub fn parse_timestamp(text: &str) -> Result<i64, DbError> {
    parse_timestamp_with_format(text, None)
}

/// Parse a timestamp using a small Oracle-compatible format-model subset.
///
/// Supported tokens include `YYYY`, `MM`, `DD`, `HH24`, `MI`, `SS`, `FF` and
/// common punctuation. Without a format the engine accepts ISO dates and
/// datetimes in UTC.
pub fn parse_timestamp_with_format(text: &str, format: Option<&str>) -> Result<i64, DbError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(DbError::TypeMismatch(
            "cannot convert empty string to timestamp".into(),
        ));
    }

    if let Some(format) = format {
        let chrono_format = oracle_format_to_chrono(format);
        if let Ok(dt) = NaiveDateTime::parse_from_str(text, &chrono_format) {
            return micros_exact(dt, text);
        }
        if let Ok(date) = NaiveDate::parse_from_str(text, &chrono_format) {
            return Ok(date.and_time(NaiveTime::MIN).and_utc().timestamp_micros());
        }
        return Err(DbError::TypeMismatch(format!(
            "timestamp `{text}` does not match format `{format}`"
        )));
    }

    for fmt in [
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y/%m/%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d",
        "%Y/%m/%d",
    ] {
        if let Ok(dt) = NaiveDateTime::parse_from_str(text, fmt) {
            return micros_exact(dt, text);
        }
        if let Ok(date) = NaiveDate::parse_from_str(text, fmt) {
            return Ok(date.and_time(NaiveTime::MIN).and_utc().timestamp_micros());
        }
    }
    Err(DbError::TypeMismatch(format!(
        "cannot parse `{text}` as a UTC timestamp"
    )))
}

fn oracle_format_to_chrono(format: &str) -> String {
    // Token replacement is deliberately longest-first. Oracle format models are
    // case-insensitive for these elements, so normalize before substitution.
    let upper = format.to_uppercase();
    let mut out = upper;
    for (oracle, chrono) in [
        ("HH24", "%H"),
        ("YYYY", "%Y"),
        (".FF6", "%.6f"),
        (".FF3", "%.3f"),
        (".FF", "%.f"),
        ("FF6", "%f"),
        ("FF3", "%f"),
        ("FF", "%f"),
        ("MM", "%m"),
        ("DD", "%d"),
        ("HH", "%H"),
        ("MI", "%M"),
        ("SS", "%S"),
    ] {
        out = out.replace(oracle, chrono);
    }
    out
}

/// Truncate a UTC-microsecond datetime to an Oracle TRUNC unit. The default
/// unit is day midnight (`DD`). Supported unit spellings follow Oracle's
/// format models: year (`YYYY`/`YEAR`/`YY`), month (`MM`/`MONTH`/`MON`),
/// day (`DD`/`DDD`), hour (`HH24`/`HH`) and minute (`MI`). Quarter (`Q`),
/// week (`IW`/`W`) and the other calendar-shaped units are honestly
/// unsupported rather than approximated.
pub fn trunc_datetime(micros: i64, unit: Option<&str>) -> Result<i64, DbError> {
    let unit = unit.unwrap_or("DD").to_uppercase();
    let dt = DateTime::from_timestamp_micros(micros)
        .ok_or_else(|| DbError::TypeMismatch(format!("timestamp {micros} out of range")))?
        .naive_utc();
    use chrono::{Datelike, Timelike};
    let truncated = match unit.as_str() {
        "YYYY" | "YEAR" | "YY" => NaiveDate::from_ymd_opt(dt.year(), 1, 1)
            .map(|d| d.and_time(NaiveTime::MIN)),
        "MM" | "MONTH" | "MON" => NaiveDate::from_ymd_opt(dt.year(), dt.month(), 1)
            .map(|d| d.and_time(NaiveTime::MIN)),
        "DD" | "DDD" => Some(dt.date().and_time(NaiveTime::MIN)),
        "HH24" | "HH" | "HH12" => dt
            .date()
            .and_hms_opt(dt.hour(), 0, 0),
        "MI" => dt.date().and_hms_opt(dt.hour(), dt.minute(), 0),
        other => {
            return Err(DbError::Unsupported(format!(
                "TRUNC datetime unit `{other}` is not implemented; supported: YYYY, MM, DD, HH24, MI"
            )))
        }
    };
    let Some(truncated) = truncated else {
        return Err(DbError::Internal("TRUNC produced an invalid calendar date".into()));
    };
    Ok(truncated.and_utc().timestamp_micros())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_iso_date_and_datetime() {
        assert_eq!(parse_timestamp("1970-01-01").unwrap(), 0);
        assert_eq!(parse_timestamp("1970-01-01 00:00:01").unwrap(), 1_000_000);
    }

    #[test]
    fn parses_oracle_format() {
        assert_eq!(
            parse_timestamp_with_format("2024/02/03 04:05:06", Some("YYYY/MM/DD HH24:MI:SS"))
                .unwrap(),
            parse_timestamp("2024-02-03 04:05:06").unwrap()
        );
    }
}
