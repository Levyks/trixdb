//! The date and time functions.

use trixdb_core::{DbError, Decimal, RoundingStrategy, Value};

use super::convert::{self, DateRules, shown};
use super::eval::Args;
use super::func::Func;
use super::locales::{LOCALES, NAMES};
use super::temporal::{self, DAY, Fields, Kind, SECOND, Span, Unit};
use super::{Class, Env, SqlModes, Ty, error};

type Result<T> = std::result::Result<T, DbError>;

/// The last second `FROM_UNIXTIME` and `CONVERT_TZ` know.
const MAX_UNIX_TIME: i64 = 32_536_771_199;

/// The rules of a function that only reads parts of a date: a zero date
/// written as text is refused by `NO_ZERO_DATE`, a stored one is not.
fn parts_rules(args: &Args<'_>, at: usize) -> DateRules {
    DateRules {
        no_zero_date: args.ty(at).is_textual() && args.env().modes.has(SqlModes::NO_ZERO_DATE),
        ..DateRules::fuzzy()
    }
}

/// The rules of a function that computes with the date.
const COMPLETE: DateRules = DateRules {
    no_zero_date: true,
    no_zero_in_date: true,
    invalid_dates: false,
};

/// The names of a locale: months, short months, weekdays, short weekdays.
fn locale_names(env: &Env) -> [&'static str; 4] {
    let at = LOCALES
        .iter()
        .find(|locale| locale.0 == env.lc_time_names)
        .map_or(0, |locale| usize::from(locale.4));
    NAMES[at]
}

