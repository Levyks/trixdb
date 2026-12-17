//! Datetime format models, their inverse, calendar units and intervals.

use std::cell::RefCell;
use std::rc::Rc;

use chrono::{DateTime, Datelike, Days, Months, NaiveDate, NaiveDateTime, Timelike};
use trixdb_core::{DatetimeFault, DbError, Decimal, FunctionFault, RoundingStrategy, Value};

use super::nls::Nls;
use crate::value::{NumericOp, numeric_binary};
use crate::zone::{region_offset_minutes, zone_offset};

const SECOND: i64 = 1_000_000;
const MINUTE: i64 = 60 * SECOND;
const HOUR: i64 = 60 * MINUTE;
pub(super) const DAY: i64 = 24 * HOUR;

pub(super) fn fault(fault: DatetimeFault) -> DbError {
    DbError::Function(FunctionFault::Datetime(fault))
}

pub(super) fn civil(micros: i64) -> Result<NaiveDateTime, DbError> {
    DateTime::from_timestamp_micros(micros)
        .map(|dt| dt.naive_utc())
        .filter(|dt| (-4712..=9999).contains(&dt.year()))
        .ok_or_else(|| fault(DatetimeFault::Year))
}

pub(super) fn micros(dt: NaiveDateTime) -> i64 {
    dt.and_utc().timestamp_micros()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Element {
    SignedYear,
    Year(u8),
    CommaYear,
    RoundYear(u8),
    IsoYear(u8),
    YearWords { signed: bool },
    Century { signed: bool },
    Era { periods: bool },
    Quarter,
    Month,
    MonthName,
    MonthShort,
    RomanMonth,
    Week,
    IsoWeek,
    MonthWeek,
    DayOfYear,
    Day,
    DayOfWeek,
    DayName,
    DayShort,
    Julian,
    Hour12,
    Hour24,
    Minute,
    Second,
    SecondOfDay,
    Fraction(u8),
    Meridian { periods: bool },
    Radix,
    ZoneHour,
    ZoneMinute,
    ZoneRegion,
    ZoneName,
    LongDate,
    ShortDate,
    ShortTime,
    Fill,
    Exact,
}

/// Longest spellings first, so that a prefix never hides them.
const ELEMENTS: [(&str, Element); 66] = [
    ("SYYYY", Element::SignedYear),
    ("SYEAR", Element::YearWords { signed: true }),
    ("Y,YYY", Element::CommaYear),
    ("SSSSS", Element::SecondOfDay),
    ("MONTH", Element::MonthName),
    ("YYYY", Element::Year(4)),
    ("RRRR", Element::RoundYear(4)),
    ("IYYY", Element::IsoYear(4)),
    ("YEAR", Element::YearWords { signed: false }),
    ("HH24", Element::Hour24),
    ("HH12", Element::Hour12),
    ("A.M.", Element::Meridian { periods: true }),
    ("P.M.", Element::Meridian { periods: true }),
    ("B.C.", Element::Era { periods: true }),
    ("A.D.", Element::Era { periods: true }),
    ("SCC", Element::Century { signed: true }),
    ("YYY", Element::Year(3)),
    ("IYY", Element::IsoYear(3)),
    ("DDD", Element::DayOfYear),
    ("DAY", Element::DayName),
    ("MON", Element::MonthShort),
    ("TZH", Element::ZoneHour),
    ("TZM", Element::ZoneMinute),
    ("TZR", Element::ZoneRegion),
    ("TZD", Element::ZoneName),
    ("FF1", Element::Fraction(1)),
    ("FF2", Element::Fraction(2)),
    ("FF3", Element::Fraction(3)),
    ("FF4", Element::Fraction(4)),
    ("FF5", Element::Fraction(5)),
    ("FF6", Element::Fraction(6)),
    ("FF7", Element::Fraction(7)),
    ("FF8", Element::Fraction(8)),
    ("FF9", Element::Fraction(9)),
    ("YY", Element::Year(2)),
    ("RR", Element::RoundYear(2)),
    ("IY", Element::IsoYear(2)),
    ("CC", Element::Century { signed: false }),
    ("BC", Element::Era { periods: false }),
    ("AD", Element::Era { periods: false }),
    ("MM", Element::Month),
    ("RM", Element::RomanMonth),
    ("WW", Element::Week),
    ("IW", Element::IsoWeek),
    ("DD", Element::Day),
    ("DY", Element::DayShort),
    ("HH", Element::Hour12),
    ("MI", Element::Minute),
    ("SS", Element::Second),
    ("FF", Element::Fraction(0)),
    ("AM", Element::Meridian { periods: false }),
    ("PM", Element::Meridian { periods: false }),
    ("DL", Element::LongDate),
    ("DS", Element::ShortDate),
    ("TS", Element::ShortTime),
    ("FM", Element::Fill),
    ("FX", Element::Exact),
    ("Y", Element::Year(1)),
    ("I", Element::IsoYear(1)),
    ("Q", Element::Quarter),
    ("W", Element::MonthWeek),
    ("D", Element::DayOfWeek),
    ("J", Element::Julian),
    ("X", Element::Radix),
    // Reserved for calendars with eras, which this engine has none of.
    ("EE", Element::Exact),
    ("E", Element::Exact),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LetterCase {
    Upper,
    Title,
    Lower,
}

#[derive(Debug, Clone, PartialEq)]
enum Piece {
    Element {
        element: Element,
        case: LetterCase,
        spelled: bool,
        ordinal: bool,
    },
    /// Text between elements; `quoted` text must match letter for letter.
    Text { text: String, quoted: bool },
}

fn letter_case(written: &str) -> LetterCase {
    let mut letters = written.chars().filter(|c| c.is_alphabetic());
    let first = letters.next().is_some_and(char::is_uppercase);
    // A single letter is its own case.
    let second = letters.next().map_or(first, char::is_uppercase);
    match (first, second) {
        (true, true) => LetterCase::Upper,
        (true, false) => LetterCase::Title,
        _ => LetterCase::Lower,
    }
}

fn apply_case(name: &str, case: LetterCase) -> String {
    match case {
        LetterCase::Upper => name.to_uppercase(),
        LetterCase::Lower => name.to_lowercase(),
        LetterCase::Title => {
            let mut start = true;
            name.chars()
                .flat_map(|c| {
                    let shown: Vec<char> = if start {
                        c.to_uppercase().collect()
                    } else {
                        c.to_lowercase().collect()
                    };
                    start = !c.is_alphanumeric();
                    shown
                })
                .collect()
        }
    }
}

fn parse_model(model: &str) -> Result<Vec<Piece>, DbError> {
    let mut pieces: Vec<Piece> = Vec::new();
    let mut rest = model;
    while let Some(first) = rest.chars().next() {
        if first == '"' {
            let body = &rest[1..];
            let end = body.find('"').unwrap_or(body.len());
            pieces.push(Piece::Text {
                text: body[..end].to_string(),
                quoted: true,
            });
            rest = body.get(end + 1..).unwrap_or("");
            continue;
        }
        if !first.is_ascii_alphanumeric() {
            pieces.push(Piece::Text {
                text: first.to_string(),
                quoted: false,
            });
            rest = &rest[first.len_utf8()..];
            continue;
        }
        let unknown = || fault(DatetimeFault::Model);
        let &(spelling, element) = ELEMENTS
            .iter()
            .find(|(spelling, _)| {
                rest.get(..spelling.len())
                    .is_some_and(|head| head.eq_ignore_ascii_case(spelling))
            })
            .ok_or_else(unknown)?;
        if spelling == "E" || spelling == "EE" {
            return Err(unknown());
        }
        let written = &rest[..spelling.len()];
        rest = &rest[spelling.len()..];
        let (mut spelled, mut ordinal) = (false, false);
        let numeric = !matches!(
            element,
            Element::MonthName
                | Element::MonthShort
                | Element::DayName
                | Element::DayShort
                | Element::RomanMonth
                | Element::Meridian { .. }
                | Element::Era { .. }
                | Element::YearWords { .. }
                | Element::Fill
                | Element::Exact
                | Element::Radix
        );
        while numeric
            && let Some(suffix) = rest.get(..2)
            && (suffix.eq_ignore_ascii_case("SP") || suffix.eq_ignore_ascii_case("TH"))
        {
            if suffix.eq_ignore_ascii_case("SP") {
                spelled = true;
            } else {
                ordinal = true;
            }
            rest = &rest[2..];
        }
        pieces.push(Piece::Element {
            element,
            case: letter_case(written),
            spelled,
            ordinal,
        });
    }
    Ok(pieces)
}

type Model = Rc<Vec<Piece>>;

thread_local! {
    static MODELS: RefCell<Vec<(String, Model)>> = const { RefCell::new(Vec::new()) };
}

fn model(text: &str) -> Result<Model, DbError> {
    MODELS.with_borrow_mut(|models| {
        if let Some((_, model)) = models.iter().find(|(known, _)| known == text) {
            return Ok(Rc::clone(model));
        }
        let model = Rc::new(parse_model(text)?);
        if models.len() == 8 {
            models.remove(0);
        }
        models.push((text.to_string(), Rc::clone(&model)));
        Ok(model)
    })
}

/// Whether `text` is a usable datetime model, for settings that store one.
pub fn check_model(text: &str) -> Result<(), DbError> {
    parse_model(text).map(|_| ())
}

const UNITS: [&str; 20] = [
    "zero",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "ten",
    "eleven",
    "twelve",
    "thirteen",
    "fourteen",
    "fifteen",
    "sixteen",
    "seventeen",
    "eighteen",
    "nineteen",
];
const TENS: [&str; 10] = [
    "", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
];

fn spell(value: i64) -> String {
    let value = value.unsigned_abs() as usize;
    let join = |head: String, tail: usize, separator: &str| {
        if tail == 0 {
            head
        } else {
            format!("{head}{separator}{}", spell(tail as i64))
        }
    };
    match value {
        0..=19 => UNITS[value].into(),
        20..=99 => join(TENS[value / 10].into(), value % 10, "-"),
        100..=999 => join(format!("{} hundred", UNITS[value / 100]), value % 100, " "),
        1_000..=999_999 => join(
            format!("{} thousand", spell((value / 1000) as i64)),
            value % 1000,
            " ",
        ),
        _ => join(
            format!("{} million", spell((value / 1_000_000) as i64)),
            value % 1_000_000,
            " ",
        ),
    }
}

fn spell_ordinal(value: i64) -> String {
    let words = spell(value);
    let at = words.rfind([' ', '-']).map_or(0, |at| at + 1);
    let (head, last) = words.split_at(at);
    let last = match last {
        "one" => "first".into(),
        "two" => "second".into(),
        "three" => "third".into(),
        "five" => "fifth".into(),
        "eight" => "eighth".into(),
        "nine" => "ninth".into(),
        "twelve" => "twelfth".into(),
        other => match other.strip_suffix('y') {
            Some(stem) => format!("{stem}ieth"),
            None => format!("{other}th"),
        },
    };
    format!("{head}{last}")
}

fn ordinal_suffix(value: i64) -> &'static str {
    match (value % 10, value % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    }
}

fn widest(names: &[&str]) -> usize {
    names
        .iter()
        .map(|name| name.chars().count())
        .max()
        .unwrap_or(0)
}

const ROMAN: [&str; 12] = [
    "I", "II", "III", "IV", "V", "VI", "VII", "VIII", "IX", "X", "XI", "XII",
];

/// The zone a value is shown in.
#[derive(Debug, Clone, Copy)]
pub(super) struct Zone {
    pub offset_minutes: i16,
}

impl Zone {
    fn hours(self) -> String {
        let sign = if self.offset_minutes < 0 { '-' } else { '+' };
        format!("{sign}{:02}", self.offset_minutes.unsigned_abs() / 60)
    }

    fn minutes(self) -> i64 {
        i64::from(self.offset_minutes.unsigned_abs() % 60)
    }
}

/// What a formatted value is, which decides the elements it has.
#[derive(Debug, Clone, Copy)]
pub(super) enum Shown {
    Date,
    /// With the fraction digits a bare `FF` stands for.
    Timestamp(u8),
    Zoned(Zone, u8),
}

struct Formatter<'a> {
    dt: NaiveDateTime,
    shown: Shown,
    nls: &'a Nls,
    fill: bool,
    out: String,
}

