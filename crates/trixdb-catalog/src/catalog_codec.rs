//! Versioned catalog object codec (K1.3). Persisted catalog values use a
//! stable, explicitly tagged binary format instead of ser/de of evolving
//! in-memory enums: every enum variant and object field carries a fixed
//! numeric tag, decoding is fully checked, and unknown tags, truncation,
//! trailing bytes, duplicates and missing required fields are all explicit
//! errors. The format is deliberately independent of variant declaration
//! order in the Rust source.
//!
//! Envelope layout: `[version u8 = 1][kind u8][TLV fields...]` where each
//! field is `[tag u8][length u32 BE][payload]`. Nested objects are TLV
//! payloads containing their own field sequence (no nested envelope).

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use trixdb_core::{
    DataType, DbError, Domain, DomainProvenance, IntervalUnit, LengthUnit, PartitionBoundValue,
    PartitionBounds, PartitionHashing, PartitionId, PartitionKeyComponent, PartitionKeyFunction,
    PartitionMeta, PartitionMethod, PartitionNullOrder, PartitionSpec, TextKind, TextType, Value,
};

use crate::catalog::{
    CheckDef, ColumnDef, ColumnExtras, DeleteRule, DependencyKind, ForeignKeyDef, IdentityDef,
    IdentityGeneration, IndexColumnDef, IndexDef, ObjectDependency, SequenceDef, TableDef,
    TableExtras, TempTableScope, ViewDef,
};

pub const CATALOG_FORMAT_VERSION: u8 = 1;

pub const KIND_TABLE: u8 = 1;
pub const KIND_VIEW: u8 = 2;
pub const KIND_SEQUENCE: u8 = 3;
pub const KIND_PARTITION_META: u8 = 4;
pub const KIND_TABLE_EXTRAS: u8 = 5;

fn corrupt(detail: impl Into<String>) -> DbError {
    DbError::Storage(format!("corrupt catalog object: {}", detail.into()))
}

// ---------------------------------------------------------------------------
// TLV writer/reader primitives
// ---------------------------------------------------------------------------

#[derive(Default)]
struct TlvWriter {
    out: Vec<u8>,
}

impl TlvWriter {
    fn raw(&mut self, tag: u8, payload: &[u8]) {
        self.out.push(tag);
        self.out
            .extend_from_slice(&(payload.len() as u32).to_be_bytes());
        self.out.extend_from_slice(payload);
    }
    fn u8f(&mut self, tag: u8, value: u8) {
        self.raw(tag, &[value]);
    }
    fn boolf(&mut self, tag: u8, value: bool) {
        self.u8f(tag, u8::from(value));
    }
    fn u32f(&mut self, tag: u8, value: u32) {
        self.raw(tag, &value.to_be_bytes());
    }
    fn u64f(&mut self, tag: u8, value: u64) {
        self.raw(tag, &value.to_be_bytes());
    }
    fn i64f(&mut self, tag: u8, value: i64) {
        self.raw(tag, &value.to_be_bytes());
    }
    fn strf(&mut self, tag: u8, value: &str) {
        self.raw(tag, value.as_bytes());
    }
    /// Encode an optional nested payload. Absent values omit the field tag
    /// entirely — never an empty payload — so a truncation landing on a field
    /// boundary cannot masquerade as a valid shorter encoding.
    fn opt_nested(&mut self, tag: u8, value: Option<Vec<u8>>) {
        if let Some(inner) = value {
            self.raw(tag, &inner);
        }
    }
}

struct TlvReader<'a> {
    fields: BTreeMap<u8, &'a [u8]>,
}

impl<'a> TlvReader<'a> {
    fn parse(data: &'a [u8]) -> Result<Self, DbError> {
        let mut fields = BTreeMap::new();
        let mut pos = 0usize;
        while pos < data.len() {
            let Some(&tag) = data.get(pos) else {
                return Err(corrupt("truncated field tag"));
            };
            pos += 1;
            if pos + 4 > data.len() {
                return Err(corrupt("truncated field length"));
            }
            let mut len_bytes = [0u8; 4];
            len_bytes.copy_from_slice(&data[pos..pos + 4]);
            let len = u32::from_be_bytes(len_bytes) as usize;
            pos += 4;
            if pos + len > data.len() {
                return Err(corrupt("truncated field payload"));
            }
            let payload = &data[pos..pos + len];
            pos += len;
            if fields.insert(tag, payload).is_some() {
                return Err(corrupt(format!("duplicate field tag {tag}")));
            }
        }
        Ok(Self { fields })
    }

    fn reject_unknown(&self, allowed: &[u8]) -> Result<(), DbError> {
        for tag in self.fields.keys() {
            if !allowed.contains(tag) {
                return Err(corrupt(format!("unknown field tag {tag}")));
            }
        }
        Ok(())
    }

    fn required(&self, tag: u8) -> Result<&'a [u8], DbError> {
        self.fields
            .get(&tag)
            .copied()
            .ok_or_else(|| corrupt(format!("missing required field tag {tag}")))
    }

    fn u8f(&self, tag: u8) -> Result<u8, DbError> {
        let payload = self.required(tag)?;
        if payload.len() != 1 {
            return Err(corrupt(format!("field {tag}: bad u8 width")));
        }
        Ok(payload[0])
    }

    fn boolf(&self, tag: u8) -> Result<bool, DbError> {
        match self.u8f(tag)? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(corrupt(format!("field {tag}: invalid bool tag {other}"))),
        }
    }

    fn u32f(&self, tag: u8) -> Result<u32, DbError> {
        let payload = self.required(tag)?;
        if payload.len() != 4 {
            return Err(corrupt(format!("field {tag}: bad u32 width")));
        }
        let mut bytes = [0u8; 4];
        bytes.copy_from_slice(payload);
        Ok(u32::from_be_bytes(bytes))
    }

    fn u64f(&self, tag: u8) -> Result<u64, DbError> {
        let payload = self.required(tag)?;
        if payload.len() != 8 {
            return Err(corrupt(format!("field {tag}: bad u64 width")));
        }
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(payload);
        Ok(u64::from_be_bytes(bytes))
    }

    fn i64f(&self, tag: u8) -> Result<i64, DbError> {
        Ok(self.u64f(tag)? as i64)
    }

    fn strf(&self, tag: u8) -> Result<String, DbError> {
        let payload = self.required(tag)?;
        String::from_utf8(payload.to_vec())
            .map_err(|_| corrupt(format!("field {tag}: invalid UTF-8")))
    }

    fn opt_i64f(&self, tag: u8) -> Result<Option<i64>, DbError> {
        match self.fields.get(&tag) {
            None => Ok(None),
            Some(_) => self.i64f(tag).map(Some),
        }
    }

    fn opt_u8f(&self, tag: u8) -> Result<Option<u8>, DbError> {
        match self.fields.get(&tag) {
            None => Ok(None),
            Some(_) => self.u8f(tag).map(Some),
        }
    }

    fn opt_strf(&self, tag: u8) -> Result<Option<String>, DbError> {
        match self.fields.get(&tag) {
            None => Ok(None),
            Some(_) => self.strf(tag).map(Some),
        }
    }

    fn opt_boolf(&self, tag: u8) -> Result<Option<bool>, DbError> {
        match self.fields.get(&tag) {
            None => Ok(None),
            Some(_) => self.boolf(tag).map(Some),
        }
    }

    fn opt_u64f(&self, tag: u8) -> Result<Option<u64>, DbError> {
        match self.fields.get(&tag) {
            None => Ok(None),
            Some(_) => self.u64f(tag).map(Some),
        }
    }
}

/// Encode a list of nested TLV objects as `count u32 BE` followed by each
/// length-prefixed object.
fn encode_nested_list(items: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(items.len() as u32).to_be_bytes());
    for item in items {
        out.extend_from_slice(&(item.len() as u32).to_be_bytes());
        out.extend_from_slice(item);
    }
    out
}

