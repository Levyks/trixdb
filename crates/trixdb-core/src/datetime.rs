//! UTC timestamp parsing and formatting helpers.

use crate::DbError;
#[cfg(not(target_arch = "wasm32"))]
use chrono::Utc;
use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime};

/// The stored form of MySQL's `0000-00-00`. The dates no calendar has, with a
/// zero month or day, follow it in order and stay far below any real instant.
pub const ZERO_DATETIME: i64 = -(1 << 62);

pub fn now_micros() -> i64 {
    #[cfg(target_arch = "wasm32")]
    {
        (wasm_clock::now_ms() * 1000.0) as i64
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        Utc::now().timestamp_micros()
    }
}

#[cfg(target_arch = "wasm32")]
mod wasm_clock {
    #[wasm_bindgen::prelude::wasm_bindgen]
    extern "C" {
        #[wasm_bindgen::prelude::wasm_bindgen(js_namespace = Date, js_name = now)]
        pub fn now_ms() -> f64;
    }
}

/// A DATE value without its midnight time-of-day part.
pub fn date_to_string(micros: i64) -> String {
    DateTime::from_timestamp_micros(micros).map_or_else(
        || timestamp_to_string(micros),
        |dt| dt.format("%Y-%m-%d").to_string(),
    )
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

/// The wall-clock reading, in microseconds, of an instant at an offset.
pub fn local_micros(utc_micros: i64, offset_minutes: i16) -> i64 {
    utc_micros.saturating_add(i64::from(offset_minutes) * 60_000_000)
}

/// Local reading followed by the `+HH:MM` offset.
pub fn timestamp_tz_to_string(utc_micros: i64, offset_minutes: i16) -> String {
    let sign = if offset_minutes < 0 { '-' } else { '+' };
    let minutes = offset_minutes.unsigned_abs();
    format!(
        "{} {sign}{:02}:{:02}",
        timestamp_to_string(local_micros(utc_micros, offset_minutes)),
        minutes / 60,
        minutes % 60
    )
}

/// Parse a datetime with an optional trailing `+HH:MM`, `-HH:MM` or `Z`,
/// returning the instant and the offset. Without one the value is read in the
/// session zone, UTC. Region names are not supported.
pub fn parse_timestamp_tz(text: &str) -> Result<(i64, i16), DbError> {
    let text = text.trim();
    let (local, offset) = split_offset(text)?;
    let micros = parse_timestamp(local)?;
    let utc = micros
        .checked_sub(i64::from(offset) * 60_000_000)
        .ok_or_else(|| DbError::TypeMismatch(format!("timestamp `{text}` out of range")))?;
    Ok((utc, offset))
}

fn split_offset(text: &str) -> Result<(&str, i16), DbError> {
    if let Some(local) = text.strip_suffix(['Z', 'z']) {
        return Ok((local.trim_end(), 0));
    }
    let Some(at) = text
        .len()
        .checked_sub(6)
        .filter(|at| text.is_char_boundary(*at))
    else {
        return Ok((text, 0));
    };
    let (local, zone) = text.split_at(at);
    let bytes = zone.as_bytes();
    let shaped = matches!(bytes[0], b'+' | b'-')
        && bytes[3] == b':'
        && [1, 2, 4, 5].iter().all(|i| bytes[*i].is_ascii_digit());
    if !shaped {
        return Ok((text, 0));
    }
    let hours = i16::from(bytes[1] - b'0') * 10 + i16::from(bytes[2] - b'0');
    let minutes = i16::from(bytes[4] - b'0') * 10 + i16::from(bytes[5] - b'0');
    // Oracle's offset domain is -12:00 through +14:00.
    let total = hours * 60 + minutes;
    let negative = bytes[0] == b'-';
    if minutes > 59 || total > if negative { 12 * 60 } else { 14 * 60 } {
        return Err(DbError::TypeMismatch(format!(
            "time zone offset `{zone}` is out of range"
        )));
    }
    Ok((local.trim_end(), if negative { -total } else { total }))
}

/// Round half up to `precision` fraction digits; six or more keeps the value.
pub fn round_to_precision(micros: i64, precision: u8) -> Result<i64, DbError> {
    if precision >= 6 {
        return Ok(micros);
    }
    let step = 10i64.pow(u32::from(6 - precision));
    micros
        .checked_add(step / 2)
        .and_then(|v| v.checked_sub(v.rem_euclid(step)))
        .ok_or_else(|| DbError::TypeMismatch("timestamp out of range".into()))
}

/// Drop the fraction digits past `precision`, towards the past.
pub fn truncate_to_precision(micros: i64, precision: u8) -> i64 {
    let step = 10i64.pow(u32::from(6 - precision.min(6)));
    micros - micros.rem_euclid(step)
}

const MICROS_PER_SECOND: i64 = 1_000_000;
/// MySQL's `TIME` bound, `838:59:59`.
pub const MAX_TIME_MICROS: i64 = (838 * 3600 + 59 * 60 + 59) * MICROS_PER_SECOND;

fn invalid(kind: &str, text: &str) -> DbError {
    DbError::TypeMismatch(format!("invalid {kind} value `{text}`"))
}

fn split_sign(text: &str) -> (i64, &str) {
    match text.strip_prefix('-') {
        Some(rest) => (-1, rest),
        None => (1, text.strip_prefix('+').unwrap_or(text)),
    }
}

/// An unsigned field of one to nine digits no larger than `max`.
fn field(text: &str, max: i64) -> Option<i64> {
    let digits = (1..=9).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit());
    digits
        .then(|| text.parse::<i64>().ok())
        .flatten()
        .filter(|value| *value <= max)
}

