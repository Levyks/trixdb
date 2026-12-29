//! Typed observations. Every producer (embedded engine, TNS client, JDBC
//! bridge, MySQL client) builds [`Cell`]s from the value its driver handed
//! over; nothing here is parsed back from a rendered string except where the
//! driver's own wire form is text (DECIMAL, JDBC payload tags).
//!
//! Human-readable text (corpus goldens, mismatch logs) lives in `render.rs`.

#[allow(unused_imports)]
use std::collections::BTreeMap;
use std::fmt;

/// The SQL dialect a run compares. Carried by [`Profile`]; there is no
/// process-global dialect state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Dialect {
    Oracle,
    Mysql,
}

impl Dialect {
    pub fn is_mysql(self) -> bool {
        self == Dialect::Mysql
    }
}

// ---------------------------------------------------------------------------
// Cells
// ---------------------------------------------------------------------------

/// Exact decimal: `(-1)^negative * digits * 10^-scale`. Normalized so digits
/// has no leading zeros and zero is never negative. The scale is kept: 1.50
/// and 1.5 are different observations unless a named conversion says
/// otherwise.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Decimal {
    pub negative: bool,
    pub digits: String,
    pub scale: i32,
}

impl Decimal {
    pub fn new(negative: bool, digits: &str, scale: i32) -> Self {
        let trimmed = digits.trim_start_matches('0');
        let digits = if trimmed.is_empty() { "0" } else { trimmed };
        Self {
            negative: negative && digits != "0",
            digits: digits.to_string(),
            scale,
        }
    }

    pub fn from_i64(v: i64) -> Self {
        Self::new(v < 0, &v.unsigned_abs().to_string(), 0)
    }

    /// Parse the textual wire form of a decimal: `[+-]digits[.digits][e[+-]n]`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let bad = || format!("not a decimal: {text:?}");
        let t = text.trim();
        let (negative, rest) = match t.strip_prefix('-') {
            Some(r) => (true, r),
            None => (false, t.strip_prefix('+').unwrap_or(t)),
        };
        let (mantissa, exp) = match rest.find(['e', 'E']) {
            Some(i) => (&rest[..i], rest[i + 1..].parse::<i32>().map_err(|_| bad())?),
            None => (rest, 0),
        };
        let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        if (int.is_empty() && frac.is_empty())
            || !int.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit())
        {
            return Err(bad());
        }
        Ok(Self::new(
            negative,
            &format!("{int}{frac}"),
            frac.len() as i32 - exp,
        ))
    }

    /// The same value with trailing fraction zeros removed (scale >= 0 only
    /// shrinks toward 0; negative scales are expanded to scale 0).
    pub fn minimal(&self) -> Self {
        let mut digits = self.digits.clone();
        let mut scale = self.scale;
        if digits == "0" {
            return Self::new(false, "0", 0);
        }
        while scale > 0 && digits.ends_with('0') {
            digits.pop();
            scale -= 1;
        }
        while scale < 0 {
            digits.push('0');
            scale += 1;
        }
        Self::new(self.negative, &digits, scale)
    }

    /// Plain positional text (never an exponent), scale preserved.
    pub fn plain(&self) -> String {
        let sign = if self.negative { "-" } else { "" };
        if self.scale <= 0 {
            let zeros = "0".repeat(self.scale.unsigned_abs() as usize);
            return format!("{sign}{}{zeros}", self.digits);
        }
        let scale = self.scale as usize;
        let padded = if self.digits.len() <= scale {
            format!(
                "{}{}",
                "0".repeat(scale + 1 - self.digits.len()),
                self.digits
            )
        } else {
            self.digits.clone()
        };
        let (int, frac) = padded.split_at(padded.len() - scale);
        format!("{sign}{int}.{frac}")
    }
}

/// IEEE float kept as bits so -0.0, NaN payloads and 32 versus 64 bit width
/// stay observable. A 32-bit value is stored in the low half.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Float {
    pub bits: u64,
    pub single: bool,
}

