//! Character, byte and encoding builtins.
//!
//! Text is UTF-8, as in a database of character set `AL32UTF8`. National text
//! has the same representation; only `DUMP` shows its `AL16UTF16` form.

use chrono::{Datelike, Timelike};
use sha1::Digest;
use trixdb_core::{DataType, DbError, Decimal, FunctionFault, Value};

use super::datetime;

fn out_of_range(value: impl ToString) -> DbError {
    DbError::Function(FunctionFault::ArgumentValue(value.to_string()))
}

/// Text as a value: an empty result is NULL.
pub(super) fn text_value(text: String) -> Value {
    if text.is_empty() {
        Value::Null
    } else {
        Value::Varchar(text)
    }
}

/// The half-open range `SUBSTR` selects out of `length` units.
pub(super) fn substr_range(
    length: usize,
    position: i64,
    count: Option<i64>,
) -> Option<(usize, usize)> {
    let length = i64::try_from(length).ok()?;
    let start = match position {
        0 => 0,
        1.. => position - 1,
        _ => length.checked_add(position)?,
    };
    if !(0..length).contains(&start) {
        return None;
    }
    let end = match count {
        None => length,
        Some(count) if count < 1 => return None,
        Some(count) => start.saturating_add(count).min(length),
    };
    Some((start as usize, end as usize))
}

pub(super) fn substr(text: &str, position: i64, count: Option<i64>) -> Value {
    if text.is_ascii() {
        return substr_range(text.len(), position, count)
            .map_or(Value::Null, |(from, to)| text_value(text[from..to].into()));
    }
    let chars: Vec<char> = text.chars().collect();
    substr_range(chars.len(), position, count).map_or(Value::Null, |(from, to)| {
        text_value(chars[from..to].iter().collect())
    })
}

/// `SUBSTRB`: a character the range cuts is replaced by blanks.
pub(super) fn substr_bytes(text: &str, position: i64, count: Option<i64>) -> Value {
    let Some((from, to)) = substr_range(text.len(), position, count) else {
        return Value::Null;
    };
    let mut first = from;
    while !text.is_char_boundary(first) && first < to {
        first += 1;
    }
    let mut last = to;
    while !text.is_char_boundary(last) && last > first {
        last -= 1;
    }
    let mut out = " ".repeat(first - from);
    out.push_str(&text[first..last]);
    out.push_str(&" ".repeat(to - last));
    text_value(out)
}

/// The one-based position of an occurrence, zero without one. A negative
/// position searches backwards from that far before the end.
pub(super) fn instr<T: PartialEq>(
    text: &[T],
    wanted: &[T],
    position: i64,
    occurrence: i64,
) -> Result<i64, DbError> {
    if occurrence < 1 {
        return Err(out_of_range(occurrence));
    }
    if position == 0 || wanted.is_empty() || wanted.len() > text.len() {
        return Ok(0);
    }
    let last = text.len() - wanted.len();
    let matches = |at: &usize| text[*at..*at + wanted.len()] == *wanted;
    let skip = usize::try_from(occurrence - 1).unwrap_or(usize::MAX);
    let found = if position > 0 {
        let first = usize::try_from(position - 1).unwrap_or(usize::MAX);
        (first..=last).filter(matches).nth(skip)
    } else {
        let back = usize::try_from(position.unsigned_abs()).unwrap_or(usize::MAX);
        match text.len().checked_sub(back) {
            Some(first) => (0..=first.min(last)).rev().filter(matches).nth(skip),
            None => None,
        }
    };
    Ok(found.map_or(0, |at| at as i64 + 1))
}