impl Formatter<'_> {
    fn run(&mut self, pieces: &[Piece]) -> Result<(), DbError> {
        for piece in pieces {
            match piece {
                Piece::Text { text, .. } => self.out.push_str(text),
                Piece::Element {
                    element,
                    case,
                    spelled,
                    ordinal,
                } => self.element(*element, *case, *spelled, *ordinal)?,
            }
        }
        Ok(())
    }

    fn name(&mut self, name: &str, width: usize, case: LetterCase) {
        let name = apply_case(name, case);
        self.out.push_str(&name);
        if !self.fill {
            let missing = width.saturating_sub(name.chars().count());
            self.out.extend(std::iter::repeat_n(' ', missing));
        }
    }

    fn element(
        &mut self,
        element: Element,
        case: LetterCase,
        spelled: bool,
        ordinal: bool,
    ) -> Result<(), DbError> {
        let dt = self.dt;
        let language = self.nls.language;
        let territory = self.nls.territory;
        let unknown = || fault(DatetimeFault::Model);
        // Year zero is 1 BC.
        let common_era = dt.year() > 0;
        let year = i64::from(if common_era { dt.year() } else { 1 - dt.year() });
        let signed = |text: String| {
            if common_era {
                format!(" {text}")
            } else {
                format!("-{text}")
            }
        };
        let iso = dt.iso_week();
        let weekday = dt.weekday().num_days_from_monday() as usize;
        let (value, width) = match element {
            Element::Fill => {
                self.fill = !self.fill;
                return Ok(());
            }
            Element::Exact => return Ok(()),
            Element::Radix => {
                self.out.push(self.nls.decimal);
                return Ok(());
            }
            Element::LongDate => return self.run(&model(territory.long_date)?),
            Element::ShortDate => return self.run(&model(territory.short_date)?),
            Element::ShortTime => {
                // The abbreviated models carry their own fill mode.
                let fill = std::mem::replace(&mut self.fill, false);
                self.run(&model(territory.short_time)?)?;
                self.fill = fill;
                return Ok(());
            }
            Element::MonthName => {
                self.name(
                    language.months[dt.month0() as usize],
                    widest(&language.months),
                    case,
                );
                return Ok(());
            }
            Element::MonthShort => {
                self.name(
                    language.month_abbreviations[dt.month0() as usize],
                    widest(&language.month_abbreviations),
                    case,
                );
                return Ok(());
            }
            Element::DayName => {
                self.name(language.days[weekday], widest(&language.days), case);
                return Ok(());
            }
            Element::DayShort => {
                self.name(
                    language.day_abbreviations[weekday],
                    widest(&language.day_abbreviations),
                    case,
                );
                return Ok(());
            }
            Element::RomanMonth => {
                self.name(ROMAN[dt.month0() as usize], 4, case);
                return Ok(());
            }
            Element::YearWords { signed: sign } => {
                let words = match (year / 100, year % 100) {
                    (0, low) => spell(low),
                    (high, 0) if high % 10 == 0 => format!("{} thousand", spell(high / 10)),
                    (high, 0) => format!("{} hundred", spell(high)),
                    (high, low) => format!("{} {}", spell(high), spell(low)),
                };
                let words = apply_case(&words, case);
                self.out.push_str(&if sign { signed(words) } else { words });
                return Ok(());
            }
            Element::Era { periods } => {
                let era = language.eras[usize::from(periods) * 2 + usize::from(common_era)];
                self.out.push_str(&apply_case(era, case));
                return Ok(());
            }
            Element::Meridian { periods } => {
                let name = language.meridians[usize::from(dt.hour() >= 12)];
                let name = if periods && name.len() == 2 {
                    format!("{}.{}.", &name[..1], &name[1..])
                } else {
                    name.to_string()
                };
                self.out.push_str(&apply_case(&name, case));
                return Ok(());
            }
            Element::Fraction(digits) => {
                let declared = match self.shown {
                    Shown::Date => return Err(unknown()),
                    Shown::Timestamp(declared) | Shown::Zoned(_, declared) => declared,
                };
                let digits = usize::from(if digits == 0 { declared } else { digits });
                let full = format!("{:06}000", dt.nanosecond() / 1000);
                self.out.push_str(&full[..digits]);
                return Ok(());
            }
            Element::ZoneHour | Element::ZoneMinute | Element::ZoneRegion | Element::ZoneName => {
                let Shown::Zoned(zone, _) = self.shown else {
                    return Err(unknown());
                };
                match element {
                    Element::ZoneHour => self.out.push_str(&zone.hours()),
                    Element::ZoneMinute => self.out.push_str(&format!("{:02}", zone.minutes())),
                    Element::ZoneRegion => {
                        let text = format!("{}:{:02}", zone.hours(), zone.minutes());
                        self.out.push_str(&text);
                    }
                    // Only a region has an abbreviation, and values keep their
                    // offset alone.
                    _ => {}
                }
                return Ok(());
            }
            Element::SignedYear => {
                let digits = if self.fill {
                    year.to_string()
                } else {
                    format!("{year:04}")
                };
                let text = if self.fill && common_era {
                    digits
                } else {
                    signed(digits)
                };
                self.out.push_str(&text);
                return Ok(());
            }
            Element::CommaYear => {
                self.out
                    .push_str(&format!("{},{:03}", year / 1000, year % 1000));
                return Ok(());
            }
            Element::Century { signed: sign } => {
                let century = (year + 99) / 100;
                if sign {
                    let text = signed(format!("{century:02}"));
                    self.out.push_str(&text);
                    return Ok(());
                }
                (century, 2)
            }
            Element::Year(digits) | Element::RoundYear(digits) => {
                (year % 10_i64.pow(u32::from(digits)), usize::from(digits))
            }
            Element::IsoYear(digits) => (
                i64::from(iso.year()) % 10_i64.pow(u32::from(digits)),
                usize::from(digits),
            ),
            Element::Quarter => (i64::from(dt.month0() / 3 + 1), 1),
            Element::Month => (i64::from(dt.month()), 2),
            Element::Week => (i64::from(dt.ordinal0() / 7 + 1), 2),
            Element::IsoWeek => (i64::from(iso.week()), 2),
            Element::MonthWeek => (i64::from(dt.day0() / 7 + 1), 1),
            Element::DayOfYear => (i64::from(dt.ordinal()), 3),
            Element::Day => (i64::from(dt.day()), 2),
            Element::DayOfWeek => (
                i64::from(if territory.week_starts_monday {
                    dt.weekday().number_from_monday()
                } else {
                    dt.weekday().number_from_sunday()
                }),
                1,
            ),
            Element::Julian => (i64::from(dt.num_days_from_ce()) + 1_721_425, 7),
            Element::Hour12 => (i64::from((dt.hour() + 11) % 12 + 1), 2),
            Element::Hour24 => (i64::from(dt.hour()), 2),
            Element::Minute => (i64::from(dt.minute()), 2),
            Element::Second => (i64::from(dt.second()), 2),
            Element::SecondOfDay => (i64::from(dt.num_seconds_from_midnight()), 5),
        };
        let text = match (spelled, ordinal) {
            (true, true) => apply_case(&spell_ordinal(value), case),
            (true, false) => apply_case(&spell(value), case),
            (false, ordinal) => {
                let mut text = if self.fill {
                    value.to_string()
                } else {
                    format!("{value:0width$}")
                };
                if ordinal {
                    let suffix = ordinal_suffix(value);
                    if case == LetterCase::Upper {
                        text.push_str(&suffix.to_uppercase());
                    } else {
                        text.push_str(suffix);
                    }
                }
                text
            }
        };
        self.out.push_str(&text);
        Ok(())
    }
}