impl Float {
    pub fn f64(v: f64) -> Self {
        Self {
            bits: v.to_bits(),
            single: false,
        }
    }
    pub fn f32(v: f32) -> Self {
        Self {
            bits: u64::from(v.to_bits()),
            single: true,
        }
    }
    pub fn value(&self) -> f64 {
        if self.single {
            f64::from(f32::from_bits(self.bits as u32))
        } else {
            f64::from_bits(self.bits)
        }
    }
    /// Shortest round-trip decimal text of the value at its own width.
    pub fn shortest(&self) -> String {
        if self.single {
            f32::from_bits(self.bits as u32).to_string()
        } else {
            f64::from_bits(self.bits).to_string()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DateParts {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TimeParts {
    pub date: DateParts,
    pub nanos: u32,
    /// `Some` only for zone-carrying types; the date fields are then the
    /// local reading in that offset.
    pub offset_minutes: Option<i16>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IntervalParts {
    YearMonth { months: i64 },
    DaySecond { nanos: i128 },
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Cell {
    Null,
    Text(String),
    Bytes(Vec<u8>),
    Exact(Decimal),
    Float(Float),
    /// A calendar date, with whole-second time of day (Oracle DATE; MySQL
    /// DATE has a zero time).
    Date(DateParts),
    /// A zone-less or zone-carrying timestamp with a fraction.
    Timestamp(TimeParts),
    /// MySQL TIME: signed nanoseconds, may exceed 24 hours.
    Time {
        nanos: i128,
    },
    Interval(IntervalParts),
    Bool(bool),
    /// A projected clock value that satisfied its case's clock relation (see
    /// `check_clock`). Produced only by relation checking, never by a driver.
    ClockChecked(ClockKind),
}

/// What a clock-checked cell was: a DATE read as a TIMESTAMP (or the other
/// way round) stays a difference even though the instant is not compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ClockKind {
    Date,
    Timestamp,
    TimestampTz,
}

impl fmt::Display for Cell {
    /// Unambiguous typed text for diagnostics. Not the golden format.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Cell::Null => write!(f, "NULL"),
            Cell::Text(s) => write!(f, "text{s:?}"),
            Cell::Bytes(b) => write!(f, "bytes:0x{}", hex(b)),
            Cell::Exact(d) => write!(f, "exact:{}", d.plain()),
            Cell::Float(x) => write!(
                f,
                "float{}:0x{:x}({})",
                if x.single { 32 } else { 64 },
                x.bits,
                x.shortest()
            ),
            Cell::Date(d) => write!(
                f,
                "date:{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                d.year, d.month, d.day, d.hour, d.minute, d.second
            ),
            Cell::Timestamp(t) => {
                let d = t.date;
                write!(
                    f,
                    "timestamp:{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:09}",
                    d.year, d.month, d.day, d.hour, d.minute, d.second, t.nanos
                )?;
                match t.offset_minutes {
                    Some(o) => write!(
                        f,
                        " {}{:02}:{:02}",
                        if o < 0 { '-' } else { '+' },
                        o.abs() / 60,
                        o.abs() % 60
                    ),
                    None => Ok(()),
                }
            }
            Cell::Time { nanos } => write!(f, "time:{nanos}ns"),
            Cell::Interval(IntervalParts::YearMonth { months }) => {
                write!(f, "interval-ym:{months}mo")
            }
            Cell::Interval(IntervalParts::DaySecond { nanos }) => {
                write!(f, "interval-ds:{nanos}ns")
            }
            Cell::Bool(b) => write!(f, "bool:{b}"),
            Cell::ClockChecked(kind) => write!(f, "clock(checked {kind:?})"),
        }
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn unhex(text: &str) -> Result<Vec<u8>, String> {
    if !text.len().is_multiple_of(2) {
        return Err(format!("odd-length hex {text:?}"));
    }
    (0..text.len())
        .step_by(2)
        .map(|i| {
            text.get(i..i + 2)
                .and_then(|p| u8::from_str_radix(p, 16).ok())
                .ok_or_else(|| format!("bad hex {text:?}"))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Descriptors, stages, outcomes
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Family {
    Number,
    Char,
    Date,
    Datetime,
    Timestamp,
    TimestampTz,
    Time,
    IntervalYm,
    IntervalDs,
    Raw,
    Bool,
    Other,
}

impl Family {
    pub fn label(self) -> &'static str {
        match self {
            Family::Number => "NUMBER",
            Family::Char => "CHAR",
            Family::Date => "DATE",
            Family::Datetime => "DATETIME",
            Family::Timestamp => "TIMESTAMP",
            Family::TimestampTz => "TIMESTAMP WITH TIME ZONE",
            Family::Time => "TIME",
            Family::IntervalYm => "INTERVAL YEAR TO MONTH",
            Family::IntervalDs => "INTERVAL DAY TO SECOND",
            Family::Raw => "RAW",
            Family::Bool => "BOOL",
            Family::Other => "OTHER",
        }
    }
}

/// A result column as the target reported it. `name` and `family` are
/// compared across targets; `native` (the driver's or engine's own type name)
/// is evidence and selects conversions, `precision`/`scale` are recorded only.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Descriptor {
    pub name: String,
    pub family: Family,
    pub native: String,
    /// The modelled type class (NUMBER, BINARY_DOUBLE, VARCHAR2, CLOB ...)
    /// or empty where the producer has no model for the type: reported as
    /// unmodelled, never defaulted.
    pub class: String,
    pub precision: Option<i32>,
    pub scale: Option<i32>,
    pub nullable: Option<bool>,
}

impl Descriptor {
    pub fn new(name: &str, family: Family, native: &str) -> Self {
        Self {
            name: name.to_string(),
            family,
            native: native.to_string(),
            class: String::new(),
            precision: None,
            scale: None,
            nullable: None,
        }
    }
    pub fn with_class(mut self, class: &str) -> Self {
        self.class = class.to_string();
        self
    }
    pub fn label(&self) -> String {
        format!("({:?}, {})", self.name, self.family.label())
    }
}

/// Where in the statement's life a result or failure belongs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Stage {
    /// Fixture or setup (case-level seeded state).
    Setup,
    Prepare,
    Describe,
    Execute,
    FirstFetch,
    LaterFetch,
    Commit,
    Rollback,
    Reuse,
}

impl Stage {
    pub const ALL: [Stage; 9] = [
        Stage::Setup,
        Stage::Prepare,
        Stage::Describe,
        Stage::Execute,
        Stage::FirstFetch,
        Stage::LaterFetch,
        Stage::Commit,
        Stage::Rollback,
        Stage::Reuse,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Stage::Setup => "setup",
            Stage::Prepare => "prepare",
            Stage::Describe => "describe",
            Stage::Execute => "execute",
            Stage::FirstFetch => "first-fetch",
            Stage::LaterFetch => "later-fetch",
            Stage::Commit => "commit",
            Stage::Rollback => "rollback",
            Stage::Reuse => "reuse",
        }
    }
    pub fn parse(text: &str) -> Option<Stage> {
        Stage::ALL.into_iter().find(|s| s.label() == text)
    }
}

/// What a connection's API exposes. A stage a connection cannot separate is
/// recorded as unavailable, and cross-target comparison collapses to the
/// coarsest stage both sides can see (see `compare::joint_stage`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caps {
    /// Prepare is a separate API call.
    pub prepare: bool,
    /// The first fetch is separate from execute (no prefetch with execute).
    pub first_fetch: bool,
    /// Fetches after the first are separate calls.
    pub later_fetch: bool,
    /// Rows per fetch call where fixed and known.
    pub fetch_rows: Option<usize>,
}

impl Caps {
    /// A driver that returns the first rows with execute and cannot say more.
    pub const MERGED: Caps = Caps {
        prepare: false,
        first_fetch: false,
        later_fetch: false,
        fetch_rows: None,
    };
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Rows {
        columns: Vec<Descriptor>,
        rows: Vec<Vec<Cell>>,
    },
    Affected(u64),
    Done,
    /// The result sets a call sent, in order, and how it ended.
    Results {
        sets: Vec<Outcome>,
        end: Box<Outcome>,
    },
    /// A statement failure the server reported, with its vendor code.
    Error {
        code: u32,
        message: String,
        stage: Stage,
        /// Rows the driver had delivered when the failure surfaced.
        rows_before: usize,
    },
    /// A failure of the harness or its driver (timeout, panic, undecodable
    /// cell, bridge exception, a non-server error). It is never a statement
    /// outcome: it equals nothing, is always a failure and cannot be ledgered.
    Fault {
        stage: Stage,
        message: String,
    },
}

impl Outcome {
    /// A failure of the harness or driver while reading a result. Never cell
    /// text: the whole observation fails.
    pub fn failure(stage: Stage, message: impl Into<String>) -> Self {
        Outcome::Fault {
            stage,
            message: message.into(),
        }
    }

    pub fn is_fault(&self) -> bool {
        match self {
            Outcome::Fault { .. } => true,
            Outcome::Results { sets, end } => end.is_fault() || sets.iter().any(Self::is_fault),
            _ => false,
        }
    }
}

/// Typed table contents for one session view.
pub type State = BTreeMap<String, Outcome>;

// ---------------------------------------------------------------------------
// Profile and keys
// ---------------------------------------------------------------------------

/// The settings a reference session actually runs with, as the server and
/// driver reported them (never assumed from what was requested).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub driver: String,
    pub sql_modes: Vec<String>,
    pub charset: String,
    pub zone: String,
    pub nls: Vec<(String, String)>,
}

/// Run-local settings every target sees. Replaces the old process-global
/// MySQL flag. Without a reference the settings are the configured ones and
/// `observed` is false; with one they are what the reference server reported
/// for the session the cases ran in, and `build` names that server exactly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    pub dialect: Dialect,
    pub driver: String,
    pub sql_modes: Vec<String>,
    pub charset: String,
    pub zone: String,
    pub nls: Vec<(String, String)>,
    pub build: Option<ServerBuild>,
    pub observed: bool,
}

impl Profile {
    /// The release our side speaks: the one the reference reports, so that each
    /// reference is compared with its own language.
    pub fn release(&self) -> trixdb_core::Release {
        match (&self.build, self.dialect) {
            (Some(build), Dialect::Oracle) => trixdb_core::Release::oracle(&build.version)
                .unwrap_or_else(|| panic!("no profile of Oracle {}", build.version)),
            _ => trixdb_core::Release::Current,
        }
    }