fn name(list: &'static str, at: i64) -> &'static str {
    usize::try_from(at)
        .ok()
        .and_then(|at| list.split('|').nth(at))
        .unwrap_or_default()
}

/// The amount an `INTERVAL` adds; `None` for NULL.
fn interval(args: &Args<'_>, at: usize, unit: Unit, negative: bool) -> Result<Option<Span>> {
    let env = args.env();
    let ty = args.ty(at);
    let sign = if negative { -1 } else { 1 };
    let overflow = || Span {
        months: i64::MAX / 4,
        ..Span::default()
    };
    let parts = unit.parts();
    if unit != Unit::YearMonth && parts.is_empty() {
        if unit == Unit::Second && !matches!(ty.class, Class::Int | Class::Year | Class::Bit) {
            let Some(value) = args.decimal(at)? else {
                return Ok(None);
            };
            let micros = (value * Decimal::from(SECOND))
                .round_to_scale(0, RoundingStrategy::ToZero)
                .and_then(|v| v.to_i64());
            return Ok(Some(micros.map_or_else(overflow, |micros| Span {
                micros: micros * sign,
                ..Span::default()
            })));
        }
        let Some(count) = args.int(at)? else {
            return Ok(None);
        };
        return Ok(Some(
            i64::try_from(count)
                .ok()
                .and_then(|count| unit.span(count.checked_mul(sign)?))
                .unwrap_or_else(overflow),
        ));
    }
    let Some(text) = args.text(at)? else {
        return Ok(None);
    };
    let trimmed = text.trim_start();
    let (sign, digits) = match trimmed.strip_prefix('-') {
        Some(rest) => (-sign, rest),
        None => (sign, trimmed),
    };
    let count = if unit == Unit::YearMonth {
        2
    } else {
        parts.len()
    };
    let mut values: Vec<(i64, usize)> = Vec::new();
    let mut rest = digits.trim_start_matches(|c: char| !c.is_ascii_digit());
    while !rest.is_empty() && values.len() < count {
        let len = rest.bytes().take_while(u8::is_ascii_digit).count();
        let Ok(value) = rest[..len].parse() else {
            return Ok(Some(overflow()));
        };
        values.push((value, len));
        rest = rest[len..].trim_start_matches(|c: char| !c.is_ascii_digit());
    }
    if !rest.is_empty() {
        env.warn(
            1292,
            format!("Truncated incorrect INTERVAL value: '{}'", shown(&text)),
        )?;
    }
    // The last microseconds are a fraction: `1.5` is half a second.
    if unit.has_micros()
        && values.len() > 1
        && let Some((value, len)) = values.last_mut()
        && *len < 6
    {
        *value *= 10i64.pow(6 - *len as u32);
    }
    // Missing parts are the leading ones.
    let values: Vec<i64> = std::iter::repeat_n(0, count - values.len())
        .chain(values.iter().map(|(value, _)| *value))
        .collect();
    if unit == Unit::YearMonth {
        let months = values[0]
            .checked_mul(12)
            .and_then(|months| months.checked_add(values[1]));
        return Ok(Some(months.map_or_else(overflow, |months| Span {
            months: months * sign,
            ..Span::default()
        })));
    }
    let total = values
        .iter()
        .zip(parts)
        .try_fold(0i64, |sum, (value, width)| {
            sum.checked_add(value.checked_mul(*width)?)
        });
    Ok(Some(total.map_or_else(overflow, |micros| Span {
        micros: micros * sign,
        ..Span::default()
    })))
}

/// A datetime as text: the fraction shows only when there is one.
fn plain_text(fields: &Fields) -> String {
    fields.text(if fields.micros == 0 { 0 } else { 6 })
}

fn date_add(args: &Args<'_>, unit: Unit, negative: bool) -> Result<Value> {
    let env = args.env();
    let ty = args.call().ty;
    let Some(span) = interval(args, 1, unit, negative)? else {
        return Ok(Value::Null);
    };
    if args.ty(0).class == Class::Time && ty.class == Class::Time {
        let Some(time) = args.time(0)? else {
            return Ok(Value::Null);
        };
        let total = span
            .days
            .checked_mul(DAY)
            .and_then(|days| days.checked_add(span.micros))
            .and_then(|delta| time.to_time().checked_add(delta))
            .filter(|total| span.months == 0 && total.abs() <= temporal::MAX_TIME);
        return match total {
            Some(total) => Ok(Value::Time(total)),
            None => overflowed(env),
        };
    }
    let Some(start) = args.datetime(0, COMPLETE)? else {
        return Ok(Value::Null);
    };
    let moved = temporal::add_span(&start, span);
    let Some(mut moved) = moved else {
        return overflowed(env);
    };
    if !unit.is_date_unit() {
        moved.kind = Kind::DateTime;
    }
    Ok(match ty.class {
        Class::Date => {
            moved.kind = Kind::Date;
            moved.to_value()
        }
        Class::DateTime => moved.as_datetime(0).to_value(),
        _ => args.out(plain_text(&moved)),
    })
}

fn overflowed(env: &Env) -> Result<Value> {
    env.warn(1441, "Datetime function: datetime field overflow")?;
    Ok(Value::Null)
}

/// `EXTRACT`.
fn extract(args: &Args<'_>, unit: Unit) -> Result<Value> {
    let dated = matches!(
        unit,
        Unit::Year | Unit::YearMonth | Unit::Quarter | Unit::Month | Unit::Week | Unit::Day
    );
    let fields = if dated {
        args.datetime(0, parts_rules(args, 0))?
    } else {
        clock(args, 0)?
    };
    let Some(f) = fields else {
        return Ok(Value::Null);
    };
    let sign = if f.negative { -1 } else { 1 };
    let hour = f.day * 100 + f.hour;
    let value = match unit {
        Unit::Year => f.year,
        Unit::YearMonth => f.year * 100 + f.month,
        Unit::Quarter => (f.month + 2) / 3,
        Unit::Month => f.month,
        Unit::Week => temporal::week(&f, args.env().default_week_format, false).0,
        Unit::Day => f.day,
        Unit::DayHour => hour,
        Unit::DayMinute => hour * 100 + f.minute,
        Unit::DaySecond => (hour * 100 + f.minute) * 100 + f.second,
        Unit::DayMicrosecond => ((hour * 100 + f.minute) * 100 + f.second) * SECOND + f.micros,
        Unit::Hour => f.hour,
        Unit::HourMinute => f.hour * 100 + f.minute,
        Unit::HourSecond => (f.hour * 100 + f.minute) * 100 + f.second,
        Unit::HourMicrosecond => ((f.hour * 100 + f.minute) * 100 + f.second) * SECOND + f.micros,
        Unit::Minute => f.minute,
        Unit::MinuteSecond => f.minute * 100 + f.second,
        Unit::MinuteMicrosecond => (f.minute * 100 + f.second) * SECOND + f.micros,
        Unit::Second => f.second,
        Unit::SecondMicrosecond => f.second * SECOND + f.micros,
        Unit::Microsecond => f.micros,
    };
    Ok(Value::Int64(value * sign))
}

/// The time of day of an argument, with its day when it has a date.
fn clock(args: &Args<'_>, at: usize) -> Result<Option<Fields>> {
    let ty = args.ty(at);
    if matches!(ty.class, Class::Date | Class::DateTime) {
        return Ok(convert::fields(&args.value(at)?, &ty));
    }
    if ty.is_textual()
        && let Some(text) = args.text(at)?
        && text.trim_start().len() >= 12
        && let Some(parsed) = temporal::parse_datetime(&text)
        && parsed.fields.kind == Kind::DateTime
        && temporal::parse_time(&text).is_some_and(|time| {
            time.fields.hour == parsed.fields.hour && time.fields.minute == parsed.fields.minute
        })
    {
        return Ok(Some(parsed.fields));
    }
    args.time(at)
}

fn format(fields: &Fields, format: &str, env: &Env, time_only: bool) -> Option<String> {
    use std::fmt::Write;
    let mut out = String::new();
    let mut chars = format.chars();
    let names = || locale_names(env);
    let half = |hour: i64| (hour % 24 + 11) % 12 + 1;
    let meridiem = |hour: i64| if hour % 24 < 12 { "AM" } else { "PM" };
    let weekday = || -> Option<i64> {
        if fields.year == 0 && fields.month == 0 {
            return None;
        }
        Some(temporal::weekday(fields.day_number() - 719_528))
    };
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let Some(element) = chars.next() else {
            out.push('%');
            break;
        };
        // A time has no date to show.
        if time_only
            && matches!(
                element,
                'a' | 'b' | 'D' | 'j' | 'M' | 'U' | 'u' | 'V' | 'v' | 'W' | 'w' | 'X' | 'x'
            )
        {
            return None;
        }
        let _ = match element {
            'M' | 'b' if fields.month == 0 => return None,
            'M' => write!(out, "{}", name(names()[0], fields.month - 1)),
            'b' => write!(out, "{}", name(names()[1], fields.month - 1)),
            'W' => write!(out, "{}", name(names()[2], weekday()?)),
            'a' => write!(out, "{}", name(names()[3], weekday()?)),
            'D' => {
                let suffix = match fields.day {
                    11..=13 => "th",
                    day => match day % 10 {
                        1 => "st",
                        2 => "nd",
                        3 => "rd",
                        _ => "th",
                    },
                };
                write!(out, "{}{suffix}", fields.day)
            }
            'Y' => write!(out, "{:04}", fields.year),
            'y' => write!(out, "{:02}", fields.year % 100),
            'm' => write!(out, "{:02}", fields.month),
            'c' => write!(out, "{}", fields.month),
            'd' => write!(out, "{:02}", fields.day),
            'e' => write!(out, "{}", fields.day),
            'f' => write!(out, "{:06}", fields.micros),
            'H' => write!(out, "{:02}", fields.hour),
            'k' => write!(out, "{}", fields.hour),
            'h' | 'I' => write!(out, "{:02}", half(fields.hour)),
            'l' => write!(out, "{}", half(fields.hour)),
            'i' => write!(out, "{:02}", fields.minute),
            's' | 'S' => write!(out, "{:02}", fields.second),
            'p' => write!(out, "{}", meridiem(fields.hour)),
            'r' => write!(
                out,
                "{:02}:{:02}:{:02} {}",
                half(fields.hour),
                fields.minute,
                fields.second,
                meridiem(fields.hour)
            ),
            'T' => write!(
                out,
                "{:02}:{:02}:{:02}",
                fields.hour, fields.minute, fields.second
            ),
            'j' => write!(
                out,
                "{:03}",
                fields.day_number() - temporal::day_number(fields.year, 1, 1) + 1
            ),
            'U' => write!(out, "{:02}", temporal::week(fields, 0, false).0),
            'u' => write!(out, "{:02}", temporal::week(fields, 1, false).0),
            'V' => write!(out, "{:02}", temporal::week(fields, 2, false).0),
            'v' => write!(out, "{:02}", temporal::week(fields, 3, false).0),
            'X' => write!(out, "{:04}", temporal::week(fields, 2, true).1),
            'x' => write!(out, "{:04}", temporal::week(fields, 3, true).1),
            'w' => write!(out, "{}", (weekday()? + 1) % 7),
            other => write!(out, "{other}"),
        };
    }
    Some(out)
}