/// `TO_CHAR` of a datetime given as its wall-clock reading.
pub(super) fn format(local: i64, shown: Shown, text: &str, nls: &Nls) -> Result<String, DbError> {
    let mut formatter = Formatter {
        dt: civil(local)?,
        shown,
        nls,
        fill: false,
        out: String::new(),
    };
    formatter.run(&model(text)?)?;
    Ok(formatter.out)
}

/// What a conversion from text produces, which decides the elements it takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Target {
    Date,
    Timestamp,
    Zoned,
}

/// A converted text: its wall-clock reading and the offset it named.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Reading {
    pub local: i64,
    pub offset_minutes: Option<i16>,
}

#[derive(Default)]
struct Fields {
    year: Option<i64>,
    before_era: bool,
    month: Option<u32>,
    day: Option<u32>,
    day_of_year: Option<u32>,
    julian: Option<i64>,
    weekday: Option<u32>,
    hour: Option<u32>,
    hour12: Option<u32>,
    afternoon: Option<bool>,
    minute: u32,
    second: u32,
    second_of_day: Option<u32>,
    fraction: i64,
    zone_hour: Option<i16>,
    zone_negative: bool,
    zone_minute: i16,
    region: Option<String>,
}

struct Reader<'a> {
    text: &'a str,
    exact: bool,
    /// Punctuation of the model was absent from the text just before here.
    separator_skipped: bool,
    /// The year of the current date, for elements that complete a year.
    current_year: i64,
}

