//! Time zone offset resolution.

/// Minutes east of UTC named by a `+HH:MM` or `-HH:MM` zone.
pub fn zone_offset(text: &str) -> Option<i16> {
    let (sign, rest) = match text.as_bytes().first()? {
        b'+' => (1, &text[1..]),
        b'-' => (-1, &text[1..]),
        _ => return None,
    };
    let (hours, minutes) = rest.split_once(':')?;
    let hours: i16 = hours.parse().ok()?;
    let minutes: i16 = minutes.parse().ok()?;
    ((0..=14).contains(&hours) && (0..60).contains(&minutes)).then(|| sign * (hours * 60 + minutes))
}

/// The offset in minutes east of UTC that the IANA region `name` has at
/// `utc_micros`, or `None` for an unknown region.
pub fn region_offset_minutes(name: &str, utc_micros: i64) -> Option<i16> {
    use chrono::{Offset, TimeZone};
    let zone: chrono_tz::Tz = name.parse().ok()?;
    let instant = chrono::DateTime::from_timestamp_micros(utc_micros)?;
    let seconds = zone
        .offset_from_utc_datetime(&instant.naive_utc())
        .fix()
        .local_minus_utc();
    i16::try_from(seconds / 60).ok()
}

/// The offset the IANA region `name` has now, or `None` for an unknown region.
pub fn current_region_offset_minutes(name: &str) -> Option<i16> {
    region_offset_minutes(name, chrono::Utc::now().timestamp_micros())
}
