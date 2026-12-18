//! MySQL dates and times: fields, parsing, packing and calendar arithmetic.
//!
//! MySQL has dates that no calendar has (`0000-00-00`, `2024-02-00`). They
//! share [`trixdb_core::Value::Timestamp`] with ordinary instants in a range
//! far below any real one, see [`trixdb_core::datetime::ZERO_DATETIME`].

use trixdb_core::Value;
use trixdb_core::datetime::ZERO_DATETIME;

pub const SECOND: i64 = 1_000_000;
pub const DAY: i64 = 86_400 * SECOND;
/// `838:59:59`, the limit of `TIME`.
pub const MAX_TIME: i64 = (838 * 3600 + 59 * 60 + 59) * SECOND;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Date,
    DateTime,
    Time,
}

/// Broken-down date and time. The hour of a `Time` may exceed 23.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fields {
    pub kind: Kind,
    pub negative: bool,
    pub year: i64,
    pub month: i64,
    pub day: i64,
    pub hour: i64,
    pub minute: i64,
    pub second: i64,
    pub micros: i64,
}

pub fn is_leap(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

pub fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(year) => 29,
        2 => 28,
        1..=12 => 31,
        _ => 0,
    }
}

/// Days since 1970-01-01 of a proleptic Gregorian date.
pub fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

pub fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

/// `TO_DAYS`: days since the day before year zero.
pub fn day_number(year: i64, month: i64, day: i64) -> i64 {
    if year == 0 && month == 0 {
        return 0;
    }
    let year_shift = if month <= 2 { year - 1 } else { year };
    let mut days = 365 * year + 31 * (month - 1) + day;
    if month > 2 {
        days -= (month * 4 + 23) / 10;
    }
    days + year_shift / 4 - (year_shift / 100 + 1) * 3 / 4
}

/// The date of a day number; zero outside MySQL's range.
pub fn date_of_day_number(number: i64) -> Option<(i64, i64, i64)> {
    if !(366..=3_652_424).contains(&number) {
        return None;
    }
    Some(civil_from_days(number - 719_528))
}

impl Fields {
    pub const ZERO: Self = Self {
        kind: Kind::DateTime,
        negative: false,
        year: 0,
        month: 0,
        day: 0,
        hour: 0,
        minute: 0,
        second: 0,
        micros: 0,
    };

    pub fn date(year: i64, month: i64, day: i64) -> Self {
        Self {
            kind: Kind::Date,
            year,
            month,
            day,
            ..Self::ZERO
        }
    }

    /// The fields of a stored date or datetime.
    pub fn from_micros(micros: i64, kind: Kind) -> Self {
        let with_time = |year, month, day, time: i64| {
            let seconds = time / SECOND;
            Self {
                kind,
                negative: false,
                year,
                month,
                day,
                hour: seconds / 3600,
                minute: seconds % 3600 / 60,
                second: seconds % 60,
                micros: time % SECOND,
            }
        };
        if is_uncalendared(micros) {
            let packed = micros - ZERO_DATETIME;
            let (date, time) = (packed / DAY, packed % DAY);
            let (months, day) = (date / 32, date % 32);
            return with_time(months / 13, months % 13, day, time);
        }
        let (year, month, day) = civil_from_days(micros.div_euclid(DAY));
        with_time(year, month, day, micros.rem_euclid(DAY))
    }

    pub fn from_time(micros: i64) -> Self {
        let total = micros.abs();
        let seconds = total / SECOND;
        Self {
            kind: Kind::Time,
            negative: micros < 0,
            hour: seconds / 3600,
            minute: seconds % 3600 / 60,
            second: seconds % 60,
            micros: total % SECOND,
            ..Self::ZERO
        }
    }

    /// The fields of a temporal value.
    pub fn of(value: &Value, kind: Kind) -> Option<Self> {
        match value {
            Value::Timestamp(micros) => Some(Self::from_micros(*micros, kind)),
            Value::TimestampTz { utc_micros, .. } => Some(Self::from_micros(*utc_micros, kind)),
            Value::Time(micros) => Some(Self::from_time(*micros)),
            _ => None,
        }
    }