fn decode_nested_list(data: &[u8]) -> Result<Vec<Vec<u8>>, DbError> {
    if data.len() < 4 {
        return Err(corrupt("truncated nested list count"));
    }
    let mut count_bytes = [0u8; 4];
    count_bytes.copy_from_slice(&data[..4]);
    let count = u32::from_be_bytes(count_bytes) as usize;
    let mut pos = 4usize;
    let mut out = Vec::with_capacity(count.min(1024));
    for _ in 0..count {
        if pos + 4 > data.len() {
            return Err(corrupt("truncated nested list item length"));
        }
        let mut len_bytes = [0u8; 4];
        len_bytes.copy_from_slice(&data[pos..pos + 4]);
        let len = u32::from_be_bytes(len_bytes) as usize;
        pos += 4;
        if pos + len > data.len() {
            return Err(corrupt("truncated nested list item"));
        }
        out.push(data[pos..pos + len].to_vec());
        pos += len;
    }
    if pos != data.len() {
        return Err(corrupt("trailing bytes after nested list"));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// DataType — explicit variant tags, never declaration order
// ---------------------------------------------------------------------------

const TYPE_DECIMAL: u8 = 1;
const TYPE_INT64: u8 = 2;
const TYPE_FLOAT64: u8 = 3;
const TYPE_VARCHAR: u8 = 4;
const TYPE_TIMESTAMP: u8 = 5;
const TYPE_BYTES: u8 = 6;
const TYPE_BOOL: u8 = 7;
const TYPE_DATE: u8 = 8;
const TYPE_DATEONLY: u8 = 9;
const TYPE_JSON: u8 = 14;
const TYPE_UUID: u8 = 15;
const TYPE_UNSIGNED: u8 = 16;
const TYPE_ENUM: u8 = 17;
const TYPE_TIMESTAMP_LTZ: u8 = 18;
const TYPE_BLOB: u8 = 19;
const TYPE_COLLATED: u8 = 26;
const TYPE_YEAR: u8 = 27;
const TYPE_BIT: u8 = 28;
const TYPE_SET: u8 = 29;
const TYPE_GEOMETRY: u8 = 30;
const TYPE_TEXT: u8 = 20;
const TYPE_FLOAT32: u8 = 21;
const TYPE_BINARY_DECIMAL: u8 = 22;
const TYPE_RAW: u8 = 23;
const TYPE_LONG_RAW: u8 = 24;
const TYPE_ROWID: u8 = 25;

const TEXT_KINDS: [TextKind; 6] = [
    TextKind::Varchar2,
    TextKind::Char,
    TextKind::Nvarchar2,
    TextKind::Nchar,
    TextKind::Long,
    TextKind::Nclob,
];
const TYPE_TIMESTAMPTZ: u8 = 10;
const TYPE_TIME: u8 = 11;
const TYPE_INTERVAL_YM: u8 = 12;
const TYPE_INTERVAL_DS: u8 = 13;

pub fn encode_data_type(ty: &DataType) -> Vec<u8> {
    let mut out = Vec::new();
    match ty {
        DataType::Decimal { precision, scale } => {
            out.push(TYPE_DECIMAL);
            match precision {
                None => out.push(0),
                Some(p) => {
                    out.push(1);
                    out.push(*p);
                }
            }
            match scale {
                None => out.push(0),
                Some(s) => {
                    out.push(1);
                    out.push(*s as u8);
                }
            }
        }
        DataType::Int64 => out.push(TYPE_INT64),
        DataType::Float64 => out.push(TYPE_FLOAT64),
        DataType::Varchar { max_len } => {
            out.push(TYPE_VARCHAR);
            match max_len {
                None => out.push(0),
                Some(len) => {
                    out.push(1);
                    out.extend_from_slice(&len.to_be_bytes());
                }
            }
        }
        DataType::Timestamp { precision } => {
            out.push(TYPE_TIMESTAMP);
            out.push(*precision);
        }
        DataType::TimestampTz { precision } => {
            out.push(TYPE_TIMESTAMPTZ);
            out.push(*precision);
        }
        DataType::Time { precision } => {
            out.push(TYPE_TIME);
            out.push(*precision);
        }
        DataType::IntervalYm { precision } => {
            out.push(TYPE_INTERVAL_YM);
            out.push(*precision);
        }
        DataType::IntervalDs {
            day_precision,
            fraction_precision,
        } => {
            out.push(TYPE_INTERVAL_DS);
            out.push(*day_precision);
            out.push(*fraction_precision);
        }
        DataType::Date => out.push(TYPE_DATE),
        DataType::DateOnly => out.push(TYPE_DATEONLY),
        DataType::Bytes => out.push(TYPE_BYTES),
        DataType::Blob => out.push(TYPE_BLOB),
        DataType::Bool => out.push(TYPE_BOOL),
        DataType::Text(text) => {
            let kind = TEXT_KINDS.iter().position(|kind| *kind == text.kind);
            out.extend_from_slice(&[
                TYPE_TEXT,
                kind.expect("every text kind is listed") as u8,
                u8::from(text.bytes),
                u8::from(text.max_len.is_some()),
            ]);
            out.extend_from_slice(&text.max_len.unwrap_or(0).to_be_bytes());
        }
        DataType::Float32 => out.push(TYPE_FLOAT32),
        DataType::BinaryDecimal { bits } => {
            out.extend_from_slice(&[TYPE_BINARY_DECIMAL, *bits]);
        }
        DataType::Raw { max_len } => {
            out.push(TYPE_RAW);
            out.extend_from_slice(&max_len.to_be_bytes());
        }
        DataType::LongRaw => out.push(TYPE_LONG_RAW),
        DataType::RowId { universal } => {
            out.extend_from_slice(&[TYPE_ROWID, u8::from(*universal)]);
        }
        DataType::Json => out.push(TYPE_JSON),
        DataType::Uuid => out.push(TYPE_UUID),
        DataType::Unsigned { bits } => out.extend_from_slice(&[TYPE_UNSIGNED, *bits]),
        DataType::Collated { max_len, collation } => {
            out.push(TYPE_COLLATED);
            out.extend_from_slice(&collation.id().to_be_bytes());
            if let Some(len) = max_len {
                out.extend_from_slice(&len.to_be_bytes());
            }
        }
        DataType::Year => out.push(TYPE_YEAR),
        DataType::Bit { bits } => out.extend_from_slice(&[TYPE_BIT, *bits]),
        DataType::Geometry { shape, srid } => {
            out.extend_from_slice(&[TYPE_GEOMETRY, shape.wkb_type() as u8]);
            if let Some(srid) = srid {
                out.extend_from_slice(&srid.to_be_bytes());
            }
        }
        DataType::Enum { members } | DataType::Set { members } => {
            out.push(match ty {
                DataType::Set { .. } => TYPE_SET,
                _ => TYPE_ENUM,
            });
            for member in members {
                out.extend_from_slice(&(member.len() as u32).to_be_bytes());
                out.extend_from_slice(member.as_bytes());
            }
        }
        DataType::TimestampLtz { precision } => {
            out.extend_from_slice(&[TYPE_TIMESTAMP_LTZ, *precision]);
        }
    }
    out
}

/// Decode an optional u8: presence byte 0 = absent, 1 = present with the
/// value in the next byte(s). Returns the presence and remaining input.
fn decode_data_type(data: &[u8]) -> Result<DataType, DbError> {
    let Some((&tag, rest)) = data.split_first() else {
        return Err(corrupt("empty data type encoding"));
    };
    let no_trailing = |rest: &[u8], what: &str| {
        if rest.is_empty() {
            Ok(())
        } else {
            Err(corrupt(format!("trailing bytes in {what} type")))
        }
    };
    match tag {
        TYPE_DECIMAL => {
            let (precision, rest) = decode_opt_u8(rest, "decimal precision")?;
            let (scale, rest) = decode_opt_u8(rest, "decimal scale")?;
            no_trailing(rest, "decimal")?;
            Ok(DataType::Decimal {
                precision,
                scale: scale.map(|s| s as i8),
            })
        }
        TYPE_INT64 => {
            no_trailing(rest, "int64")?;
            Ok(DataType::Int64)
        }
        TYPE_FLOAT64 => {
            no_trailing(rest, "float64")?;
            Ok(DataType::Float64)
        }
        TYPE_VARCHAR => {
            let Some((&presence, rest)) = rest.split_first() else {
                return Err(corrupt("truncated varchar presence"));
            };
            match presence {
                0 => {
                    no_trailing(rest, "varchar")?;
                    Ok(DataType::Varchar { max_len: None })
                }
                1 => {
                    if rest.len() != 4 {
                        return Err(corrupt("bad varchar max_len width"));
                    }
                    let mut bytes = [0u8; 4];
                    bytes.copy_from_slice(rest);
                    Ok(DataType::Varchar {
                        max_len: Some(u32::from_be_bytes(bytes)),
                    })
                }
                other => Err(corrupt(format!("invalid varchar presence tag {other}"))),
            }
        }
        TYPE_TIMESTAMP => Ok(DataType::Timestamp {
            precision: decode_precision(rest)?,
        }),
        TYPE_TIMESTAMPTZ => Ok(DataType::TimestampTz {
            precision: decode_precision(rest)?,
        }),
        TYPE_TIME => Ok(DataType::Time {
            precision: decode_precision(rest)?,
        }),
        TYPE_INTERVAL_YM => Ok(DataType::IntervalYm {
            precision: decode_precision(rest)?,
        }),
        TYPE_INTERVAL_DS => match rest {
            [day, fraction] if *day <= 9 && *fraction <= 9 => Ok(DataType::IntervalDs {
                day_precision: *day,
                fraction_precision: *fraction,
            }),
            _ => Err(corrupt("bad interval precision")),
        },
        TYPE_DATE => {
            no_trailing(rest, "date")?;
            Ok(DataType::Date)
        }
        TYPE_DATEONLY => {
            no_trailing(rest, "dateonly")?;
            Ok(DataType::DateOnly)
        }
        TYPE_BYTES => {
            no_trailing(rest, "bytes")?;
            Ok(DataType::Bytes)
        }
        TYPE_BLOB => {
            no_trailing(rest, "blob")?;
            Ok(DataType::Blob)
        }
        TYPE_BOOL => {
            no_trailing(rest, "bool")?;
            Ok(DataType::Bool)
        }
        TYPE_TEXT => match rest {
            [kind, bytes @ (0 | 1), limited @ (0 | 1), length @ ..] if length.len() == 4 => {
                let kind = *TEXT_KINDS
                    .get(usize::from(*kind))
                    .ok_or_else(|| corrupt("unknown text kind"))?;
                let length = u32::from_be_bytes(length.try_into().expect("four bytes"));
                Ok(DataType::Text(TextType::new(
                    kind,
                    (*limited == 1).then_some(length),
                    *bytes == 1,
                )))
            }
            _ => Err(corrupt("bad text type")),
        },
        TYPE_FLOAT32 => {
            no_trailing(rest, "float32")?;
            Ok(DataType::Float32)
        }
        TYPE_BINARY_DECIMAL => match rest {
            [bits] if (1..=126).contains(bits) => Ok(DataType::BinaryDecimal { bits: *bits }),
            _ => Err(corrupt("bad binary precision")),
        },
        TYPE_RAW => Ok(DataType::Raw {
            max_len: u32::from_be_bytes(rest.try_into().map_err(|_| corrupt("bad raw length"))?),
        }),
        TYPE_LONG_RAW => {
            no_trailing(rest, "long raw")?;
            Ok(DataType::LongRaw)
        }
        TYPE_ROWID => match rest {
            [universal @ (0 | 1)] => Ok(DataType::RowId {
                universal: *universal == 1,
            }),
            _ => Err(corrupt("bad rowid type")),
        },
        TYPE_JSON => {
            no_trailing(rest, "json")?;
            Ok(DataType::Json)
        }
        TYPE_UUID => {
            no_trailing(rest, "uuid")?;
            Ok(DataType::Uuid)
        }
        TYPE_UNSIGNED => match rest {
            [bits] if *bits <= 64 => Ok(DataType::Unsigned { bits: *bits }),
            _ => Err(corrupt("bad unsigned width")),
        },
        TYPE_COLLATED => {
            let (id, rest) = rest
                .split_first_chunk::<2>()
                .ok_or_else(|| corrupt("truncated text collation"))?;
            let max_len = match rest {
                [] => None,
                [a, b, c, d] => Some(u32::from_be_bytes([*a, *b, *c, *d])),
                _ => return Err(corrupt("bad text length width")),
            };
            Ok(DataType::Collated {
                max_len,
                collation: decode_collation(u16::from_be_bytes(*id))?,
            })
        }
        TYPE_YEAR => {
            no_trailing(rest, "year")?;
            Ok(DataType::Year)
        }
        TYPE_BIT => match rest {
            [bits @ 1..=64] => Ok(DataType::Bit { bits: *bits }),
            _ => Err(corrupt("bad bit width")),
        },
        TYPE_GEOMETRY => {
            let (shape, srid) = match rest {
                [shape] => (shape, None),
                [shape, a, b, c, d] => (shape, Some(u32::from_be_bytes([*a, *b, *c, *d]))),
                _ => return Err(corrupt("bad geometry width")),
            };
            Ok(DataType::Geometry {
                shape: trixdb_core::GeometryShape::from_wkb_type(u32::from(*shape))
                    .ok_or_else(|| corrupt("unknown geometry shape"))?,
                srid,
            })
        }
        TYPE_ENUM | TYPE_SET => {
            let mut members = Vec::new();
            let mut rest = rest;
            while !rest.is_empty() {
                let (length, after) = rest
                    .split_first_chunk::<4>()
                    .ok_or_else(|| corrupt("truncated enum member"))?;
                let length = u32::from_be_bytes(*length) as usize;
                let text = after
                    .get(..length)
                    .and_then(|bytes| std::str::from_utf8(bytes).ok())
                    .ok_or_else(|| corrupt("bad enum member"))?;
                members.push(text.to_string());
                rest = &after[length..];
            }
            Ok(if tag == TYPE_SET {
                DataType::Set { members }
            } else {
                DataType::Enum { members }
            })
        }
        TYPE_TIMESTAMP_LTZ => Ok(DataType::TimestampLtz {
            precision: decode_precision(rest)?,
        }),
        other => Err(corrupt(format!("unknown data type tag {other}"))),
    }
}

fn decode_collation(id: u16) -> Result<trixdb_core::CollationId, DbError> {
    trixdb_core::CollationId::from_id(id).ok_or_else(|| corrupt(format!("unknown collation {id}")))
}

fn decode_precision(rest: &[u8]) -> Result<u8, DbError> {
    match rest {
        [precision] if *precision <= 9 => Ok(*precision),
        _ => Err(corrupt("bad timestamp precision")),
    }
}

/// Decode an optional u8: presence byte 0 = absent, 1 = present with the
/// value in the next byte. Returns the value and the remaining input.
fn decode_opt_u8<'a>(data: &'a [u8], what: &str) -> Result<(Option<u8>, &'a [u8]), DbError> {
    let Some((&presence, rest)) = data.split_first() else {
        return Err(corrupt(format!("truncated {what} presence")));
    };
    match presence {
        0 => Ok((None, rest)),
        1 => {
            let Some((&value, rest)) = rest.split_first() else {
                return Err(corrupt(format!("truncated {what} value")));
            };
            Ok((Some(value), rest))
        }
        other => Err(corrupt(format!("invalid {what} presence tag {other}"))),
    }
}

// ---------------------------------------------------------------------------
// Typed Domain codec (G11.B). Stable variant tags and field tags; never
// inferred from declaration order.
// ---------------------------------------------------------------------------

pub mod domain_tags {
    pub const DOMAIN_SIGNED: u8 = 1;
    pub const DOMAIN_UNSIGNED: u8 = 2;
    pub const DOMAIN_DECIMAL: u8 = 3;
    pub const DOMAIN_BINARY_FLOAT: u8 = 4;
    pub const DOMAIN_TEXT: u8 = 5;
    pub const DOMAIN_BINARY: u8 = 6;
    pub const DOMAIN_CALENDAR_DATE: u8 = 7;
    pub const DOMAIN_DATE_TIME: u8 = 8;
    pub const DOMAIN_TIME: u8 = 9;
    pub const DOMAIN_YEAR: u8 = 10;
    pub const DOMAIN_ENUM: u8 = 11;
    pub const DOMAIN_JSON: u8 = 12;
    pub const DOMAIN_UUID: u8 = 13;
    pub const DOMAIN_BOOL: u8 = 14;
    pub const DOMAIN_INTERVAL: u8 = 15;
    pub const DOMAIN_BIT: u8 = 16;
    pub const DOMAIN_SET: u8 = 17;
    pub const DOMAIN_GEOMETRY: u8 = 18;

    pub const FLOAT_F32: u8 = 1;
    pub const FLOAT_F64: u8 = 2;
    pub const SPECIAL_REJECT: u8 = 1;
    pub const SPECIAL_ALLOW_IEEE: u8 = 2;
    pub const UNIT_CHARACTERS: u8 = 1;
    pub const UNIT_BYTES: u8 = 2;
    pub const PAD_NONE: u8 = 1;
    pub const PAD_SPACE_RIGHT: u8 = 2;
    pub const PAD_ZERO_RIGHT: u8 = 3;
    pub const ZONE_LOCAL: u8 = 1;
    pub const ZONE_INSTANT: u8 = 2;
    pub const ZONE_STORED_OFFSET: u8 = 3;
    pub const INTERVAL_YEAR_TO_MONTH: u8 = 1;
    pub const INTERVAL_DAY_TO_SECOND: u8 = 2;
}

pub fn encode_domain(domain: &Domain) -> Vec<u8> {
    use domain_tags::*;
    use trixdb_core::domain::{FloatWidth, IntervalSpec, Pad, SpecialPolicy, ZonePolicy};
    let mut w = TlvWriter::default();
    match domain {
        Domain::Signed { bits } => {
            w.u8f(1, DOMAIN_SIGNED);
            w.u8f(2, *bits);
        }
        Domain::Unsigned { bits } => {
            w.u8f(1, DOMAIN_UNSIGNED);
            w.u8f(2, *bits);
        }
        Domain::Decimal { precision, scale } => {
            w.u8f(1, DOMAIN_DECIMAL);
            if let Some(precision) = precision {
                w.u8f(2, *precision);
            }
            if let Some(scale) = scale {
                w.raw(3, &scale.to_be_bytes());
            }
        }
        Domain::BinaryFloat { width, specials } => {
            w.u8f(1, DOMAIN_BINARY_FLOAT);
            w.u8f(
                2,
                match width {
                    FloatWidth::F32 => FLOAT_F32,
                    FloatWidth::F64 => FLOAT_F64,
                },
            );
            w.u8f(
                3,
                match specials {
                    SpecialPolicy::Reject => SPECIAL_REJECT,
                    SpecialPolicy::AllowIeee => SPECIAL_ALLOW_IEEE,
                },
            );
        }
        Domain::Text {
            limit,
            unit,
            padding,
            collation,
        } => {
            w.u8f(1, DOMAIN_TEXT);
            if let Some(limit) = limit {
                w.u32f(2, *limit);
            }
            w.u8f(
                3,
                match unit {
                    LengthUnit::Characters => UNIT_CHARACTERS,
                    LengthUnit::Bytes => UNIT_BYTES,
                },
            );
            w.u8f(
                4,
                match padding {
                    Pad::None => PAD_NONE,
                    Pad::SpaceRight => PAD_SPACE_RIGHT,
                    Pad::ZeroRight => PAD_ZERO_RIGHT,
                },
            );
            w.raw(5, &collation.id().to_be_bytes());
        }
        Domain::Binary { limit, padding } => {
            w.u8f(1, DOMAIN_BINARY);
            if let Some(limit) = limit {
                w.u32f(2, *limit);
            }
            w.u8f(
                3,
                match padding {
                    Pad::None => PAD_NONE,
                    Pad::SpaceRight => PAD_SPACE_RIGHT,
                    Pad::ZeroRight => PAD_ZERO_RIGHT,
                },
            );
        }
        Domain::CalendarDate => {
            w.u8f(1, DOMAIN_CALENDAR_DATE);
        }
        Domain::DateTime { precision, zone } => {
            w.u8f(1, DOMAIN_DATE_TIME);
            w.u8f(2, *precision);
            w.u8f(
                3,
                match zone {
                    ZonePolicy::Local => ZONE_LOCAL,
                    ZonePolicy::Instant => ZONE_INSTANT,
                    ZonePolicy::StoredOffset => ZONE_STORED_OFFSET,
                },
            );
        }
        Domain::Time { precision } => {
            w.u8f(1, DOMAIN_TIME);
            w.u8f(2, *precision);
        }
        Domain::Year { min, max, zero } => {
            w.u8f(1, DOMAIN_YEAR);
            w.raw(2, &min.to_be_bytes());
            w.raw(3, &max.to_be_bytes());
            w.boolf(4, *zero);
        }
        Domain::Bit { bits } => {
            w.u8f(1, DOMAIN_BIT);
            w.u8f(2, *bits);
        }
        Domain::Geometry => {
            w.u8f(1, DOMAIN_GEOMETRY);
        }
        Domain::Enum(members) | Domain::Set(members) => {
            w.u8f(
                1,
                match domain {
                    Domain::Set(_) => DOMAIN_SET,
                    _ => DOMAIN_ENUM,
                },
            );
            let mut payload = Vec::new();
            payload.extend_from_slice(&(members.len() as u32).to_be_bytes());
            for member in members {
                payload.extend_from_slice(&(member.len() as u32).to_be_bytes());
                payload.extend_from_slice(member.as_bytes());
            }
            w.raw(2, &payload);
        }
        Domain::Json => {
            w.u8f(1, DOMAIN_JSON);
        }
        Domain::Uuid => {
            w.u8f(1, DOMAIN_UUID);
        }
        Domain::Bool => {
            w.u8f(1, DOMAIN_BOOL);
        }
        Domain::Interval(spec) => {
            w.u8f(1, DOMAIN_INTERVAL);
            match spec {
                IntervalSpec::YearToMonth { year_precision } => {
                    w.u8f(2, INTERVAL_YEAR_TO_MONTH);
                    w.u8f(3, *year_precision);
                }
                IntervalSpec::DayToSecond {
                    day_precision,
                    frac_precision,
                } => {
                    w.u8f(2, INTERVAL_DAY_TO_SECOND);
                    w.u8f(3, *day_precision);
                    w.u8f(4, *frac_precision);
                }
            }
        }
    }
    w.out
}

pub fn decode_domain(data: &[u8]) -> Result<Domain, DbError> {
    use domain_tags::*;
    use trixdb_core::domain::{FloatWidth, IntervalSpec, SpecialPolicy, ZonePolicy};
    let r = TlvReader::parse(data)?;
    let tag = r.u8f(1)?;
    let domain = match tag {
        DOMAIN_SIGNED => {
            r.reject_unknown(&[1, 2])?;
            Domain::signed(r.u8f(2)?)?
        }
        DOMAIN_UNSIGNED => {
            r.reject_unknown(&[1, 2])?;
            Domain::unsigned(r.u8f(2)?)?
        }
        DOMAIN_DECIMAL => {
            r.reject_unknown(&[1, 2, 3])?;
            let precision = r.opt_u8f(2)?;
            let scale = match r.fields.get(&3) {
                None => None,
                Some(payload) if payload.len() == 2 => {
                    Some(i16::from_be_bytes([payload[0], payload[1]]))
                }
                Some(_) => return Err(corrupt("bad decimal scale width")),
            };
            Domain::decimal(precision, scale)?
        }
        DOMAIN_BINARY_FLOAT => {
            r.reject_unknown(&[1, 2, 3])?;
            let width = match r.u8f(2)? {
                FLOAT_F32 => FloatWidth::F32,
                FLOAT_F64 => FloatWidth::F64,
                other => return Err(corrupt(format!("unknown float width tag {other}"))),
            };
            let specials = match r.u8f(3)? {
                SPECIAL_REJECT => SpecialPolicy::Reject,
                SPECIAL_ALLOW_IEEE => SpecialPolicy::AllowIeee,
                other => return Err(corrupt(format!("unknown special policy tag {other}"))),
            };
            Domain::binary_float(width, specials)
        }
        DOMAIN_TEXT => {
            r.reject_unknown(&[1, 2, 3, 4, 5])?;
            let limit = match r.fields.get(&2) {
                None => None,
                Some(_) => Some(r.u32f(2)?),
            };
            let unit = match r.u8f(3)? {
                UNIT_CHARACTERS => LengthUnit::Characters,
                UNIT_BYTES => LengthUnit::Bytes,
                other => return Err(corrupt(format!("unknown text length unit tag {other}"))),
            };
            let padding = decode_pad_tag(r.u8f(4)?)?;
            let collation = match r.required(5)? {
                [high, low] => decode_collation(u16::from_be_bytes([*high, *low]))?,
                _ => return Err(corrupt("bad collation width")),
            };
            Domain::text(limit, unit, padding, collation)?
        }
        DOMAIN_BINARY => {
            r.reject_unknown(&[1, 2, 3])?;
            let limit = match r.fields.get(&2) {
                None => None,
                Some(_) => Some(r.u32f(2)?),
            };
            Domain::binary(limit, decode_pad_tag(r.u8f(3)?)?)?
        }
        DOMAIN_CALENDAR_DATE => {
            r.reject_unknown(&[1])?;
            Domain::calendar_date()
        }
        DOMAIN_DATE_TIME => {
            r.reject_unknown(&[1, 2, 3])?;
            let precision = r.u8f(2)?;
            let zone = match r.u8f(3)? {
                ZONE_LOCAL => ZonePolicy::Local,
                ZONE_INSTANT => ZonePolicy::Instant,
                ZONE_STORED_OFFSET => ZonePolicy::StoredOffset,
                other => return Err(corrupt(format!("unknown zone policy tag {other}"))),
            };
            Domain::date_time(precision, zone)?
        }
        DOMAIN_TIME => {
            r.reject_unknown(&[1, 2])?;
            Domain::time(r.u8f(2)?)?
        }
        DOMAIN_YEAR => {
            r.reject_unknown(&[1, 2, 3, 4])?;
            let min_bytes = r.required(2)?;
            let max_bytes = r.required(3)?;
            if min_bytes.len() != 2 || max_bytes.len() != 2 {
                return Err(corrupt("bad YEAR bound width"));
            }
            let min = u16::from_be_bytes([min_bytes[0], min_bytes[1]]);
            let max = u16::from_be_bytes([max_bytes[0], max_bytes[1]]);
            Domain::year(min, max, r.boolf(4)?)?
        }
        DOMAIN_BIT => {
            r.reject_unknown(&[1, 2])?;
            Domain::bit(r.u8f(2)?)?
        }
        DOMAIN_GEOMETRY => {
            r.reject_unknown(&[1])?;
            Domain::Geometry
        }
        DOMAIN_ENUM | DOMAIN_SET => {
            r.reject_unknown(&[1, 2])?;
            let payload = r.required(2)?;
            if payload.len() < 4 {
                return Err(corrupt("truncated enum member count"));
            }
            let mut count_bytes = [0u8; 4];
            count_bytes.copy_from_slice(&payload[..4]);
            let count = u32::from_be_bytes(count_bytes) as usize;
            let mut pos = 4usize;
            let mut members = Vec::with_capacity(count.min(256));
            for _ in 0..count {
                if pos + 4 > payload.len() {
                    return Err(corrupt("truncated enum member length"));
                }
                let mut len_bytes = [0u8; 4];
                len_bytes.copy_from_slice(&payload[pos..pos + 4]);
                let len = u32::from_be_bytes(len_bytes) as usize;
                pos += 4;
                let bytes = payload
                    .get(pos..pos + len)
                    .ok_or_else(|| corrupt("truncated enum member"))?;
                let member = std::str::from_utf8(bytes)
                    .map_err(|_| corrupt("invalid UTF-8 in enum member"))?;
                members.push(member.to_string());
                pos += len;
            }
            if pos != payload.len() {
                return Err(corrupt("trailing bytes after enum members"));
            }
            if tag == DOMAIN_SET {
                Domain::set_domain(members)?
            } else {
                Domain::enum_domain(members)?
            }
        }
        DOMAIN_JSON => {
            r.reject_unknown(&[1])?;
            Domain::Json
        }
        DOMAIN_UUID => {
            r.reject_unknown(&[1])?;
            Domain::Uuid
        }
        DOMAIN_BOOL => {
            r.reject_unknown(&[1])?;
            Domain::Bool
        }
        DOMAIN_INTERVAL => {
            r.reject_unknown(&[1, 2, 3, 4])?;
            let spec = match r.u8f(2)? {
                INTERVAL_YEAR_TO_MONTH => IntervalSpec::YearToMonth {
                    year_precision: r.u8f(3)?,
                },
                INTERVAL_DAY_TO_SECOND => IntervalSpec::DayToSecond {
                    day_precision: r.u8f(3)?,
                    frac_precision: r.u8f(4)?,
                },
                other => return Err(corrupt(format!("unknown interval kind tag {other}"))),
            };
            Domain::interval(spec)?
        }
        other => return Err(corrupt(format!("unknown domain variant tag {other}"))),
    };
    domain.validate()?;
    Ok(domain)
}

fn decode_pad_tag(tag: u8) -> Result<trixdb_core::domain::Pad, DbError> {
    use domain_tags::*;
    use trixdb_core::domain::Pad;
    match tag {
        PAD_NONE => Ok(Pad::None),
        PAD_SPACE_RIGHT => Ok(Pad::SpaceRight),
        PAD_ZERO_RIGHT => Ok(Pad::ZeroRight),
        other => Err(corrupt(format!("unknown padding tag {other}"))),
    }
}

// ---------------------------------------------------------------------------
// Nested object codecs
// ---------------------------------------------------------------------------

pub const COLUMN_FIELD_NAME: u8 = 1;
pub const COLUMN_FIELD_TYPE: u8 = 2;
pub const COLUMN_FIELD_NULLABLE: u8 = 3;
pub const COLUMN_FIELD_HIDDEN: u8 = 4;
pub const COLUMN_FIELD_DEFAULT: u8 = 5;
pub const COLUMN_FIELD_SPELLING: u8 = 6;
pub const COLUMN_FIELD_DECLARED: u8 = 7;
pub const COLUMN_FIELD_DOMAIN: u8 = 8;
pub const COLUMN_FIELD_DOMAIN_PROVENANCE: u8 = 9;
pub const COLUMN_FIELD_DEFAULT_CREATION: u8 = 10;
pub const COLUMN_FIELD_NOT_NULL_FROM_KEY: u8 = 11;
pub const COLUMN_FIELD_INVISIBLE: u8 = 12;
pub const COLUMN_FIELD_NOT_NULL: u8 = 13;
pub const COLUMN_FIELD_NOT_NULL_STATE: u8 = 14;

const PROVENANCE_CANONICAL: u8 = 1;
const PROVENANCE_DECLARATION: u8 = 2;
const PROVENANCE_LEGACY_UNKNOWN: u8 = 3;

fn encode_column(column: &ColumnDef) -> Vec<u8> {
    let mut w = TlvWriter::default();
    w.strf(COLUMN_FIELD_NAME, &column.name);
    w.raw(COLUMN_FIELD_TYPE, &encode_data_type(&column.data_type));
    w.boolf(COLUMN_FIELD_NULLABLE, column.nullable);
    if column.not_null_from_key {
        w.boolf(COLUMN_FIELD_NOT_NULL_FROM_KEY, true);
    }
    if let Some(constraint) = &column.not_null {
        w.strf(COLUMN_FIELD_NOT_NULL, &constraint.name);
        encode_constraint_state(&mut w, COLUMN_FIELD_NOT_NULL_STATE, constraint.state);
    }
    w.boolf(COLUMN_FIELD_HIDDEN, column.hidden);
    if column.invisible {
        w.boolf(COLUMN_FIELD_INVISIBLE, true);
    }
    if let Some(default) = &column.default_sql {
        w.strf(COLUMN_FIELD_DEFAULT, default);
    }
    if !column.spelling.is_empty() {
        w.strf(COLUMN_FIELD_SPELLING, &column.spelling);
    }
    if !column.declared.is_empty() {
        w.strf(COLUMN_FIELD_DECLARED, &column.declared);
    }
    w.raw(COLUMN_FIELD_DOMAIN, &encode_domain(&column.domain));
    w.u8f(
        COLUMN_FIELD_DOMAIN_PROVENANCE,
        match column.domain_provenance {
            DomainProvenance::CanonicalType => PROVENANCE_CANONICAL,
            DomainProvenance::Declaration => PROVENANCE_DECLARATION,
            DomainProvenance::LegacyUnknown => PROVENANCE_LEGACY_UNKNOWN,
        },
    );
    if let Some(creation) = &column.default_creation {
        w.raw(COLUMN_FIELD_DEFAULT_CREATION, &encode_creation(creation));
    }
    w.out
}

pub fn decode_column(data: &[u8]) -> Result<ColumnDef, DbError> {
    let r = TlvReader::parse(data)?;
    r.reject_unknown(&[
        COLUMN_FIELD_NAME,
        COLUMN_FIELD_TYPE,
        COLUMN_FIELD_NULLABLE,
        COLUMN_FIELD_HIDDEN,
        COLUMN_FIELD_DEFAULT,
        COLUMN_FIELD_SPELLING,
        COLUMN_FIELD_DECLARED,
        COLUMN_FIELD_DOMAIN,
        COLUMN_FIELD_DOMAIN_PROVENANCE,
        COLUMN_FIELD_DEFAULT_CREATION,
        COLUMN_FIELD_NOT_NULL_FROM_KEY,
        COLUMN_FIELD_INVISIBLE,
        COLUMN_FIELD_NOT_NULL,
        COLUMN_FIELD_NOT_NULL_STATE,
    ])?;
    let type_payload = r.required(COLUMN_FIELD_TYPE)?;
    let data_type = decode_data_type(type_payload)?;
    let declared = r.opt_strf(COLUMN_FIELD_DECLARED)?.unwrap_or_default();
    let (domain, domain_provenance) = match r.fields.get(&COLUMN_FIELD_DOMAIN) {
        Some(payload) => {
            let domain = decode_domain(payload)?;
            let provenance = match r.opt_u8f(COLUMN_FIELD_DOMAIN_PROVENANCE)? {
                Some(PROVENANCE_CANONICAL) | None => DomainProvenance::CanonicalType,
                Some(PROVENANCE_DECLARATION) => DomainProvenance::Declaration,
                Some(PROVENANCE_LEGACY_UNKNOWN) => DomainProvenance::LegacyUnknown,
                Some(other) => {
                    return Err(corrupt(format!("unknown domain provenance tag {other}")));
                }
            };
            (domain, provenance)
        }
        None => {
            if r.fields.contains_key(&COLUMN_FIELD_DOMAIN_PROVENANCE) {
                return Err(corrupt(
                    "domain provenance present without typed domain field",
                ));
            }
            // Legacy record: migrate once from stored canonical type and the
            // legacy declaration when present. Never consult the caller's
            // current dialect or invent a width.
            let declared_opt = if declared.is_empty() {
                None
            } else {
                Some(declared.as_str())
            };
            Domain::migrate_declared(&data_type, declared_opt)?
        }
    };
    let default_creation = r
        .fields
        .get(&COLUMN_FIELD_DEFAULT_CREATION)
        .map(|payload| decode_creation(payload))
        .transpose()?;
    let column = ColumnDef {
        name: r.strf(COLUMN_FIELD_NAME)?,
        data_type,
        nullable: r.boolf(COLUMN_FIELD_NULLABLE)?,
        not_null_from_key: r.fields.contains_key(&COLUMN_FIELD_NOT_NULL_FROM_KEY)
            && r.boolf(COLUMN_FIELD_NOT_NULL_FROM_KEY)?,
        not_null: match r.opt_strf(COLUMN_FIELD_NOT_NULL)? {
            Some(name) => Some(Box::new(crate::catalog::NotNullDef {
                name,
                state: decode_constraint_state(&r, COLUMN_FIELD_NOT_NULL_STATE)?,
            })),
            None => None,
        },
        hidden: r.boolf(COLUMN_FIELD_HIDDEN)?,
        invisible: r.opt_boolf(COLUMN_FIELD_INVISIBLE)?.unwrap_or(false),
        default_sql: r.opt_strf(COLUMN_FIELD_DEFAULT)?,
        // Absent on objects persisted before spelling capture: the canonical
        // key is the correct fallback spelling for them.
        spelling: r.opt_strf(COLUMN_FIELD_SPELLING)?.unwrap_or_default(),
        declared,
        domain,
        domain_provenance,
        default_creation,
    };
    column.validate_domain()?;
    Ok(column)
}

fn encode_index_column(column: &IndexColumnDef) -> Vec<u8> {
    let mut w = TlvWriter::default();
    w.u32f(1, column.column_idx as u32);
    w.boolf(2, column.desc);
    if let Some(prefix) = column.prefix {
        w.u32f(3, prefix);
    }
    w.out
}

fn decode_index_column(data: &[u8]) -> Result<IndexColumnDef, DbError> {
    let r = TlvReader::parse(data)?;
    r.reject_unknown(&[1, 2, 3])?;
    Ok(IndexColumnDef {
        column_idx: r.u32f(1)? as usize,
        desc: r.boolf(2)?,
        prefix: r.fields.contains_key(&3).then(|| r.u32f(3)).transpose()?,
    })
}

const INDEX_KIND_PRIMARY_ALIAS: u8 = 1;
const INDEX_KIND_SECONDARY: u8 = 2;
const INDEX_KIND_FULLTEXT: u8 = 3;

fn encode_index(index: &IndexDef) -> Vec<u8> {
    let mut w = TlvWriter::default();
    w.u32f(1, index.id);
    w.strf(2, &index.name);
    let columns: Vec<Vec<u8>> = index.columns.iter().map(encode_index_column).collect();
    w.raw(3, &encode_nested_list(&columns));
    w.boolf(4, index.unique);
    w.u8f(
        5,
        match index.kind {
            crate::catalog::IndexKind::PrimaryAlias => INDEX_KIND_PRIMARY_ALIAS,
            crate::catalog::IndexKind::Secondary => INDEX_KIND_SECONDARY,
            crate::catalog::IndexKind::Fulltext => INDEX_KIND_FULLTEXT,
        },
    );
    w.u8f(
        6,
        match index.nulls {
            trixdb_core::UniqueNulls::ExemptAllNull => 1,
            trixdb_core::UniqueNulls::ExemptAnyNull => 2,
        },
    );
    if !index.spelling.is_empty() {
        w.strf(7, &index.spelling);
    }
    if let Some(provenance) = index.constraint {
        w.u8f(
            8,
            match provenance {
                crate::catalog::ConstraintProvenance::PrimaryKey => 1,
                crate::catalog::ConstraintProvenance::Unique => 2,
            },
        );
    }
    encode_constraint_state(&mut w, 9, index.state);
    let attributes = &index.attributes;
    if !attributes.comment.is_empty() {
        w.strf(10, &attributes.comment);
    }
    if attributes.invisible {
        w.boolf(11, true);
    }
    if attributes.supports_key {
        w.boolf(12, true);
    }
    if let Some(key) = &index.key_index {
        w.strf(13, &key.name);
        w.boolf(14, key.owned);
        w.boolf(15, key.unique);
    }
    if attributes.spatial {
        w.boolf(16, true);
    }
    w.out
}

fn decode_index(data: &[u8]) -> Result<IndexDef, DbError> {
    let r = TlvReader::parse(data)?;
    r.reject_unknown(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16])?;
    let columns = decode_nested_list(r.required(3)?)?
        .iter()
        .map(|item| decode_index_column(item))
        .collect::<Result<Vec<_>, _>>()?;
    // The kind tag is required in new writes; absent means Secondary only
    // because the format has never been deployed and nothing older exists.
    let kind = match r.fields.get(&5) {
        None => crate::catalog::IndexKind::Secondary,
        Some(_) => match r.u8f(5)? {
            INDEX_KIND_PRIMARY_ALIAS => crate::catalog::IndexKind::PrimaryAlias,
            INDEX_KIND_SECONDARY => crate::catalog::IndexKind::Secondary,
            INDEX_KIND_FULLTEXT => crate::catalog::IndexKind::Fulltext,
            other => return Err(corrupt(format!("unknown index kind tag {other}"))),
        },
    };
    let nulls = match r.fields.get(&6) {
        // Absent means pre-policy encoding; the conservative legacy behavior
        // was any-NULL exemption. No deployed stores exist either way.
        None => trixdb_core::UniqueNulls::ExemptAnyNull,
        Some(_) => match r.u8f(6)? {
            1 => trixdb_core::UniqueNulls::ExemptAllNull,
            2 => trixdb_core::UniqueNulls::ExemptAnyNull,
            other => return Err(corrupt(format!("unknown unique-nulls tag {other}"))),
        },
    };
    let constraint = match r.opt_u8f(8)? {
        None => None,
        Some(1) => Some(crate::catalog::ConstraintProvenance::PrimaryKey),
        Some(2) => Some(crate::catalog::ConstraintProvenance::Unique),
        Some(other) => {
            return Err(corrupt(format!(
                "unknown constraint-provenance tag {other}"
            )));
        }
    };
    Ok(IndexDef {
        id: r.u32f(1)?,
        name: r.strf(2)?,
        columns,
        unique: r.boolf(4)?,
        kind,
        nulls,
        spelling: r.opt_strf(7)?.unwrap_or_default(),
        constraint,
        state: decode_constraint_state(&r, 9)?,
        attributes: crate::catalog::IndexAttributes {
            comment: r.opt_strf(10)?.unwrap_or_default(),
            invisible: r.opt_boolf(11)?.unwrap_or(false),
            supports_key: r.opt_boolf(12)?.unwrap_or(false),
            spatial: r.opt_boolf(16)?.unwrap_or(false),
        },
        key_index: match r.opt_strf(13)? {
            Some(name) => Some(crate::catalog::KeyIndexRef {
                name,
                owned: r.boolf(14)?,
                unique: r.boolf(15)?,
            }),
            None => None,
        },
    })
}

