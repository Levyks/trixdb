//! The text functions.

use trixdb_core::{CharsetId, CollationId, DbError, Value};

use super::convert::{self, shown};
use super::eval::Args;
use super::func::Func;
use super::locales::LOCALES;
use super::{Class, Env, Ty, compare, error};

type Result<T> = std::result::Result<T, DbError>;

/// Upper or lower case, character by character as MySQL folds them.
fn fold(text: &str, upper: bool) -> String {
    if text.is_ascii() {
        return if upper {
            text.to_ascii_uppercase()
        } else {
            text.to_ascii_lowercase()
        };
    }
    text.chars()
        .map(|c| {
            let mut folded = if upper {
                Folded::Upper(c.to_uppercase())
            } else {
                Folded::Lower(c.to_lowercase())
            };
            match (folded.next(), folded.next()) {
                (Some(one), None) => one,
                // A letter that has no single counterpart stays, but for the
                // dotted capital I.
                (Some(first), Some(_)) if !upper => first,
                _ => c,
            }
        })
        .collect()
}

#[cfg(test)]
mod fold_tests {
    use super::fold;

    #[test]
    fn ascii_folding_matches_character_folding() {
        let ascii: String = (0..=127).map(char::from).collect();
        assert_eq!(fold(&ascii, false), ascii.to_lowercase());
        assert_eq!(fold(&ascii, true), ascii.to_uppercase());
        assert_eq!(fold("İßÉ", false), "ißé");
        assert_eq!(fold("İßÉ", true), "İßÉ");
    }
}

enum Folded {
    Upper(std::char::ToUppercase),
    Lower(std::char::ToLowercase),
}

impl Iterator for Folded {
    type Item = char;
    fn next(&mut self) -> Option<char> {
        match self {
            Self::Upper(it) => it.next(),
            Self::Lower(it) => it.next(),
        }
    }
}

/// Refuse a result longer than a packet, with a warning.
fn bounded(env: &Env, function: &str, len: u128) -> Result<bool> {
    if len > u128::from(env.max_allowed_packet) {
        env.warn(
            1301,
            format!(
                "Result of {function}() was larger than max_allowed_packet ({}) - truncated",
                env.max_allowed_packet
            ),
        )?;
        return Ok(false);
    }
    Ok(true)
}

/// Byte length of REPLACE's result, computed before allocating it.
pub(crate) fn replacement_size(text: &str, from: &str, to: &str) -> u128 {
    if from.is_empty() {
        return text.len() as u128;
    }
    let matches = text.matches(from).count() as u128;
    text.len() as u128 - matches * from.len() as u128 + matches * to.len() as u128
}

/// A cheap upper bound avoids a preliminary search for ordinary replacements.
fn replacement_fits_packet(text: &str, from: &str, to: &str, limit: u64) -> bool {
    let extra = if from.is_empty() || to.len() <= from.len() {
        0
    } else {
        (text.len() / from.len()) as u128 * (to.len() - from.len()) as u128
    };
    text.len() as u128 + extra <= u128::from(limit)
}

/// The text a call works on, as units that are characters or bytes.
enum Units {
    Chars(Vec<char>),
    Bytes(Vec<u8>),
}

impl Units {
    fn of(args: &Args<'_>, at: usize) -> Result<Option<Self>> {
        if args.ty(at).is_binary_text() || args.call().ty.is_binary_text() {
            return Ok(args.bytes(at)?.map(Self::Bytes));
        }
        Ok(args
            .text(at)?
            .map(|text| Self::Chars(text.chars().collect())))
    }

    fn len(&self) -> usize {
        match self {
            Self::Chars(units) => units.len(),
            Self::Bytes(units) => units.len(),
        }
    }

    fn slice(&self, from: usize, to: usize) -> Value {
        match self {
            Self::Chars(units) => Value::Varchar(units[from..to].iter().collect()),
            Self::Bytes(units) => Value::Bytes(units[from..to].to_vec()),
        }
    }

    fn reversed(self) -> Value {
        match self {
            Self::Chars(units) => Value::Varchar(units.into_iter().rev().collect()),
            Self::Bytes(units) => Value::Bytes(units.into_iter().rev().collect()),
        }
    }
}

fn clamp(value: i128) -> i64 {
    value.clamp(i64::MIN.into(), i64::MAX.into()) as i64
}