/// `SS[.ffffff]` in microseconds. Digits beyond the sixth must be zero.
fn seconds_field(text: &str) -> Option<i64> {
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    if !fraction.bytes().all(|b| b.is_ascii_digit()) || fraction.bytes().skip(6).any(|b| b != b'0')
    {
        return None;
    }
    let mut micros = 0;
    for place in 0..6 {
        micros = micros * 10 + i64::from(fraction.as_bytes().get(place).map_or(0, |b| b - b'0'));
    }
    Some(field(whole, 59)? * MICROS_PER_SECOND + micros)
}

/// `HH:MM[:SS[.f]]` with hours up to `max_hours`.
fn clock(text: &str, max_hours: i64) -> Option<i64> {
    let mut parts = text.split(':');
    let hours = field(parts.next()?, max_hours)?;
    let minutes = field(parts.next()?, 59)?;
    let seconds = parts.next().map_or(Some(0), seconds_field)?;
    parts
        .next()
        .is_none()
        .then_some((hours * 3600 + minutes * 60) * MICROS_PER_SECOND + seconds)
}

fn clock_to_string(micros: u64) -> String {
    let seconds = micros / 1_000_000;
    let mut out = format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    );
    let fraction = micros % 1_000_000;
    if fraction != 0 {
        out.push_str(format!(".{fraction:06}").trim_end_matches('0'));
    }
    out
}

/// Parse `[-]HHH:MM[:SS[.f]]`.
pub fn parse_time(text: &str) -> Result<i64, DbError> {
    let (sign, rest) = split_sign(text.trim());
    clock(rest, 838)
        .filter(|micros| *micros <= MAX_TIME_MICROS)
        .map(|micros| sign * micros)
        .ok_or_else(|| invalid("TIME", text))
}

pub fn time_to_string(micros: i64) -> String {
    let sign = if micros < 0 { "-" } else { "" };
    format!("{sign}{}", clock_to_string(micros.unsigned_abs()))
}

/// Parse `[+-]Y-M` into months.
pub fn parse_interval_ym(text: &str) -> Result<i32, DbError> {
    let (sign, rest) = split_sign(text.trim());
    rest.split_once('-')
        .and_then(|(years, months)| Some(field(years, 999_999_999)? * 12 + field(months, 11)?))
        .and_then(|months| i32::try_from(sign * months).ok())
        .ok_or_else(|| invalid("INTERVAL YEAR TO MONTH", text))
}

/// Oracle's `+YY-MM`.
pub fn interval_ym_to_string(months: i32) -> String {
    let sign = if months < 0 { '-' } else { '+' };
    let months = months.unsigned_abs();
    format!("{sign}{:02}-{:02}", months / 12, months % 12)
}

/// Parse `[+-]D HH:MM[:SS[.f]]` into microseconds.
pub fn parse_interval_ds(text: &str) -> Result<i64, DbError> {
    let (sign, rest) = split_sign(text.trim());
    rest.split_once(' ')
        .and_then(|(days, time)| {
            field(days, 999_999_999)?
                .checked_mul(86_400 * MICROS_PER_SECOND)?
                .checked_add(clock(time.trim_start(), 23)?)
        })
        .map(|micros| sign * micros)
        .ok_or_else(|| invalid("INTERVAL DAY TO SECOND", text))
}

/// Oracle's `+DD HH:MM:SS[.f]`.
pub fn interval_ds_to_string(micros: i64) -> String {
    let sign = if micros < 0 { '-' } else { '+' };
    let micros = micros.unsigned_abs();
    let day = 86_400_000_000;
    format!(
        "{sign}{:02} {}",
        micros / day,
        clock_to_string(micros % day)
    )
}