/// One bit per flag, with the written meaning of zero the usual state.
fn encode_constraint_state(w: &mut TlvWriter, tag: u8, state: trixdb_core::ConstraintState) {
    let bits = u8::from(!state.enabled)
        | u8::from(!state.validated) << 1
        | u8::from(state.deferrable) << 2
        | u8::from(state.deferred) << 3
        | u8::from(state.rely) << 4;
    if bits != 0 {
        w.u8f(tag, bits);
    }
}

fn decode_constraint_state(
    r: &TlvReader<'_>,
    tag: u8,
) -> Result<trixdb_core::ConstraintState, DbError> {
    let bits = r.opt_u8f(tag)?.unwrap_or(0);
    if bits >= 1 << 5 {
        return Err(corrupt(format!("unknown constraint state {bits}")));
    }
    let flag = |at: u8| bits & (1 << at) != 0;
    Ok(trixdb_core::ConstraintState {
        enabled: !flag(0),
        validated: !flag(1),
        deferrable: flag(2),
        deferred: flag(3),
        rely: flag(4),
    })
}

const UNIT_HOUR: u8 = 1;
const UNIT_DAY: u8 = 2;
const UNIT_MONTH: u8 = 3;
const UNIT_YEAR: u8 = 4;

fn encode_unit(unit: IntervalUnit) -> u8 {
    match unit {
        IntervalUnit::Hour => UNIT_HOUR,
        IntervalUnit::Day => UNIT_DAY,
        IntervalUnit::Month => UNIT_MONTH,
        IntervalUnit::Year => UNIT_YEAR,
    }
}