    /// The configured settings: what the embedded targets run with.
    pub fn new(dialect: Dialect) -> Self {
        match dialect {
            Dialect::Oracle => Self {
                dialect,
                driver: "oracle-thin 0.1 (wire)".into(),
                sql_modes: Vec::new(),
                charset: "UTF-8 (client)".into(),
                zone: "+00:00".into(),
                nls: crate::oracle::SESSION_NLS
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
                build: None,
                observed: false,
            },
            Dialect::Mysql => Self {
                dialect,
                driver: "mysql_async 0.36".into(),
                sql_modes: crate::mysql::SQL_MODES
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
                charset: "utf8mb4 (client default)".into(),
                zone: "+00:00".into(),
                nls: Vec::new(),
                build: None,
                observed: false,
            },
        }
    }

    /// The profile of a run judged by one real reference server.
    pub fn observed(dialect: Dialect, build: ServerBuild, settings: Settings) -> Self {
        Self {
            dialect,
            driver: settings.driver,
            sql_modes: settings.sql_modes,
            charset: settings.charset,
            zone: settings.zone,
            nls: settings.nls,
            build: Some(build),
            observed: true,
        }
    }

    /// A short digest of every setting that can change a result, so two runs
    /// on one image with different modes, zone, charset or driver cannot
    /// share a ledger key.
    pub fn fingerprint(&self) -> String {
        let mut modes = self.sql_modes.clone();
        modes.sort();
        let mut nls = self.nls.clone();
        nls.sort();
        let text = format!(
            "{}|{}|{}|{}|{:?}",
            self.driver,
            modes.join(","),
            self.charset,
            self.zone,
            nls
        );
        // FNV-1a, 32 bits: a label, not a security boundary.
        let mut h: u32 = 0x811c_9dc5;
        for b in text.bytes() {
            h ^= u32::from(b);
            h = h.wrapping_mul(0x0100_0193);
        }
        format!("{h:08x}")
    }