pub(super) fn soundex(text: &str) -> Value {
    let code = |c: char| match c {
        'B' | 'F' | 'P' | 'V' => Some('1'),
        'C' | 'G' | 'J' | 'K' | 'Q' | 'S' | 'X' | 'Z' => Some('2'),
        'D' | 'T' => Some('3'),
        'L' => Some('4'),
        'M' | 'N' => Some('5'),
        'R' => Some('6'),
        _ => None,
    };
    let mut letters = text
        .chars()
        .filter(char::is_ascii_alphabetic)
        .map(|c| c.to_ascii_uppercase());
    let Some(first) = letters.next() else {
        return Value::Null;
    };
    let mut out = String::from(first);
    let mut previous = code(first);
    for letter in letters {
        let current = code(letter);
        if let Some(digit) = current
            && current != previous
        {
            out.push(digit);
            if out.len() == 4 {
                break;
            }
        }
        // `H` and `W` do not separate letters of one code.
        if !matches!(letter, 'H' | 'W') {
            previous = current;
        }
    }
    Value::Varchar(format!("{out:0<4}"))
}

pub(super) fn ascii_str(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut units = [0u16; 2];
    for c in text.chars() {
        if c == '\\' {
            out.push_str("\\005C");
        } else if c.is_ascii() {
            out.push(c);
        } else {
            for unit in c.encode_utf16(&mut units) {
                out.push_str(&format!("\\{unit:04X}"));
            }
        }
    }
    out
}

/// `UNISTR`: `\xxxx` is a UTF-16 unit and `\\` a backslash.
pub(super) fn unistr(text: &str) -> Result<Value, DbError> {
    let invalid = || DbError::Function(FunctionFault::UnicodeEscape);
    let mut units: Vec<u16> = Vec::with_capacity(text.len());
    let mut buffer = [0u16; 2];
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            units.extend_from_slice(c.encode_utf16(&mut buffer));
            continue;
        }
        let first = chars.next().ok_or_else(invalid)?;
        if first == '\\' {
            units.push(u16::from(b'\\'));
            continue;
        }
        let mut unit = first.to_digit(16).ok_or_else(invalid)?;
        for _ in 0..3 {
            let digit = chars.next().and_then(|c| c.to_digit(16));
            unit = unit * 16 + digit.ok_or_else(invalid)?;
        }
        units.push(unit as u16);
    }
    Ok(text_value(String::from_utf16_lossy(&units)))
}

/// `CHR(n)`: the bytes of `n` as a character of the database character set.
pub(super) fn chr(code: i64) -> Result<Value, DbError> {
    let code = u32::try_from(code).map_err(|_| DbError::NumericOverflow {
        operation: "CHR".into(),
    })?;
    let bytes = code.to_be_bytes();
    let first = bytes.iter().position(|b| *b != 0).unwrap_or(3);
    let text = std::str::from_utf8(&bytes[first..])
        .map_or_else(|_| "\u{FFFD}".to_string(), str::to_string);
    Ok(Value::Varchar(text))
}

/// `NCHR(n)`: the character of UTF-16 unit `n`, which wraps around.
pub(super) fn nchr(code: i64) -> Result<Value, DbError> {
    let code = u32::try_from(code).map_err(|_| out_of_range(code))?;
    Ok(Value::Varchar(String::from_utf16_lossy(&[code as u16])))
}

/// `ASCII`: the bytes of the first character as one number.
pub(super) fn ascii(text: &str) -> Option<i64> {
    let first = text.chars().next()?;
    let mut buffer = [0u8; 4];
    Some(
        first
            .encode_utf8(&mut buffer)
            .bytes()
            .fold(0, |code, byte| code << 8 | i64::from(byte)),
    )
}

pub(super) fn to_single_byte(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\u{3000}' => ' ',
            '\u{FF01}'..='\u{FF5E}' => {
                char::from_u32(c as u32 - 0xFEE0).expect("the ASCII range is contiguous")
            }
            other => other,
        })
        .collect()
}

pub(super) fn to_multi_byte(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            ' ' => '\u{3000}',
            '!'..='~' => {
                char::from_u32(c as u32 + 0xFEE0).expect("the fullwidth range is contiguous")
            }
            other => other,
        })
        .collect()
}

/// `STANDARD_HASH`.
pub(super) fn standard_hash(input: &[u8], method: &str) -> Result<Value, DbError> {
    Ok(Value::Bytes(match method.to_ascii_uppercase().as_str() {
        "MD5" => md5::Md5::digest(input).to_vec(),
        "SHA1" => sha1::Sha1::digest(input).to_vec(),
        "SHA256" => sha2::Sha256::digest(input).to_vec(),
        "SHA384" => sha2::Sha384::digest(input).to_vec(),
        "SHA512" => sha2::Sha512::digest(input).to_vec(),
        _ => return Err(DbError::Function(FunctionFault::HashMethod)),
    }))
}