fn decode_unit(tag: u8) -> Result<IntervalUnit, DbError> {
    match tag {
        UNIT_HOUR => Ok(IntervalUnit::Hour),
        UNIT_DAY => Ok(IntervalUnit::Day),
        UNIT_MONTH => Ok(IntervalUnit::Month),
        UNIT_YEAR => Ok(IntervalUnit::Year),
        other => Err(corrupt(format!("unknown interval unit tag {other}"))),
    }
}

// ---------------------------------------------------------------------------
// Partition values, bounds and table partitioning schemes
// ---------------------------------------------------------------------------

const PARTITION_SPEC_FORMAT_V2: u8 = 2;
const PARTITION_META_FORMAT_V2: u8 = 2;

const SPEC_KIND_INTERVAL: u8 = 1;
const SPEC_KIND_FIXED: u8 = 2;

const KEY_FUNCTION_NONE: u8 = 0;
const KEY_FUNCTION_YEAR: u8 = 1;
const KEY_FUNCTION_MONTH: u8 = 2;
const KEY_FUNCTION_DAY: u8 = 3;
const KEY_FUNCTION_TO_DAYS: u8 = 4;

fn encode_key_function(function: PartitionKeyFunction) -> u8 {
    match function {
        PartitionKeyFunction::None => KEY_FUNCTION_NONE,
        PartitionKeyFunction::Year => KEY_FUNCTION_YEAR,
        PartitionKeyFunction::Month => KEY_FUNCTION_MONTH,
        PartitionKeyFunction::Day => KEY_FUNCTION_DAY,
        PartitionKeyFunction::ToDays => KEY_FUNCTION_TO_DAYS,
    }
}

fn decode_key_function(tag: u8) -> Result<PartitionKeyFunction, DbError> {
    match tag {
        KEY_FUNCTION_NONE => Ok(PartitionKeyFunction::None),
        KEY_FUNCTION_YEAR => Ok(PartitionKeyFunction::Year),
        KEY_FUNCTION_MONTH => Ok(PartitionKeyFunction::Month),
        KEY_FUNCTION_DAY => Ok(PartitionKeyFunction::Day),
        KEY_FUNCTION_TO_DAYS => Ok(PartitionKeyFunction::ToDays),
        other => Err(corrupt(format!(
            "unknown partition key function tag {other}"
        ))),
    }
}

fn encode_partition_method(method: PartitionMethod) -> u8 {
    match method {
        PartitionMethod::Range => 1,
        PartitionMethod::RangeColumns => 2,
        PartitionMethod::List => 3,
        PartitionMethod::ListColumns => 4,
        PartitionMethod::Hash => 5,
        PartitionMethod::LinearHash => 6,
        PartitionMethod::Key => 7,
        PartitionMethod::LinearKey => 8,
    }
}

fn decode_partition_method(tag: u8) -> Result<PartitionMethod, DbError> {
    match tag {
        1 => Ok(PartitionMethod::Range),
        2 => Ok(PartitionMethod::RangeColumns),
        3 => Ok(PartitionMethod::List),
        4 => Ok(PartitionMethod::ListColumns),
        5 => Ok(PartitionMethod::Hash),
        6 => Ok(PartitionMethod::LinearHash),
        7 => Ok(PartitionMethod::Key),
        8 => Ok(PartitionMethod::LinearKey),
        other => Err(corrupt(format!("unknown partition method tag {other}"))),
    }
}

/// Typed partition values use a self-delimiting tag-plus-payload encoding.
/// Unlike SQL text rendering this preserves the exact `Value` variant; unlike
/// ordered key bytes it does not conflate values at domain equality.
fn encode_partition_value(value: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    match value {
        Value::Null => out.push(0),
        Value::Bool(v) => {
            out.push(1);
            out.push(u8::from(*v));
        }
        Value::Int64(v) => {
            out.push(2);
            out.extend_from_slice(&v.to_be_bytes());
        }
        Value::Float64(v) => {
            out.push(3);
            out.extend_from_slice(&v.to_bits().to_be_bytes());
        }
        Value::Decimal(v) => {
            out.push(4);
            out.extend_from_slice(v.to_string().as_bytes());
        }
        Value::Varchar(v) => {
            out.push(5);
            out.extend_from_slice(v.as_bytes());
        }
        Value::Timestamp(v) => {
            out.push(6);
            out.extend_from_slice(&v.to_be_bytes());
        }
        Value::Bytes(v) => {
            out.push(7);
            out.extend_from_slice(v);
        }
        Value::TimestampTz {
            utc_micros,
            offset_minutes,
        } => {
            out.push(8);
            out.extend_from_slice(&utc_micros.to_be_bytes());
            out.extend_from_slice(&offset_minutes.to_be_bytes());
        }
        Value::Time(v) => {
            out.push(9);
            out.extend_from_slice(&v.to_be_bytes());
        }
        Value::IntervalYm(v) => {
            out.push(10);
            out.extend_from_slice(&v.to_be_bytes());
        }
        Value::IntervalDs(v) => {
            out.push(11);
            out.extend_from_slice(&v.to_be_bytes());
        }
        Value::Uuid(v) => {
            out.push(12);
            out.extend_from_slice(v);
        }
    }
    out
}