    pub fn time_of_day(&self) -> i64 {
        (((self.hour * 60 + self.minute) * 60) + self.second) * SECOND + self.micros
    }

    /// The stored form of a date or datetime.
    pub fn to_micros(&self) -> i64 {
        if self.month == 0 || self.day == 0 || self.day > days_in_month(self.year, self.month) {
            return ZERO_DATETIME
                + ((self.year * 13 + self.month) * 32 + self.day) * DAY
                + self.time_of_day();
        }
        days_from_civil(self.year, self.month, self.day) * DAY + self.time_of_day()
    }

    pub fn to_time(&self) -> i64 {
        let total = self.time_of_day();
        if self.negative { -total } else { total }
    }

    pub fn to_value(&self) -> Value {
        match self.kind {
            Kind::Time => Value::Time(self.to_time()),
            Kind::Date => Value::Timestamp(
                Self {
                    hour: 0,
                    minute: 0,
                    second: 0,
                    micros: 0,
                    ..*self
                }
                .to_micros(),
            ),
            Kind::DateTime => Value::Timestamp(self.to_micros()),
        }
    }

    pub fn is_zero_date(&self) -> bool {
        self.year == 0 && self.month == 0 && self.day == 0
    }

    pub fn has_zero_part(&self) -> bool {
        self.month == 0 || self.day == 0
    }

    /// An order that places every date, calendared or not, among the others.
    pub fn packed(&self) -> i64 {
        let packed = ((self.year * 13 + self.month) * 32 + self.day) * DAY + self.time_of_day();
        if self.negative { -packed } else { packed }
    }

    pub fn day_number(&self) -> i64 {
        day_number(self.year, self.month, self.day)
    }

    /// `YYYYMMDD`, `YYYYMMDDhhmmss` or `hhmmss`.
    pub fn as_integer(&self) -> i64 {
        let date = (self.year * 100 + self.month) * 100 + self.day;
        let time = (self.hour * 100 + self.minute) * 100 + self.second;
        let value = match self.kind {
            Kind::Date => date,
            Kind::DateTime => date * 1_000_000 + time,
            Kind::Time => time,
        };
        if self.negative { -value } else { value }
    }

    pub fn text(&self, decimals: u8) -> String {
        let mut out = match self.kind {
            Kind::Date => format!("{:04}-{:02}-{:02}", self.year, self.month, self.day),
            Kind::DateTime => format!(
                "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                self.year, self.month, self.day, self.hour, self.minute, self.second
            ),
            Kind::Time => format!(
                "{}{:02}:{:02}:{:02}",
                if self.negative { "-" } else { "" },
                self.hour,
                self.minute,
                self.second
            ),
        };
        if self.kind != Kind::Date && decimals > 0 {
            let decimals = usize::from(decimals.min(6));
            let fraction = format!("{:06}", self.micros);
            out.push('.');
            out.push_str(&fraction[..decimals]);
        }
        out
    }

    /// Round the fraction to `decimals` digits, carrying into the fields.
    pub fn rounded(&self, decimals: u8) -> Self {
        if decimals >= 6 || self.kind == Kind::Date {
            return *self;
        }
        let unit = 10i64.pow(6 - u32::from(decimals));
        if self.micros % unit == 0 {
            return *self;
        }
        let micros = (self.micros + unit / 2) / unit * unit;
        if micros < SECOND {
            return Self { micros, ..*self };
        }
        let cut = Self { micros: 0, ..*self };
        if self.kind == Kind::Time {
            let total = cut.time_of_day() + SECOND;
            return Self::from_time(if self.negative { -total } else { total });
        }
        if self.has_zero_part() {
            return cut;
        }
        Self::from_micros(cut.to_micros() + SECOND, self.kind)
    }

