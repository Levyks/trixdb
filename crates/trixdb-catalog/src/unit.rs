//! What a stored unit records besides its text: when it was written, the order
//! of triggers and the schedule of events.

use serde::{Deserialize, Serialize};

/// The facts about a unit its text does not hold.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitAttributes {
    /// Microseconds since the epoch, UTC; zero when unknown.
    pub created: i64,
    pub altered: i64,
    /// The place among the triggers of one table, event and timing, from one.
    pub action_order: u32,
    /// The table a trigger belongs to, kept here because `RENAME TABLE` moves
    /// it without touching the trigger's text.
    pub table: Option<(String, String)>,
    pub event: Option<Box<EventSchedule>>,
    /// A trigger that does not fire.
    pub disabled: bool,
}

/// When a scheduled event runs. `T` is the form of a point in time: text while
/// a statement is read, microseconds UTC once stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EventTimes<T> {
    At(T),
    Every {
        /// The interval as `SHOW EVENTS` prints it.
        count: String,
        field: IntervalField,
        starts: Option<T>,
        ends: Option<T>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventSchedule {
    pub times: EventTimes<i64>,
    /// `ON COMPLETION PRESERVE`: an event that will not run again stays,
    /// disabled.
    pub preserve: bool,
    pub status: String,
    pub comment: String,
    /// The session time zone the event was created in.
    pub time_zone: String,
    /// The scheduled time of the last run.
    pub last_executed: Option<i64>,
}

impl EventSchedule {
    pub const ENABLED: &'static str = "ENABLED";
    pub const DISABLED: &'static str = "DISABLED";
    pub const REPLICA_SIDE_DISABLED: &'static str = "REPLICA_SIDE_DISABLED";

    /// The first scheduled time after `after`, or `None` when the event will
    /// not run again. `offset` is the zone offset in microseconds calendar
    /// units are counted in.
    pub fn next_after(&self, after: i64, offset: i64) -> Option<i64> {
        match &self.times {
            EventTimes::At(at) => (self.last_executed.is_none()).then_some(*at),
            EventTimes::Every {
                count,
                field,
                starts,
                ends,
            } => {
                let start = starts.unwrap_or(after);
                let due = if start > after {
                    start
                } else {
                    let (months, micros) = field.length(count)?;
                    if months > 0 {
                        let local = start + offset;
                        // No month is longer, so this many steps have passed.
                        let mut steps = (after - start) / (31 * 86_400_000_000) / months;
                        loop {
                            let next = trixdb_core::datetime::shift_months(local, steps * months)
                                .ok()?
                                - offset;
                            if next > after {
                                break next;
                            }
                            steps += 1;
                        }
                    } else if micros > 0 {
                        start + ((after - start) / micros + 1) * micros
                    } else {
                        return None;
                    }
                };
                ends.is_none_or(|ends| due <= ends).then_some(due)
            }
        }
    }
}

macro_rules! fields {
    ($($name:ident = $text:literal),* $(,)?) => {
        /// The units of an event interval.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub enum IntervalField { $($name),* }

        impl IntervalField {
            pub fn name(self) -> &'static str {
                match self { $(Self::$name => $text),* }
            }

            /// The unit an upper-case word names.
            pub fn parse(word: &str) -> Option<Self> {
                match word { $($text => Some(Self::$name),)* _ => None }
            }
        }
    };
}

fields! {
    Year = "YEAR", Quarter = "QUARTER", Month = "MONTH", Week = "WEEK", Day = "DAY",
    Hour = "HOUR", Minute = "MINUTE", Second = "SECOND",
    YearMonth = "YEAR_MONTH", DayHour = "DAY_HOUR", DayMinute = "DAY_MINUTE",
    DaySecond = "DAY_SECOND", HourMinute = "HOUR_MINUTE", HourSecond = "HOUR_SECOND",
    MinuteSecond = "MINUTE_SECOND",
}