fn decode_partition_value(data: &[u8]) -> Result<Value, DbError> {
    let Some((&tag, rest)) = data.split_first() else {
        return Err(corrupt("empty partition value"));
    };
    let fixed = |width: usize| -> Result<&[u8], DbError> {
        if rest.len() == width {
            Ok(rest)
        } else {
            Err(corrupt("bad partition value width"))
        }
    };
    match tag {
        0 if rest.is_empty() => Ok(Value::Null),
        1 => match fixed(1)?[0] {
            0 => Ok(Value::Bool(false)),
            1 => Ok(Value::Bool(true)),
            other => Err(corrupt(format!("invalid partition bool tag {other}"))),
        },
        2 => {
            let bytes: [u8; 8] = fixed(8)?.try_into().expect("width checked");
            Ok(Value::Int64(i64::from_be_bytes(bytes)))
        }
        3 => {
            let bytes: [u8; 8] = fixed(8)?.try_into().expect("width checked");
            Ok(Value::Float64(f64::from_bits(u64::from_be_bytes(bytes))))
        }
        4 => {
            let text =
                std::str::from_utf8(rest).map_err(|_| corrupt("partition decimal is not UTF-8"))?;
            Ok(Value::Decimal(trixdb_core::numeric::parse_exact_decimal(
                text,
            )?))
        }
        5 => {
            let text =
                std::str::from_utf8(rest).map_err(|_| corrupt("partition text is not UTF-8"))?;
            Ok(Value::Varchar(text.to_string()))
        }
        6 => {
            let bytes: [u8; 8] = fixed(8)?.try_into().expect("width checked");
            Ok(Value::Timestamp(i64::from_be_bytes(bytes)))
        }
        7 => Ok(Value::Bytes(rest.to_vec())),
        8 => {
            if rest.len() != 10 {
                return Err(corrupt("bad partition timestamptz width"));
            }
            Ok(Value::TimestampTz {
                utc_micros: i64::from_be_bytes(rest[..8].try_into().expect("width checked")),
                offset_minutes: i16::from_be_bytes(rest[8..10].try_into().expect("width checked")),
            })
        }
        9 => {
            let bytes: [u8; 8] = fixed(8)?.try_into().expect("width checked");
            Ok(Value::Time(i64::from_be_bytes(bytes)))
        }
        10 => {
            let bytes: [u8; 4] = fixed(4)?.try_into().expect("width checked");
            Ok(Value::IntervalYm(i32::from_be_bytes(bytes)))
        }
        11 => {
            let bytes: [u8; 8] = fixed(8)?.try_into().expect("width checked");
            Ok(Value::IntervalDs(i64::from_be_bytes(bytes)))
        }
        12 => {
            let bytes: [u8; 16] = fixed(16)?.try_into().expect("width checked");
            Ok(Value::Uuid(bytes))
        }
        other => Err(corrupt(format!("unknown partition value tag {other}"))),
    }
}

fn encode_bound_value(value: &PartitionBoundValue) -> Vec<u8> {
    let mut w = TlvWriter::default();
    match value {
        PartitionBoundValue::Value(value) => {
            w.u8f(1, 1);
            w.raw(2, &encode_partition_value(value));
        }
        PartitionBoundValue::MaxValue => w.u8f(1, 2),
    }
    w.out
}

fn decode_bound_value(data: &[u8]) -> Result<PartitionBoundValue, DbError> {
    let r = TlvReader::parse(data)?;
    r.reject_unknown(&[1, 2])?;
    match r.u8f(1)? {
        1 => Ok(PartitionBoundValue::Value(decode_partition_value(
            r.required(2)?,
        )?)),
        2 => {
            if r.fields.contains_key(&2) {
                return Err(corrupt("MAXVALUE partition bound carries a value"));
            }
            Ok(PartitionBoundValue::MaxValue)
        }
        other => Err(corrupt(format!("unknown range bound value tag {other}"))),
    }
}

fn encode_value_tuple(values: &[Value]) -> Vec<u8> {
    let items: Vec<Vec<u8>> = values.iter().map(encode_partition_value).collect();
    encode_nested_list(&items)
}

fn decode_value_tuple(data: &[u8]) -> Result<Vec<Value>, DbError> {
    decode_nested_list(data)?
        .iter()
        .map(|item| decode_partition_value(item))
        .collect()
}

fn encode_partition_bounds(bounds: &PartitionBounds) -> Vec<u8> {
    let mut w = TlvWriter::default();
    match bounds {
        PartitionBounds::Timestamp {
            low_bound,
            high_bound,
        } => {
            w.u8f(1, 1);
            w.i64f(2, *low_bound);
            w.i64f(3, *high_bound);
        }
        PartitionBounds::RangeUpper(values) => {
            w.u8f(1, 2);
            let items: Vec<Vec<u8>> = values.iter().map(encode_bound_value).collect();
            w.raw(4, &encode_nested_list(&items));
        }
        PartitionBounds::List { values, default } => {
            w.u8f(1, 3);
            let items: Vec<Vec<u8>> = values
                .iter()
                .map(|tuple| encode_value_tuple(tuple))
                .collect();
            w.raw(5, &encode_nested_list(&items));
            if *default {
                w.boolf(6, true);
            }
        }
        PartitionBounds::Hash { index } => {
            w.u8f(1, 4);
            w.u32f(7, *index);
        }
    }
    w.out
}

fn decode_partition_bounds(data: &[u8]) -> Result<PartitionBounds, DbError> {
    let r = TlvReader::parse(data)?;
    r.reject_unknown(&[1, 2, 3, 4, 5, 6, 7])?;
    match r.u8f(1)? {
        1 => {
            for tag in [4, 5, 6, 7] {
                if r.fields.contains_key(&tag) {
                    return Err(corrupt(
                        "timestamp partition bound carries unrelated fields",
                    ));
                }
            }
            let low_bound = r.i64f(2)?;
            let high_bound = r.i64f(3)?;
            if low_bound > high_bound {
                return Err(corrupt(
                    "timestamp partition has low bound above high bound",
                ));
            }
            Ok(PartitionBounds::Timestamp {
                low_bound,
                high_bound,
            })
        }
        2 => {
            for tag in [2, 3, 5, 6, 7] {
                if r.fields.contains_key(&tag) {
                    return Err(corrupt("range partition bound carries unrelated fields"));
                }
            }
            let values = decode_nested_list(r.required(4)?)?
                .iter()
                .map(|item| decode_bound_value(item))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(PartitionBounds::RangeUpper(values))
        }
        3 => {
            for tag in [2, 3, 4, 7] {
                if r.fields.contains_key(&tag) {
                    return Err(corrupt("list partition bound carries unrelated fields"));
                }
            }
            let values = match r.fields.get(&5) {
                None => Vec::new(),
                Some(payload) => decode_nested_list(payload)?
                    .iter()
                    .map(|tuple| decode_value_tuple(tuple))
                    .collect::<Result<Vec<_>, _>>()?,
            };
            let default = r.opt_boolf(6)?.unwrap_or(false);
            if default && !values.is_empty() {
                return Err(corrupt("default list partition carries explicit values"));
            }
            Ok(PartitionBounds::List { values, default })
        }
        4 => {
            for tag in [2, 3, 4, 5, 6] {
                if r.fields.contains_key(&tag) {
                    return Err(corrupt("hash partition bound carries unrelated fields"));
                }
            }
            Ok(PartitionBounds::Hash { index: r.u32f(7)? })
        }
        other => Err(corrupt(format!("unknown partition bounds tag {other}"))),
    }
}

fn encode_key_component(component: &PartitionKeyComponent) -> Vec<u8> {
    let mut w = TlvWriter::default();
    w.u32f(1, component.column_idx as u32);
    w.u8f(2, encode_key_function(component.function));
    w.out
}

fn decode_key_component(data: &[u8]) -> Result<PartitionKeyComponent, DbError> {
    let r = TlvReader::parse(data)?;
    r.reject_unknown(&[1, 2])?;
    Ok(PartitionKeyComponent {
        column_idx: r.u32f(1)? as usize,
        function: decode_key_function(r.u8f(2)?)?,
    })
}

/// One kind byte, then the per-column storage widths of a MySQL `KEY` hash.
fn encode_hashing(hashing: &PartitionHashing) -> Vec<u8> {
    match hashing {
        PartitionHashing::Stable => vec![1],
        PartitionHashing::MysqlValue => vec![2],
        PartitionHashing::MysqlKey { widths } => {
            let mut out = Vec::with_capacity(1 + widths.len());
            out.push(3);
            out.extend_from_slice(widths);
            out
        }
    }
}

fn decode_hashing(bytes: &[u8], key_len: usize) -> Result<PartitionHashing, DbError> {
    match bytes {
        [1] => Ok(PartitionHashing::Stable),
        [2] => Ok(PartitionHashing::MysqlValue),
        [3, widths @ ..]
            if widths.len() == key_len && widths.iter().all(|w| matches!(w, 1..=8)) =>
        {
            Ok(PartitionHashing::MysqlKey {
                widths: widths.to_vec(),
            })
        }
        _ => Err(corrupt("bad partition hashing")),
    }
}

fn encode_null_order(null_order: PartitionNullOrder) -> u8 {
    match null_order {
        PartitionNullOrder::Low => 1,
        PartitionNullOrder::High => 2,
    }
}

fn decode_null_order(tag: u8) -> Result<PartitionNullOrder, DbError> {
    match tag {
        1 => Ok(PartitionNullOrder::Low),
        2 => Ok(PartitionNullOrder::High),
        other => Err(corrupt(format!(
            "unknown partition NULL ordering tag {other}"
        ))),
    }
}

/// Encode the table-owned partitioning scheme.
///
/// The nested payload is explicitly format-tagged at field zero. Payloads
/// without field zero are the legacy v1 interval encoding `(1=column,
/// 2=unit, 3=count, 4=retention, 5=transition)` and continue to decode as
/// `PartitionSpec::Interval`. New payloads never reuse that ambiguity: their
/// variant and variant-specific fields are validated under format v2.
fn encode_partition_spec(spec: &PartitionSpec) -> Vec<u8> {
    let mut w = TlvWriter::default();
    w.u8f(0, PARTITION_SPEC_FORMAT_V2);
    match spec {
        PartitionSpec::Interval {
            column_idx,
            interval_unit,
            interval_count,
            retention,
            transition_bound,
        } => {
            w.u8f(1, SPEC_KIND_INTERVAL);
            w.u32f(2, *column_idx as u32);
            w.u8f(3, encode_unit(*interval_unit));
            w.u32f(4, *interval_count);
            if let Some((unit, count)) = retention {
                let mut inner = Vec::with_capacity(5);
                inner.push(encode_unit(*unit));
                inner.extend_from_slice(&count.to_be_bytes());
                w.raw(5, &inner);
            }
            if let Some(bound) = transition_bound {
                w.i64f(6, *bound);
            }
        }
        PartitionSpec::Fixed {
            method,
            key,
            partition_count,
            null_order,
            hashing,
        } => {
            w.u8f(1, SPEC_KIND_FIXED);
            w.u8f(7, encode_partition_method(*method));
            w.u32f(8, *partition_count);
            let items: Vec<Vec<u8>> = key.iter().map(encode_key_component).collect();
            w.raw(9, &encode_nested_list(&items));
            w.u8f(10, encode_null_order(*null_order));
            w.raw(11, &encode_hashing(hashing));
        }
    }
    w.out
}

fn decode_retention(payload: &[u8]) -> Result<(IntervalUnit, u32), DbError> {
    if payload.len() != 5 {
        return Err(corrupt("bad retention payload width"));
    }
    let unit = decode_unit(payload[0])?;
    let mut bytes = [0u8; 4];
    bytes.copy_from_slice(&payload[1..5]);
    Ok((unit, u32::from_be_bytes(bytes)))
}

fn decode_partition_spec(data: &[u8]) -> Result<PartitionSpec, DbError> {
    let r = TlvReader::parse(data)?;
    if !r.fields.contains_key(&0) {
        // Legacy v1 interval spec: fields 1..5 exactly as persisted by the
        // original interval-only catalog. No fixed-shape field is accepted here.
        r.reject_unknown(&[1, 2, 3, 4, 5])?;
        let retention = r
            .fields
            .get(&4)
            .map(|payload| decode_retention(payload))
            .transpose()?;
        return Ok(PartitionSpec::Interval {
            column_idx: r.u32f(1)? as usize,
            interval_unit: decode_unit(r.u8f(2)?)?,
            interval_count: r.u32f(3)?,
            retention,
            transition_bound: r.opt_i64f(5)?,
        });
    }

    r.reject_unknown(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11])?;
    if r.u8f(0)? != PARTITION_SPEC_FORMAT_V2 {
        return Err(corrupt("unsupported partition spec format"));
    }
    match r.u8f(1)? {
        SPEC_KIND_INTERVAL => {
            for tag in [7, 8, 9, 10, 11] {
                if r.fields.contains_key(&tag) {
                    return Err(corrupt("interval partition spec carries fixed fields"));
                }
            }
            let retention = r
                .fields
                .get(&5)
                .map(|payload| decode_retention(payload))
                .transpose()?;
            Ok(PartitionSpec::Interval {
                column_idx: r.u32f(2)? as usize,
                interval_unit: decode_unit(r.u8f(3)?)?,
                interval_count: r.u32f(4)?,
                retention,
                transition_bound: r.opt_i64f(6)?,
            })
        }
        SPEC_KIND_FIXED => {
            for tag in [2, 3, 4, 5, 6] {
                if r.fields.contains_key(&tag) {
                    return Err(corrupt("fixed partition spec carries interval fields"));
                }
            }
            let method = decode_partition_method(r.u8f(7)?)?;
            let partition_count = r.u32f(8)?;
            if method.is_hash() != (partition_count != 0) {
                return Err(corrupt(
                    "partition count does not match the partition method",
                ));
            }
            let key = decode_nested_list(r.required(9)?)?
                .iter()
                .map(|item| decode_key_component(item))
                .collect::<Result<Vec<_>, _>>()?;
            if key.is_empty() {
                return Err(corrupt("fixed partition spec has no key components"));
            }
            let hashing = decode_hashing(r.required(11)?, key.len())?;
            Ok(PartitionSpec::Fixed {
                method,
                key,
                hashing,
                partition_count,
                null_order: decode_null_order(r.u8f(10)?)?,
            })
        }
        other => Err(corrupt(format!("unknown partition spec kind {other}"))),
    }
}