impl<'a> Reader<'a> {
    /// Up to `width` digits. Fewer are accepted where something else follows.
    fn digits(&mut self, width: usize) -> Result<&'a str, DbError> {
        let count = self
            .text
            .bytes()
            .take(width)
            .take_while(u8::is_ascii_digit)
            .count();
        if count == 0 {
            return Err(fault(DatetimeFault::NonNumeric));
        }
        if self.exact && count < width {
            return Err(fault(DatetimeFault::NumericLength));
        }
        if self.separator_skipped && count < width {
            return Err(fault(DatetimeFault::Literal));
        }
        let (digits, rest) = self.text.split_at(count);
        self.text = rest;
        Ok(digits)
    }

    fn number(&mut self, width: usize) -> Result<u32, DbError> {
        Ok(self.digits(width)?.parse().unwrap_or(0))
    }

    /// The position of the name the text starts with.
    fn named(&mut self, full: &[&str], short: &[&str]) -> Option<usize> {
        let upper = self.text.to_uppercase();
        for names in [full, short] {
            for (at, name) in names.iter().enumerate() {
                let name = name.to_uppercase();
                if upper.starts_with(&name) {
                    let length: usize = self
                        .text
                        .chars()
                        .take(name.chars().count())
                        .map(char::len_utf8)
                        .sum();
                    self.text = &self.text[length..];
                    return Some(at);
                }
            }
        }
        None
    }

    fn eat(&mut self, word: &str) -> bool {
        let found = self
            .text
            .get(..word.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(word));
        if found {
            self.text = &self.text[word.len()..];
        }
        found
    }

    fn literal(&mut self, text: &str, quoted: bool) -> Result<(), DbError> {
        for wanted in text.chars() {
            let Some(found) = self.text.chars().next() else {
                return Ok(());
            };
            if quoted || self.exact {
                if found != wanted {
                    return Err(fault(DatetimeFault::Literal));
                }
                self.text = &self.text[found.len_utf8()..];
            } else if wanted.is_whitespace() {
                self.text = self.text.trim_start();
            } else if found.is_alphanumeric() {
                // The separators of a model may be left out of the text.
                self.separator_skipped = true;
            } else {
                self.text = &self.text[found.len_utf8()..];
            }
        }
        Ok(())
    }

    /// Complete a year written with fewer than four digits.
    fn year(&mut self, width: u8, rounding: bool) -> Result<i64, DbError> {
        let current = self.current_year;
        let leading = self.text.bytes().take_while(u8::is_ascii_digit).count();
        // Two-digit elements take a whole year where one stands alone.
        let width = if width == 2 && leading == 4 {
            4
        } else {
            usize::from(width)
        };
        let digits = self.digits(width).map_err(|error| match error {
            DbError::Function(FunctionFault::Datetime(DatetimeFault::NonNumeric)) => {
                fault(DatetimeFault::Year)
            }
            other => other,
        })?;
        let value: i64 = digits.parse().unwrap_or(0);
        if rounding && digits.len() <= 2 {
            let century = current / 100 * 100;
            return Ok(match (value < 50, current % 100 < 50) {
                (true, false) => century + 100 + value,
                (false, true) => century - 100 + value,
                _ => century + value,
            });
        }
        if width == 4 {
            return Ok(value);
        }
        let unit = 10_i64.pow(width as u32);
        Ok(current / unit * unit + value)
    }

    fn element(
        &mut self,
        element: Element,
        target: Target,
        nls: &Nls,
        fields: &mut Fields,
    ) -> Result<(), DbError> {
        let check = |holds: bool, problem| if holds { Ok(()) } else { Err(fault(problem)) };
        let language = nls.language;
        if !matches!(element, Element::Radix | Element::Fill | Element::Exact) {
            self.text = self.text.trim_start_matches(' ');
        }
        match element {
            Element::Fill => {}
            Element::Exact => self.exact = true,
            Element::Radix => {
                if let Some(rest) = self.text.strip_prefix([nls.decimal, '.']) {
                    self.text = rest;
                }
            }
            Element::SignedYear => {
                let negative = self.text.starts_with('-');
                self.text = self.text.trim_start_matches(['-', '+']);
                let year = self.year(4, false)?;
                fields.year = Some(if negative { -year } else { year });
            }
            Element::Year(width) => fields.year = Some(self.year(width, false)?),
            Element::RoundYear(width) => fields.year = Some(self.year(width, true)?),
            Element::CommaYear => {
                let high = self.number(1)?;
                self.eat(",");
                let low = self.number(3)?;
                fields.year = Some(i64::from(high * 1000 + low));
            }
            Element::Era { .. } => {
                let era = language
                    .eras
                    .iter()
                    .position(|era| self.eat(era))
                    .ok_or_else(|| fault(DatetimeFault::Era))?;
                fields.before_era = era % 2 == 0;
            }
            Element::Month => {
                let starts_with_digit = self.text.starts_with(|c: char| c.is_ascii_digit());
                let month = if starts_with_digit {
                    self.number(2)?
                } else {
                    self.named(&language.months, &language.month_abbreviations)
                        .ok_or_else(|| fault(DatetimeFault::NonNumeric))? as u32
                        + 1
                };
                check((1..=12).contains(&month), DatetimeFault::Month)?;
                fields.month = Some(month);
            }
            Element::MonthName | Element::MonthShort => {
                let at = self
                    .named(&language.months, &language.month_abbreviations)
                    .ok_or_else(|| fault(DatetimeFault::Month))?;
                fields.month = Some(at as u32 + 1);
            }
            Element::RomanMonth => {
                let length = self
                    .text
                    .bytes()
                    .take_while(|b| matches!(b.to_ascii_uppercase(), b'I' | b'V' | b'X'))
                    .count();
                let at = ROMAN
                    .iter()
                    .position(|roman| roman.eq_ignore_ascii_case(&self.text[..length]))
                    .ok_or_else(|| fault(DatetimeFault::Month))?;
                self.text = &self.text[length..];
                fields.month = Some(at as u32 + 1);
            }
            Element::Day => {
                let day = self.number(2)?;
                check((1..=31).contains(&day), DatetimeFault::Day)?;
                fields.day = Some(day);
            }
            Element::DayOfYear => {
                let day = self.number(3)?;
                check((1..=366).contains(&day), DatetimeFault::DayOfYear)?;
                fields.day_of_year = Some(day);
            }
            Element::Julian => {
                let day = i64::from(self.number(7)?);
                check((1..=5_373_484).contains(&day), DatetimeFault::Julian)?;
                fields.julian = Some(day);
            }
            Element::DayName | Element::DayShort => {
                let at = self
                    .named(&language.days, &language.day_abbreviations)
                    .ok_or_else(|| fault(DatetimeFault::DayOfWeek))?;
                fields.weekday = Some(at as u32);
            }
            Element::Hour12 => {
                let hour = self.number(2)?;
                check((1..=12).contains(&hour), DatetimeFault::Hour12)?;
                fields.hour12 = Some(hour);
            }
            Element::Hour24 => {
                let hour = self.number(2)?;
                check(hour < 24, DatetimeFault::Hour24)?;
                fields.hour = Some(hour);
            }
            Element::Minute => {
                fields.minute = self.number(2)?;
                check(fields.minute < 60, DatetimeFault::Minute)?;
            }
            Element::Second => {
                fields.second = self.number(2)?;
                check(fields.second < 60, DatetimeFault::Second)?;
            }
            Element::SecondOfDay => {
                let second = self.number(5)?;
                check(second < 86_400, DatetimeFault::SecondOfDay)?;
                fields.second_of_day = Some(second);
            }
            Element::Meridian { .. } => {
                let before = [language.meridians[0], "A.M."];
                let after = [language.meridians[1], "P.M."];
                let afternoon = if after.iter().any(|word| self.eat(word)) {
                    true
                } else if before.iter().any(|word| self.eat(word)) {
                    false
                } else {
                    return Err(fault(DatetimeFault::Meridian));
                };
                fields.afternoon = Some(afternoon);
            }
            Element::Fraction(digits) => {
                if target == Target::Date {
                    return Err(fault(DatetimeFault::Model));
                }
                let width = if digits == 0 { 9 } else { usize::from(digits) };
                let exact = std::mem::replace(&mut self.exact, false);
                let digits = format!("{:0<6}", self.digits(width)?);
                self.exact = exact;
                fields.fraction = microseconds(&digits)?;
            }
            Element::ZoneHour | Element::ZoneMinute | Element::ZoneRegion | Element::ZoneName
                if target != Target::Zoned =>
            {
                return Err(fault(DatetimeFault::Model));
            }
            Element::ZoneHour => {
                fields.zone_negative = self.text.starts_with('-');
                self.text = self.text.trim_start_matches(['-', '+']);
                let hour = self.number(2)?;
                check(hour <= 15, DatetimeFault::ZoneHour)?;
                fields.zone_hour = Some(hour as i16);
            }
            Element::ZoneMinute => {
                let minute = self.number(2)?;
                check(minute < 60, DatetimeFault::ZoneMinute)?;
                fields.zone_minute = minute as i16;
            }
            Element::ZoneRegion => {
                let end = self.text.find(' ').unwrap_or(self.text.len());
                fields.region = Some(self.text[..end].to_string());
                self.text = &self.text[end..];
            }
            Element::ZoneName => {
                let end = self
                    .text
                    .find(|c: char| !c.is_ascii_alphabetic())
                    .unwrap_or(self.text.len());
                self.text = &self.text[end..];
            }
            Element::LongDate | Element::ShortDate | Element::ShortTime => {
                let territory = nls.territory;
                let nested = match element {
                    Element::LongDate => territory.long_date,
                    Element::ShortDate => territory.short_date,
                    _ => territory.short_time,
                };
                for piece in model(nested)?.iter() {
                    match piece {
                        Piece::Text { text, quoted } => self.literal(text, *quoted)?,
                        Piece::Element { element, .. } => {
                            self.element(*element, target, nls, fields)?;
                        }
                    }
                }
            }
            Element::IsoYear(_)
            | Element::YearWords { .. }
            | Element::Century { .. }
            | Element::Quarter
            | Element::Week
            | Element::IsoWeek
            | Element::MonthWeek
            | Element::DayOfWeek => return Err(fault(DatetimeFault::OutputOnly)),
        }
        self.separator_skipped = false;
        Ok(())
    }
}