    /// Cut the fraction to `decimals` digits.
    pub fn truncated(&self, decimals: u8) -> Self {
        let unit = 10i64.pow(6 - u32::from(decimals.min(6)));
        Self {
            micros: self.micros / unit * unit,
            ..*self
        }
    }

    /// This value as a datetime; a time takes its date from `today`, the
    /// micros of a midnight.
    pub fn as_datetime(&self, today: i64) -> Self {
        match self.kind {
            Kind::Time => Self::from_micros(today + self.to_time(), Kind::DateTime),
            _ => Self {
                kind: Kind::DateTime,
                ..*self
            },
        }
    }
}

/// Whether a stored datetime is one of those no calendar has.
pub fn is_uncalendared(micros: i64) -> bool {
    micros < ZERO_DATETIME / 2
}

/// What a text was read as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Parsed {
    pub fields: Fields,
    /// Characters were left over, so the value is usable with a warning.
    pub truncated: bool,
    /// Offset in minutes written after a datetime.
    pub offset: Option<i64>,
    /// Fraction digits written.
    pub decimals: u8,
}

fn two_digit_year(year: i64) -> i64 {
    if year < 70 { year + 2000 } else { year + 1900 }
}

/// Whether the fields form a time of day and a date that is in range, zero
/// parts included.
fn plausible(fields: &Fields) -> bool {
    fields.year <= 9999
        && fields.month <= 12
        && fields.day <= 31
        && fields.hour <= 23
        && fields.minute <= 59
        && fields.second <= 59
}

/// Read a date or datetime as MySQL does: any punctuation separates the
/// fields, or none does.
pub fn parse_datetime(text: &str) -> Option<Parsed> {
    let s = text.trim_start();
    let bytes = s.as_bytes();
    if !bytes.first().is_some_and(u8::is_ascii_digit) {
        return None;
    }
    let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    let next = bytes.get(digits).copied();
    // Digits alone, or digits with a fraction or a `T`: fixed-width fields.
    let internal = matches!(next, None | Some(b'.')) && digits != 4
        || digits >= 8
        || next == Some(b'T') && digits >= 6;
    let mut at = 0;
    let mut parts = [0i64; 7];
    let mut count = 0;
    let mut year_digits = 0;
    let mut has_time = false;
    let mut decimals = 0;
    if internal {
        let year_len = if matches!(digits, 4 | 8) || digits >= 14 {
            4
        } else {
            2
        };
        let field = |at: &mut usize, len: usize| -> Option<i64> {
            let end = (*at + len).min(digits);
            if *at >= end {
                return None;
            }
            let value = s[*at..end].parse().ok();
            *at = end;
            value
        };
        year_digits = year_len;
        for (slot, len) in [year_len, 2, 2, 2, 2, 2].into_iter().enumerate() {
            match field(&mut at, len) {
                Some(value) => {
                    parts[slot] = value;
                    count = slot + 1;
                }
                None => break,
            }
        }
        if count == 3 && bytes.get(at) == Some(&b'T') {
            let time = &s[at + 1..];
            let len = time.bytes().take_while(u8::is_ascii_digit).count();
            for slot in 0..3 {
                if let Some(value) = time.get(slot * 2..(slot * 2 + 2).min(len)) {
                    if value.is_empty() {
                        break;
                    }
                    parts[3 + slot] = value.parse().ok()?;
                    count = 4 + slot;
                }
            }
            at += 1 + len.min(6);
        }
        has_time |= count > 3;
    } else {
        for (slot, part) in parts.iter_mut().enumerate().take(6) {
            let start = at;
            let widest = if slot == 0 { 4 } else { 2 };
            while at < bytes.len() && at - start < widest && bytes[at].is_ascii_digit() {
                at += 1;
            }
            if start == at {
                break;
            }
            *part = s[start..at].parse().ok()?;
            count = slot + 1;
            if slot == 0 {
                year_digits = at - start;
            }
            if slot == 5 {
                break;
            }
            let before = at;
            if slot == 2 {
                // Spaces or one `T` come between date and time.
                if bytes.get(at) == Some(&b'T') {
                    at += 1;
                } else {
                    while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
                        at += 1;
                    }
                    if at == before {
                        while bytes.get(at).is_some_and(u8::is_ascii_punctuation) {
                            at += 1;
                        }
                    }
                }
            } else {
                while bytes
                    .get(at)
                    .is_some_and(|b| b.is_ascii_punctuation() || slot > 2 && *b == b' ')
                {
                    if slot >= 3 && matches!(bytes[at], b'+' | b'-') {
                        break;
                    }
                    at += 1;
                }
            }
            if at == before || !bytes.get(at).is_some_and(u8::is_ascii_digit) {
                at = before;
                break;
            }
        }
        has_time |= count > 3;
    }
    if count < 3 {
        return None;
    }
    if count == 6 && bytes.get(at) == Some(&b'.') || internal && bytes.get(at) == Some(&b'.') {
        let digits = bytes[at + 1..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        parts[6] = fraction(&s[at + 1..at + 1 + digits]);
        decimals = digits.min(6) as u8;
        has_time |= digits > 0;
        at += 1 + digits;
    }
    let mut offset = None;
    if has_time
        && let Some(sign) = bytes.get(at).filter(|b| matches!(b, b'+' | b'-'))
        && let Some((h, m)) = s[at + 1..].split_once(':')
        && h.len() == 2
        && m.len() == 2
        && let (Ok(h), Ok(m)) = (h.parse::<i64>(), m.parse::<i64>())
    {
        if h > 14 || m > 59 || h == 14 && m > 0 || *sign == b'-' && (h > 13 || h == 0 && m == 0) {
            return None;
        }
        offset = Some((h * 60 + m) * if *sign == b'-' { -1 } else { 1 });
        at = bytes.len();
    }
    if year_digits <= 2 && parts[..6].iter().any(|part| *part != 0) {
        parts[0] = two_digit_year(parts[0]);
    }
    let fields = Fields {
        kind: if has_time { Kind::DateTime } else { Kind::Date },
        negative: false,
        year: parts[0],
        month: parts[1],
        day: parts[2],
        hour: parts[3],
        minute: parts[4],
        second: parts[5],
        micros: parts[6] / 10,
    };
    if !plausible(&fields) {
        return None;
    }
    let round_up = parts[6] % 10 >= 5;
    let fields = if round_up && !fields.has_zero_part() {
        Fields::from_micros(fields.to_micros() + 1, fields.kind)
    } else {
        fields
    };
    let truncated = !s[at..].trim().is_empty();
    Some(Parsed {
        fields,
        truncated,
        offset,
        decimals,
    })
}