// ---------------------------------------------------------------------------
// Top-level object codecs with envelope
// ---------------------------------------------------------------------------

fn envelope(kind: u8, body: Vec<u8>) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 2);
    out.push(CATALOG_FORMAT_VERSION);
    out.push(kind);
    out.extend_from_slice(&body);
    out
}

fn open_envelope(data: &[u8], expected_kind: u8) -> Result<&[u8], DbError> {
    if data.len() < 2 {
        return Err(corrupt("truncated catalog envelope"));
    }
    if data[0] != CATALOG_FORMAT_VERSION {
        return Err(corrupt(format!(
            "unsupported catalog format version {}",
            data[0]
        )));
    }
    if data[1] != expected_kind {
        return Err(corrupt(format!(
            "catalog object kind mismatch: expected {expected_kind}, found {}",
            data[1]
        )));
    }
    Ok(&data[2..])
}

fn encode_creation(creation: &crate::creation::CreationContext) -> Vec<u8> {
    let mut w = TlvWriter::default();
    w.raw(
        1,
        &[match creation.dialect {
            trixdb_core::Dialect::Oracle => 1u8,
            trixdb_core::Dialect::MySql => 2u8,
        }],
    );
    w.strf(2, &creation.schema);
    w.raw(3, &[u8::from(creation.empty_string_as_null)]);
    if !creation.settings.is_default() {
        w.raw(4, &encode_bind_settings(&creation.settings));
    }
    if creation.owner_id != 0 {
        w.u64f(5, creation.owner_id);
    }
    if creation.strict_vendor {
        w.raw(6, &[1]);
    }
    if creation.mysql != crate::creation::MySqlLanguage::default() {
        w.u64f(7, creation.mysql.modes.0);
        w.u32f(8, u32::from(creation.mysql.collation.id()));
        w.u32f(9, u32::from(creation.mysql.client.id()));
    }
    match creation.release {
        trixdb_core::Release::Current => {}
        trixdb_core::Release::Oracle11 => w.raw(10, &[11]),
    }
    w.out
}

fn encode_bind_settings(settings: &crate::creation::BindSettings) -> Vec<u8> {
    let mut w = TlvWriter::default();
    if let Some(format) = &settings.date_format {
        w.strf(1, format);
    }
    if let Some(format) = &settings.timestamp_format {
        w.strf(2, format);
    }
    w.i64f(3, i64::from(settings.time_zone_minutes));
    if let Some(region) = &settings.time_zone_region {
        w.strf(4, region);
    }
    w.out
}

fn decode_bind_settings(data: &[u8]) -> Result<crate::creation::BindSettings, DbError> {
    let r = TlvReader::parse(data)?;
    r.reject_unknown(&[1, 2, 3, 4])?;
    let minutes = r.opt_i64f(3)?.unwrap_or(0);
    let time_zone_minutes = i16::try_from(minutes)
        .map_err(|_| corrupt("bind settings time-zone offset out of range"))?;
    Ok(crate::creation::BindSettings {
        date_format: r.opt_strf(1)?,
        timestamp_format: r.opt_strf(2)?,
        time_zone_minutes,
        time_zone_region: r.opt_strf(4)?,
    })
}

fn decode_creation(data: &[u8]) -> Result<crate::creation::CreationContext, DbError> {
    let r = TlvReader::parse(data)?;
    r.reject_unknown(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10])?;
    let dialect = match r.required(1)? {
        [1] => trixdb_core::Dialect::Oracle,
        [2] => trixdb_core::Dialect::MySql,
        other => {
            return Err(corrupt(format!(
                "unknown creation dialect tag {}",
                other.first().copied().unwrap_or(0)
            )));
        }
    };
    let empty_string_as_null = match r.required(3)? {
        [0] => false,
        [1] => true,
        _ => return Err(corrupt("malformed empty-string policy byte")),
    };
    let settings = match r.fields.get(&4) {
        None => crate::creation::BindSettings::default(),
        Some(payload) => decode_bind_settings(payload)?,
    };
    let strict_vendor = match r.fields.get(&6).map(|payload| &**payload) {
        None => false,
        Some([1]) => true,
        Some(_) => return Err(corrupt("malformed strict vendor byte")),
    };
    let collation = |tag| {
        u16::try_from(r.u32f(tag)?)
            .map_err(|_| corrupt("bad collation number"))
            .and_then(decode_collation)
    };
    let mysql = match r.opt_u64f(7)? {
        None => crate::creation::MySqlLanguage::default(),
        Some(bits) => crate::creation::MySqlLanguage {
            modes: trixdb_core::SqlModes(bits),
            collation: collation(8)?,
            client: collation(9)?,
        },
    };
    let release = match r.fields.get(&10).map(|payload| &**payload) {
        None => trixdb_core::Release::Current,
        Some([11]) => trixdb_core::Release::Oracle11,
        Some(_) => return Err(corrupt("unknown release byte")),
    };
    Ok(crate::creation::CreationContext {
        mysql,
        release,
        strict_vendor,
        dialect,
        schema: r.strf(2)?,
        empty_string_as_null,
        settings,
        owner_id: r.opt_u64f(5)?.unwrap_or(0),
    })
}

fn encode_check(check: &CheckDef) -> Vec<u8> {
    let mut w = TlvWriter::default();
    w.strf(1, &check.name);
    w.strf(2, &check.expr_sql);
    if let Some(creation) = &check.creation {
        w.raw(3, &encode_creation(creation));
    }
    encode_constraint_state(&mut w, 4, check.state);
    if !check.spelling.is_empty() {
        w.strf(5, &check.spelling);
    }
    w.out
}

fn decode_check(data: &[u8]) -> Result<CheckDef, DbError> {
    let r = TlvReader::parse(data)?;
    r.reject_unknown(&[1, 2, 3, 4, 5])?;
    let creation = r
        .fields
        .get(&3)
        .map(|payload| decode_creation(payload))
        .transpose()?;
    Ok(CheckDef {
        name: r.strf(1)?,
        expr_sql: r.strf(2)?,
        creation,
        state: decode_constraint_state(&r, 4)?,
        spelling: r.opt_strf(5)?.unwrap_or_default(),
    })
}

fn encode_slots(slots: &[usize]) -> Vec<u8> {
    slots
        .iter()
        .flat_map(|slot| (*slot as u32).to_be_bytes())
        .collect()
}

fn decode_slots(payload: &[u8]) -> Result<Vec<usize>, DbError> {
    let (chunks, rest) = payload.as_chunks::<4>();
    if !rest.is_empty() {
        return Err(corrupt("bad column slot payload width"));
    }
    Ok(chunks
        .iter()
        .map(|chunk| u32::from_be_bytes(*chunk) as usize)
        .collect())
}

fn encode_rule(rule: DeleteRule) -> u8 {
    match rule {
        DeleteRule::NoAction => 1,
        DeleteRule::Cascade => 2,
        DeleteRule::SetNull => 3,
        DeleteRule::Restrict => 4,
    }
}

fn decode_rule(tag: u8) -> Result<DeleteRule, DbError> {
    Ok(match tag {
        1 => DeleteRule::NoAction,
        2 => DeleteRule::Cascade,
        3 => DeleteRule::SetNull,
        4 => DeleteRule::Restrict,
        other => return Err(corrupt(format!("unknown referential rule {other}"))),
    })
}

fn encode_foreign_key(key: &ForeignKeyDef) -> Vec<u8> {
    let mut w = TlvWriter::default();
    w.strf(1, &key.name);
    w.raw(2, &encode_slots(&key.columns));
    w.strf(3, &key.parent_schema);
    w.strf(4, &key.parent_table);
    w.raw(5, &encode_slots(&key.parent_columns));
    w.u8f(6, encode_rule(key.on_delete));
    encode_constraint_state(&mut w, 7, key.state);
    w.u8f(8, encode_rule(key.on_update));
    if !key.spelling.is_empty() {
        w.strf(9, &key.spelling);
    }
    w.out
}

fn decode_foreign_key(data: &[u8]) -> Result<ForeignKeyDef, DbError> {
    let r = TlvReader::parse(data)?;
    r.reject_unknown(&[1, 2, 3, 4, 5, 6, 7, 8, 9])?;
    Ok(ForeignKeyDef {
        name: r.strf(1)?,
        columns: decode_slots(r.required(2)?)?,
        parent_schema: r.strf(3)?,
        parent_table: r.strf(4)?,
        parent_columns: decode_slots(r.required(5)?)?,
        on_delete: decode_rule(r.u8f(6)?)?,
        on_update: decode_rule(r.u8f(8)?)?,
        spelling: r.opt_strf(9)?.unwrap_or_default(),
        state: decode_constraint_state(&r, 7)?,
    })
}

fn encode_dependency(dep: &ObjectDependency) -> Vec<u8> {
    let mut w = TlvWriter::default();
    w.u8f(1, dep.kind.tag());
    w.strf(2, &dep.name);
    if let Some(id) = dep.target_id {
        w.u32f(3, id);
    }
    w.u64f(4, dep.definition_version);
    w.out
}

fn decode_dependency(data: &[u8]) -> Result<ObjectDependency, DbError> {
    let r = TlvReader::parse(data)?;
    r.reject_unknown(&[1, 2, 3, 4])?;
    let kind = DependencyKind::from_tag(r.u8f(1)?)
        .ok_or_else(|| corrupt("unknown dependency kind tag"))?;
    let target_id = match r.fields.get(&3) {
        None => None,
        Some(_) => Some(r.u32f(3)?),
    };
    Ok(ObjectDependency {
        kind,
        name: r.strf(2)?,
        target_id,
        definition_version: r.u64f(4)?,
    })
}

pub fn encode_table(table: &TableDef) -> Vec<u8> {
    let mut w = TlvWriter::default();
    w.u32f(1, table.id);
    w.strf(2, &table.schema);
    w.strf(3, &table.name);
    let columns: Vec<Vec<u8>> = table.columns.iter().map(encode_column).collect();
    w.raw(4, &encode_nested_list(&columns));
    let mut pk = Vec::with_capacity(table.primary_key.len() * 4);
    for slot in &table.primary_key {
        pk.extend_from_slice(&(*slot as u32).to_be_bytes());
    }
    w.raw(5, &pk);
    let indexes: Vec<Vec<u8>> = table.indexes.iter().map(encode_index).collect();
    w.raw(6, &encode_nested_list(&indexes));
    w.opt_nested(7, table.partition.as_ref().map(encode_partition_spec));
    w.raw(8, &encode_creation(&table.creation));
    if !table.spelling.is_empty() {
        w.strf(9, &table.spelling);
    }
    if !table.checks.is_empty() {
        let checks: Vec<Vec<u8>> = table.checks.iter().map(encode_check).collect();
        w.raw(10, &encode_nested_list(&checks));
    }
    if !table.foreign_keys.is_empty() {
        let keys: Vec<Vec<u8>> = table.foreign_keys.iter().map(encode_foreign_key).collect();
        w.raw(11, &encode_nested_list(&keys));
    }
    w.u64f(12, table.definition_version);
    if !table.dependencies.is_empty() {
        let deps: Vec<Vec<u8>> = table.dependencies.iter().map(encode_dependency).collect();
        w.raw(13, &encode_nested_list(&deps));
    }
    envelope(KIND_TABLE, w.out)
}

pub fn decode_table(data: &[u8]) -> Result<TableDef, DbError> {
    decode_table_impl(data, false)
}

/// Decode a legacy catalog table record written before `definition_version`
/// was appended to the table encoding. Used only when the store has no catalog
/// header (the legacy v1 format); new-format records require the field.
pub fn decode_table_legacy(data: &[u8]) -> Result<TableDef, DbError> {
    decode_table_impl(data, true)
}

fn decode_table_impl(data: &[u8], allow_missing_version: bool) -> Result<TableDef, DbError> {
    let body = open_envelope(data, KIND_TABLE)?;
    let r = TlvReader::parse(body)?;
    r.reject_unknown(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13])?;
    let checks = match r.fields.get(&10) {
        None => Vec::new(),
        Some(payload) => decode_nested_list(payload)?
            .iter()
            .map(|item| decode_check(item))
            .collect::<Result<Vec<_>, _>>()?,
    };
    let foreign_keys = match r.fields.get(&11) {
        None => Vec::new(),
        Some(payload) => decode_nested_list(payload)?
            .iter()
            .map(|item| decode_foreign_key(item))
            .collect::<Result<Vec<_>, _>>()?,
    };
    let columns = decode_nested_list(r.required(4)?)?
        .iter()
        .map(|item| decode_column(item))
        .collect::<Result<Vec<_>, _>>()?;
    let pk_payload = r.required(5)?;
    if pk_payload.len() % 4 != 0 {
        return Err(corrupt("bad primary key slot payload width"));
    }
    let mut primary_key = Vec::with_capacity(pk_payload.len() / 4);
    for chunk in pk_payload.as_chunks::<4>().0 {
        let mut slot_bytes = [0u8; 4];
        slot_bytes.copy_from_slice(chunk);
        primary_key.push(u32::from_be_bytes(slot_bytes) as usize);
    }
    let indexes = decode_nested_list(r.required(6)?)?
        .iter()
        .map(|item| decode_index(item))
        .collect::<Result<Vec<_>, _>>()?;
    let partition = match r.fields.get(&7) {
        None => None,
        Some(payload) => {
            if payload.is_empty() {
                return Err(corrupt("empty optional partition field"));
            }
            Some(decode_partition_spec(payload)?)
        }
    };
    let dependencies = match r.fields.get(&13) {
        None => Vec::new(),
        Some(payload) => decode_nested_list(payload)?
            .iter()
            .map(|item| decode_dependency(item))
            .collect::<Result<Vec<_>, _>>()?,
    };
    let table = TableDef {
        id: r.u32f(1)?,
        schema: r.strf(2)?,
        name: r.strf(3)?,
        spelling: r.opt_strf(9)?.unwrap_or_default(),
        columns,
        primary_key,
        indexes,
        partition,
        creation: decode_creation(r.required(8)?)?,
        checks,
        foreign_keys,
        definition_version: if allow_missing_version {
            r.opt_u64f(12)?.unwrap_or(0)
        } else {
            r.u64f(12)?
        },
        dependencies,
    };
    validate_table(&table)?;
    Ok(table)
}