/// `STR_TO_DATE`: the fields `text` has under `format`, and what is left.
fn parse_with<'t>(text: &'t str, format: &str) -> Option<(Fields, &'t str)> {
    let mut fields = Fields::ZERO;
    let mut rest = text;
    let mut afternoon: Option<bool> = None;
    let (mut twelve, mut year_day) = (false, None);
    let (mut week, mut week_year, mut weekday) = (None, None, None);
    let mut chars = format.chars();
    let english = NAMES[LOCALES
        .iter()
        .find(|locale| locale.0 == "en_US")
        .map_or(0, |locale| usize::from(locale.4))];
    fn number(rest: &mut &str, width: usize) -> Option<i64> {
        let len = rest
            .bytes()
            .take(width)
            .take_while(u8::is_ascii_digit)
            .count();
        let value = rest[..len].parse().ok()?;
        *rest = &rest[len..];
        Some(value)
    }
    fn word(rest: &mut &str, list: &str) -> Option<i64> {
        let len = rest
            .find(|c: char| !c.is_alphabetic())
            .unwrap_or(rest.len());
        let written = &rest[..len];
        let matches = |known: &str| {
            !written.is_empty()
                && known.len() >= written.len()
                && known.is_char_boundary(written.len())
                && known[..written.len()].eq_ignore_ascii_case(written)
        };
        let exact = list
            .split('|')
            .position(|known| known.eq_ignore_ascii_case(written));
        let mut near = list
            .split('|')
            .enumerate()
            .filter(|(_, known)| matches(known));
        let at = exact.or_else(|| match (near.next(), near.next()) {
            (Some((at, _)), None) => Some(at),
            _ => None,
        })?;
        *rest = &rest[len..];
        Some(at as i64)
    }
    while let Some(c) = chars.next() {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        if c != '%' {
            if !c.is_whitespace() {
                rest = rest.strip_prefix(c)?;
            }
            continue;
        }
        match chars.next()? {
            'Y' => {
                let before = rest.len();
                fields.year = number(&mut rest, 4)?;
                if before - rest.len() <= 2 {
                    fields.year += if fields.year < 70 { 2000 } else { 1900 };
                }
            }
            'y' => {
                let year = number(&mut rest, 2)?;
                fields.year = year + if year < 70 { 2000 } else { 1900 };
            }
            'm' | 'c' => fields.month = number(&mut rest, 2)?,
            'M' => fields.month = word(&mut rest, english[0])? + 1,
            'b' => fields.month = word(&mut rest, english[1])? + 1,
            'd' | 'e' => fields.day = number(&mut rest, 2)?,
            'D' => {
                fields.day = number(&mut rest, 2)?;
                rest = rest.get(2..).unwrap_or("");
            }
            element @ ('h' | 'I' | 'l' | 'H' | 'k') => {
                twelve = matches!(element, 'h' | 'I' | 'l');
                fields.hour = number(&mut rest, 2)?;
            }
            'i' => fields.minute = number(&mut rest, 2)?,
            's' | 'S' => fields.second = number(&mut rest, 2)?,
            'f' => {
                let before = rest.len();
                let value = number(&mut rest, 6)?;
                fields.micros = value * 10i64.pow(6 - (before - rest.len()) as u32);
            }
            'p' => {
                if !twelve {
                    return None;
                }
                let part = rest.get(..2)?;
                afternoon = Some(if part.eq_ignore_ascii_case("PM") {
                    true
                } else if part.eq_ignore_ascii_case("AM") {
                    false
                } else {
                    return None;
                });
                rest = &rest[2..];
            }
            'W' => weekday = Some(word(&mut rest, english[2])?),
            'a' => weekday = Some(word(&mut rest, english[3])?),
            'w' => {
                let value = number(&mut rest, 1)?;
                if value > 6 {
                    return None;
                }
                weekday = Some((value + 6) % 7);
            }
            'j' => year_day = Some(number(&mut rest, 3).filter(|day| (1..=366).contains(day))?),
            element @ ('U' | 'u' | 'V' | 'v') => {
                let value = number(&mut rest, 2)?;
                if value > 53 || value == 0 && matches!(element, 'V' | 'v') {
                    return None;
                }
                week = Some((
                    value,
                    matches!(element, 'U' | 'V'),
                    matches!(element, 'V' | 'v'),
                ));
            }
            element @ ('X' | 'x') => {
                week_year = Some((number(&mut rest, 4)?, element == 'X'));
            }
            'r' | 'T' => {
                let twelve_hours = format.contains("%r");
                fields.hour = number(&mut rest, 2)?;
                rest = rest.strip_prefix(':')?;
                fields.minute = number(&mut rest, 2)?;
                rest = rest.strip_prefix(':')?;
                fields.second = number(&mut rest, 2)?;
                if twelve_hours {
                    twelve = true;
                    rest = rest.trim_start();
                    let part = rest.get(..2)?;
                    afternoon = Some(part.eq_ignore_ascii_case("PM"));
                    rest = &rest[2..];
                }
            }
            '.' => rest = rest.trim_start_matches(|c: char| c.is_ascii_punctuation()),
            '@' => rest = rest.trim_start_matches(char::is_alphabetic),
            '#' => rest = rest.trim_start_matches(|c: char| c.is_ascii_digit()),
            '%' => rest = rest.strip_prefix('%')?,
            _ => return None,
        }
    }
    if twelve {
        if !(1..=12).contains(&fields.hour) {
            return None;
        }
        if let Some(afternoon) = afternoon {
            fields.hour = fields.hour % 12 + if afternoon { 12 } else { 0 };
        }
    }
    let from_days = |days: i64, fields: &mut Fields| -> Option<()> {
        let (year, month, day) = temporal::date_of_day_number(days)?;
        (fields.year, fields.month, fields.day) = (year, month, day);
        Some(())
    };
    if let Some(day) = year_day {
        let days = temporal::day_number(fields.year, 1, 1) + day - 1;
        from_days(days, &mut fields)?;
    }
    if let (Some((number, sunday, strict)), Some(weekday)) = (week, weekday) {
        let year = match (strict, week_year) {
            (true, Some((year, of_sunday))) if of_sunday == sunday => year,
            (false, None) => fields.year,
            _ => return None,
        };
        let start = temporal::day_number(year, 1, 1);
        let first = temporal::weekday(start - 719_528);
        let days = if sunday {
            let first = (first + 1) % 7;
            let offset = if first == 0 { 0 } else { 7 };
            start + offset - first + (number - 1) * 7 + (weekday + 1) % 7
        } else {
            let offset = if first <= 3 { 0 } else { 7 };
            start + offset - first + (number - 1) * 7 + weekday
        };
        from_days(days, &mut fields)?;
    }
    if fields.month > 12
        || fields.day > 31
        || fields.hour > 23
        || fields.minute > 59
        || fields.second > 59
    {
        return None;
    }
    Some((fields, rest))
}

