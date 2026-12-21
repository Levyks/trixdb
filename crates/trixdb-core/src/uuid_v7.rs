//! RFC 9562 UUIDv7 time fields and millisecond boundaries.
//!
//! UUIDs use network byte order. Their first 48 bits are Unix milliseconds;
//! the version and variant bits must be checked before using an ID as a clock.

use crate::{DbError, Value};

/// Exclusive upper limit of the unsigned 48-bit Unix millisecond field.
pub const MILLIS_LIMIT: i64 = 1 << 48;

/// Interpret the leading 48 bits as milliseconds, even for a comparison
/// operand that is not a UUIDv7. Lexicographic UUID order uses these bytes.
pub fn prefix_millis(bytes: &[u8; 16]) -> i64 {
    let mut prefix = [0u8; 8];
    prefix[2..].copy_from_slice(&bytes[..6]);
    i64::from_be_bytes(prefix)
}

/// Return the UTC timestamp of a valid UUIDv7 in Unix microseconds.
pub fn timestamp_micros(bytes: &[u8; 16]) -> Result<i64, DbError> {
    if bytes[6] >> 4 != 7 || bytes[8] >> 6 != 2 {
        return Err(DbError::Partition(
            "UUID interval partition keys must be RFC 9562 UUIDv7 values".into(),
        ));
    }
    Ok(prefix_millis(bytes) * 1_000)
}

/// The smallest or largest UUIDv7 in the millisecond containing `micros`.
/// Input is UTC Unix microseconds, and sub-millisecond precision is floored.
pub fn boundary(micros: i64, maximum: bool) -> Result<[u8; 16], DbError> {
    let millis = micros.div_euclid(1_000);
    if !(0..MILLIS_LIMIT).contains(&millis) {
        return Err(DbError::TypeMismatch(
            "UUID_V7 boundary is outside the 48-bit Unix millisecond range".into(),
        ));
    }
    let mut bytes = if maximum { [0xff; 16] } else { [0; 16] };
    bytes[..6].copy_from_slice(&millis.to_be_bytes()[2..]);
    bytes[6] = if maximum { 0x7f } else { 0x70 };
    bytes[8] = if maximum { 0xbf } else { 0x80 };
    Ok(bytes)
}

/// Convert a temporal or UUID interval key to the common bucket clock.
pub fn interval_micros(value: &Value) -> Result<i64, DbError> {
    match value {
        Value::Timestamp(micros) => Ok(*micros),
        Value::Uuid(bytes) => timestamp_micros(bytes),
        other => Err(DbError::Partition(format!(
            "interval partition key requires a non-null temporal or UUIDv7 value, got {other:?}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boundaries_preserve_rfc_bits_and_floor_milliseconds() {
        let min = boundary(1_234_999, false).unwrap();
        let max = boundary(1_234_999, true).unwrap();
        assert_eq!(&min[..6], &[0, 0, 0, 0, 4, 210]);
        assert_eq!((min[6], min[8]), (0x70, 0x80));
        assert_eq!((max[6], max[8]), (0x7f, 0xbf));
        assert_eq!(timestamp_micros(&min).unwrap(), 1_234_000);
        assert_eq!(timestamp_micros(&max).unwrap(), 1_234_000);
        assert!(boundary(-1, false).is_err());
        assert!(boundary(MILLIS_LIMIT * 1_000, false).is_err());
        let mut invalid = min;
        invalid[8] = 0;
        assert!(timestamp_micros(&invalid).is_err());
        invalid = min;
        invalid[6] = 0x40;
        assert!(timestamp_micros(&invalid).is_err());
    }
}
