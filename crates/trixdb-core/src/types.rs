use std::cmp::Ordering;

use crate::collation::CollationId;
use crate::error::DbError;
use crate::number::{MAX_PRECISION, Number};

/// Canonical internal type system. Protocol adapters convert only at the edge.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DataType {
    /// Exact decimal (Oracle NUMBER). Optional `(precision, scale)`.
    Decimal {
        precision: Option<u8>,
        scale: Option<i8>,
    },
    /// 64-bit signed integer fast path.
    Int64,
    /// 64-bit IEEE-754 float.
    Float64,
    /// UTF-8 string.
    Varchar { max_len: Option<u32> },
    /// `TIMESTAMP(precision)`: a zone-less datetime in microseconds since the
    /// Unix epoch. `precision` is the declared fraction digits (0..=9);
    /// values carry at most six.
    Timestamp { precision: u8 },
    /// Raw binary bytes.
    Bytes,
    /// Boolean, mainly for predicates and modern SQL clients.
    Bool,
    /// Oracle `DATE`: a datetime constrained to whole-second precision.
    /// Same microsecond representation as `Timestamp`; the separate tag
    /// carries Oracle's DATE/TIMESTAMP distinction for describe fidelity.
    /// Appended last so any index-based serialization of earlier variants
    /// keeps its existing assignments.
    Date,
    /// Calendar date with no time component — MySQL `DATE` semantics. The
    /// microsecond representation is always midnight-aligned (time-of-day
    /// exactly zero); assignment coercion truncates toward the calendar day.
    /// Distinct from Oracle `Date`, which keeps time-of-day to seconds: the
    /// two datatypes share no value domain beyond coincidence at midnight.
    DateOnly,
    /// `TIMESTAMP(precision) WITH TIME ZONE`: an instant that keeps the
    /// offset it was written with.
    TimestampTz { precision: u8 },
    /// MySQL `TIME(precision)`: a signed duration-like time of day within
    /// `±838:59:59`.
    Time { precision: u8 },
    /// `INTERVAL YEAR(precision) TO MONTH`.
    IntervalYm { precision: u8 },
    /// `INTERVAL DAY(day_precision) TO SECOND(fraction_precision)`.
    IntervalDs {
        day_precision: u8,
        fraction_precision: u8,
    },
    /// A JSON document, held as validated compact text.
    Json,
    /// A 128-bit UUID in network byte order.
    Uuid,
    /// MySQL `UNSIGNED` integer of `bits` width.
    Unsigned { bits: u8 },
    /// MySQL `ENUM`, held as the member's text.
    Enum { members: Vec<String> },
    /// `TIMESTAMP(precision) WITH LOCAL TIME ZONE`: an instant held in UTC and
    /// read in the session time zone.
    TimestampLtz { precision: u8 },
    /// Oracle `BLOB`: binary like [`Self::Bytes`], but delivered to clients
    /// through a LOB locator. Appended last (serialization index).
    Blob,
    /// Text of a MySQL character set, ordered by its collation. A length is in
    /// characters.
    Collated {
        max_len: Option<u32>,
        collation: CollationId,
    },
    /// MySQL `YEAR`.
    Year,
    /// MySQL `BIT(bits)`, held as an unsigned integer.
    Bit { bits: u8 },
    /// MySQL `SET`, held as the text of its chosen members in declared order.
    Set { members: Vec<String> },
    /// MySQL geometry: a little-endian SRID followed by WKB. `srid` is the one
    /// the column is restricted to.
    Geometry {
        shape: GeometryShape,
        srid: Option<u32>,
    },
    /// An Oracle character type that [`Self::Varchar`] does not describe.
    Text(TextType),
    /// 32-bit IEEE-754 float. Values are held as the `f64` of equal value.
    Float32,
    /// Oracle `FLOAT(p)`: an exact decimal rounded to `bits` binary digits.
    BinaryDecimal { bits: u8 },
    /// Oracle `RAW(n)`.
    Raw { max_len: u32 },
    /// Oracle `LONG RAW`.
    LongRaw,
    /// Oracle `ROWID` and, when `universal`, `UROWID`, held as text.
    RowId { universal: bool },
}

/// The geometry types a MySQL column can be declared with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum GeometryShape {
    Any,
    Point,
    LineString,
    Polygon,
    MultiPoint,
    MultiLineString,
    MultiPolygon,
    Collection,
}

