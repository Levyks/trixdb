//! The one place typed cells become human-readable text, and where legacy
//! corpus goldens (which are text) are matched against typed rows.
//!
//! Rendering is lossy by design (it trims decimal scale, hides midnight times
//! and prints NULL as `NULL`). Nothing is compared through it except an
//! authored golden, via [`legacy_row_matches`], whose rules are explicit.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use crate::observe::{Cell, Dialect, Family, IntervalParts, hex};

/// Canonical decimal text: no trailing fraction zeros, a leading zero.
pub fn number(text: &str) -> String {
    let mut s = text.to_string();
    if s.contains('.') && !s.contains(['e', 'E']) {
        s.truncate(s.trim_end_matches('0').trim_end_matches('.').len());
    }
    if s.starts_with('.') {
        s.insert(0, '0');
    } else if s.starts_with("-.") {
        s.insert(1, '0');
    }
    if s.is_empty() || s == "-0" {
        s = "0".into();
    }
    s
}

pub fn datetime(y: i32, mo: u8, d: u8, h: u8, mi: u8, s: u8, micros: u32) -> String {
    let mut out = format!("{y:04}-{mo:02}-{d:02}");
    if h != 0 || mi != 0 || s != 0 || micros != 0 {
        out.push_str(&format!(" {h:02}:{mi:02}:{s:02}"));
        if micros != 0 {
            out.push_str(format!(".{micros:06}").trim_end_matches('0'));
        }
    }
    out
}

pub fn time_text(micros: i64) -> String {
    let sign = if micros < 0 { "-" } else { "" };
    let micros = micros.unsigned_abs();
    let (s, f) = (micros / 1_000_000, micros % 1_000_000);
    let text = format!("{sign}{:02}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60);
    if f == 0 {
        text
    } else {
        format!("{text}.{f:06}").trim_end_matches('0').to_string()
    }
}

pub fn interval_ds(micros: i64) -> String {
    let text = trixdb_core::datetime::interval_ds_to_string(micros);
    match text.split_once('.') {
        Some((head, fraction)) => format!("{head}.{fraction:0<6}"),
        None => format!("{text}.000000"),
    }
}

/// Render one cell the way legacy goldens write it.
pub fn render_cell(cell: &Cell, family: Family, dialect: Dialect) -> String {
    let mysql = dialect.is_mysql();
    match cell {
        Cell::Null => "NULL".into(),
        Cell::Text(s) => s.clone(),
        Cell::Bytes(b) => format!("0x{}", hex(b)),
        Cell::Exact(d) => number(&d.plain()),
        Cell::Float(f) => number(&f.shortest()),
        Cell::Date(d) => {
            if mysql && family == Family::Date {
                format!("{:04}-{:02}-{:02}", d.year, d.month, d.day)
            } else {
                let text = datetime(d.year, d.month, d.day, d.hour, d.minute, d.second, 0);
                if mysql && !text.contains(' ') {
                    format!("{text} 00:00:00")
                } else {
                    text
                }
            }
        }
        Cell::Timestamp(t) => {
            let d = t.date;
            let mut text = datetime(
                d.year,
                d.month,
                d.day,
                d.hour,
                d.minute,
                d.second,
                t.nanos / 1000,
            );
            if mysql && !text.contains(' ') {
                text.push_str(" 00:00:00");
            }
            if let Some(o) = t.offset_minutes.filter(|o| *o != 0) {
                text.push_str(&format!(
                    " {}{:02}:{:02}",
                    if o < 0 { '-' } else { '+' },
                    o.abs() / 60,
                    o.abs() % 60
                ));
            }
            text
        }
        Cell::Time { nanos } => time_text((*nanos / 1000) as i64),
        Cell::Interval(IntervalParts::YearMonth { months }) => {
            trixdb_core::datetime::interval_ym_to_string(*months as i32)
        }
        Cell::Interval(IntervalParts::DaySecond { nanos }) => interval_ds((*nanos / 1000) as i64),
        Cell::Bool(b) => {
            if mysql {
                i32::from(*b).to_string()
            } else {
                b.to_string()
            }
        }
        Cell::ClockChecked(_) => "<clock>".into(),
    }
}

pub fn render_row(row: &[Cell], families: &[Family], dialect: Dialect) -> String {
    row.iter()
        .enumerate()
        .map(|(i, c)| {
            render_cell(
                c,
                families.get(i).copied().unwrap_or(Family::Other),
                dialect,
            )
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

/// Legacy-text judgement of one typed row against one golden line. Explicit
/// rules, because a golden is text:
/// * cells are matched left to right against the golden with the renderer's
///   text for that cell, so `|` inside a value is not a delimiter;
/// * the golden token `NULL` matches only a real NULL, never the text 'NULL';
/// * numbers match by value with scale trimmed (the renderer's rule), bytes by
///   `0x` hex, datetimes by the renderer's text. Every other typed difference
///   (float vs decimal, date vs timestamp) is invisible to a legacy golden,
///   which is why such cases need a typed reference observation as well.
pub fn legacy_row_matches(
    row: &[Cell],
    families: &[Family],
    dialect: Dialect,
    golden: &str,
) -> bool {
    let mut rest = golden;
    for (i, cell) in row.iter().enumerate() {
        let text = render_cell(
            cell,
            families.get(i).copied().unwrap_or(Family::Other),
            dialect,
        );
        let Some(after) = rest.strip_prefix(text.as_str()) else {
            return false;
        };
        if text == "NULL" && !matches!(cell, Cell::Null) {
            return false;
        }
        rest = if i + 1 == row.len() {
            after
        } else {
            match after.strip_prefix(" | ") {
                Some(r) => r,
                None => return false,
            }
        };
    }
    rest.is_empty()
}

// ---------------------------------------------------------------------------
// Calendar helpers shared by producers
// ---------------------------------------------------------------------------

pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = i64::from((m + 9) % 12);
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::observe::Decimal;

    #[test]
    fn golden_null_is_only_null_and_delimiters_in_data_are_data() {
        let f = [Family::Char];
        assert!(legacy_row_matches(
            &[Cell::Null],
            &f,
            Dialect::Oracle,
            "NULL"
        ));
        assert!(!legacy_row_matches(
            &[Cell::Text("NULL".into())],
            &f,
            Dialect::Oracle,
            "NULL"
        ));
        let two = [Cell::Text("a | b".into()), Cell::Text("c".into())];
        let f2 = [Family::Char, Family::Char];
        assert!(legacy_row_matches(&two, &f2, Dialect::Oracle, "a | b | c"));
        assert!(!legacy_row_matches(&two, &f2, Dialect::Oracle, "a | b"));
    }

    #[test]
    fn legacy_numbers_trim_scale_explicitly() {
        let c = [Cell::Exact(Decimal::parse("1.50").unwrap())];
        assert!(legacy_row_matches(
            &c,
            &[Family::Number],
            Dialect::Oracle,
            "1.5"
        ));
    }
}