/// The kind of value a format of `STR_TO_DATE` describes, and its decimals.
pub fn format_type(format: &str) -> Ty {
    let (mut date, mut time, mut micros) = (false, false, false);
    let mut chars = format.chars();
    while let Some(c) = chars.next() {
        if c == '%' {
            match chars.next() {
                Some('f') => (time, micros) = (true, true),
                Some('h' | 'I' | 'l' | 'H' | 'k' | 'i' | 's' | 'S' | 'r' | 'T' | 'p') => {
                    time = true;
                }
                Some(
                    'Y' | 'y' | 'm' | 'c' | 'M' | 'b' | 'd' | 'e' | 'D' | 'j' | 'U' | 'u' | 'V'
                    | 'v' | 'X' | 'x' | 'W' | 'a' | 'w',
                ) => date = true,
                _ => {}
            }
        }
    }
    let decimals = if micros { 6 } else { 0 };
    match (date, time) {
        (true, true) => Ty::datetime(decimals),
        (false, true) => Ty::time(decimals),
        _ => Ty::DATE,
    }
}

fn str_to_date(args: &Args<'_>) -> Result<Value> {
    let (Some(text), Some(format)) = (args.text(0)?, args.text(1)?) else {
        return Ok(Value::Null);
    };
    let env = args.env();
    let ty = args.call().ty;
    let refused = || -> Result<Value> {
        env.warn(
            1411,
            format!(
                "Incorrect datetime value: '{}' for function str_to_date",
                shown(&text)
            ),
        )?;
        Ok(Value::Null)
    };
    let Some((mut fields, rest)) = parse_with(&text, &format) else {
        return refused();
    };
    if ty.class != Class::Time && !DateRules::of(env).accepts(&fields) {
        return refused();
    }
    if !rest.trim().is_empty() {
        let kind = match ty.class {
            Class::Date => "date",
            Class::Time => "time",
            _ => "datetime",
        };
        env.warn(
            1292,
            format!("Truncated incorrect {kind} value: '{}'", shown(&text)),
        )?;
    }
    fields.kind = match ty.class {
        Class::Date => Kind::Date,
        Class::Time => Kind::Time,
        _ => Kind::DateTime,
    };
    if fields.kind == Kind::Time {
        fields.hour += fields.day * 24;
    }
    Ok(fields.to_value())
}