/// Reopen-time structural validation (K1.3): ids, slot ranges and internal
/// consistency are checked before the object enters the catalog.
fn validate_table(table: &TableDef) -> Result<(), DbError> {
    if table.id == 0 || table.id > crate::catalog::MAX_TABLE_ID {
        return Err(corrupt(format!(
            "table id {} outside the supported range 1..={}",
            table.id,
            crate::catalog::MAX_TABLE_ID
        )));
    }
    for slot in &table.primary_key {
        if *slot >= table.columns.len() {
            return Err(corrupt(format!(
                "primary key slot {slot} outside column count {}",
                table.columns.len()
            )));
        }
    }
    let mut seen_index_ids = BTreeSet::new();
    for index in &table.indexes {
        if !seen_index_ids.insert(index.id) {
            return Err(corrupt(format!("duplicate index id {}", index.id)));
        }
        for column in &index.columns {
            if column.column_idx >= table.columns.len() {
                return Err(corrupt(format!(
                    "index {} references column slot {} outside column count {}",
                    index.name,
                    column.column_idx,
                    table.columns.len()
                )));
            }
        }
    }
    for key in &table.foreign_keys {
        if key.columns.len() != key.parent_columns.len()
            || key.columns.iter().any(|slot| *slot >= table.columns.len())
        {
            return Err(corrupt(format!("malformed foreign key {}", key.name)));
        }
    }
    if let Some(spec) = &table.partition {
        for slot in spec.key_columns() {
            if slot >= table.columns.len() {
                return Err(corrupt(format!(
                    "partition column slot {} outside column count {}",
                    slot,
                    table.columns.len()
                )));
            }
        }
    }
    Ok(())
}

pub fn encode_view(view: &ViewDef) -> Vec<u8> {
    let mut w = TlvWriter::default();
    w.u32f(1, view.id);
    w.strf(2, &view.schema);
    w.strf(3, &view.name);
    w.strf(4, &view.query_sql);
    let columns: Vec<Vec<u8>> = view.columns.iter().map(encode_column).collect();
    w.raw(5, &encode_nested_list(&columns));
    w.raw(6, &encode_creation(&view.creation));
    if !view.spelling.is_empty() {
        w.strf(7, &view.spelling);
    }
    w.u64f(8, view.definition_version);
    if view.algorithm != crate::catalog::ViewAlgorithm::Undefined {
        w.u8f(9, view.algorithm.tag());
    }
    if view.rights != crate::creation::RightsPolicy::Definer {
        w.u8f(10, view.rights.tag());
    }
    if view.check_option != crate::catalog::ViewCheckOption::None {
        w.u8f(11, view.check_option.tag());
    }
    if !view.definer_user.is_empty() {
        w.strf(12, &view.definer_user);
    }
    if !view.definer_host.is_empty() {
        w.strf(13, &view.definer_host);
    }
    if view.definer_id != 0 {
        w.u64f(14, view.definer_id);
    }
    envelope(KIND_VIEW, w.out)
}

pub fn decode_view(data: &[u8]) -> Result<ViewDef, DbError> {
    let body = open_envelope(data, KIND_VIEW)?;
    let r = TlvReader::parse(body)?;
    r.reject_unknown(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14])?;
    let columns = decode_nested_list(r.required(5)?)?
        .iter()
        .map(|item| decode_column(item))
        .collect::<Result<Vec<_>, _>>()?;
    let algorithm = match r.opt_u8f(9)? {
        None => crate::catalog::ViewAlgorithm::Undefined,
        Some(tag) => crate::catalog::ViewAlgorithm::from_tag(tag)
            .ok_or_else(|| corrupt(format!("invalid view algorithm tag {tag}")))?,
    };
    let rights = match r.opt_u8f(10)? {
        None => crate::creation::RightsPolicy::Definer,
        Some(tag) => crate::creation::RightsPolicy::from_tag(tag)
            .ok_or_else(|| corrupt(format!("invalid view rights tag {tag}")))?,
    };
    let check_option = match r.opt_u8f(11)? {
        None => crate::catalog::ViewCheckOption::None,
        Some(tag) => crate::catalog::ViewCheckOption::from_tag(tag)
            .ok_or_else(|| corrupt(format!("invalid view check option tag {tag}")))?,
    };
    Ok(ViewDef {
        id: r.u32f(1)?,
        schema: r.strf(2)?,
        name: r.strf(3)?,
        spelling: r.opt_strf(7)?.unwrap_or_default(),
        query_sql: r.strf(4)?,
        creation: decode_creation(r.required(6)?)?,
        columns,
        definition_version: r.opt_u64f(8)?.unwrap_or(0),
        algorithm,
        rights,
        check_option,
        definer_user: r.opt_strf(12)?.unwrap_or_default(),
        definer_host: r.opt_strf(13)?.unwrap_or_default(),
        definer_id: r.opt_u64f(14)?.unwrap_or(0),
    })
}

pub fn encode_sequence(sequence: &SequenceDef) -> Vec<u8> {
    let mut w = TlvWriter::default();
    w.u32f(1, sequence.id);
    w.strf(2, &sequence.schema);
    w.strf(3, &sequence.name);
    w.i64f(4, sequence.start);
    w.i64f(5, sequence.increment);
    if let Some(min) = sequence.min_value {
        w.i64f(6, min);
    }
    if let Some(max) = sequence.max_value {
        w.i64f(7, max);
    }
    w.boolf(8, sequence.cycle);
    w.u64f(9, sequence.definition_version);
    envelope(KIND_SEQUENCE, w.out)
}

pub fn decode_sequence(data: &[u8]) -> Result<SequenceDef, DbError> {
    let body = open_envelope(data, KIND_SEQUENCE)?;
    let r = TlvReader::parse(body)?;
    r.reject_unknown(&[1, 2, 3, 4, 5, 6, 7, 8, 9])?;
    Ok(SequenceDef {
        id: r.u32f(1)?,
        schema: r.strf(2)?,
        name: r.strf(3)?,
        start: r.i64f(4)?,
        increment: r.i64f(5)?,
        min_value: r.opt_i64f(6)?,
        max_value: r.opt_i64f(7)?,
        cycle: r.boolf(8)?,
        definition_version: r.opt_u64f(9)?.unwrap_or(0),
    })
}

const PROGRAM_UNIT_FORMAT_MAGIC: &[u8; 5] = b"TXPU\x01";

fn encode_unit_attributes(attributes: &crate::unit::UnitAttributes) -> Vec<u8> {
    let mut w = TlvWriter::default();
    w.i64f(1, attributes.created);
    w.i64f(2, attributes.altered);
    w.u64f(3, u64::from(attributes.action_order));
    if let Some((schema, table)) = &attributes.table {
        w.strf(4, schema);
        w.strf(5, table);
    }
    if let Some(event) = &attributes.event {
        w.raw(6, &encode_event(event));
    }
    if attributes.disabled {
        w.boolf(7, true);
    }
    w.out
}

fn decode_unit_attributes(data: &[u8]) -> Result<crate::unit::UnitAttributes, DbError> {
    let r = TlvReader::parse(data)?;
    r.reject_unknown(&[1, 2, 3, 4, 5, 6, 7])?;
    Ok(crate::unit::UnitAttributes {
        disabled: r.opt_boolf(7)?.unwrap_or(false),
        created: r.i64f(1)?,
        altered: r.i64f(2)?,
        action_order: u32::try_from(r.u64f(3)?).map_err(|_| corrupt("trigger order"))?,
        table: r.opt_strf(4)?.zip(r.opt_strf(5)?),
        event: match r.fields.get(&6) {
            None => None,
            Some(payload) => Some(Box::new(decode_event(payload)?)),
        },
    })
}

fn encode_event(event: &crate::unit::EventSchedule) -> Vec<u8> {
    use crate::unit::EventTimes;
    let mut w = TlvWriter::default();
    match &event.times {
        EventTimes::At(at) => w.i64f(1, *at),
        EventTimes::Every {
            count,
            field,
            starts,
            ends,
        } => {
            w.strf(2, count);
            w.strf(3, field.name());
            if let Some(starts) = starts {
                w.i64f(4, *starts);
            }
            if let Some(ends) = ends {
                w.i64f(5, *ends);
            }
        }
    }
    w.raw(6, &[u8::from(event.preserve)]);
    w.strf(7, &event.status);
    w.strf(8, &event.comment);
    w.strf(9, &event.time_zone);
    if let Some(last) = event.last_executed {
        w.i64f(10, last);
    }
    w.out
}

fn decode_event(data: &[u8]) -> Result<crate::unit::EventSchedule, DbError> {
    use crate::unit::{EventTimes, IntervalField};
    let r = TlvReader::parse(data)?;
    r.reject_unknown(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10])?;
    Ok(crate::unit::EventSchedule {
        times: match r.opt_i64f(1)? {
            Some(at) => EventTimes::At(at),
            None => EventTimes::Every {
                count: r.strf(2)?,
                field: IntervalField::parse(&r.strf(3)?)
                    .ok_or_else(|| corrupt("unknown event interval unit"))?,
                starts: r.opt_i64f(4)?,
                ends: r.opt_i64f(5)?,
            },
        },
        preserve: r.boolf(6)?,
        status: r.strf(7)?,
        comment: r.strf(8)?,
        time_zone: r.strf(9)?,
        last_executed: r.opt_i64f(10)?,
    })
}

/// Encode persisted definition metadata for a program unit (G13.A/B).
/// Legacy stores hold raw UTF-8 source bytes with no magic prefix; the magic
/// is outside the grammar of any legacy source text.
pub fn encode_program_unit(unit: &crate::catalog::ProgramUnitDef) -> Vec<u8> {
    let mut w = TlvWriter::default();
    w.raw(1, &encode_creation(&unit.creation));
    w.u8f(2, unit.rights.tag());
    w.u64f(3, unit.owner_id);
    w.strf(4, &unit.source);
    w.u64f(5, unit.definition_version);
    if !unit.references.is_empty() {
        let references: Vec<Vec<u8>> = unit
            .references
            .iter()
            .map(|(schema, name)| format!("{schema}\0{name}").into_bytes())
            .collect();
        w.raw(6, &encode_nested_list(&references));
    }
    if unit.attributes != crate::unit::UnitAttributes::default() {
        w.raw(7, &encode_unit_attributes(&unit.attributes));
    }
    let mut out = Vec::with_capacity(PROGRAM_UNIT_FORMAT_MAGIC.len() + w.out.len());
    out.extend_from_slice(PROGRAM_UNIT_FORMAT_MAGIC);
    out.extend_from_slice(&w.out);
    out
}

/// Decode a program unit value. Legacy raw-source values decode under their
/// persisted schema with the Oracle defaults (G11/G13.A migration).
pub fn decode_program_unit(
    data: &[u8],
    schema: &str,
    kind: crate::catalog::ProgramUnitKind,
    name: &str,
) -> Result<crate::catalog::ProgramUnitDef, DbError> {
    let unit = |source, creation, rights, owner_id, definition_version, references, attributes| {
        crate::catalog::ProgramUnitDef {
            schema: schema.to_string(),
            name: name.to_string(),
            kind,
            source,
            creation,
            rights,
            owner_id,
            definition_version,
            references,
            attributes,
            compiled: Default::default(),
        }
    };
    let Some(body) = data.strip_prefix(PROGRAM_UNIT_FORMAT_MAGIC) else {
        // Raw source predates stored contexts. Only the Oracle procedural
        // frontend could create program units, so their language is known.
        let source = String::from_utf8(data.to_vec())
            .map_err(|_| corrupt("invalid UTF-8 in legacy program unit source"))?;
        let creation =
            crate::creation::CreationContext::new(trixdb_core::Dialect::Oracle, schema, true);
        return Ok(unit(
            source,
            creation,
            crate::creation::RightsPolicy::Definer,
            0,
            0,
            Vec::new(),
            Default::default(),
        ));
    };
    let r = TlvReader::parse(body)?;
    r.reject_unknown(&[1, 2, 3, 4, 5, 6, 7])?;
    let references = match r.fields.get(&6) {
        None => Vec::new(),
        Some(payload) => decode_nested_list(payload)?
            .into_iter()
            .map(|item| {
                String::from_utf8(item)
                    .ok()
                    .and_then(|text| {
                        text.split_once('\0')
                            .map(|(schema, name)| (schema.to_string(), name.to_string()))
                    })
                    .ok_or_else(|| corrupt("malformed program unit reference"))
            })
            .collect::<Result<Vec<_>, _>>()?,
    };
    let version = if r.required(5).is_ok() { r.u64f(5)? } else { 0 };
    let rights_tag = r.u8f(2)?;
    let rights = crate::creation::RightsPolicy::from_tag(rights_tag)
        .ok_or_else(|| corrupt(format!("unknown rights policy tag {rights_tag}")))?;
    Ok(unit(
        r.strf(4)?,
        decode_creation(r.required(1)?)?,
        rights,
        r.u64f(3)?,
        version,
        references,
        match r.fields.get(&7) {
            None => Default::default(),
            Some(payload) => decode_unit_attributes(payload)?,
        },
    ))
}

pub fn encode_partition_meta(partition: &PartitionMeta) -> Vec<u8> {
    let mut w = TlvWriter::default();
    w.u8f(0, PARTITION_META_FORMAT_V2);
    w.u64f(1, partition.id);
    w.strf(2, &partition.name);
    w.u32f(3, partition.ordinal);
    w.raw(4, &encode_partition_bounds(&partition.bounds));
    envelope(KIND_PARTITION_META, w.out)
}

/// Decode one physical partition record.
///
/// Records without the v2 format tag are legacy v1 interval records
/// `(1=id, 2=name, 3=low, 4=high)`. They decode as timestamp bounds with
/// ordinal zero; interval scans order those records by bounds, so no invented
/// declaration order is needed. New records carry ordinal and a typed bounds
/// object under an explicit format tag.
pub fn decode_partition_meta(data: &[u8]) -> Result<PartitionMeta, DbError> {
    let body = open_envelope(data, KIND_PARTITION_META)?;
    let r = TlvReader::parse(body)?;
    if !r.fields.contains_key(&0) {
        r.reject_unknown(&[1, 2, 3, 4])?;
        let low_bound = r.i64f(3)?;
        let high_bound = r.i64f(4)?;
        if low_bound > high_bound {
            return Err(corrupt(format!(
                "partition {} has low bound above high bound",
                r.strf(2)?
            )));
        }
        return Ok(PartitionMeta::timestamp(
            r.u64f(1)? as PartitionId,
            r.strf(2)?,
            0,
            low_bound,
            high_bound,
        ));
    }

    r.reject_unknown(&[0, 1, 2, 3, 4])?;
    if r.u8f(0)? != PARTITION_META_FORMAT_V2 {
        return Err(corrupt("unsupported partition metadata format"));
    }
    Ok(PartitionMeta {
        id: r.u64f(1)? as PartitionId,
        name: r.strf(2)?,
        ordinal: r.u32f(3)?,
        bounds: decode_partition_bounds(r.required(4)?)?,
    })
}