/// The first seven digits of a fraction as tenths of a microsecond.
fn fraction(digits: &str) -> i64 {
    let mut value = 0;
    for at in 0..7 {
        value = value * 10
            + digits
                .as_bytes()
                .get(at)
                .map_or(0, |digit| i64::from(digit - b'0'));
    }
    value
}

/// Read a `TIME`: `[-][days ]hh:mm:ss[.fraction]`, `hhmmss`, or the time of a
/// full datetime. `None` when nothing of it is a time.
pub fn parse_time(text: &str) -> Option<Parsed> {
    let s = text.trim_start();
    let (negative, s) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s),
    };
    if !negative && s.len() >= 12 {
        // A full datetime is read as one.
        let lead = s.bytes().take_while(u8::is_ascii_digit).count();
        let separated = s
            .as_bytes()
            .get(lead)
            .is_some_and(|b| matches!(b, b'-' | b'/'));
        if (separated || lead >= 12)
            && let Some(parsed) = parse_datetime(s)
            && parsed.fields.kind == Kind::DateTime
        {
            return Some(Parsed {
                fields: Fields {
                    kind: Kind::Time,
                    year: 0,
                    month: 0,
                    day: 0,
                    ..parsed.fields
                },
                ..parsed
            });
        }
    }
    let bytes = s.as_bytes();
    let mut at = 0;
    let number = |at: &mut usize| -> Option<i64> {
        let start = *at;
        while bytes.get(*at).is_some_and(u8::is_ascii_digit) {
            *at += 1;
        }
        (start != *at).then(|| s[start..*at].parse().unwrap_or(i64::from(u32::MAX)))
    };
    let first = number(&mut at);
    if first.is_none() && bytes.first() != Some(&b'.') {
        return None;
    }
    let first = first.unwrap_or(0);
    let mut days = 0;
    let (hour, minute, second);
    let after = at;
    while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
        at += 1;
    }
    if at > after && bytes.get(at).is_some_and(u8::is_ascii_digit) {
        days = first;
        hour = number(&mut at).unwrap_or(0);
        let mut rest = [0; 2];
        for slot in &mut rest {
            if bytes.get(at) == Some(&b':') && bytes.get(at + 1).is_some_and(u8::is_ascii_digit) {
                at += 1;
                *slot = number(&mut at).unwrap_or(0);
            } else {
                break;
            }
        }
        [minute, second] = rest;
    } else {
        at = after;
        if bytes.get(at) == Some(&b':') && bytes.get(at + 1).is_some_and(u8::is_ascii_digit) {
            at += 1;
            hour = first;
            minute = number(&mut at).unwrap_or(0);
            second = if bytes.get(at) == Some(&b':')
                && bytes.get(at + 1).is_some_and(u8::is_ascii_digit)
            {
                at += 1;
                number(&mut at).unwrap_or(0)
            } else {
                0
            };
        } else {
            hour = first / 10_000;
            minute = first / 100 % 100;
            second = first % 100;
        }
    }
    let mut micros = 0;
    let mut decimals = 0;
    if bytes.get(at) == Some(&b'.') {
        let digits = bytes[at + 1..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        micros = fraction(&s[at + 1..at + 1 + digits]);
        decimals = digits.min(6) as u8;
        at += 1 + digits;
    }
    if minute > 59 || second > 59 {
        return None;
    }
    let truncated = !s[at..].trim().is_empty();
    let total = (((days * 24 + hour) * 60 + minute) * 60 + second)
        .saturating_mul(SECOND)
        .saturating_add((micros + 5) / 10);
    let fields = Fields::from_time(if negative { -total } else { total });
    Some(Parsed {
        fields: Fields {
            negative: negative && total != 0,
            ..fields
        },
        truncated,
        offset: None,
        decimals,
    })
}