    /// The identifier in ledger keys: the reference build plus the settings
    /// fingerprint, or `golden-<dialect>` when only authored goldens judge.
    pub fn id(&self) -> String {
        match &self.build {
            Some(b) => format!("{}~{}", b.id(), self.fingerprint()),
            None => format!(
                "golden-{}",
                if self.dialect.is_mysql() {
                    "mysql"
                } else {
                    "oracle"
                }
            ),
        }
    }

    /// Whether a run under this profile is evidence about `product`. A MariaDB
    /// run is never MySQL evidence, nor the reverse.
    pub fn is_evidence_for(&self, product: &str) -> bool {
        self.build.as_ref().is_some_and(|b| b.product == product)
    }

    /// Human-readable block for the run report.
    pub fn report(&self) -> Vec<String> {
        let mut out = Vec::new();
        match &self.build {
            Some(b) => {
                out.push(format!("profile: {}", self.id()));
                out.push(format!(
                    "  reference: {} {} ({}); image {}",
                    b.product,
                    b.version,
                    if b.detail.is_empty() { "-" } else { &b.detail },
                    b.image_digest.as_deref().unwrap_or("not a managed image"),
                ));
            }
            None => out.push(format!(
                "profile: {} (no reference server; settings are configured, not observed)",
                self.id()
            )),
        }
        out.push(format!(
            "  driver {}; charset {}; zone {}{}{}",
            self.driver,
            self.charset,
            self.zone,
            if self.sql_modes.is_empty() {
                String::new()
            } else {
                format!("; sql_mode {}", self.sql_modes.join(","))
            },
            if self.nls.is_empty() {
                String::new()
            } else {
                format!(
                    "; {}",
                    self.nls
                        .iter()
                        .map(|(k, v)| format!("{k}={v}"))
                        .collect::<Vec<_>>()
                        .join("; ")
                )
            },
        ));
        out
    }
}

/// The reference server a run was judged against.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerBuild {
    pub product: String,
    pub version: String,
    /// `None` where the server is not a managed image (recorded, not guessed).
    pub image_digest: Option<String>,
    /// The server's own banner, for the report only.
    pub detail: String,
}