impl GeometryShape {
    const NAMES: [(Self, &'static str); 8] = [
        (Self::Any, "geometry"),
        (Self::Point, "point"),
        (Self::LineString, "linestring"),
        (Self::Polygon, "polygon"),
        (Self::MultiPoint, "multipoint"),
        (Self::MultiLineString, "multilinestring"),
        (Self::MultiPolygon, "multipolygon"),
        (Self::Collection, "geomcollection"),
    ];

    /// The type name as `information_schema` spells it.
    pub fn name(self) -> &'static str {
        Self::NAMES[self as usize].1
    }

    /// The shape of a type name, which is matched in any case.
    pub fn from_name(name: &str) -> Option<Self> {
        if name.eq_ignore_ascii_case("geometrycollection") {
            return Some(Self::Collection);
        }
        Self::NAMES
            .iter()
            .find(|(_, known)| known.eq_ignore_ascii_case(name))
            .map(|(shape, _)| *shape)
    }

    /// The shape numbered `kind`, see [`Self::wkb_type`].
    pub fn from_wkb_type(kind: u32) -> Option<Self> {
        Self::NAMES
            .get(usize::try_from(kind).ok()?)
            .map(|(shape, _)| *shape)
    }

    /// The WKB type number; zero for [`Self::Any`].
    pub fn wkb_type(self) -> u32 {
        self as u32
    }
}

/// The character types whose declaration changes padding, length counting or
/// the description a client receives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum TextKind {
    Varchar2,
    /// Blank-padded to the declared length.
    Char,
    Nvarchar2,
    /// Blank-padded, in the national character set.
    Nchar,
    Long,
    Nclob,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct TextType {
    pub kind: TextKind,
    pub max_len: Option<u32>,
    /// `max_len` counts UTF-8 bytes rather than characters.
    pub bytes: bool,
}

impl TextType {
    pub const fn new(kind: TextKind, max_len: Option<u32>, bytes: bool) -> Self {
        Self {
            kind,
            max_len,
            bytes,
        }
    }

    /// Whether values are blank-padded to the declared length.
    pub const fn is_fixed(self) -> bool {
        matches!(self.kind, TextKind::Char | TextKind::Nchar)
    }

    /// Whether the type belongs to the national character set.
    pub const fn is_national(self) -> bool {
        matches!(
            self.kind,
            TextKind::Nvarchar2 | TextKind::Nchar | TextKind::Nclob
        )
    }

    /// The length of `text` in the unit `max_len` counts.
    pub fn measure(self, text: &str) -> usize {
        if self.bytes {
            text.len()
        } else {
            text.chars().count()
        }
    }

    /// `text` with the blanks its declaration adds.
    pub fn pad(self, mut text: String) -> String {
        if self.is_fixed()
            && let Some(max_len) = self.max_len
        {
            let missing = (max_len as usize).saturating_sub(self.measure(&text));
            text.extend(std::iter::repeat_n(' ', missing));
        }
        text
    }
}

impl DataType {
    /// The declared length that marks Oracle `CLOB`: text like any other
    /// `Varchar`, delivered to clients through a LOB locator. Carrying it in
    /// the type keeps it through column references into result descriptors.
    pub const CLOB_LENGTH: u32 = u32::MAX;

    /// Oracle `CLOB`.
    pub const CLOB: Self = Self::Varchar {
        max_len: Some(Self::CLOB_LENGTH),
    };

    /// Oracle DATE and TIMESTAMP share one microsecond representation and
    /// one value domain; they differ only in describe/wire typing.
    pub fn is_temporal(&self) -> bool {
        matches!(
            self,
            Self::Timestamp { .. }
                | Self::Date
                | Self::DateOnly
                | Self::TimestampTz { .. }
                | Self::TimestampLtz { .. }
        )
    }

    /// Any character type, large objects included.
    pub fn is_text(&self) -> bool {
        matches!(
            self,
            Self::Varchar { .. } | Self::Collated { .. } | Self::Text(_)
        )
    }

    /// The declared maximum length of a character type, in its own unit.
    pub fn max_text_len(&self) -> Option<u32> {
        match self {
            Self::Varchar { max_len } | Self::Collated { max_len, .. } => *max_len,
            Self::Text(text) => text.max_len,
            _ => None,
        }
    }