/// Where `needle` starts in `text` from character `from`, by collation.
fn find(text: &[char], needle: &[char], from: usize, collation: CollationId) -> Option<usize> {
    (from..=text.len().checked_sub(needle.len())?).find(|at| {
        text[*at..]
            .iter()
            .zip(needle)
            .all(|(a, b)| collation.same_character(*a, *b))
    })
}

fn locate(args: &Args<'_>, needle_at: usize, text_at: usize, start: Option<i64>) -> Result<Value> {
    let types = [args.ty(needle_at), args.ty(text_at)];
    let (collation, _) =
        compare::aggregate_collation("locate", &types, args.env().connection_collation, true)?;
    let (Some(needle), Some(text)) = (args.text(needle_at)?, args.text(text_at)?) else {
        return Ok(Value::Null);
    };
    let Some(from) = usize::try_from(start.unwrap_or(1).saturating_sub(1)).ok() else {
        return Ok(Value::Int64(0));
    };
    let (needle, text): (Vec<char>, Vec<char>) = (needle.chars().collect(), text.chars().collect());
    if from > text.len() {
        return Ok(Value::Int64(0));
    }
    let found = if collation == CollationId::BINARY {
        find(&text, &needle, from, CollationId::CODE_POINT)
    } else {
        find(&text, &needle, from, collation)
    };
    Ok(Value::Int64(found.map_or(0, |at| at as i64 + 1)))
}

fn pad(args: &Args<'_>, left: bool) -> Result<Value> {
    let (Some(text), Some(len), Some(fill)) =
        (Units::of(args, 0)?, args.int(1)?, Units::of(args, 2)?)
    else {
        return Ok(Value::Null);
    };
    let Ok(len) = usize::try_from(len) else {
        return Ok(Value::Null);
    };
    if len <= text.len() {
        return Ok(text.slice(0, len));
    }
    let name = if left { "lpad" } else { "rpad" };
    if !bounded(args.env(), name, len as u128)? {
        return Ok(Value::Null);
    }
    if fill.len() == 0 {
        return Ok(args.out(String::new()));
    }
    let missing = len - text.len();
    Ok(match (text, fill) {
        (Units::Chars(text), Units::Chars(fill)) => {
            let fill = fill.iter().cycle().take(missing);
            Value::Varchar(if left {
                fill.chain(&text).collect()
            } else {
                text.iter().chain(fill).collect()
            })
        }
        (Units::Bytes(text), Units::Bytes(fill)) => {
            let fill = fill.iter().copied().cycle().take(missing);
            Value::Bytes(if left {
                fill.chain(text).collect()
            } else {
                text.into_iter().chain(fill).collect()
            })
        }
        _ => Value::Null,
    })
}

fn trim(args: &Args<'_>, leading: bool, trailing: bool) -> Result<Value> {
    let remove = if args.len() > 1 {
        match args.bytes(1)? {
            Some(bytes) => bytes,
            None => return Ok(Value::Null),
        }
    } else {
        vec![b' ']
    };
    let Some(bytes) = args.bytes(0)? else {
        return Ok(Value::Null);
    };
    let mut rest: &[u8] = &bytes;
    if !remove.is_empty() {
        while leading && rest.starts_with(&remove) {
            rest = &rest[remove.len()..];
        }
        while trailing && rest.ends_with(&remove) {
            rest = &rest[..rest.len() - remove.len()];
        }
    }
    Ok(if args.call().ty.is_binary_text() {
        Value::Bytes(rest.to_vec())
    } else {
        Value::Varchar(args.ty(0).charset().decode(rest).unwrap_or_default())
    })
}

/// `SUBSTRING_INDEX`, which compares exactly whatever the collation.
fn substring_index(text: &str, delimiter: &str, count: i64) -> String {
    if delimiter.is_empty() || count == 0 {
        return String::new();
    }
    let places: Vec<usize> = text.match_indices(delimiter).map(|(at, _)| at).collect();
    let wanted = usize::try_from(count.unsigned_abs()).unwrap_or(usize::MAX);
    if wanted > places.len() {
        return text.to_string();
    }
    if count > 0 {
        text[..places[wanted - 1]].to_string()
    } else {
        let backwards: Vec<usize> = text.rmatch_indices(delimiter).map(|(at, _)| at).collect();
        text[backwards[wanted - 1] + delimiter.len()..].to_string()
    }
}