/// Read a number as `[YY]YYMMDD[hhmmss]`.
pub fn datetime_of_number(number: i64) -> Option<Fields> {
    let expand = |n: i64| -> Option<i64> {
        Some(match n {
            0 => 0,
            ..=100 => return None,
            101..=691_231 => (n + 20_000_000) * 1_000_000,
            691_232..=700_100 => return None,
            700_101..=991_231 => (n + 19_000_000) * 1_000_000,
            991_232..=10_000_100 => return None,
            10_000_101..=99_991_231 => n * 1_000_000,
            99_991_232..=101_000_000 => return None,
            101_000_001..=691_231_235_959 => n + 20_000_000_000_000,
            691_231_235_960..=700_101_000_000 => return None,
            700_101_000_001..=991_231_235_959 => n + 19_000_000_000_000,
            _ => n,
        })
    };
    let has_time = number > 99_991_231;
    let full = expand(number)?;
    let (date, time) = (full / 1_000_000, full % 1_000_000);
    let fields = Fields {
        kind: if has_time { Kind::DateTime } else { Kind::Date },
        negative: false,
        year: date / 10_000,
        month: date / 100 % 100,
        day: date % 100,
        hour: time / 10_000,
        minute: time / 100 % 100,
        second: time % 100,
        micros: 0,
    };
    plausible(&fields).then_some(fields)
}