    /// Blank-padded text.
    pub fn is_fixed_text(&self) -> bool {
        matches!(self, Self::Text(text) if text.is_fixed())
    }

    /// A character large object.
    pub fn is_character_lob(&self) -> bool {
        *self == Self::CLOB || matches!(self, Self::Text(text) if text.kind == TextKind::Nclob)
    }

    /// Any binary type.
    pub fn is_binary(&self) -> bool {
        matches!(
            self,
            Self::Bytes | Self::Blob | Self::Raw { .. } | Self::LongRaw
        )
    }

    /// A binary floating-point type.
    pub fn is_float(&self) -> bool {
        matches!(self, Self::Float64 | Self::Float32)
    }

    /// An exact decimal type.
    pub fn is_decimal(&self) -> bool {
        matches!(self, Self::Decimal { .. } | Self::BinaryDecimal { .. })
    }

    pub fn is_numeric(&self) -> bool {
        self.is_float() || self.is_decimal() || matches!(self, Self::Int64 | Self::Unsigned { .. })
    }

    pub fn is_interval(&self) -> bool {
        matches!(self, Self::IntervalYm { .. } | Self::IntervalDs { .. })
    }

    /// Oracle `CHAR(len)` counted in bytes.
    pub fn char(len: u32) -> Self {
        Self::Text(TextType::new(TextKind::Char, Some(len), true))
    }

    /// `TIMESTAMP` with Oracle's default fraction precision.
    pub fn timestamp() -> Self {
        Self::Timestamp {
            precision: DEFAULT_TIMESTAMP_PRECISION,
        }
    }

    pub fn number() -> Self {
        Self::Decimal {
            precision: None,
            scale: None,
        }
    }
}

/// Fraction digits of a `TIMESTAMP` declared without a precision.
pub const DEFAULT_TIMESTAMP_PRECISION: u8 = 6;

/// Canonical SQL value representation.
#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Value {
    Null,
    Bool(bool),
    Int64(i64),
    Float64(f64),
    Decimal(Number),
    Varchar(String),
    /// Microseconds since Unix epoch (UTC).
    Timestamp(i64),
    Bytes(Vec<u8>),
    /// An instant with the UTC offset it was written in. Comparisons use the
    /// instant only; derived `PartialEq` also sees the offset.
    TimestampTz {
        utc_micros: i64,
        offset_minutes: i16,
    },
    /// Signed microseconds of a `TIME` value.
    Time(i64),
    /// Signed months.
    IntervalYm(i32),
    /// Signed microseconds.
    IntervalDs(i64),
    Uuid([u8; 16]),
}

impl Clone for Value {
    fn clone(&self) -> Self {
        match self {
            Value::Null => Value::Null,
            Value::Bool(v) => Value::Bool(*v),
            Value::Int64(v) => Value::Int64(*v),
            Value::Float64(v) => Value::Float64(*v),
            Value::Decimal(v) => Value::Decimal(*v),
            Value::Varchar(v) => Value::Varchar(v.clone()),
            Value::Timestamp(v) => Value::Timestamp(*v),
            Value::Bytes(v) => Value::Bytes(v.clone()),
            Value::TimestampTz {
                utc_micros,
                offset_minutes,
            } => Value::TimestampTz {
                utc_micros: *utc_micros,
                offset_minutes: *offset_minutes,
            },
            Value::Time(v) => Value::Time(*v),
            Value::IntervalYm(v) => Value::IntervalYm(*v),
            Value::IntervalDs(v) => Value::IntervalDs(*v),
            Value::Uuid(v) => Value::Uuid(*v),
        }
    }

    /// Text and bytes are copied into the buffer the value already has, so
    /// a row reassigned for each output reuses its allocations.
    #[inline]
    fn clone_from(&mut self, source: &Self) {
        match (self, source) {
            (Value::Null, Value::Null) => {}
            (Value::Int64(dst), Value::Int64(src)) => *dst = *src,
            (Value::Decimal(dst), Value::Decimal(src)) => *dst = *src,
            (Value::Timestamp(dst), Value::Timestamp(src)) => *dst = *src,
            (Value::Varchar(dst), Value::Varchar(src)) => dst.clone_from(src),
            (Value::Bytes(dst), Value::Bytes(src)) => dst.clone_from(src),
            (dst, src) => *dst = src.clone(),
        }
    }
}