/// The fraction digits of a second as microseconds, which is what values
/// carry. Digits beyond them are refused rather than dropped.
fn microseconds(digits: &str) -> Result<i64, DbError> {
    let (kept, beyond) = digits.split_at(6);
    if beyond.bytes().any(|digit| digit != b'0') {
        return Err(DbError::Unsupported(
            "fractions of a second finer than a microsecond".into(),
        ));
    }
    Ok(kept.parse().unwrap_or(0))
}

/// A `DATE 'yyyy-mm-dd'` or `TIMESTAMP 'yyyy-mm-dd hh:mi:ss.ff zone'` literal.
/// Unlike `TO_DATE` it takes no abbreviation.
pub fn datetime_literal(text: &str, timestamp: bool) -> Result<Value, DbError> {
    let literal = |error: DbError| match error {
        DbError::Function(FunctionFault::Datetime(
            DatetimeFault::TooShort | DatetimeFault::TextLeft,
        )) => fault(DatetimeFault::Literal),
        DbError::Function(FunctionFault::Datetime(DatetimeFault::DayOfMonth)) => {
            fault(DatetimeFault::Day)
        }
        other => other,
    };
    let nls = Nls::default();
    let text = text.trim();
    let read = |text: &str, model: &str, target| parse(text, model, target, &nls, 0);
    if !timestamp {
        return read(text, "SYYYY-MM-DD", Target::Date)
            .map(|read| Value::Timestamp(read.local))
            .map_err(literal);
    }
    // The zone follows the seconds: after a blank, or as a sign.
    let time = text.find([' ', 'T']).map_or(text.len(), |at| at + 1);
    let zone = text[time..]
        .find([' ', '+', '-'])
        .map(|at| (text[..time + at].trim_end(), text[time + at..].trim()));
    let (clock, zone) = zone.unwrap_or((text, ""));
    if clock.matches(':').count() != 2 {
        // The parts that are there are still checked first.
        read(clock, "SYYYY-MM-DD HH24:MI:SS.FF", Target::Timestamp).map_err(literal)?;
        return Err(fault(DatetimeFault::Literal));
    }
    let local = read(clock, "SYYYY-MM-DD HH24:MI:SS.FF", Target::Timestamp)
        .map_err(literal)?
        .local;
    if zone.is_empty() {
        return Ok(Value::Timestamp(local));
    }
    let offset_minutes = zone_at(zone, local)?;
    Ok(Value::TimestampTz {
        utc_micros: local - i64::from(offset_minutes) * MINUTE,
        offset_minutes,
    })
}

/// What an element says, for the rule that nothing is said twice.
fn subject(element: Element) -> u32 {
    match element {
        Element::SignedYear | Element::Year(_) | Element::RoundYear(_) | Element::CommaYear => 1,
        Element::Month | Element::MonthName | Element::MonthShort | Element::RomanMonth => 2,
        Element::Hour12 | Element::Hour24 => 4,
        Element::DayName | Element::DayShort => 8,
        Element::Day => 16,
        Element::Minute => 32,
        Element::Second => 64,
        Element::SecondOfDay => 128,
        Element::DayOfYear => 256,
        Element::Julian => 512,
        Element::Meridian { .. } => 1024,
        Element::Era { .. } => 2048,
        Element::Fraction(_) => 4096,
        Element::ZoneHour => 8192,
        Element::ZoneMinute => 16384,
        Element::ZoneRegion => 32768,
        _ => 0,
    }
}

fn check_input_model(pieces: &[Piece]) -> Result<(), DbError> {
    let mut seen = 0;
    let mut spellings: Vec<Element> = Vec::new();
    for piece in pieces {
        let Piece::Element { element, .. } = piece else {
            continue;
        };
        let bit = subject(*element);
        if bit != 0 && seen & bit != 0 {
            return Err(fault(match bit {
                _ if spellings.contains(element) => DatetimeFault::ElementTwice,
                1 => DatetimeFault::YearTwice,
                2 => DatetimeFault::MonthTwice,
                4 => DatetimeFault::HourTwice,
                _ => DatetimeFault::ElementTwice,
            }));
        }
        seen |= bit;
        spellings.push(*element);
    }
    if spellings.contains(&Element::Hour24) && seen & 1024 != 0 {
        return Err(fault(DatetimeFault::MeridianWithHour24));
    }
    if spellings.contains(&Element::SignedYear) && seen & 2048 != 0 {
        return Err(fault(DatetimeFault::EraWithSignedYear));
    }
    Ok(())
}

/// Elements the text may end before.
fn may_be_missing(element: Element) -> bool {
    matches!(
        element,
        Element::Hour12
            | Element::Hour24
            | Element::Minute
            | Element::Second
            | Element::SecondOfDay
            | Element::Fraction(_)
            | Element::Meridian { .. }
            | Element::Radix
            | Element::Fill
            | Element::Exact
            | Element::ZoneHour
            | Element::ZoneMinute
            | Element::ZoneRegion
            | Element::ZoneName
    )
}

/// The conversion behind `TO_DATE` and its siblings. `now` completes the
/// fields the model leaves out.
pub(super) fn parse(
    text: &str,
    model_text: &str,
    target: Target,
    nls: &Nls,
    now: i64,
) -> Result<Reading, DbError> {
    let pieces = model(model_text)?;
    check_input_model(&pieces)?;
    let today = civil(now)?;
    let mut fields = Fields::default();
    let mut reader = Reader {
        text: text.trim(),
        exact: false,
        separator_skipped: false,
        current_year: i64::from(today.year()),
    };
    for (at, piece) in pieces.iter().enumerate() {
        if reader.text.is_empty() {
            let needed = pieces[at..].iter().any(
                |piece| matches!(piece, Piece::Element { element, .. } if !may_be_missing(*element)),
            );
            if needed {
                return Err(fault(DatetimeFault::TooShort));
            }
            // What follows still has to be a model for this target.
            for piece in &pieces[at..] {
                if let Piece::Element { element, .. } = piece
                    && (matches!(element, Element::Fraction(_)) && target == Target::Date)
                {
                    return Err(fault(DatetimeFault::Model));
                }
            }
            break;
        }
        match piece {
            Piece::Text { text, quoted } => reader.literal(text, *quoted)?,
            Piece::Element { element, .. } => {
                reader.element(*element, target, nls, &mut fields)?;
            }
        }
    }
    if !reader.text.trim().is_empty() {
        return Err(fault(DatetimeFault::TextLeft));
    }
    let date = resolve_date(&fields, today)?;
    let seconds = match (fields.second_of_day, fields.hour, fields.hour12) {
        (Some(second), ..) => second,
        (None, hour, hour12) => {
            let hour = match (hour, hour12, fields.afternoon) {
                (Some(hour), ..) => hour,
                (None, Some(hour), afternoon) => {
                    hour % 12 + if afternoon == Some(true) { 12 } else { 0 }
                }
                _ => 0,
            };
            hour * 3600 + fields.minute * 60 + fields.second
        }
    };
    let midnight = date
        .and_hms_opt(0, 0, 0)
        .ok_or_else(|| fault(DatetimeFault::Year))?;
    let local = micros(midnight) + i64::from(seconds) * SECOND + fields.fraction;
    let offset_minutes = match (&fields.region, fields.zone_hour) {
        (Some(region), _) => Some(zone_at(region, local)?),
        (None, Some(hour)) => {
            let minutes = hour * 60 + fields.zone_minute;
            Some(if fields.zone_negative {
                -minutes
            } else {
                minutes
            })
        }
        _ => None,
    };
    Ok(Reading {
        local,
        offset_minutes,
    })
}