/// Add calendar months. A month end stays a month end only through
/// `ADD_MONTHS`; interval arithmetic rejects a day the month does not have
/// (ORA-01839).
pub fn shift_months(micros: i64, months: i64) -> Result<i64, DbError> {
    use chrono::Datelike;
    let out_of_range = |text: String| DbError::InvalidTemporal {
        fault: crate::TemporalFault::YearOutOfRange,
        text,
    };
    let dt = chrono::DateTime::from_timestamp_micros(micros)
        .ok_or_else(|| out_of_range(format!("{micros}us")))?
        .naive_utc();
    let total = i64::from(dt.year())
        .checked_mul(12)
        .and_then(|base| base.checked_add(i64::from(dt.month0())))
        .and_then(|base| base.checked_add(months))
        .ok_or_else(|| out_of_range(format!("{micros}us")))?;
    let year = i32::try_from(total.div_euclid(12))
        .map_err(|_| out_of_range(format!("year {}", total.div_euclid(12))))?;
    let month = total.rem_euclid(12) as u32 + 1;
    // A month the calendar cannot represent is a year problem; a missing day
    // inside a representable month is the day problem.
    if chrono::NaiveDate::from_ymd_opt(year, month, 1).is_none() {
        return Err(out_of_range(format!("year {year}")));
    }
    chrono::NaiveDate::from_ymd_opt(year, month, dt.day())
        .map(|date| date.and_time(dt.time()).and_utc().timestamp_micros())
        .ok_or_else(|| DbError::InvalidTemporal {
            fault: crate::TemporalFault::DayInvalidForMonth,
            text: format!("{year}-{month:02}-{:02}", dt.day()),
        })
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
    // Oracle reads the year first: text without one is a bad year.
    let fault = if text.starts_with(|c: char| c.is_ascii_digit()) {
        crate::TemporalFault::NonNumeric
    } else {
        crate::TemporalFault::YearOutOfRange
    };
    Err(DbError::InvalidTemporal {
        fault,
        text: text.to_string(),
    })
}

fn oracle_format_to_chrono(format: &str) -> String {
    // Token replacement is deliberately longest-first. Oracle format models are
    // case-insensitive for these elements, so normalize before substitution.
    let upper = format.to_uppercase();
    let mut out = upper;
    for (oracle, chrono) in [
        ("MONTH", "%B"),
        ("MON", "%b"),
        ("DAY", "%A"),
        ("DY", "%a"),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_iso_date_and_datetime() {
        assert_eq!(parse_timestamp("1970-01-01").unwrap(), 0);
        assert_eq!(parse_timestamp("1970-01-01 00:00:01").unwrap(), 1_000_000);
    }

    #[test]
    fn parses_offsets_and_rounds_fractions() {
        let base = parse_timestamp("2024-01-02 03:04:05").unwrap();
        assert_eq!(
            parse_timestamp_tz("2024-01-02 08:04:05 +05:00").unwrap(),
            (base, 300)
        );
        assert_eq!(
            parse_timestamp_tz("2024-01-01 23:34:05-03:30").unwrap(),
            (base, -210)
        );
        assert_eq!(
            parse_timestamp_tz("2024-01-02 03:04:05Z").unwrap(),
            (base, 0)
        );
        assert_eq!(
            parse_timestamp_tz("2024-01-02 03:04:05").unwrap(),
            (base, 0)
        );
        assert_eq!(
            timestamp_tz_to_string(base, -210),
            "2024-01-01 23:34:05 -03:30"
        );
        assert!(parse_timestamp_tz("2024-01-02 03:04:05 +15:00").is_err());
        assert_eq!(round_to_precision(1_499_999, 0).unwrap(), 1_000_000);
        assert_eq!(round_to_precision(1_500_000, 0).unwrap(), 2_000_000);
        assert_eq!(round_to_precision(-1_500_000, 0).unwrap(), -1_000_000);
        assert_eq!(round_to_precision(1_234_567, 3).unwrap(), 1_235_000);
    }

    #[test]
    fn time_and_interval_text_round_trips() {
        for text in ["00:00:00", "-838:59:59", "12:34:56.000001", "100:00:00.5"] {
            assert_eq!(time_to_string(parse_time(text).unwrap()), text);
        }
        for bad in ["839:00:00", "12:60:00", "12", "1:2:3:4", "12:00:00.0000001"] {
            assert!(parse_time(bad).is_err(), "{bad}");
        }
        assert_eq!(parse_interval_ym("-1-02").unwrap(), -14);
        assert_eq!(interval_ym_to_string(-14), "-01-02");
        assert!(parse_interval_ym("1-12").is_err());
        let micros = parse_interval_ds("3 04:05:06.7").unwrap();
        assert_eq!(micros, 273_906_700_000);
        assert_eq!(interval_ds_to_string(micros), "+03 04:05:06.7");
        assert_eq!(parse_interval_ds("-0 00:00:01").unwrap(), -1_000_000);
        assert!(parse_interval_ds("1 24:00:00").is_err());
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