fn encode_identity(identity: &IdentityDef) -> Vec<u8> {
    let mut w = TlvWriter::default();
    w.u8f(
        1,
        match identity.generation {
            IdentityGeneration::Always => 1,
            IdentityGeneration::ByDefault => 2,
            IdentityGeneration::ByDefaultOnNull => 3,
            IdentityGeneration::AutoIncrement => 4,
        },
    );
    w.strf(2, &identity.sequence_schema);
    w.strf(3, &identity.sequence_name);
    w.out
}

fn decode_identity(data: &[u8]) -> Result<IdentityDef, DbError> {
    let r = TlvReader::parse(data)?;
    r.reject_unknown(&[1, 2, 3])?;
    let generation = match r.u8f(1)? {
        1 => IdentityGeneration::Always,
        2 => IdentityGeneration::ByDefault,
        3 => IdentityGeneration::ByDefaultOnNull,
        4 => IdentityGeneration::AutoIncrement,
        other => return Err(corrupt(format!("unknown identity generation tag {other}"))),
    };
    Ok(IdentityDef {
        generation,
        sequence_schema: r.strf(2)?,
        sequence_name: r.strf(3)?,
    })
}

fn encode_column_extras(name: &str, col: &ColumnExtras) -> Vec<u8> {
    let mut w = TlvWriter::default();
    w.strf(1, name);
    if col.default_on_null {
        w.boolf(2, true);
    }
    if let Some(expr_sql) = &col.generated_expr_sql {
        w.strf(3, expr_sql);
    }
    if let Some(identity) = &col.identity {
        w.raw(4, &encode_identity(identity));
    }
    if let Some(creation) = &col.generated_creation {
        w.raw(5, &encode_creation(creation));
    }
    if col.stored {
        w.boolf(6, true);
    }
    if col.on_update_now {
        w.boolf(7, true);
    }
    w.out
}

fn decode_column_extras(data: &[u8]) -> Result<(String, ColumnExtras), DbError> {
    let r = TlvReader::parse(data)?;
    r.reject_unknown(&[1, 2, 3, 4, 5, 6, 7])?;
    let name = r.strf(1)?;
    let default_on_null = r.opt_boolf(2)?.unwrap_or(false);
    let generated_expr_sql = r.opt_strf(3)?;
    let identity = r
        .fields
        .get(&4)
        .map(|payload| decode_identity(payload))
        .transpose()?;
    let generated_creation = r
        .fields
        .get(&5)
        .map(|payload| decode_creation(payload))
        .transpose()?;
    Ok((
        name,
        ColumnExtras {
            default_on_null,
            generated_expr_sql,
            identity,
            generated_creation,
            stored: r.opt_boolf(6)?.unwrap_or(false),
            on_update_now: r.opt_boolf(7)?.unwrap_or(false),
        },
    ))
}

pub fn encode_table_extras(extras: &TableExtras) -> Vec<u8> {
    let mut w = TlvWriter::default();
    if let Some(temp) = extras.temporary {
        w.u8f(
            1,
            match temp {
                TempTableScope::DeleteRows => 1,
                TempTableScope::PreserveRows => 2,
            },
        );
    }
    if !extras.columns.is_empty() {
        let cols: Vec<Vec<u8>> = extras
            .columns
            .iter()
            .filter(|(_, col)| !col.is_empty())
            .map(|(name, col)| encode_column_extras(name, col))
            .collect();
        if !cols.is_empty() {
            w.raw(2, &encode_nested_list(&cols));
        }
    }
    if let Some(query) = &extras.materialized_query {
        w.strf(3, query);
    }
    if !extras.options.is_empty() {
        let options: Vec<Vec<u8>> = extras
            .options
            .iter()
            .map(|(name, value)| {
                let mut w = TlvWriter::default();
                w.strf(1, name);
                w.strf(2, value);
                w.out
            })
            .collect();
        w.raw(4, &encode_nested_list(&options));
    }
    if extras.created != 0 {
        w.i64f(5, extras.created);
    }
    envelope(KIND_TABLE_EXTRAS, w.out)
}

pub fn decode_table_extras(data: &[u8]) -> Result<TableExtras, DbError> {
    let body = open_envelope(data, KIND_TABLE_EXTRAS)?;
    let r = TlvReader::parse(body)?;
    r.reject_unknown(&[1, 2, 3, 4, 5])?;
    let temporary = match r.opt_u8f(1)? {
        None => None,
        Some(1) => Some(TempTableScope::DeleteRows),
        Some(2) => Some(TempTableScope::PreserveRows),
        Some(other) => return Err(corrupt(format!("unknown temp table scope tag {other}"))),
    };
    let mut columns = BTreeMap::new();
    if let Some(payload) = r.fields.get(&2) {
        for item in decode_nested_list(payload)? {
            let (name, col) = decode_column_extras(&item)?;
            columns.insert(name, col);
        }
    }
    let materialized_query = r.opt_strf(3)?;
    let mut options = BTreeMap::new();
    if let Some(payload) = r.fields.get(&4) {
        for item in decode_nested_list(payload)? {
            let r = TlvReader::parse(&item)?;
            r.reject_unknown(&[1, 2])?;
            options.insert(r.strf(1)?, r.strf(2)?);
        }
    }
    Ok(TableExtras {
        temporary,
        columns,
        materialized_query,
        options,
        created: r.opt_i64f(5)?.unwrap_or(0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_extras_roundtrip_and_rejects_unknown_tags() {
        let mut extras = TableExtras {
            temporary: Some(TempTableScope::PreserveRows),
            columns: BTreeMap::new(),
            materialized_query: Some("SELECT 1 FROM DUAL".into()),
            options: BTreeMap::from([("ROW_FORMAT".into(), "DYNAMIC".into())]),
            created: 7,
        };
        extras.columns.insert(
            "ID".into(),
            ColumnExtras {
                default_on_null: false,
                generated_expr_sql: None,
                identity: Some(IdentityDef {
                    generation: IdentityGeneration::Always,
                    sequence_schema: "DEFAULT".into(),
                    sequence_name: "ISEQ$$_1_0".into(),
                }),
                generated_creation: None,
                stored: false,
                on_update_now: true,
            },
        );
        extras.columns.insert(
            "TOTAL".into(),
            ColumnExtras {
                default_on_null: true,
                generated_expr_sql: Some("PRICE * QTY".into()),
                identity: None,
                generated_creation: Some(crate::creation::CreationContext::new(
                    trixdb_core::Dialect::MySql,
                    "APP",
                    false,
                )),
                stored: true,
                on_update_now: false,
            },
        );
        let bytes = encode_table_extras(&extras);
        assert_eq!(decode_table_extras(&bytes).unwrap(), extras);

        let mut bad = bytes.clone();
        bad.extend_from_slice(&[99, 0, 0, 0, 1, 0]);
        assert!(decode_table_extras(&bad).is_err());
    }

    #[test]
    fn legacy_interval_partition_spec_decodes_as_interval() {
        let mut w = TlvWriter::default();
        w.u32f(1, 2);
        w.u8f(2, encode_unit(IntervalUnit::Month));
        w.u32f(3, 3);
        let mut retention = Vec::new();
        retention.push(encode_unit(IntervalUnit::Year));
        retention.extend_from_slice(&2u32.to_be_bytes());
        w.raw(4, &retention);
        w.i64f(5, 1_700_000_000_000_000);

        assert_eq!(
            decode_partition_spec(&w.out).unwrap(),
            PartitionSpec::Interval {
                column_idx: 2,
                interval_unit: IntervalUnit::Month,
                interval_count: 3,
                retention: Some((IntervalUnit::Year, 2)),
                transition_bound: Some(1_700_000_000_000_000),
            }
        );

        let mut unknown = TlvWriter::default();
        unknown.u32f(1, 2);
        unknown.u8f(2, encode_unit(IntervalUnit::Month));
        unknown.u32f(3, 3);
        unknown.u32f(6, 4);
        assert!(decode_partition_spec(&unknown.out).is_err());
    }

    #[test]
    fn partition_spec_v2_roundtrips_interval_and_fixed_variants() {
        let specs = vec![
            PartitionSpec::Interval {
                column_idx: 1,
                interval_unit: IntervalUnit::Day,
                interval_count: 7,
                retention: Some((IntervalUnit::Month, 4)),
                transition_bound: Some(42),
            },
            PartitionSpec::Fixed {
                method: PartitionMethod::RangeColumns,
                key: vec![
                    PartitionKeyComponent {
                        column_idx: 0,
                        function: PartitionKeyFunction::None,
                    },
                    PartitionKeyComponent {
                        column_idx: 2,
                        function: PartitionKeyFunction::Year,
                    },
                ],
                partition_count: 0,
                null_order: PartitionNullOrder::High,
                hashing: PartitionHashing::Stable,
            },
            PartitionSpec::Fixed {
                method: PartitionMethod::LinearKey,
                key: vec![PartitionKeyComponent {
                    column_idx: 3,
                    function: PartitionKeyFunction::ToDays,
                }],
                partition_count: 11,
                null_order: PartitionNullOrder::Low,
                hashing: PartitionHashing::MysqlKey { widths: vec![4] },
            },
            PartitionSpec::Fixed {
                method: PartitionMethod::Hash,
                key: vec![PartitionKeyComponent {
                    column_idx: 0,
                    function: PartitionKeyFunction::None,
                }],
                partition_count: 4,
                null_order: PartitionNullOrder::Low,
                hashing: PartitionHashing::MysqlValue,
            },
        ];
        for spec in specs {
            assert_eq!(
                decode_partition_spec(&encode_partition_spec(&spec)).unwrap(),
                spec
            );
        }

        let mut wrong_count = PartitionSpec::Fixed {
            method: PartitionMethod::List,
            key: vec![PartitionKeyComponent {
                column_idx: 0,
                function: PartitionKeyFunction::None,
            }],
            partition_count: 2,
            null_order: PartitionNullOrder::Low,
            hashing: PartitionHashing::Stable,
        };
        assert!(decode_partition_spec(&encode_partition_spec(&wrong_count)).is_err());
        wrong_count = PartitionSpec::Fixed {
            method: PartitionMethod::Hash,
            key: vec![PartitionKeyComponent {
                column_idx: 0,
                function: PartitionKeyFunction::None,
            }],
            partition_count: 0,
            null_order: PartitionNullOrder::Low,
            hashing: PartitionHashing::Stable,
        };
        assert!(decode_partition_spec(&encode_partition_spec(&wrong_count)).is_err());
    }

    #[test]
    fn legacy_partition_meta_decodes_as_timestamp_bounds() {
        let mut w = TlvWriter::default();
        w.u64f(1, 44);
        w.strf(2, "P_OLD");
        w.i64f(3, -10);
        w.i64f(4, 99);
        let bytes = envelope(KIND_PARTITION_META, w.out);

        assert_eq!(
            decode_partition_meta(&bytes).unwrap(),
            PartitionMeta::timestamp(44, "P_OLD", 0, -10, 99)
        );

        let mut invalid = TlvWriter::default();
        invalid.u64f(1, 44);
        invalid.strf(2, "P_OLD");
        invalid.i64f(3, 100);
        invalid.i64f(4, 99);
        assert!(decode_partition_meta(&envelope(KIND_PARTITION_META, invalid.out)).is_err());
    }

    #[test]
    fn partition_meta_v2_roundtrips_typed_bounds() {
        let decimal = Value::Decimal(trixdb_core::Number::new(12_345, 2));
        let values = vec![
            Value::Null,
            Value::Bool(true),
            Value::Int64(-3),
            Value::Float64(2.5),
            decimal,
            Value::Varchar("text".into()),
            Value::Timestamp(123),
            Value::Bytes(vec![0, 1, 255]),
            Value::TimestampTz {
                utc_micros: 456,
                offset_minutes: -300,
            },
            Value::Time(789),
            Value::IntervalYm(14),
            Value::IntervalDs(-15),
            Value::Uuid([7; 16]),
        ];
        let metas = vec![
            PartitionMeta::timestamp(1, "pt", 0, -5, 5),
            PartitionMeta {
                id: 2,
                name: "pr".into(),
                ordinal: 3,
                bounds: PartitionBounds::RangeUpper(vec![
                    PartitionBoundValue::Value(values[2].clone()),
                    PartitionBoundValue::MaxValue,
                ]),
            },
            PartitionMeta {
                id: 3,
                name: "pl".into(),
                ordinal: 4,
                bounds: PartitionBounds::List {
                    values: vec![values.clone(), vec![Value::Int64(9)]],
                    default: false,
                },
            },
            PartitionMeta {
                id: 4,
                name: "pd".into(),
                ordinal: 5,
                bounds: PartitionBounds::List {
                    values: Vec::new(),
                    default: true,
                },
            },
            PartitionMeta {
                id: 5,
                name: "ph".into(),
                ordinal: 6,
                bounds: PartitionBounds::Hash { index: 17 },
            },
        ];
        for meta in metas {
            assert_eq!(
                decode_partition_meta(&encode_partition_meta(&meta)).unwrap(),
                meta
            );
        }

        let mut mixed = PartitionMeta {
            id: 6,
            name: "bad".into(),
            ordinal: 0,
            bounds: PartitionBounds::List {
                values: vec![vec![Value::Int64(1)]],
                default: true,
            },
        };
        assert!(decode_partition_meta(&encode_partition_meta(&mixed)).is_err());
        mixed.bounds = PartitionBounds::Timestamp {
            low_bound: 2,
            high_bound: 1,
        };
        assert!(decode_partition_meta(&encode_partition_meta(&mixed)).is_err());
    }
}