fn soundex(text: &str) -> String {
    let code = |c: char| match c.to_ascii_uppercase() {
        'B' | 'F' | 'P' | 'V' => b'1',
        'C' | 'G' | 'J' | 'K' | 'Q' | 'S' | 'X' | 'Z' => b'2',
        'D' | 'T' => b'3',
        'L' => b'4',
        'M' | 'N' => b'5',
        'R' => b'6',
        _ => b'0',
    };
    let mut letters = text.chars().filter(|c| c.is_alphabetic());
    let Some(first) = letters.next() else {
        return String::new();
    };
    let mut out = String::from(first.to_uppercase().next().unwrap_or(first));
    let mut last = code(first);
    for c in letters {
        if !c.is_ascii() {
            continue;
        }
        let next = code(c);
        if next != b'0' && next != last {
            out.push(char::from(next));
        }
        // H and W do not separate equal codes.
        if !matches!(c.to_ascii_uppercase(), 'H' | 'W') {
            last = next;
        }
    }
    while out.chars().count() < 4 {
        out.push('0');
    }
    out
}

/// `FORMAT`: digits in groups, with the punctuation of a locale.
fn format_number(args: &Args<'_>) -> Result<Value> {
    let (point, separator, group) = if args.len() > 2 {
        let name = args.text(2)?.unwrap_or_default();
        match LOCALES
            .iter()
            .find(|locale| locale.0.eq_ignore_ascii_case(&name))
        {
            Some((_, point, separator, group, _)) => (*point, *separator, *group),
            None => {
                args.env().warn(1649, format!("Unknown locale: '{name}'"))?;
                ('.', ",", 3)
            }
        }
    } else {
        ('.', ",", 3)
    };
    let Some(decimals) = args.int(1)? else {
        return Ok(Value::Null);
    };
    let decimals = decimals.clamp(0, 30) as u8;
    let ty = args.ty(0);
    let text = if matches!(ty.class, Class::Decimal | Class::Int) {
        match args.decimal(0)? {
            Some(value) => convert::decimal_text(&value, decimals),
            None => return Ok(Value::Null),
        }
    } else {
        match args.double(0)? {
            Some(value) => {
                let unit = 10f64.powi(i32::from(decimals));
                let scaled = (value * unit).round_ties_even() / unit;
                format!(
                    "{:.*}",
                    usize::from(decimals),
                    if scaled.is_finite() { scaled } else { value }
                )
            }
            None => return Ok(Value::Null),
        }
    };
    let (sign, digits) = match text.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", text.as_str()),
    };
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    let mut grouped = String::from(sign);
    let len = whole.len();
    for (at, digit) in whole.chars().enumerate() {
        let left = len - at;
        let breaks = match group {
            0 => false,
            1 => left == 3,
            2 => left == 3 || left > 3 && (left - 3).is_multiple_of(2),
            _ => left.is_multiple_of(3),
        };
        if at > 0 && breaks {
            grouped.push_str(separator);
        }
        grouped.push(digit);
    }
    if !fraction.is_empty() {
        grouped.push(point);
        grouped.push_str(fraction);
    }
    Ok(args.out(grouped))
}

/// Digits of a size or duration beside its unit.
fn scaled(value: f64, units: &[(f64, &str)], smallest: &str) -> String {
    for (size, unit) in units {
        if value.abs() >= *size {
            let shown = value / size;
            if shown.abs() >= 100_000.0 {
                return format!("{:.2e} {unit}", shown).replace('e', "e+");
            }
            return format!("{shown:.2} {unit}");
        }
    }
    format!("{:>4} {smallest}", value as i64)
}

fn set_member(name: &str, set: &str, collation: CollationId) -> i64 {
    if set.is_empty() || name.contains(',') {
        return 0;
    }
    set.split(',')
        .position(|member| collation.compare(member, name).is_eq())
        .map_or(0, |at| at as i64 + 1)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02X}")).collect()
}

