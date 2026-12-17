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

/// The spelling of the IANA region `name`, written in any case.
pub fn region_named(name: &str) -> Option<&'static str> {
    chrono_tz::TZ_VARIANTS
        .iter()
        .map(|zone| zone.name())
        .find(|known| known.eq_ignore_ascii_case(name))
}

/// Whether `name` is a known IANA region.
pub fn is_region(name: &str) -> bool {
    name.parse::<chrono_tz::Tz>().is_ok()
}

/// [`region_offset_minutes`] in seconds, which old offsets need.
pub fn region_offset_seconds(name: &str, utc_micros: i64) -> Option<i64> {
    use chrono::{Offset, TimeZone};
    let zone: chrono_tz::Tz = name.parse().ok()?;
    let instant = chrono::DateTime::from_timestamp_micros(utc_micros)?;
    Some(i64::from(
        zone.offset_from_utc_datetime(&instant.naive_utc())
            .fix()
            .local_minus_utc(),
    ))
}

/// The instant of a local reading in a region. A reading the region passes
/// twice is the first one; one it skips is the moment it skips at, and the
/// second value says so.
pub fn region_to_utc(name: &str, local_micros: i64) -> (i64, bool) {
    const DAY: i64 = 86_400_000_000;
    let offset = |utc: i64| region_offset_seconds(name, utc).unwrap_or(0) * 1_000_000;
    let before = local_micros - offset(local_micros - DAY);
    let after = local_micros - offset(local_micros + DAY);
    for utc in [before.min(after), before.max(after)] {
        if utc + offset(utc) == local_micros {
            return (utc, false);
        }
    }
    // Skipped: find the change between the two guesses.
    let (mut low, mut high) = (before.min(after) - DAY, before.max(after) + DAY);
    let old = offset(low);
    while high - low > 1 {
        let middle = low + (high - low) / 2;
        if offset(middle) == old {
            low = middle;
        } else {
            high = middle;
        }
    }
    (high, true)
}

/// The offset the IANA region `name` has now, or `None` for an unknown region.
pub fn current_region_offset_minutes(name: &str) -> Option<i16> {
    region_offset_minutes(name, trixdb_core::datetime::now_micros())
}