fn resolve_date(fields: &Fields, today: NaiveDateTime) -> Result<NaiveDate, DbError> {
    if let Some(julian) = fields.julian {
        return NaiveDate::from_num_days_from_ce_opt((julian - 1_721_425) as i32)
            .ok_or_else(|| fault(DatetimeFault::Julian));
    }
    let year = match fields.year {
        Some(0) => return Err(fault(DatetimeFault::Year)),
        Some(year) if year < 0 || fields.before_era => {
            let year = 1 - year.abs();
            if year < -4711 {
                return Err(fault(DatetimeFault::Year));
            }
            year
        }
        Some(year) if year > 9999 => return Err(fault(DatetimeFault::Year)),
        Some(year) => year,
        None => i64::from(today.year()),
    } as i32;
    let date = if let Some(day) = fields.day_of_year {
        NaiveDate::from_yo_opt(year, day).ok_or_else(|| fault(DatetimeFault::DayOfYear))?
    } else {
        let month = fields.month.unwrap_or(today.month());
        NaiveDate::from_ymd_opt(year, month, fields.day.unwrap_or(1))
            .ok_or_else(|| fault(DatetimeFault::DayOfMonth))?
    };
    if let Some(weekday) = fields.weekday
        && date.weekday().num_days_from_monday() != weekday
    {
        return Err(fault(DatetimeFault::WeekdayConflict));
    }
    Ok(date)
}

/// The offset of `zone`, a region or `+hh:mm`, at a wall-clock reading.
pub(super) fn zone_at(zone: &str, local: i64) -> Result<i16, DbError> {
    let zone = zone.trim();
    if zone.eq_ignore_ascii_case("UTC") || zone.eq_ignore_ascii_case("GMT") {
        return Ok(0);
    }
    if zone.starts_with(['+', '-']) || zone.starts_with(|c: char| c.is_ascii_digit()) {
        return match zone_offset(zone) {
            Some(minutes) if minutes.unsigned_abs() <= 15 * 60 => Ok(minutes),
            Some(_) => Err(fault(DatetimeFault::ZoneHour)),
            None => {
                let hours = zone
                    .trim_start_matches(['+', '-'])
                    .split(':')
                    .next()
                    .and_then(|hours| hours.parse::<u32>().ok());
                Err(match hours {
                    Some(hours) if hours > 15 => fault(DatetimeFault::ZoneHour),
                    Some(_) => fault(DatetimeFault::ZoneMinute),
                    None => DbError::Function(FunctionFault::UnknownRegion),
                })
            }
        };
    }
    let region = |utc: i64| region_offset_minutes(zone, utc).ok_or(FunctionFault::UnknownRegion);
    // The offset depends on the instant, which depends on the offset.
    let first = region(local).map_err(DbError::Function)?;
    region(local - i64::from(first) * MINUTE).map_err(DbError::Function)
}

/// The offset of `zone` at an instant.
pub(super) fn zone_at_instant(zone: &str, utc: i64) -> Result<i16, DbError> {
    match region_offset_minutes(zone.trim(), utc) {
        Some(minutes) => Ok(minutes),
        None => zone_at(zone, utc),
    }
}

/// First instant of the unit containing `dt` and of the next one.
fn unit_floor(
    dt: NaiveDateTime,
    unit: &str,
    week_starts_monday: bool,
) -> Option<(NaiveDateTime, NaiveDateTime)> {
    let date = dt.date();
    let midnight = |d: NaiveDate| d.and_hms_opt(0, 0, 0);
    let days_from = |start: NaiveDate, span: u64| {
        Some((
            midnight(start)?,
            midnight(start.checked_add_days(Days::new(span))?)?,
        ))
    };
    let months_from = |year: i32, month: u32, span: u32| {
        let start = NaiveDate::from_ymd_opt(year, month, 1)?;
        Some((
            midnight(start)?,
            midnight(start.checked_add_months(Months::new(span))?)?,
        ))
    };
    let weekly_from = |anchor: NaiveDate| {
        let behind = (date - anchor).num_days().rem_euclid(7) as u64;
        days_from(date.checked_sub_days(Days::new(behind))?, 7)
    };
    let iso_year_start = |year: i32| NaiveDate::from_isoywd_opt(year, 1, chrono::Weekday::Mon);
    match unit {
        "CC" | "SCC" => months_from((date.year() - 1) / 100 * 100 + 1, 1, 1200),
        "SYYYY" | "YYYY" | "YEAR" | "SYEAR" | "YYY" | "YY" | "Y" => months_from(date.year(), 1, 12),
        "IYYY" | "IYY" | "IY" | "I" => {
            let year = date.iso_week().year();
            Some((
                midnight(iso_year_start(year)?)?,
                midnight(iso_year_start(year + 1)?)?,
            ))
        }
        "Q" => months_from(date.year(), (date.month() - 1) / 3 * 3 + 1, 3),
        "MONTH" | "MON" | "MM" | "RM" => months_from(date.year(), date.month(), 1),
        "WW" => weekly_from(NaiveDate::from_ymd_opt(date.year(), 1, 1)?),
        "IW" => weekly_from(NaiveDate::from_isoywd_opt(2000, 1, chrono::Weekday::Mon)?),
        "W" => weekly_from(date.with_day(1)?),
        "DAY" | "DY" | "D" => {
            let first = if week_starts_monday { 3 } else { 2 };
            weekly_from(NaiveDate::from_ymd_opt(2000, 1, first)?)
        }
        "DDD" | "DD" | "J" => days_from(date, 1),
        "HH" | "HH12" | "HH24" => {
            let start = date.and_hms_opt(dt.hour(), 0, 0)?;
            Some((start, start + chrono::Duration::hours(1)))
        }
        "MI" => {
            let start = date.and_hms_opt(dt.hour(), dt.minute(), 0)?;
            Some((start, start + chrono::Duration::minutes(1)))
        }
        _ => None,
    }
}

/// `TRUNC` and `ROUND` of a datetime to a calendar unit.
pub(super) fn to_unit(value: i64, unit: &str, nls: &Nls, round: bool) -> Result<i64, DbError> {
    let unit = unit.to_uppercase();
    let dt = civil(value)?;
    let (floor, next) = unit_floor(dt, &unit, nls.territory.week_starts_monday)
        .ok_or_else(|| fault(DatetimeFault::Model))?;
    // Calendar units round at fixed calendar points.
    let up = round
        && match unit.as_str() {
            "SYYYY" | "YYYY" | "YEAR" | "SYEAR" | "YYY" | "YY" | "Y" => dt.month() >= 7,
            "Q" => (dt.month() - 1) % 3 > 1 || ((dt.month() - 1) % 3 == 1 && dt.day() >= 16),
            "MONTH" | "MON" | "MM" | "RM" => dt.day() >= 16,
            _ => dt - floor >= next - dt,
        };
    Ok(micros(if up { next } else { floor }))
}