/// Make `dst` the values of `parts`, one after another, reusing the text and
/// byte buffers of the values it holds (see [`Value`]'s `clone_from`).
pub fn assign_values(dst: &mut Vec<Value>, parts: &[&[Value]]) {
    let len = parts.iter().map(|part| part.len()).sum();
    dst.truncate(len);
    for (at, value) in parts.iter().flat_map(|part| part.iter()).enumerate() {
        match dst.get_mut(at) {
            Some(slot) => slot.clone_from(value),
            None => dst.push(value.clone()),
        }
    }
}

impl Value {
    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    /// SQL equality/comparison ordering. Returns `None` when either input is
    /// NULL, mirroring three-valued logic. Numeric values are compared across
    /// Int64/Decimal/Float64 with the promotion rules fixed by the spec.
    pub fn cmp_sql(&self, other: &Self) -> Option<Ordering> {
        crate::stage::count(crate::stage::Counter::Comparisons, 1);
        if self.is_null() || other.is_null() {
            return None;
        }
        if let Some((a, b)) = numeric_pair(self, other) {
            return match (a, b) {
                (Numeric::Int(a), Numeric::Int(b)) => Some(a.cmp(&b)),
                (Numeric::Float(a), Numeric::Float(b)) => match (a.is_nan(), b.is_nan()) {
                    // IEEE/Oracle NaN never compares equal, including to
                    // itself. Ordering it above ordinary numbers (and below no
                    // number) keeps range comparisons deterministic without
                    // turning NaN into an equality hit.
                    (true, true) => Some(Ordering::Greater),
                    (true, false) => Some(Ordering::Greater),
                    (false, true) => Some(Ordering::Less),
                    (false, false) => a.partial_cmp(&b),
                },
                (Numeric::Decimal(a), Numeric::Decimal(b)) => Some(a.cmp(&b)),
                _ => unreachable!(),
            };
        }
        match (self, other) {
            (Self::Bool(a), Self::Bool(b)) => Some(a.cmp(b)),
            (Self::Varchar(a), Self::Varchar(b)) => Some(a.cmp(b)),
            (Self::Timestamp(a), Self::Timestamp(b)) => Some(a.cmp(b)),
            (Self::TimestampTz { utc_micros: a, .. }, Self::TimestampTz { utc_micros: b, .. }) => {
                Some(a.cmp(b))
            }
            // A zone-less datetime compared with an instant reads as UTC, the
            // session default zone.
            (Self::TimestampTz { utc_micros: a, .. }, Self::Timestamp(b)) => Some(a.cmp(b)),
            (Self::Timestamp(a), Self::TimestampTz { utc_micros: b, .. }) => Some(a.cmp(b)),
            (Self::Uuid(a), Self::Uuid(b)) => Some(a.cmp(b)),
            (Self::Bytes(a), Self::Bytes(b)) => Some(a.cmp(b)),
            (Self::Time(a), Self::Time(b)) => Some(a.cmp(b)),
            (Self::IntervalYm(a), Self::IntervalYm(b)) => Some(a.cmp(b)),
            (Self::IntervalDs(a), Self::IntervalDs(b)) => Some(a.cmp(b)),
            _ => None,
        }
    }

    /// Deterministic total order for indexes and ORDER BY. Unlike SQL boolean
    /// comparisons this must always order values; non-comparable types are
    /// ordered by a stable type tag after all compatible comparisons.
    ///
    /// Numeric values compare through a transitive composite: first the
    /// promoted finite-f64 magnitude (the same promotion SQL equality uses),
    /// then exact within-representation comparison as a tiebreak. Pairwise
    /// SQL promotion alone is not transitive near 2^53 — an integer can
    /// promote-equal a float that a neighboring integer does not — so the
    /// exact tiebreak is what makes sorting a total order. Cross-type pairs
    /// that SQL-promotion calls equal may therefore sort adjacent but
    /// unequal; no total order can avoid that without abandoning either
    /// promotion semantics or transitivity.
    pub fn cmp_sort(&self, other: &Self, nulls_first: bool) -> Ordering {
        if self.is_null() || other.is_null() {
            return match (self.is_null(), other.is_null()) {
                (true, true) => Ordering::Equal,
                (true, false) if nulls_first => Ordering::Less,
                (true, false) => Ordering::Greater,
                (false, true) if nulls_first => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => unreachable!("null check already excluded non-null pair"),
            };
        }
        if let (Some(a), Some(b)) = (numeric_sort_key(self), numeric_sort_key(other)) {
            return numeric_sort_cmp(a, b);
        }
        if let Some(ord) = self.cmp_sql(other) {
            return ord;
        }
        type_rank(self).cmp(&type_rank(other))
    }