impl IntervalField {
    /// Months and microseconds of an interval written as `'1:30'`, `5`, ....
    /// `None` when a part is not a number or the interval is not positive.
    pub fn length(self, count: &str) -> Option<(i64, i64)> {
        const SECOND: i64 = 1_000_000;
        const UNITS: [i64; 4] = [86_400 * SECOND, 3_600 * SECOND, 60 * SECOND, SECOND];
        let count = count.trim_matches('\'').trim();
        // A sign counts at the front only; `1-2` is two parts.
        if count.starts_with('-') {
            return None;
        }
        let parts: Vec<i64> = count
            .split(|c: char| !c.is_ascii_digit())
            .filter(|part| !part.is_empty())
            .map(|part| part.parse().ok())
            .collect::<Option<_>>()?;
        let single = || match parts.as_slice() {
            [count] => Some(*count),
            _ => None,
        };
        // A compound value with fewer parts fills the smallest units.
        let compound = |from: usize, to: usize| {
            let units = &UNITS[from..=to];
            if parts.len() > units.len() {
                return None;
            }
            units[units.len() - parts.len()..]
                .iter()
                .zip(&parts)
                .try_fold(0i64, |sum, (unit, part)| {
                    sum.checked_add(unit.checked_mul(*part)?)
                })
        };
        let (months, micros) = match self {
            Self::Year => (single()?.checked_mul(12)?, 0),
            Self::Quarter => (single()?.checked_mul(3)?, 0),
            Self::Month => (single()?, 0),
            Self::Week => (0, single()?.checked_mul(7 * UNITS[0])?),
            Self::Day => (0, single()?.checked_mul(UNITS[0])?),
            Self::Hour => (0, single()?.checked_mul(UNITS[1])?),
            Self::Minute => (0, single()?.checked_mul(UNITS[2])?),
            Self::Second => (0, single()?.checked_mul(UNITS[3])?),
            Self::YearMonth => match parts.as_slice() {
                [months] => (*months, 0),
                [years, months] => (years.checked_mul(12)?.checked_add(*months)?, 0),
                _ => return None,
            },
            Self::DayHour => (0, compound(0, 1)?),
            Self::DayMinute => (0, compound(0, 2)?),
            Self::DaySecond => (0, compound(0, 3)?),
            Self::HourMinute => (0, compound(1, 2)?),
            Self::HourSecond => (0, compound(1, 3)?),
            Self::MinuteSecond => (0, compound(2, 3)?),
        };
        (months > 0 || micros > 0).then_some((months, micros))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn every(count: &str, field: IntervalField, starts: i64, ends: Option<i64>) -> EventSchedule {
        EventSchedule {
            times: EventTimes::Every {
                count: count.into(),
                field,
                starts: Some(starts),
                ends,
            },
            preserve: false,
            status: EventSchedule::ENABLED.into(),
            comment: String::new(),
            time_zone: "SYSTEM".into(),
            last_executed: None,
        }
    }

    #[test]
    fn a_recurring_event_keeps_the_phase_of_its_start() {
        let hour = 3_600_000_000;
        let event = every("2", IntervalField::Hour, hour, Some(6 * hour));
        assert_eq!(event.next_after(0, 0), Some(hour));
        assert_eq!(event.next_after(hour, 0), Some(3 * hour));
        assert_eq!(event.next_after(4 * hour, 0), Some(5 * hour));
        assert_eq!(event.next_after(5 * hour, 0), None);
    }

    #[test]
    fn compound_intervals_fill_the_smallest_units() {
        let minute = 60_000_000;
        assert_eq!(
            IntervalField::HourMinute.length("'1:30'"),
            Some((0, 90 * minute))
        );
        assert_eq!(
            IntervalField::HourMinute.length("30"),
            Some((0, 30 * minute))
        );
        assert_eq!(IntervalField::YearMonth.length("'1-2'"), Some((14, 0)));
        assert_eq!(IntervalField::Day.length("0"), None);
        assert_eq!(IntervalField::Day.length("-1"), None);
    }
}