pub(super) fn months_between(a: i64, b: i64) -> Result<Value, DbError> {
    let (a, b) = (civil(a)?, civil(b)?);
    let months = i64::from(a.year() - b.year()) * 12 + i64::from(a.month()) - i64::from(b.month());
    let last = |d: NaiveDateTime| d.date().succ_opt().is_none_or(|next| next.day() == 1);
    if a.day() == b.day() || (last(a) && last(b)) {
        return Ok(Value::Int64(months));
    }
    let seconds =
        |d: NaiveDateTime| i64::from(d.day()) * 86_400 + i64::from(d.num_seconds_from_midnight());
    let fraction = Decimal::from(seconds(a) - seconds(b)) / Decimal::from(31 * 86_400);
    Ok(Value::Decimal(Decimal::from(months) + fraction))
}

/// The next `name`d weekday after `from`, keeping the time of day.
pub(super) fn next_day(from: i64, name: &str, nls: &Nls) -> Result<i64, DbError> {
    let dt = civil(from)?;
    let name = name.trim().to_uppercase();
    let position = |names: &[&str]| names.iter().position(|known| name == known.to_uppercase());
    let language = nls.language;
    let target = position(&language.days)
        .or_else(|| position(&language.day_abbreviations))
        .ok_or_else(|| fault(DatetimeFault::DayOfWeek))?;
    Ok(next_weekday(dt, target))
}

/// [`next_day`] by day number in the session's territory.
pub(super) fn next_day_number(from: i64, number: i64, nls: &Nls) -> Result<i64, DbError> {
    let dt = civil(from)?;
    if !(1..=7).contains(&number) {
        return Err(fault(DatetimeFault::DayOfWeek));
    }
    let shift = if nls.territory.week_starts_monday {
        0
    } else {
        6
    };
    Ok(next_weekday(dt, ((number - 1 + shift) % 7) as usize))
}

fn next_weekday(from: NaiveDateTime, target: usize) -> i64 {
    let today = from.weekday().num_days_from_monday() as usize;
    let ahead = (target + 6 - today) % 7 + 1;
    micros(from) + ahead as i64 * DAY
}

/// Offsets in hours of the zones `NEW_TIME` knows.
pub(super) fn new_time_offset(zone: &str) -> Result<i64, DbError> {
    Ok(match zone.trim().to_ascii_uppercase().as_str() {
        "GMT" => 0,
        "NST" => return Ok(-(3 * HOUR + 30 * MINUTE)),
        "ADT" => -3,
        "AST" | "EDT" => -4,
        "EST" | "CDT" => -5,
        "CST" | "MDT" => -6,
        "MST" | "PDT" => -7,
        "PST" | "YDT" => -8,
        "YST" | "HDT" => -9,
        "HST" | "BDT" => -10,
        "BST" => -11,
        _ => return Err(fault(DatetimeFault::NewTimeZone)),
    } * HOUR)
}

/// The text of a day-to-second interval with its declared digits.
pub(super) fn interval_ds_text(value: i64, day_digits: u8, fraction_digits: u8) -> String {
    let sign = if value < 0 { '-' } else { '+' };
    let value = value.unsigned_abs();
    let (day, hour, minute) = (DAY as u64, HOUR as u64, MINUTE as u64);
    let mut out = format!(
        "{sign}{:0width$} {:02}:{:02}:{:02}",
        value / day,
        value % day / hour,
        value % hour / minute,
        value % minute / SECOND as u64,
        width = usize::from(day_digits),
    );
    if fraction_digits > 0 {
        let fraction = format!("{:06}000", value % SECOND as u64);
        out.push('.');
        out.push_str(&fraction[..usize::from(fraction_digits.min(9))]);
    }
    out
}

pub(super) fn interval_ym_text(value: i32, year_digits: u8) -> String {
    let sign = if value < 0 { '-' } else { '+' };
    let months = value.unsigned_abs();
    format!(
        "{sign}{:0width$}-{:02}",
        months / 12,
        months % 12,
        width = usize::from(year_digits)
    )
}

fn invalid_interval() -> DbError {
    fault(DatetimeFault::Interval)
}

/// The fields of an ISO 8601 duration: `P1Y2M3DT4H5M6.7S`.
fn iso_duration(text: &str) -> Option<(i32, i64)> {
    let (negative, body) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let body = body.strip_prefix(['P', 'p'])?;
    let (mut months, mut micros) = (0i32, 0i64);
    let mut in_time = false;
    let mut number = String::new();
    for c in body.chars() {
        match c.to_ascii_uppercase() {
            'T' if number.is_empty() => in_time = true,
            c @ ('0'..='9' | '.') => number.push(c),
            unit => {
                let amount = std::mem::take(&mut number);
                let whole: i64 = if unit == 'S' { 0 } else { amount.parse().ok()? };
                match (unit, in_time) {
                    ('Y', false) => months += i32::try_from(whole).ok()? * 12,
                    ('M', false) => months += i32::try_from(whole).ok()?,
                    ('D', false) => micros += whole * DAY,
                    ('H', true) => micros += whole * HOUR,
                    ('M', true) => micros += whole * MINUTE,
                    ('S', true) => micros += seconds(&amount)?,
                    _ => return None,
                }
            }
        }
    }
    if !number.is_empty() {
        return None;
    }
    let sign = if negative { -1 } else { 1 };
    Some((months * sign, micros * i64::from(sign)))
}

/// Seconds with an optional fraction, in microseconds.
fn seconds(text: &str) -> Option<i64> {
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    if !fraction.bytes().all(|b| b.is_ascii_digit()) || fraction.len() > 9 {
        return None;
    }
    let whole: i64 = if whole.is_empty() && !fraction.is_empty() {
        0
    } else {
        whole.parse().ok()?
    };
    let fraction = microseconds(&format!("{fraction:0<6}")).ok()?;
    Some(whole * SECOND + fraction)
}

/// `TO_DSINTERVAL`.
pub(super) fn to_ds_interval(text: &str) -> Result<i64, DbError> {
    let text = text.trim();
    if text.trim_start_matches('-').starts_with(['P', 'p']) {
        return iso_duration(text)
            .filter(|(months, _)| *months == 0)
            .map(|(_, micros)| micros)
            .ok_or_else(invalid_interval);
    }
    fields_to_interval(text, IntervalField::Day, IntervalField::Second)
}

/// `TO_YMINTERVAL`.
pub(super) fn to_ym_interval(text: &str) -> Result<i32, DbError> {
    let text = text.trim();
    if text.trim_start_matches('-').starts_with(['P', 'p']) {
        return iso_duration(text)
            .map(|(months, _)| months)
            .ok_or_else(invalid_interval);
    }
    year_month(text)
}

fn year_month(text: &str) -> Result<i32, DbError> {
    let (negative, body) = match text.strip_prefix(['-', '+']) {
        Some(rest) => (text.starts_with('-'), rest),
        None => (false, text),
    };
    let (years, months) = body.split_once('-').ok_or_else(invalid_interval)?;
    let years: i32 = years.trim().parse().map_err(|_| invalid_interval())?;
    let months: i32 = months.trim().parse().map_err(|_| invalid_interval())?;
    if !(0..12).contains(&months) {
        return Err(fault(DatetimeFault::Month));
    }
    let total = years
        .checked_mul(12)
        .and_then(|total| total.checked_add(months))
        .ok_or_else(invalid_interval)?;
    Ok(if negative { -total } else { total })
}

/// The fields an `INTERVAL` literal is written with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum IntervalField {
    Year,
    Month,
    Day,
    Hour,
    Minute,
    Second,
}