    pub fn truthy(&self) -> Option<bool> {
        match self {
            Self::Null => None,
            Self::Bool(v) => Some(*v),
            Self::Int64(v) => Some(*v != 0),
            Self::Float64(v) => Some(*v != 0.0),
            Self::Decimal(v) => Some(!v.is_zero()),
            _ => None,
        }
    }

    pub fn as_i64_lossless(&self) -> Option<i64> {
        match self {
            Self::Int64(v) => Some(*v),
            Self::Decimal(v) => v.to_i64(),
            Self::Timestamp(v) => Some(*v),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ColumnMeta {
    pub name: String,
    pub data_type: DataType,
    pub nullable: bool,
    /// The source column is mandatory only because it belongs to a primary
    /// key. A select describes it as NOT NULL, but a dialect whose keys do not
    /// declare their columns (`key_declares_not_null = false`, Oracle) does not
    /// copy that requirement into a table made from the query.
    #[serde(default)]
    pub not_null_from_key: bool,
}

impl ColumnMeta {
    pub fn new(name: impl Into<String>, data_type: DataType, nullable: bool) -> Self {
        Self {
            name: name.into(),
            data_type,
            nullable,
            not_null_from_key: false,
        }
    }

    pub fn with_not_null_from_key(mut self, not_null_from_key: bool) -> Self {
        self.not_null_from_key = not_null_from_key;
        self
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Row {
    pub values: Vec<Value>,
}

impl Row {
    pub fn new(values: Vec<Value>) -> Self {
        Self { values }
    }
}

/// Exact sort key for one numeric value: the promoted f64 in total order
/// (NaN sorts after all finite numbers and positive infinity), then the
/// representation rank, then the exact within-representation value. The
/// lexicographic composite of total preorders is itself a total order.
#[derive(Debug, Clone, Copy, PartialEq)]
struct NumericSortKey {
    promoted: f64,
    rank: u8,
    exact: ExactNumeric,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum ExactNumeric {
    Int(i64),
    Decimal(Number),
    Float(f64),
}

fn numeric_sort_key(value: &Value) -> Option<NumericSortKey> {
    match value {
        Value::Int64(v) => Some(NumericSortKey {
            promoted: *v as f64,
            rank: 0,
            exact: ExactNumeric::Int(*v),
        }),
        Value::Decimal(v) => Some(NumericSortKey {
            promoted: v.to_f64(),
            rank: 1,
            exact: ExactNumeric::Decimal(*v),
        }),
        Value::Float64(v) => Some(NumericSortKey {
            promoted: *v,
            rank: 2,
            exact: ExactNumeric::Float(*v),
        }),
        _ => None,
    }
}

/// Total ordering over f64 bit patterns: negative numbers ordered by value,
/// then positive, with NaN sorted after everything and all NaN payloads
/// equal. Signed zeros compare equal, matching SQL numeric equality.
fn total_f64_cmp(a: f64, b: f64) -> Ordering {
    match (a.is_nan(), b.is_nan()) {
        (true, true) => return Ordering::Equal,
        (true, false) => return Ordering::Greater,
        (false, true) => return Ordering::Less,
        (false, false) => {}
    }
    a.partial_cmp(&b).unwrap_or(Ordering::Equal)
}

fn numeric_sort_cmp(a: NumericSortKey, b: NumericSortKey) -> Ordering {
    total_f64_cmp(a.promoted, b.promoted)
        .then_with(|| a.rank.cmp(&b.rank))
        .then_with(|| match (a.exact, b.exact) {
            (ExactNumeric::Int(x), ExactNumeric::Int(y)) => x.cmp(&y),
            (ExactNumeric::Decimal(x), ExactNumeric::Decimal(y)) => x.cmp(&y),
            (ExactNumeric::Float(x), ExactNumeric::Float(y)) => total_f64_cmp(x, y),
            // Cross-representation ties in both promotion and rank cannot
            // occur: the rank orders representations, so same-rank pairs are
            // always the same representation.
            _ => unreachable!("equal rank implies equal representation"),
        })
}

enum Numeric {
    Int(i64),
    Decimal(Number),
    Float(f64),
}

fn numeric_pair(a: &Value, b: &Value) -> Option<(Numeric, Numeric)> {
    let is_num = |v: &Value| matches!(v, Value::Int64(_) | Value::Decimal(_) | Value::Float64(_));
    if !is_num(a) || !is_num(b) {
        return None;
    }
    if matches!(a, Value::Float64(_)) || matches!(b, Value::Float64(_)) {
        return Some((Numeric::Float(to_f64(a)?), Numeric::Float(to_f64(b)?)));
    }
    if matches!(a, Value::Decimal(_)) || matches!(b, Value::Decimal(_)) {
        return Some((
            Numeric::Decimal(to_decimal(a)?),
            Numeric::Decimal(to_decimal(b)?),
        ));
    }
    match (a, b) {
        (Value::Int64(x), Value::Int64(y)) => Some((Numeric::Int(*x), Numeric::Int(*y))),
        _ => unreachable!(),
    }
}

fn to_decimal(v: &Value) -> Option<Number> {
    match v {
        Value::Int64(v) => Some(Number::from(*v)),
        Value::Decimal(v) => Some(*v),
        _ => None,
    }
}

fn to_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Int64(v) => Some(*v as f64),
        Value::Decimal(v) => Some(v.to_f64()),
        Value::Float64(v) => Some(*v),
        _ => None,
    }
}

fn type_rank(v: &Value) -> u8 {
    match v {
        Value::Null => 0,
        Value::Bool(_) => 1,
        Value::Int64(_) | Value::Decimal(_) | Value::Float64(_) => 2,
        Value::Varchar(_) => 3,
        Value::Timestamp(_) | Value::TimestampTz { .. } => 4,
        Value::Uuid(_) => 9,
        Value::Bytes(_) => 5,
        Value::Time(_) => 6,
        Value::IntervalYm(_) => 7,
        Value::IntervalDs(_) => 8,
    }
}

impl DataType {
    /// A `NUMBER`/`DECIMAL` domain from declared precision and scale.
    pub fn checked_decimal(precision: Option<i64>, scale: Option<i64>) -> Result<Self, DbError> {
        let precision = precision
            .map(|p| {
                u8::try_from(p)
                    .ok()
                    .filter(|p| (1..=MAX_PRECISION as u8).contains(p))
                    .ok_or_else(|| {
                        DbError::TypeMismatch(format!(
                            "numeric precision {p} is out of range (1 to {MAX_PRECISION})"
                        ))
                    })
            })
            .transpose()?;
        let scale = scale
            .map(|s| {
                i8::try_from(s).ok().filter(|s| *s >= -84).ok_or_else(|| {
                    DbError::TypeMismatch(format!("numeric scale {s} is out of range (-84 to 127)"))
                })
            })
            .transpose()?;
        Ok(Self::Decimal { precision, scale })
    }

    /// A datetime with `precision` fraction digits, or a timestamp with time
    /// zone when `zoned`. The default and limit are the declaring language's.
    pub fn checked_timestamp(
        precision: Option<u64>,
        default: u8,
        limit: u8,
        zoned: bool,
    ) -> Result<Self, DbError> {
        let precision = precision.unwrap_or(u64::from(default));
        if precision > u64::from(limit) {
            return Err(DbError::TypeMismatch(format!(
                "datetime precision {precision} is out of range (0 to {limit})"
            )));
        }
        let precision = precision as u8;
        Ok(if zoned {
            Self::TimestampTz { precision }
        } else {
            Self::Timestamp { precision }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Decimal;

    #[test]
    fn cross_numeric_ordering() {
        assert_eq!(
            Value::Int64(2).cmp_sql(&Value::Decimal(Decimal::new(20, 1))),
            Some(Ordering::Equal)
        );
        assert_eq!(
            Value::Decimal(Decimal::new(25, 1)).cmp_sql(&Value::Float64(2.4)),
            Some(Ordering::Greater)
        );
    }

    #[test]
    fn null_sort_is_configurable() {
        assert_eq!(Value::Null.cmp_sort(&Value::Int64(1), true), Ordering::Less);
        assert_eq!(
            Value::Null.cmp_sort(&Value::Int64(1), false),
            Ordering::Greater
        );
    }
}