/// Oracle's base-100 encoding of a number.
pub(super) fn number_bytes(value: Decimal) -> Vec<u8> {
    if value.is_zero() {
        return vec![128];
    }
    let (negative, coefficient, _) = value.parts();
    let adjusted = value.adjusted();
    let mut digits = coefficient.to_string();
    // Pairs are aligned to the decimal point.
    if adjusted.rem_euclid(2) == 1 {
        digits.insert(0, '0');
    }
    if digits.len() % 2 == 1 {
        digits.push('0');
    }
    let exponent = (adjusted + 1).div_euclid(2) + 192;
    let pairs = digits.as_bytes().chunks(2).map(|pair| {
        let pair = (pair[0] - b'0') * 10 + (pair[1] - b'0');
        if negative { 101 - pair } else { pair + 1 }
    });
    let exponent = exponent as u8;
    let mut out = vec![if negative { !exponent } else { exponent }];
    out.extend(pairs);
    if negative && out.len() < 21 {
        out.push(102);
    }
    out
}

/// The internal bytes of a value with Oracle's number for its type.
fn internal(value: &Value, data_type: &DataType, literal: bool) -> Result<(u16, Vec<u8>), DbError> {
    let national = matches!(data_type, DataType::Text(text) if text.is_national());
    Ok(match value {
        Value::Varchar(text) => {
            let number = if data_type.is_fixed_text() || literal {
                96
            } else {
                1
            };
            let bytes = if national {
                text.encode_utf16().flat_map(u16::to_be_bytes).collect()
            } else {
                text.as_bytes().to_vec()
            };
            (number, bytes)
        }
        Value::Int64(v) => (2, number_bytes(Decimal::from(*v))),
        Value::Decimal(v) => (2, number_bytes(*v)),
        Value::Float64(v) => {
            // The sign is flipped, and every bit of a negative value, so that
            // the bytes sort as the numbers do.
            let ordered = |mut bytes: Vec<u8>| {
                if bytes[0] & 0x80 == 0 {
                    bytes[0] |= 0x80;
                } else {
                    bytes.iter_mut().for_each(|b| *b = !*b);
                }
                bytes
            };
            if matches!(data_type, DataType::Float32) {
                (100, ordered((*v as f32).to_be_bytes().to_vec()))
            } else {
                (101, ordered(v.to_be_bytes().to_vec()))
            }
        }
        Value::Bytes(bytes) => (23, bytes.clone()),
        Value::Timestamp(micros) => {
            let dt = datetime::civil(*micros)?;
            let mut out = vec![
                (dt.year().div_euclid(100) + 100) as u8,
                (dt.year().rem_euclid(100) + 100) as u8,
                dt.month() as u8,
                dt.day() as u8,
                dt.hour() as u8 + 1,
                dt.minute() as u8 + 1,
                dt.second() as u8 + 1,
            ];
            if matches!(data_type, DataType::Date) {
                return Ok((12, out));
            }
            if dt.nanosecond() != 0 {
                out.extend_from_slice(&dt.nanosecond().to_be_bytes());
            }
            (180, out)
        }
        _ => {
            return Err(DbError::TypeMismatch(format!(
                "DUMP does not accept {data_type:?}"
            )));
        }
    })
}