#[allow(clippy::too_many_lines)]
pub(super) fn call(func: Func, args: &Args<'_>) -> Result<Value> {
    use Func::*;
    let env = args.env();
    let ty = args.call().ty;
    let length = |len: usize| Value::Int64(len as i64);
    Ok(match func {
        Ascii => args.bytes(0)?.map_or(Value::Null, |b| {
            Value::Int64(b.first().map_or(0, |b| i64::from(*b)))
        }),
        Ord => match args.value(0)? {
            Value::Varchar(text) => {
                let first: String = text.chars().take(1).collect();
                let bytes = args.ty(0).charset().encode(&first).0;
                Value::Int64(bytes.iter().fold(0, |n, b| n << 8 | i64::from(*b)))
            }
            _ => args.bytes(0)?.map_or(Value::Null, |b| {
                Value::Int64(b.first().map_or(0, |b| i64::from(*b)))
            }),
        },
        CharFn => {
            let mut bytes = Vec::new();
            for at in 0..args.len() {
                let Some(code) = args.int(at)? else { continue };
                let code = (code as u32).to_be_bytes();
                let start = code.iter().position(|byte| *byte != 0).unwrap_or(3);
                bytes.extend(&code[start..]);
            }
            if ty.is_binary_text() {
                return Ok(Value::Bytes(bytes));
            }
            match ty.charset().decode(&bytes) {
                Ok(text) => Value::Varchar(text),
                Err(at) => {
                    env.warn(
                        1300,
                        format!(
                            "Invalid {} character string: '{}'",
                            ty.charset().name(),
                            hex(&bytes[at.min(bytes.len())..])
                        ),
                    )?;
                    if env.modes.strict() {
                        Value::Null
                    } else {
                        Value::Varchar(ty.charset().decode(&bytes[..at]).unwrap_or_default())
                    }
                }
            }
        }
        CharLength => match Units::of(args, 0)? {
            Some(units) => length(units.len()),
            None => Value::Null,
        },
        Length | BitLength => match args.bytes(0)? {
            Some(bytes) => length(bytes.len() * if func == BitLength { 8 } else { 1 }),
            None => Value::Null,
        },
        Concat => {
            if ty.is_binary_text() {
                let mut out = Vec::new();
                for at in 0..args.len() {
                    match args.bytes(at)? {
                        Some(bytes) => out.extend(bytes),
                        None => return Ok(Value::Null),
                    }
                }
                return Ok(Value::Bytes(out));
            }
            let mut out = String::new();
            for at in 0..args.len() {
                match args.text(at)? {
                    Some(text) => out.push_str(&text),
                    None => return Ok(Value::Null),
                }
            }
            if !bounded(env, "concat", out.len() as u128)? {
                return Ok(Value::Null);
            }
            Value::Varchar(out)
        }
        ConcatWs => {
            let Some(separator) = args.text(0)? else {
                return Ok(Value::Null);
            };
            let mut parts = Vec::new();
            for at in 1..args.len() {
                parts.extend(args.text(at)?);
            }
            args.out(parts.join(&separator))
        }
        Upper | Lower => match args.value(0)? {
            Value::Bytes(bytes) => Value::Bytes(bytes),
            _ => args
                .text(0)?
                .map_or(Value::Null, |text| args.out(fold(&text, func == Upper))),
        },
        Left | Right => {
            let (Some(units), Some(count)) = (Units::of(args, 0)?, args.int(1)?) else {
                return Ok(Value::Null);
            };
            let count = (count.max(0) as u128).min(units.len() as u128) as usize;
            if func == Left {
                units.slice(0, count)
            } else {
                units.slice(units.len() - count, units.len())
            }
        }
        Substring => {
            let (Some(units), Some(position)) = (Units::of(args, 0)?, args.int(1)?) else {
                return Ok(Value::Null);
            };
            let count = if args.len() > 2 {
                match args.int(2)? {
                    Some(count) => clamp(count),
                    None => return Ok(Value::Null),
                }
            } else {
                i64::MAX
            };
            let len = units.len() as i64;
            let position = clamp(position);
            let start = match position {
                0 => len,
                1.. => position - 1,
                _ => len.saturating_add(position),
            };
            if start < 0 || start >= len || count <= 0 {
                return Ok(units.slice(0, 0));
            }
            let end = start.saturating_add(count).min(len);
            units.slice(start as usize, end as usize)
        }
        SubstringIndex => {
            let (Some(text), Some(delimiter), Some(count)) =
                (args.text(0)?, args.text(1)?, args.int(2)?)
            else {
                return Ok(Value::Null);
            };
            args.out(substring_index(&text, &delimiter, clamp(count)))
        }
        Locate => {
            let start = if args.len() > 2 {
                match args.int(2)? {
                    Some(start) => Some(clamp(start)),
                    None => return Ok(Value::Null),
                }
            } else {
                None
            };
            locate(args, 0, 1, start)?
        }
        Lpad | Rpad => pad(args, func == Lpad)?,
        Trim => trim(args, true, true)?,
        TrimLeading => trim(args, true, false)?,
        TrimTrailing => trim(args, false, true)?,
        Repeat | Space => {
            let (text, count) = if func == Space {
                (Some(" ".to_string()), args.int(0)?)
            } else {
                (args.text(0)?, args.int(1)?)
            };
            let (Some(text), Some(count)) = (text, count) else {
                return Ok(Value::Null);
            };
            let count = count.max(0) as u128;
            let name = if func == Space { "space" } else { "repeat" };
            if !bounded(env, name, count.saturating_mul(text.len() as u128))? {
                return Ok(Value::Null);
            }
            args.out(text.repeat(count as usize))
        }
        Replace => {
            let (Some(text), Some(from), Some(to)) = (args.text(0)?, args.text(1)?, args.text(2)?)
            else {
                return Ok(Value::Null);
            };
            if !replacement_fits_packet(&text, &from, &to, env.max_allowed_packet)
                && !bounded(env, "replace", replacement_size(&text, &from, &to))?
            {
                return Ok(Value::Null);
            }
            args.out(if from.is_empty() {
                text
            } else {
                text.replace(&from, &to)
            })
        }
        Reverse => Units::of(args, 0)?.map_or(Value::Null, Units::reversed),
        Insert => {
            let (Some(units), Some(position), Some(count), Some(new)) = (
                Units::of(args, 0)?,
                args.int(1)?,
                args.int(2)?,
                args.text(3)?,
            ) else {
                return Ok(Value::Null);
            };
            let len = units.len() as i128;
            if position < 1 || position > len {
                return Ok(units.slice(0, units.len()));
            }
            let start = (position - 1) as usize;
            let rest = units.len() - start;
            let removed = if count < 0 {
                rest
            } else {
                (count as usize).min(rest)
            };
            let text = |value: Value| convert::to_text(&value, &ty).unwrap_or_default();
            args.out(format!(
                "{}{new}{}",
                text(units.slice(0, start)),
                text(units.slice(start + removed, units.len()))
            ))
        }
        Strcmp(collation) => match (args.value(0)?, args.value(1)?) {
            (Value::Null, _) | (_, Value::Null) => Value::Null,
            (a, b) => {
                Value::Int64(
                    compare::compare_texts(collation, (&a, &args.ty(0)), (&b, &args.ty(1))) as i64,
                )
            }
        },
        FindInSet => {
            let (collation, _) = compare::aggregate_collation(
                "find_in_set",
                &[args.ty(0), args.ty(1)],
                env.connection_collation,
                true,
            )?;
            match (args.text(0)?, args.text(1)?) {
                (Some(name), Some(set)) => Value::Int64(set_member(&name, &set, collation)),
                _ => Value::Null,
            }
        }
        Hex => {
            let from = args.ty(0);
            match args.value(0)? {
                Value::Null => Value::Null,
                Value::Varchar(_) | Value::Bytes(_) => {
                    args.out(hex(&args.bytes(0)?.unwrap_or_default()))
                }
                _ if from.is_temporal() => args.out(hex(&args.bytes(0)?.unwrap_or_default())),
                _ => {
                    let number = args.int(0)?.unwrap_or(0);
                    args.out(super::eval::in_base(number as u64, 16))
                }
            }
        }
        Unhex => {
            let Some(text) = args.text(0)? else {
                return Ok(Value::Null);
            };
            let digits: Option<Vec<u8>> = text
                .chars()
                .map(|c| c.to_digit(16).map(|digit| digit as u8))
                .collect();
            let Some(mut digits) = digits else {
                env.warn(
                    1411,
                    format!(
                        "Incorrect string value: '{}' for function unhex",
                        shown(&text)
                    ),
                )?;
                return Ok(Value::Null);
            };
            if digits.len() % 2 == 1 {
                digits.insert(0, 0);
            }
            Value::Bytes(
                digits
                    .chunks(2)
                    .map(|pair| pair[0] << 4 | pair[1])
                    .collect(),
            )
        }
        Quote => match args.text(0)? {
            None => args.out("NULL".to_string()),
            Some(text) => {
                let mut out = String::from("'");
                for c in text.chars() {
                    match c {
                        '\'' => out.push_str("\\'"),
                        '\\' => out.push_str("\\\\"),
                        '\0' => out.push_str("\\0"),
                        '\u{1a}' => out.push_str("\\Z"),
                        c => out.push(c),
                    }
                }
                out.push('\'');
                args.out(out)
            }
        },
        Soundex => args
            .text(0)?
            .map_or(Value::Null, |text| args.out(soundex(&text))),
        ExportSet => {
            let (Some(bits), Some(on), Some(off)) = (args.int(0)?, args.text(1)?, args.text(2)?)
            else {
                return Ok(Value::Null);
            };
            let separator = if args.len() > 3 {
                args.text(3)?
            } else {
                Some(",".to_string())
            };
            let count = if args.len() > 4 {
                args.int(4)?
            } else {
                Some(64)
            };
            let (Some(separator), Some(count)) = (separator, count) else {
                return Ok(Value::Null);
            };
            let count = if (0..=64).contains(&count) {
                count as usize
            } else {
                64
            };
            let bits = bits as u64;
            let parts: Vec<&str> = (0..count)
                .map(|at| {
                    if bits >> at & 1 == 1 {
                        on.as_str()
                    } else {
                        off.as_str()
                    }
                })
                .collect();
            args.out(parts.join(&separator))
        }
        MakeSet => {
            let Some(bits) = args.int(0)? else {
                return Ok(Value::Null);
            };
            let mut parts = Vec::new();
            for at in 1..args.len() {
                if at <= 64 && bits as u64 >> (at - 1) & 1 == 1 {
                    parts.extend(args.text(at)?);
                }
            }
            args.out(parts.join(","))
        }
        WeightString => match args.value(0)? {
            Value::Null => Value::Null,
            Value::Varchar(text) => {
                let from = args.ty(0);
                // The flag carries `AS BINARY(n)`, the length `AS CHAR(n)`.
                if let Some(width) = args.int(1)?.filter(|_| args.len() > 1) {
                    let width = width.max(0) as usize;
                    if args.call().name_flag() {
                        let mut bytes = from.charset().encode(&text).0;
                        bytes.resize(width, 0);
                        return Ok(Value::Bytes(bytes));
                    }
                    let mut cut: String = text.chars().take(width).collect();
                    let missing = width - cut.chars().count();
                    cut.extend(std::iter::repeat_n(' ', missing));
                    return Ok(Value::Bytes(from.collation.weight_string(&cut)));
                }
                Value::Bytes(from.collation.weight_string(&text))
            }
            Value::Bytes(bytes) => Value::Bytes(bytes),
            _ => Value::Null,
        },
        Charset => {
            let from = args.ty(0);
            args.out(charset_of(&from).name().to_string())
        }
        Collation => {
            let from = args.ty(0);
            args.out(
                if from.is_textual() || from.class == Class::Json {
                    from.collation
                } else {
                    CollationId::BINARY
                }
                .name()
                .to_string(),
            )
        }
        Coercibility => Value::Int64(i64::from(args.ty(0).coercibility)),
        Format => format_number(args)?,
        FormatBytes => {
            const UNITS: [(f64, &str); 6] = [
                (1_152_921_504_606_846_976.0, "EiB"),
                (1_125_899_906_842_624.0, "PiB"),
                (1_099_511_627_776.0, "TiB"),
                (1_073_741_824.0, "GiB"),
                (1_048_576.0, "MiB"),
                (1024.0, "KiB"),
            ];
            args.double(0)?
                .map_or(Value::Null, |v| args.out(scaled(v, &UNITS, "bytes")))
        }
        FormatPicoTime => {
            const UNITS: [(f64, &str); 7] = [
                (86_400e12, "d"),
                (3600e12, "h"),
                (60e12, "min"),
                (1e12, "s"),
                (1e9, "ms"),
                (1e6, "us"),
                (1e3, "ns"),
            ];
            args.double(0)?.map_or(Value::Null, |v| {
                args.out(format!("{:>3}", scaled(v, &UNITS, "ps").trim_start()))
            })
        }
        // No file is readable through SQL.
        LoadFile => Value::Null,
        ExtractValue | UpdateXml => super::xml::call(func, args)?,
        _ => return Err(error(1105, format!("{func:?} has no evaluation"))),
    })
}

/// The character set of a value: numbers and dates count as binary.
fn charset_of(ty: &Ty) -> CharsetId {
    if ty.is_textual() || ty.class == Class::Json {
        ty.charset()
    } else {
        CharsetId::BINARY
    }
}