/// Read a number as `[h]hhmmss`, or as the time of a full datetime.
pub fn time_of_number(number: i64) -> Option<Fields> {
    let negative = number < 0;
    let n = number.unsigned_abs() as i64;
    if n > 8_385_959 {
        if n > 9_999_999_999 {
            return datetime_of_number(number).map(|fields| Fields {
                kind: Kind::Time,
                year: 0,
                month: 0,
                day: 0,
                ..fields
            });
        }
        return None;
    }
    let (minute, second) = (n / 100 % 100, n % 100);
    if minute > 59 || second > 59 {
        return None;
    }
    Some(Fields {
        kind: Kind::Time,
        negative,
        hour: n / 10_000,
        minute,
        second,
        ..Fields::ZERO
    })
}

/// The interval units of MySQL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    Microsecond,
    Second,
    Minute,
    Hour,
    Day,
    Week,
    Month,
    Quarter,
    Year,
    SecondMicrosecond,
    MinuteMicrosecond,
    MinuteSecond,
    HourMicrosecond,
    HourSecond,
    HourMinute,
    DayMicrosecond,
    DaySecond,
    DayMinute,
    DayHour,
    YearMonth,
}

/// An amount of time as calendar months and micros.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Span {
    pub months: i64,
    pub days: i64,
    pub micros: i64,
}

impl Unit {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name.to_ascii_uppercase().as_str() {
            "MICROSECOND" | "FRAC_SECOND" => Self::Microsecond,
            "SECOND" => Self::Second,
            "MINUTE" => Self::Minute,
            "HOUR" => Self::Hour,
            "DAY" => Self::Day,
            "WEEK" => Self::Week,
            "MONTH" => Self::Month,
            "QUARTER" => Self::Quarter,
            "YEAR" => Self::Year,
            "SECOND_MICROSECOND" => Self::SecondMicrosecond,
            "MINUTE_MICROSECOND" => Self::MinuteMicrosecond,
            "MINUTE_SECOND" => Self::MinuteSecond,
            "HOUR_MICROSECOND" => Self::HourMicrosecond,
            "HOUR_SECOND" => Self::HourSecond,
            "HOUR_MINUTE" => Self::HourMinute,
            "DAY_MICROSECOND" => Self::DayMicrosecond,
            "DAY_SECOND" => Self::DaySecond,
            "DAY_MINUTE" => Self::DayMinute,
            "DAY_HOUR" => Self::DayHour,
            "YEAR_MONTH" => Self::YearMonth,
            _ => return None,
        })
    }

    /// Whether adding it can only move the date.
    pub fn is_date_unit(self) -> bool {
        matches!(
            self,
            Self::Day | Self::Week | Self::Month | Self::Quarter | Self::Year | Self::YearMonth
        )
    }

    pub fn has_micros(self) -> bool {
        matches!(
            self,
            Self::Microsecond
                | Self::SecondMicrosecond
                | Self::MinuteMicrosecond
                | Self::HourMicrosecond
                | Self::DayMicrosecond
        )
    }

    /// The widths, in micros, of the parts of a compound unit.
    pub fn parts(self) -> &'static [i64] {
        const S: i64 = SECOND;
        const M: i64 = 60 * S;
        const H: i64 = 60 * M;
        match self {
            Self::SecondMicrosecond => &[S, 1],
            Self::MinuteMicrosecond => &[M, S, 1],
            Self::MinuteSecond => &[M, S],
            Self::HourMicrosecond => &[H, M, S, 1],
            Self::HourSecond => &[H, M, S],
            Self::HourMinute => &[H, M],
            Self::DayMicrosecond => &[DAY, H, M, S, 1],
            Self::DaySecond => &[DAY, H, M, S],
            Self::DayMinute => &[DAY, H, M],
            Self::DayHour => &[DAY, H],
            _ => &[],
        }
    }

    /// `count` of a simple unit.
    pub fn span(self, count: i64) -> Option<Span> {
        let months = |size: i64| {
            count.checked_mul(size).map(|months| Span {
                months,
                ..Span::default()
            })
        };
        let micros = |size: i64| {
            count.checked_mul(size).map(|micros| Span {
                micros,
                ..Span::default()
            })
        };
        let days = |size: i64| {
            count.checked_mul(size).map(|days| Span {
                days,
                ..Span::default()
            })
        };
        match self {
            Self::Microsecond => micros(1),
            Self::Second => micros(SECOND),
            Self::Minute => micros(60 * SECOND),
            Self::Hour => micros(3600 * SECOND),
            Self::Day => days(1),
            Self::Week => days(7),
            Self::Month => months(1),
            Self::Quarter => months(3),
            Self::Year => months(12),
            _ => None,
        }
    }
}