/// `ADDTIME` and `SUBTIME`.
fn add_time(args: &Args<'_>, negative: bool) -> Result<Value> {
    let ty = args.call().ty;
    let Some(delta) = args.time(1)? else {
        return Ok(Value::Null);
    };
    if args.value(0)?.is_null() {
        return Ok(Value::Null);
    }
    let delta = if negative {
        -delta.to_time()
    } else {
        delta.to_time()
    };
    let dated = match args.ty(0).class {
        Class::Date | Class::DateTime => true,
        Class::Time => false,
        _ => args.text(0)?.is_some_and(|text| {
            temporal::parse_datetime(&text)
                .is_some_and(|p| p.fields.kind == Kind::DateTime && text.trim().len() >= 12)
        }),
    };
    if dated {
        let Some(start) = args.datetime(0, COMPLETE)? else {
            return Ok(Value::Null);
        };
        let moved = temporal::add_span(
            &start.as_datetime(0),
            Span {
                micros: delta,
                ..Span::default()
            },
        );
        return match moved {
            Some(moved) if ty.class == Class::DateTime => Ok(moved.to_value()),
            Some(moved) => Ok(args.out(plain_text(&moved))),
            None => overflowed(args.env()),
        };
    }
    let Some(start) = args.time(0)? else {
        return Ok(Value::Null);
    };
    let total = limited_time(args.env(), start.to_time().saturating_add(delta))?;
    Ok(if ty.class == Class::Time {
        Value::Time(total)
    } else {
        args.out(plain_text(&Fields::from_time(total)))
    })
}

/// A time cut to the range of the type, with a warning.
fn limited_time(env: &Env, total: i64) -> Result<i64> {
    if total.abs() <= temporal::MAX_TIME {
        return Ok(total);
    }
    let written = Fields::from_time(total);
    env.warn(
        1292,
        format!("Truncated incorrect time value: '{}'", plain_text(&written)),
    )?;
    Ok(temporal::MAX_TIME * total.signum())
}

fn period_months(period: i128) -> Option<i64> {
    let period = i64::try_from(period).ok().filter(|period| *period >= 0)?;
    if period == 0 {
        return Some(0);
    }
    let (mut year, month) = (period / 100, period % 100);
    if !(1..=12).contains(&month) {
        return None;
    }
    if year < 100 {
        year += if year < 70 { 2000 } else { 1900 };
    }
    Some(year * 12 + month - 1)
}

fn zone_offset(env: &Env, zone: &str, local: i64, to_utc: bool) -> Option<i64> {
    if let Some(minutes) = crate::zone::zone_offset(zone) {
        let delta = i64::from(minutes) * 60 * SECOND;
        return Some(if to_utc { local - delta } else { local + delta });
    }
    if zone.eq_ignore_ascii_case("SYSTEM") {
        return Some(local);
    }
    let _ = env;
    if to_utc {
        crate::zone::is_region(zone).then(|| crate::zone::region_to_utc(zone, local).0)
    } else {
        crate::zone::region_offset_seconds(zone, local).map(|offset| local + offset * SECOND)
    }
}