impl ServerBuild {
    pub fn id(&self) -> String {
        let clean = |s: &str| {
            s.chars()
                .map(|c| {
                    if c.is_whitespace() || c == '#' {
                        '_'
                    } else {
                        c
                    }
                })
                .collect::<String>()
        };
        let digest = match &self.image_digest {
            Some(d) => format!("+{}", clean(d)),
            None => "+unmanaged".to_string(),
        };
        format!("{}-{}{digest}", clean(&self.product), clean(&self.version))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CaseKey {
    pub profile: String,
    pub case: String,
    pub target: String,
    pub stage: Stage,
}

impl fmt::Display for CaseKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {} {} {}",
            self.profile,
            self.case,
            self.target,
            self.stage.label()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimal_keeps_scale_and_normalizes() {
        let d = Decimal::parse("-001.500").unwrap();
        assert_eq!((d.negative, d.digits.as_str(), d.scale), (true, "1500", 3));
        assert_eq!(d.plain(), "-1.500");
        assert_eq!(d.minimal().plain(), "-1.5");
        assert_ne!(
            Decimal::parse("1.5").unwrap(),
            Decimal::parse("1.50").unwrap()
        );
        assert!(!Decimal::parse("-0.00").unwrap().negative);
        assert_eq!(Decimal::parse("1E+2").unwrap().minimal().plain(), "100");
        assert_eq!(Decimal::parse("0.05").unwrap().plain(), "0.05");
        assert!(Decimal::parse("abc").is_err() && Decimal::parse("").is_err());
    }

    #[test]
    fn float_bits_keep_signed_zero_and_width() {
        assert_ne!(Cell::Float(Float::f64(0.0)), Cell::Float(Float::f64(-0.0)));
        assert_ne!(Cell::Float(Float::f64(1.5)), Cell::Float(Float::f32(1.5)));
        assert_eq!(Float::f32(1.1).shortest(), "1.1");
    }

    #[test]
    fn null_is_not_the_text_null_or_empty() {
        assert_ne!(Cell::Null, Cell::Text("NULL".into()));
        assert_ne!(Cell::Null, Cell::Text(String::new()));
        assert_ne!(Cell::Text("a\0b".into()), Cell::Text("ab".into()));
    }
}