/// `fields` moved by `span`; `None` outside the years 0 to 9999.
pub fn add_span(fields: &Fields, span: Span) -> Option<Fields> {
    let in_range = |fields: Fields| (0..=9999).contains(&fields.year).then_some(fields);
    if span.months != 0 {
        let total = fields
            .year
            .checked_mul(12)?
            .checked_add(fields.month - 1)?
            .checked_add(span.months)?;
        if !(0..120_000).contains(&total) {
            return None;
        }
        let (year, month) = (total / 12, total % 12 + 1);
        return Some(Fields {
            year,
            month,
            day: fields.day.min(days_in_month(year, month)),
            ..*fields
        });
    }
    if fields.has_zero_part() {
        return None;
    }
    let delta = span.days.checked_mul(DAY)?.checked_add(span.micros)?;
    let micros = fields.to_micros().checked_add(delta)?;
    if !(-62_167_219_200_000_000..=253_402_300_799_999_999).contains(&micros) {
        return None;
    }
    in_range(Fields::from_micros(micros, fields.kind))
}

/// Whole `unit`s from `from` to `to`, truncated toward zero.
pub fn difference(unit: Unit, from: &Fields, to: &Fields) -> i64 {
    let micros = |fields: &Fields| fields.day_number() * DAY + fields.time_of_day();
    let delta = micros(to) - micros(from);
    let (early, late) = if delta < 0 { (to, from) } else { (from, to) };
    let months = |size: i64| {
        let mut months = (late.year - early.year) * 12 + late.month - early.month;
        if (late.day, late.time_of_day()) < (early.day, early.time_of_day()) {
            months -= 1;
        }
        months / size * if delta < 0 { -1 } else { 1 }
    };
    match unit {
        Unit::Year => months(12),
        Unit::Quarter => months(3),
        Unit::Month => months(1),
        Unit::Week => delta / (7 * DAY),
        Unit::Day => delta / DAY,
        Unit::Hour => delta / (3600 * SECOND),
        Unit::Minute => delta / (60 * SECOND),
        Unit::Second => delta / SECOND,
        _ => delta,
    }
}

/// Monday is 0.
pub fn weekday(days_since_epoch: i64) -> i64 {
    (days_since_epoch + 3).rem_euclid(7)
}