/// Seconds and micros of a number of seconds, in the limits of `TIME`.
fn seconds_argument(args: &Args<'_>, at: usize) -> Result<Option<i64>> {
    let Some(value) = args.decimal(at)? else {
        return Ok(None);
    };
    Ok(Some(
        (value * Decimal::from(SECOND))
            .round_to_scale(0, RoundingStrategy::MidpointAwayFromZero)
            .and_then(|v| v.to_i64())
            .unwrap_or(if value.is_sign_negative() {
                i64::MIN / 2
            } else {
                i64::MAX / 2
            }),
    ))
}

#[allow(clippy::too_many_lines)]
pub(super) fn call(func: Func, args: &Args<'_>) -> Result<Value> {
    use Func::*;
    let env = args.env();
    let ty = args.call().ty;
    let cut = |micros: i64| {
        let unit = 10i64.pow(6 - u32::from(ty.dec.min(6)));
        micros - micros.rem_euclid(unit)
    };
    // A part of a date that may be incomplete.
    let part = |read: &dyn Fn(&Fields) -> Option<i64>| -> Result<Value> {
        Ok(args
            .datetime(0, parts_rules(args, 0))?
            .and_then(|fields| read(&fields))
            .map_or(Value::Null, Value::Int64))
    };
    // A number that needs the whole date.
    let whole = |read: &dyn Fn(&Fields) -> i64| -> Result<Value> {
        Ok(args
            .datetime(0, COMPLETE)?
            .map_or(Value::Null, |fields| Value::Int64(read(&fields))))
    };
    let time_part = |read: &dyn Fn(&Fields) -> i64| -> Result<Value> {
        Ok(clock(args, 0)?.map_or(Value::Null, |fields| Value::Int64(read(&fields))))
    };
    let mode = |at: usize| -> Result<i64> {
        if args.len() > at {
            Ok(args.int(at)?.unwrap_or(0) as i64)
        } else {
            Ok(env.default_week_format)
        }
    };
    Ok(match func {
        Now => Value::Timestamp(cut(env.to_local(env.clock))),
        UtcNow => Value::Timestamp(cut(env.clock)),
        SysDate => Value::Timestamp(cut(env.to_local(trixdb_core::datetime::now_micros()))),
        CurDate => Value::Timestamp(env.today()),
        UtcDate => Value::Timestamp(env.clock - env.clock.rem_euclid(DAY)),
        CurTime => Value::Time(cut(env.to_local(env.clock)).rem_euclid(DAY)),
        UtcTime => Value::Time(cut(env.clock).rem_euclid(DAY)),
        DateAdd { unit, negative } => date_add(args, unit, negative)?,
        DateDiff => {
            let rules = DateRules {
                no_zero_date: true,
                ..DateRules::fuzzy()
            };
            match (args.datetime(0, rules)?, args.datetime(1, rules)?) {
                (Some(a), Some(b)) => Value::Int64(a.day_number() - b.day_number()),
                _ => Value::Null,
            }
        }
        TimestampDiff(unit) => match (args.datetime(0, COMPLETE)?, args.datetime(1, COMPLETE)?) {
            (Some(a), Some(b)) => Value::Int64(temporal::difference(unit, &a, &b)),
            _ => Value::Null,
        },
        Extract(unit) => extract(args, unit)?,
        Date => match args.datetime(0, parts_rules(args, 0))? {
            Some(fields) => Fields {
                kind: Kind::Date,
                ..fields
            }
            .to_value(),
            None => Value::Null,
        },
        Time => match args.time(0)? {
            Some(fields) => Value::Time(fields.rounded(ty.dec).to_time()),
            None => Value::Null,
        },
        Timestamp => {
            let Some(start) = args.datetime(0, DateRules::fuzzy())? else {
                return Ok(Value::Null);
            };
            let start = start.as_datetime(0);
            if args.len() == 1 {
                return Ok(start.rounded(ty.dec).to_value());
            }
            let Some(time) = args.time(1)? else {
                return Ok(Value::Null);
            };
            let span = Span {
                micros: time.to_time(),
                ..Span::default()
            };
            match temporal::add_span(&start, span) {
                Some(moved) => moved.to_value(),
                None => return overflowed(env),
            }
        }
        Year => part(&|f| Some(f.year))?,
        Month => part(&|f| Some(f.month))?,
        Day => part(&|f| Some(f.day))?,
        Quarter => part(&|f| Some((f.month + 2) / 3))?,
        Hour => time_part(&|f| f.hour)?,
        Minute => time_part(&|f| f.minute)?,
        Second => time_part(&|f| f.second)?,
        Microsecond => time_part(&|f| f.micros)?,
        DayName => match args.datetime(0, COMPLETE)? {
            Some(f) => {
                let day = temporal::weekday(f.day_number() - 719_528);
                args.out(name(locale_names(env)[2], day).to_string())
            }
            None => Value::Null,
        },
        MonthName => match args.datetime(0, parts_rules(args, 0))? {
            Some(f) if f.month > 0 => args.out(name(locale_names(env)[0], f.month - 1).to_string()),
            _ => Value::Null,
        },
        DayOfWeek => whole(&|f| (temporal::weekday(f.day_number() - 719_528) + 1) % 7 + 1)?,
        WeekDay => whole(&|f| temporal::weekday(f.day_number() - 719_528))?,
        DayOfYear => whole(&|f| f.day_number() - temporal::day_number(f.year, 1, 1) + 1)?,
        Week => {
            let mode = mode(1)?;
            whole(&|f| temporal::week(f, mode, false).0)?
        }
        WeekOfYear => whole(&|f| temporal::week(f, 3, false).0)?,
        YearWeek => {
            let mode = if args.len() > 1 { mode(1)? } else { 0 };
            whole(&|f| {
                let (week, year) = temporal::week(f, mode | 2, true);
                year * 100 + week
            })?
        }
        LastDay => match args.datetime(0, parts_rules(args, 0))? {
            Some(f) if f.month > 0 => {
                Fields::date(f.year, f.month, temporal::days_in_month(f.year, f.month)).to_value()
            }
            Some(f) => {
                env.warn(
                    1292,
                    format!("Incorrect datetime value: '{}'", plain_text(&f)),
                )?;
                Value::Null
            }
            None => Value::Null,
        },
        ToDays => whole(&Fields::day_number)?,
        ToSeconds => whole(&|f| f.day_number() * 86_400 + f.time_of_day() / SECOND)?,
        FromDays => match args.int(0)? {
            Some(days) => {
                let (year, month, day) =
                    temporal::date_of_day_number(days as i64).unwrap_or((0, 0, 0));
                Fields::date(year, month, day).to_value()
            }
            None => Value::Null,
        },
        MakeDate => match (args.int(0)?, args.int(1)?) {
            (Some(year), Some(day)) if (0..=9999).contains(&year) && day > 0 => {
                let mut year = year as i64;
                if year < 100 {
                    year += if year < 70 { 2000 } else { 1900 };
                }
                let days = temporal::day_number(year, 1, 1).saturating_add(day as i64) - 1;
                match temporal::date_of_day_number(days) {
                    Some((y, m, d)) => Fields::date(y, m, d).to_value(),
                    None => Value::Null,
                }
            }
            _ => Value::Null,
        },
        MakeTime => {
            let (Some(hour), Some(minute), Some(second)) =
                (args.int(0)?, args.int(1)?, seconds_argument(args, 2)?)
            else {
                return Ok(Value::Null);
            };
            if !(0..60).contains(&minute) || !(0..60 * SECOND).contains(&second) {
                return Ok(Value::Null);
            }
            let total = hour.unsigned_abs().min(1 << 30) as i64 * 3600 * SECOND
                + minute as i64 * 60 * SECOND
                + second;
            Value::Time(limited_time(env, if hour < 0 { -total } else { total })?)
        }
        SecToTime => match seconds_argument(args, 0)? {
            Some(micros) => Value::Time(limited_time(env, micros)?),
            None => Value::Null,
        },
        TimeToSec => match args.time(0)? {
            Some(time) => Value::Int64(time.to_time() / SECOND),
            None => Value::Null,
        },
        AddTime { negative } => add_time(args, negative)?,
        TimeDiff => {
            let dated = |at: usize| -> Result<Option<(bool, i64)>> {
                let Some(fields) = clock(args, at)? else {
                    return Ok(None);
                };
                Ok(Some(if fields.kind == Kind::Time {
                    (false, fields.to_time())
                } else {
                    (true, fields.day_number() * DAY + fields.time_of_day())
                }))
            };
            match (dated(0)?, dated(1)?) {
                (Some((a_dated, a)), Some((b_dated, b))) if a_dated == b_dated => {
                    Value::Time(limited_time(env, a - b)?)
                }
                _ => Value::Null,
            }
        }
        PeriodAdd | PeriodDiff => {
            let (Some(a), Some(b)) = (args.int(0)?, args.int(1)?) else {
                return Ok(Value::Null);
            };
            let name = if func == PeriodAdd {
                "period_add"
            } else {
                "period_diff"
            };
            let Some(months) = period_months(a) else {
                return Err(super::wrong_arguments(name));
            };
            if func == PeriodDiff {
                let Some(other) = period_months(b) else {
                    return Err(super::wrong_arguments(name));
                };
                return Ok(Value::Int64(months - other));
            }
            let total = months.saturating_add(b as i64);
            Value::Int64(total.div_euclid(12) * 100 + total.rem_euclid(12) + 1)
        }
        UnixTimestamp => {
            if args.len() == 0 {
                return Ok(Value::Int64(env.clock.div_euclid(SECOND)));
            }
            if args.value(0)?.is_null() {
                return Ok(Value::Null);
            }
            let fields = args.datetime(0, parts_rules(args, 0))?;
            let utc = fields.map_or(0, |fields| {
                if fields.has_zero_part() {
                    return 0;
                }
                env.to_utc(fields.as_datetime(0).to_micros()).0
            });
            let utc = if (0..=MAX_UNIX_TIME * SECOND + SECOND - 1).contains(&utc) {
                utc
            } else {
                0
            };
            if ty.class == Class::Decimal {
                Value::Decimal(Decimal::new(cut(utc), 6))
            } else {
                Value::Int64(utc / SECOND)
            }
        }
        FromUnixtime => {
            let Some(micros) = seconds_argument(args, 0)? else {
                return Ok(Value::Null);
            };
            if !(0..=MAX_UNIX_TIME * SECOND + SECOND - 1).contains(&micros) {
                return Ok(Value::Null);
            }
            let local = env.to_local(micros);
            if args.len() > 1 {
                let Some(pattern) = args.text(1)? else {
                    return Ok(Value::Null);
                };
                let fields = Fields::from_micros(local, Kind::DateTime);
                return Ok(format(&fields, &pattern, env, false)
                    .map_or(Value::Null, |text| args.out(text)));
            }
            Value::Timestamp(cut(local))
        }
        ConvertTz => {
            let Some(start) = args.datetime(0, COMPLETE)? else {
                return Ok(Value::Null);
            };
            let (Some(from), Some(to)) = (args.text(1)?, args.text(2)?) else {
                return Ok(Value::Null);
            };
            let local = start.as_datetime(0).to_micros();
            let Some(utc) = zone_offset(env, &from, local, true) else {
                return Ok(Value::Null);
            };
            let Some(there) = zone_offset(env, &to, utc, false) else {
                return Ok(Value::Null);
            };
            // Outside the range of a TIMESTAMP the reading is left alone.
            Value::Timestamp(if (0..=MAX_UNIX_TIME * SECOND).contains(&utc) {
                there
            } else {
                local
            })
        }
        DateFormat | TimeFormat => {
            let Some(pattern) = args.text(1)? else {
                return Ok(Value::Null);
            };
            let time_only = func == TimeFormat;
            let fields = if time_only {
                args.time(0)?
            } else {
                args.datetime(0, parts_rules(args, 0))?
            };
            if pattern.is_empty() {
                return Ok(Value::Null);
            }
            fields
                .and_then(|fields| format(&fields, &pattern, env, time_only))
                .map_or(Value::Null, |text| args.out(text))
        }
        StrToDate => str_to_date(args)?,
        GetFormat => {
            let (Some(kind), Some(style)) = (args.text(0)?, args.text(1)?) else {
                return Ok(Value::Null);
            };
            const FORMATS: [(&str, [&str; 3]); 5] = [
                ("USA", ["%m.%d.%Y", "%Y-%m-%d %H.%i.%s", "%h:%i:%s %p"]),
                ("JIS", ["%Y-%m-%d", "%Y-%m-%d %H:%i:%s", "%H:%i:%s"]),
                ("ISO", ["%Y-%m-%d", "%Y-%m-%d %H:%i:%s", "%H:%i:%s"]),
                ("EUR", ["%d.%m.%Y", "%Y-%m-%d %H.%i.%s", "%H.%i.%s"]),
                ("INTERNAL", ["%Y%m%d", "%Y%m%d%H%i%s", "%H%i%s"]),
            ];
            let at = match kind.as_str() {
                "DATE" => 0,
                "TIME" => 2,
                _ => 1,
            };
            FORMATS
                .iter()
                .find(|(known, _)| known.eq_ignore_ascii_case(&style))
                .map_or(Value::Null, |(_, formats)| {
                    args.out(formats[at].to_string())
                })
        }
        _ => return Err(error(1105, format!("{func:?} has no evaluation"))),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str, pattern: &str) -> Option<String> {
        parse_with(text, pattern).map(|(fields, _)| fields.text(0))
    }

    #[test]
    fn texts_are_read_by_format() {
        assert_eq!(
            read("May 1, 2013", "%M %d,%Y").as_deref(),
            Some("2013-05-01 00:00:00")
        );
        assert_eq!(
            read("10:11:12 PM", "%r").as_deref(),
            Some("0000-00-00 22:11:12")
        );
        assert_eq!(
            read("200442 Monday", "%X%V %W").as_deref(),
            Some("2004-10-18 00:00:00")
        );
        assert_eq!(
            read("2024 32", "%Y %j").as_deref(),
            Some("2024-02-01 00:00:00")
        );
        assert_eq!(read("abc", "%Y"), None);
    }

    #[test]
    fn a_format_decides_the_type() {
        assert_eq!(format_type("%Y-%m-%d").class, Class::Date);
        assert_eq!(format_type("%H:%i").class, Class::Time);
        assert_eq!(format_type("%Y %H").class, Class::DateTime);
        assert_eq!(format_type("%s.%f").dec, 6);
    }
}