/// `INTERVAL 'text' first TO last`, as months or microseconds. The caller
/// checks the leading field against its declared digits.
pub fn interval_literal(
    text: &str,
    first: IntervalField,
    last: IntervalField,
) -> Result<Value, DbError> {
    let text = text.trim();
    if first == IntervalField::Year && last == IntervalField::Month {
        return year_month(text).map(Value::IntervalYm);
    }
    if first <= IntervalField::Month {
        let count: i32 = text.parse().map_err(|_| invalid_interval())?;
        let scale = if first == IntervalField::Year { 12 } else { 1 };
        return count
            .checked_mul(scale)
            .map(Value::IntervalYm)
            .ok_or_else(invalid_interval);
    }
    fields_to_interval(text, first, last).map(Value::IntervalDs)
}

fn fields_to_interval(
    text: &str,
    first: IntervalField,
    last: IntervalField,
) -> Result<i64, DbError> {
    let (negative, body) = match text.strip_prefix(['-', '+']) {
        Some(rest) => (text.starts_with('-'), rest.trim_start()),
        None => (false, text),
    };
    let mut parts: Vec<&str> = Vec::new();
    let mut rest = body;
    if first == IntervalField::Day {
        match body.split_once(' ') {
            Some((days, tail)) => {
                parts.push(days);
                rest = tail.trim_start();
            }
            None => {
                parts.push(body);
                rest = "";
            }
        }
    }
    if !rest.is_empty() {
        parts.extend(rest.split(':'));
    }
    let fields = [
        IntervalField::Day,
        IntervalField::Hour,
        IntervalField::Minute,
        IntervalField::Second,
    ];
    let fields: Vec<IntervalField> = fields
        .into_iter()
        .filter(|field| (first..=last).contains(field))
        .collect();
    if parts.len() != fields.len() {
        return Err(invalid_interval());
    }
    let mut total = 0i64;
    for (at, (part, field)) in parts.iter().zip(&fields).enumerate() {
        let part = part.trim();
        let (value, scale, limit, problem) = match field {
            IntervalField::Day => (part.parse().ok(), DAY, i64::MAX, DatetimeFault::Interval),
            IntervalField::Hour => (part.parse().ok(), HOUR, 24, DatetimeFault::Hour24),
            IntervalField::Minute => (part.parse().ok(), MINUTE, 60, DatetimeFault::Minute),
            _ => (seconds(part), 1, 60 * SECOND, DatetimeFault::Second),
        };
        let value: i64 = value.ok_or_else(invalid_interval)?;
        if value < 0 {
            return Err(invalid_interval());
        }
        // Only the leading field may exceed its place.
        if at > 0 && value >= limit {
            return Err(fault(problem));
        }
        total = value
            .checked_mul(scale)
            .and_then(|value| total.checked_add(value))
            .ok_or_else(invalid_interval)?;
    }
    Ok(if negative { -total } else { total })
}

/// `NUMTODSINTERVAL` and `NUMTOYMINTERVAL`.
pub(super) fn number_to_interval(
    amount: &Value,
    unit: &str,
    day_second: bool,
) -> Result<Value, DbError> {
    let scale: i64 = match (day_second, unit.trim().to_ascii_uppercase().as_str()) {
        (true, "DAY") => DAY,
        (true, "HOUR") => HOUR,
        (true, "MINUTE") => MINUTE,
        (true, "SECOND") => SECOND,
        (false, "YEAR") => 12,
        (false, "MONTH") => 1,
        _ => return Err(DbError::Function(FunctionFault::IllegalArgument)),
    };
    let out_of_range = || DbError::OutOfRange {
        domain: trixdb_core::RangeDomain::IntervalLeading { precision: None },
        column: None,
    };
    let amount = match numeric_binary(amount, &Value::Int64(scale), NumericOp::Mul)? {
        Value::Int64(v) => v,
        Value::Decimal(v) => v
            .round_dp_with_strategy(0, RoundingStrategy::MidpointAwayFromZero)
            .to_i64()
            .ok_or_else(out_of_range)?,
        Value::Float64(v) if v.abs() < 9.2e18 => v.round() as i64,
        _ => return Err(out_of_range()),
    };
    if day_second {
        Ok(Value::IntervalDs(amount))
    } else {
        i32::try_from(amount)
            .map(Value::IntervalYm)
            .map_err(|_| out_of_range())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_790_000_000_000_000;

    fn shown(text: &str, model: &str) -> String {
        let nls = Nls::default();
        let read = parse(
            text,
            "YYYY-MM-DD HH24:MI:SS.FF",
            Target::Timestamp,
            &nls,
            NOW,
        )
        .unwrap();
        format(read.local, Shown::Timestamp(9), model, &nls).unwrap()
    }

    fn read(text: &str, model: &str) -> Result<String, DbError> {
        let nls = Nls::default();
        let read = parse(text, model, Target::Date, &nls, NOW)?;
        format(read.local, Shown::Date, "SYYYY-MM-DD HH24:MI:SS", &nls)
    }

    // Expectations from Oracle 23 Free.
    #[test]
    fn models_format_as_the_reference_does() {
        for (model, expected) in [
            ("Day, DD Month YYYY", "Thursday , 29 February  2024"),
            ("FMDDth \"of\" Month, YYYY", "29TH of February, 2024"),
            (
                "DDTH DdTh ddSP DDSPTH DdSpTh",
                "29TH 29th twenty-nine TWENTY-NINTH Twenty-Ninth",
            ),
            ("YEAR", "TWENTY TWENTY-FOUR"),
            ("Y,YYY RM rm FMRM CC SCC", "2,024 II   ii   II 21  21"),
            (
                "J D DDD W WW IW Q I IY IYY IYYY",
                "2460370 5 060 5 09 09 1 4 24 024 2024",
            ),
            ("DL", "Thursday, February 29, 2024"),
            ("DS", "2/29/2024"),
            ("HH:MI:SS.FF3 AM SSSSS", "01:14:15.123 PM 47655"),
        ] {
            assert_eq!(shown("2024-02-29 13:14:15.123456", model), expected);
        }
    }

    #[test]
    fn text_converts_or_fails_as_the_reference_does() {
        let ok = |text, model, expected: &str| {
            assert_eq!(read(text, model).unwrap().trim_start(), expected, "{text}");
        };
        ok("20240201", "YYYY-MM-DD", "2024-02-01 00:00:00");
        ok(
            "2024-01-01 10",
            "YYYY-MM-DD HH24:MI:SS",
            "2024-01-01 10:00:00",
        );
        ok("95-2-1", "RR-MM-DD", "1995-02-01 00:00:00");
        ok("95-2-1", "YY-MM-DD", "2095-02-01 00:00:00");
        ok("2024-Feb-01", "YYYY-MM-DD", "2024-02-01 00:00:00");
        ok("XII-2024", "RM-YYYY", "2024-12-01 00:00:00");
        for (text, model, problem) in [
            ("2024-02-30", "YYYY-MM-DD", DatetimeFault::DayOfMonth),
            ("2024-13-30", "YYYY-MM-DD", DatetimeFault::Month),
            ("2024-01-32", "YYYY-MM-DD", DatetimeFault::Day),
            ("2024-01", "YYYY-MM-DD", DatetimeFault::TooShort),
            ("2024-01-01x", "YYYY-MM-DD", DatetimeFault::TextLeft),
            ("abc", "YYYY-MM-DD", DatetimeFault::Year),
            ("2024-ab-01", "YYYY-MM-DD", DatetimeFault::NonNumeric),
            ("10000-12-31", "YYYY-MM-DD", DatetimeFault::Literal),
            ("2024-02-29", "YYYY-MM-DD YYYY", DatetimeFault::ElementTwice),
            ("2024 1", "YYYY Q", DatetimeFault::OutputOnly),
            ("2024-2-29", "FXYYYY-MM-DD", DatetimeFault::NumericLength),
        ] {
            match read(text, model) {
                Err(DbError::Function(FunctionFault::Datetime(found))) => {
                    assert_eq!(found, problem, "{text}");
                }
                other => panic!("{text}: {other:?}"),
            }
        }
    }
}