/// The week number and the year it belongs to. Flags of `mode`: 1 Monday
/// first, 2 weeks from one, 4 the first week holds the first such weekday.
pub fn week(fields: &Fields, mode: i64, with_year: bool) -> (i64, i64) {
    let mut behaviour = mode & 7;
    if behaviour & 1 == 0 {
        behaviour ^= 4;
    }
    let monday_first = behaviour & 1 != 0;
    let mut week_year = behaviour & 2 != 0 || with_year;
    let first_weekday = behaviour & 4 != 0;
    let mut year = fields.year;
    let day = fields.day_number();
    let start = |year: i64| day_number(year, 1, 1);
    let weekday_of = |number: i64| {
        let monday = weekday(number - 719_528);
        if monday_first {
            monday
        } else {
            (monday + 1) % 7
        }
    };
    let mut first = start(year);
    let mut weekday = weekday_of(first);
    let first_is_partial =
        |weekday: i64| first_weekday && weekday != 0 || !first_weekday && weekday >= 4;
    if fields.month == 1 && fields.day <= 7 - weekday {
        if !week_year && first_is_partial(weekday) {
            return (0, year);
        }
        week_year = true;
        year -= 1;
        let days = if is_leap(year) { 366 } else { 365 };
        first -= days;
        weekday = (weekday + 53 * 7 - days) % 7;
    }
    let days = if first_is_partial(weekday) {
        day - (first + (7 - weekday))
    } else {
        day - (first - weekday)
    };
    if week_year && days >= 52 * 7 {
        let length = if is_leap(year) { 366 } else { 365 };
        let next = (weekday + length) % 7;
        if !first_weekday && next < 4 || first_weekday && next == 0 {
            return (1, year + 1);
        }
    }
    (days / 7 + 1, year)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn datetime(text: &str) -> Option<String> {
        parse_datetime(text).map(|parsed| parsed.fields.text(6))
    }

    #[test]
    fn datetime_texts() {
        assert_eq!(datetime("2024-02-29").as_deref(), Some("2024-02-29"));
        assert_eq!(
            datetime("20240229123456").as_deref(),
            Some("2024-02-29 12:34:56.000000")
        );
        assert_eq!(datetime("99-1-2").as_deref(), Some("1999-01-02"));
        assert_eq!(datetime("240102").as_deref(), Some("2024-01-02"));
        assert_eq!(
            datetime("2024-01-02T03:04:05.1234567").as_deref(),
            Some("2024-01-02 03:04:05.123457")
        );
        assert_eq!(datetime("2024^01^02").as_deref(), Some("2024-01-02"));
        assert_eq!(datetime("0000-00-00").as_deref(), Some("0000-00-00"));
        assert_eq!(datetime("2024-13-01"), None);
        assert_eq!(datetime("abc"), None);
        assert!(parse_datetime("2024-01-02abc").unwrap().truncated);
        assert_eq!(
            parse_datetime("2024-01-02 03:04:05+05:30").unwrap().offset,
            Some(330)
        );
    }

    #[test]
    fn time_texts() {
        let time = |text: &str| parse_time(text).map(|parsed| parsed.fields.text(0));
        assert_eq!(time("-12:34:56").as_deref(), Some("-12:34:56"));
        assert_eq!(time("1 02:03:04").as_deref(), Some("26:03:04"));
        assert_eq!(time("123456").as_deref(), Some("12:34:56"));
        assert_eq!(time("11:12").as_deref(), Some("11:12:00"));
        assert_eq!(time("2024-01-02 03:04:05").as_deref(), Some("03:04:05"));
        assert_eq!(time("838:59:59").as_deref(), Some("838:59:59"));
        assert_eq!(time("10:70"), None);
        assert_eq!(time("abc"), None);
    }

    #[test]
    fn uncalendared_dates_survive_storage() {
        for (y, m, d) in [(0, 0, 0), (2024, 2, 0), (2024, 0, 5), (2023, 2, 31)] {
            let fields = Fields::date(y, m, d);
            let Value::Timestamp(micros) = fields.to_value() else {
                panic!()
            };
            assert!(is_uncalendared(micros));
            assert_eq!(Fields::from_micros(micros, Kind::Date), fields);
        }
        assert!(!is_uncalendared(Fields::date(0, 1, 1).to_micros()));
    }

    #[test]
    fn weeks_by_mode() {
        // Read from MySQL 8.4: WEEK('2008-02-20', 0..7), WEEK('2000-01-01', n).
        let date = Fields::date(2008, 2, 20);
        let weeks: Vec<i64> = (0..8).map(|mode| week(&date, mode, false).0).collect();
        assert_eq!(weeks, [7, 8, 7, 8, 8, 7, 8, 7]);
        let date = Fields::date(2000, 1, 1);
        assert_eq!(week(&date, 0, false).0, 0);
        assert_eq!(week(&date, 2, false).0, 52);
        assert_eq!(week(&Fields::date(1987, 1, 1), 0, true), (52, 1986));
    }

    #[test]
    fn day_numbers() {
        assert_eq!(Fields::date(2007, 10, 7).day_number(), 733_321);
        assert_eq!(date_of_day_number(733_321), Some((2007, 10, 7)));
        assert_eq!(Fields::date(1970, 1, 1).day_number(), 719_528);
    }
}