/// `DUMP(value, format, start, length)`.
pub(super) fn dump(
    value: &Value,
    data_type: &DataType,
    literal: bool,
    format: i64,
    start: i64,
    length: Option<i64>,
) -> Result<String, DbError> {
    if value.is_null() {
        return Ok("NULL".into());
    }
    let (number, bytes) = internal(value, data_type, literal)?;
    let character_set = match (format >= 1000, data_type) {
        (true, DataType::Text(text)) if text.is_national() => " CharacterSet=AL16UTF16",
        (true, _) if matches!(value, Value::Varchar(_)) => " CharacterSet=AL32UTF8",
        _ => "",
    };
    let shown = match substr_range(bytes.len(), start, length) {
        Some((from, to)) => &bytes[from..to],
        None => &[][..],
    };
    let shown: Vec<String> = shown
        .iter()
        .map(|byte| match format % 1000 {
            8 => format!("{byte:o}"),
            16 => format!("{byte:x}"),
            17 if byte.is_ascii_graphic() || *byte == b' ' => char::from(*byte).to_string(),
            17 => format!("{byte:x}"),
            _ => byte.to_string(),
        })
        .collect();
    Ok(format!(
        "Typ={number} Len={}{character_set}: {}",
        bytes.len(),
        shown.join(",")
    ))
}

/// `VSIZE`: the bytes of the internal form.
pub(super) fn vsize(value: &Value, data_type: &DataType) -> Result<i64, DbError> {
    Ok(internal(value, data_type, false)?.1.len() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dumped(value: Value, data_type: DataType) -> String {
        dump(&value, &data_type, false, 10, 1, None).unwrap()
    }

    // Expectations from Oracle 11g and 23 Free.
    #[test]
    fn dump_shows_the_internal_bytes() {
        let number = |text: &str| Value::Decimal(text.parse().unwrap());
        assert_eq!(
            dumped(number("123"), DataType::number()),
            "Typ=2 Len=3: 194,2,24"
        );
        assert_eq!(
            dumped(number("-123.45"), DataType::number()),
            "Typ=2 Len=5: 61,100,78,56,102"
        );
        assert_eq!(dumped(number("0"), DataType::number()), "Typ=2 Len=1: 128");
        assert_eq!(
            dumped(number("0.00001"), DataType::number()),
            "Typ=2 Len=2: 190,11"
        );
        assert_eq!(
            dumped(Value::Float64(1.5), DataType::Float32),
            "Typ=100 Len=4: 191,192,0,0"
        );
        assert_eq!(
            dumped(Value::Float64(1.5), DataType::Float64),
            "Typ=101 Len=8: 191,248,0,0,0,0,0,0"
        );
        assert_eq!(
            dumped(Value::Varchar("ab".into()), DataType::char(2)),
            "Typ=96 Len=2: 97,98"
        );
    }

    #[test]
    fn positions_and_cuts() {
        let cut = |position, count| substr("abcdef", position, count);
        let text = |text: &str| Value::Varchar(text.into());
        assert_eq!(cut(0, Some(2)), text("ab"));
        assert_eq!(cut(-3, Some(2)), text("de"));
        assert_eq!(cut(-10, Some(2)), Value::Null);
        assert_eq!(cut(2, Some(0)), Value::Null);
        assert_eq!(cut(10, None), Value::Null);
        assert_eq!(substr_bytes("éab", 1, Some(1)), text(" "));
        assert_eq!(substr_bytes("éab", 1, Some(2)), text("é"));
        let find = |position, occurrence| instr(b"abcabc", b"c", position, occurrence);
        assert_eq!(find(-1, 1).unwrap(), 6);
        assert_eq!(find(-1, 2).unwrap(), 3);
        assert_eq!(find(1, 3).unwrap(), 0);
        assert_eq!(find(0, 1).unwrap(), 0);
        assert!(find(1, 0).is_err());
    }

    #[test]
    fn encodings() {
        assert_eq!(soundex("Smythe"), Value::Varchar("S530".into()));
        assert_eq!(soundex("123"), Value::Null);
        assert_eq!(ascii_str("aé€"), "a\\00E9\\20AC");
        assert_eq!(
            unistr("a\\00e9\\\\").unwrap(),
            Value::Varchar("aé\\".into())
        );
        assert!(unistr("a\\00").is_err());
        assert_eq!(chr(50089).unwrap(), Value::Varchar("é".into()));
        assert_eq!(ascii("é"), Some(50089));
        assert_eq!(to_single_byte(&to_multi_byte("A b")), "A b");
        assert!(standard_hash(b"abc", "FOO").is_err());
    }
}
