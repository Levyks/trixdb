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

use trixdb_core::{DataType, DbError, IntervalUnit, PartitionId, PartitionMeta, PartitionSpec};

use crate::catalog::{
    CheckDef, ColumnDef, ColumnExtras, DeleteRule, ForeignKeyDef, IdentityDef, IdentityGeneration,
    IndexColumnDef, IndexDef, SequenceDef, TableDef, TableExtras, TempTableScope, ViewDef,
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
const TYPE_TIMESTAMPTZ: u8 = 10;
const TYPE_TIME: u8 = 11;
const TYPE_INTERVAL_YM: u8 = 12;
const TYPE_INTERVAL_DS: u8 = 13;

fn encode_data_type(ty: &DataType) -> Vec<u8> {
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
        DataType::Bool => out.push(TYPE_BOOL),
        DataType::Json => out.push(TYPE_JSON),
        DataType::Uuid => out.push(TYPE_UUID),
        DataType::Unsigned { bits } => out.extend_from_slice(&[TYPE_UNSIGNED, *bits]),
        DataType::Enum { members } => {
            out.push(TYPE_ENUM);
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
        TYPE_BOOL => {
            no_trailing(rest, "bool")?;
            Ok(DataType::Bool)
        }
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
        TYPE_ENUM => {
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
            Ok(DataType::Enum { members })
        }
        TYPE_TIMESTAMP_LTZ => Ok(DataType::TimestampLtz {
            precision: decode_precision(rest)?,
        }),
        other => Err(corrupt(format!("unknown data type tag {other}"))),
    }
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
// Nested object codecs
// ---------------------------------------------------------------------------

fn encode_column(column: &ColumnDef) -> Vec<u8> {
    let mut w = TlvWriter::default();
    w.strf(1, &column.name);
    w.raw(2, &encode_data_type(&column.data_type));
    w.boolf(3, column.nullable);
    w.boolf(4, column.hidden);
    if let Some(default) = &column.default_sql {
        w.strf(5, default);
    }
    if !column.spelling.is_empty() {
        w.strf(6, &column.spelling);
    }
    if !column.declared.is_empty() {
        w.strf(7, &column.declared);
    }
    if let Some(creation) = &column.default_creation {
        w.raw(8, &encode_creation(creation));
    }
    w.out
}

fn decode_column(data: &[u8]) -> Result<ColumnDef, DbError> {
    let r = TlvReader::parse(data)?;
    r.reject_unknown(&[1, 2, 3, 4, 5, 6, 7, 8])?;
    let type_payload = r.required(2)?;
    let default_creation = r
        .fields
        .get(&8)
        .map(|payload| decode_creation(payload))
        .transpose()?;
    Ok(ColumnDef {
        name: r.strf(1)?,
        data_type: decode_data_type(type_payload)?,
        nullable: r.boolf(3)?,
        hidden: r.boolf(4)?,
        default_sql: r.opt_strf(5)?,
        // Absent on objects persisted before spelling capture: the canonical
        // key is the correct fallback spelling for them.
        spelling: r.opt_strf(6)?.unwrap_or_default(),
        declared: r.opt_strf(7)?.unwrap_or_default(),
        default_creation,
    })
}

fn encode_index_column(column: &IndexColumnDef) -> Vec<u8> {
    let mut w = TlvWriter::default();
    w.u32f(1, column.column_idx as u32);
    w.boolf(2, column.desc);
    w.out
}

fn decode_index_column(data: &[u8]) -> Result<IndexColumnDef, DbError> {
    let r = TlvReader::parse(data)?;
    r.reject_unknown(&[1, 2])?;
    Ok(IndexColumnDef {
        column_idx: r.u32f(1)? as usize,
        desc: r.boolf(2)?,
    })
}

const INDEX_KIND_PRIMARY_ALIAS: u8 = 1;
const INDEX_KIND_SECONDARY: u8 = 2;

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
        },
    );
    w.u8f(
        6,
        match index.nulls {
            crate::catalog::UniqueNulls::ExemptAllNull => 1,
            crate::catalog::UniqueNulls::ExemptAnyNull => 2,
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
    w.out
}

fn decode_index(data: &[u8]) -> Result<IndexDef, DbError> {
    let r = TlvReader::parse(data)?;
    r.reject_unknown(&[1, 2, 3, 4, 5, 6, 7, 8])?;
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
            other => return Err(corrupt(format!("unknown index kind tag {other}"))),
        },
    };
    let nulls = match r.fields.get(&6) {
        // Absent means pre-policy encoding; the conservative legacy behavior
        // was any-NULL exemption. No deployed stores exist either way.
        None => crate::catalog::UniqueNulls::ExemptAnyNull,
        Some(_) => match r.u8f(6)? {
            1 => crate::catalog::UniqueNulls::ExemptAllNull,
            2 => crate::catalog::UniqueNulls::ExemptAnyNull,
            other => return Err(corrupt(format!("unknown unique-nulls tag {other}"))),
        },
    };
    let constraint = match r.opt_u8f(8)? {
        None => None,
        Some(1) => Some(crate::catalog::ConstraintProvenance::PrimaryKey),
        Some(2) => Some(crate::catalog::ConstraintProvenance::Unique),
        Some(other) => {
            return Err(corrupt(format!("unknown constraint-provenance tag {other}")))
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

fn encode_partition_spec(spec: &PartitionSpec) -> Vec<u8> {
    let mut w = TlvWriter::default();
    w.u32f(1, spec.column_idx as u32);
    w.u8f(2, encode_unit(spec.interval_unit));
    w.u32f(3, spec.interval_count);
    if let Some((unit, count)) = spec.retention {
        let mut inner = Vec::with_capacity(5);
        inner.push(encode_unit(unit));
        inner.extend_from_slice(&count.to_be_bytes());
        w.raw(4, &inner);
    }
    if let Some(bound) = spec.transition_bound {
        w.i64f(5, bound);
    }
    w.out
}

fn decode_partition_spec(data: &[u8]) -> Result<PartitionSpec, DbError> {
    let r = TlvReader::parse(data)?;
    r.reject_unknown(&[1, 2, 3, 4, 5])?;
    let retention = match r.fields.get(&4) {
        None => None,
        Some(payload) => {
            if payload.len() != 5 {
                return Err(corrupt("bad retention payload width"));
            }
            let unit = decode_unit(payload[0])?;
            let mut bytes = [0u8; 4];
            bytes.copy_from_slice(&payload[1..5]);
            Some((unit, u32::from_be_bytes(bytes)))
        }
    };
    Ok(PartitionSpec {
        column_idx: r.u32f(1)? as usize,
        interval_unit: decode_unit(r.u8f(2)?)?,
        interval_count: r.u32f(3)?,
        retention,
        transition_bound: r.opt_i64f(5)?,
    })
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
    r.reject_unknown(&[1, 2, 3, 4])?;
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
    Ok(crate::creation::CreationContext {
        dialect,
        schema: r.strf(2)?,
        empty_string_as_null,
        settings,
    })
}

fn encode_check(check: &CheckDef) -> Vec<u8> {
    let mut w = TlvWriter::default();
    w.strf(1, &check.name);
    w.strf(2, &check.expr_sql);
    if let Some(creation) = &check.creation {
        w.raw(3, &encode_creation(creation));
    }
    w.out
}

fn decode_check(data: &[u8]) -> Result<CheckDef, DbError> {
    let r = TlvReader::parse(data)?;
    r.reject_unknown(&[1, 2, 3])?;
    let creation = r
        .fields
        .get(&3)
        .map(|payload| decode_creation(payload))
        .transpose()?;
    Ok(CheckDef {
        name: r.strf(1)?,
        expr_sql: r.strf(2)?,
        creation,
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

fn encode_foreign_key(key: &ForeignKeyDef) -> Vec<u8> {
    let mut w = TlvWriter::default();
    w.strf(1, &key.name);
    w.raw(2, &encode_slots(&key.columns));
    w.strf(3, &key.parent_schema);
    w.strf(4, &key.parent_table);
    w.raw(5, &encode_slots(&key.parent_columns));
    w.u8f(
        6,
        match key.on_delete {
            DeleteRule::NoAction => 1,
            DeleteRule::Cascade => 2,
            DeleteRule::SetNull => 3,
        },
    );
    w.out
}

fn decode_foreign_key(data: &[u8]) -> Result<ForeignKeyDef, DbError> {
    let r = TlvReader::parse(data)?;
    r.reject_unknown(&[1, 2, 3, 4, 5, 6])?;
    Ok(ForeignKeyDef {
        name: r.strf(1)?,
        columns: decode_slots(r.required(2)?)?,
        parent_schema: r.strf(3)?,
        parent_table: r.strf(4)?,
        parent_columns: decode_slots(r.required(5)?)?,
        on_delete: match r.u8f(6)? {
            1 => DeleteRule::NoAction,
            2 => DeleteRule::Cascade,
            3 => DeleteRule::SetNull,
            other => return Err(corrupt(format!("unknown delete rule {other}"))),
        },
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
    envelope(KIND_TABLE, w.out)
}

pub fn decode_table(data: &[u8]) -> Result<TableDef, DbError> {
    let body = open_envelope(data, KIND_TABLE)?;
    let r = TlvReader::parse(body)?;
    r.reject_unknown(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11])?;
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
    if let Some(spec) = &table.partition
        && spec.column_idx >= table.columns.len()
    {
        return Err(corrupt(format!(
            "partition column slot {} outside column count {}",
            spec.column_idx,
            table.columns.len()
        )));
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
    if !view.references.is_empty() {
        let refs: Vec<Vec<u8>> = view.references.iter().map(encode_dependency).collect();
        w.raw(8, &encode_nested_list(&refs));
    }
    envelope(KIND_VIEW, w.out)
}

pub fn decode_view(data: &[u8]) -> Result<ViewDef, DbError> {
    let body = open_envelope(data, KIND_VIEW)?;
    let r = TlvReader::parse(body)?;
    r.reject_unknown(&[1, 2, 3, 4, 5, 6, 7, 8])?;
    let columns = decode_nested_list(r.required(5)?)?
        .iter()
        .map(|item| decode_column(item))
        .collect::<Result<Vec<_>, _>>()?;
    let references = match r.fields.get(&8) {
        None => Vec::new(),
        Some(payload) => decode_nested_list(payload)?
            .iter()
            .map(|item| decode_dependency(item))
            .collect::<Result<Vec<_>, _>>()?,
    };
    Ok(ViewDef {
        id: r.u32f(1)?,
        schema: r.strf(2)?,
        name: r.strf(3)?,
        spelling: r.opt_strf(7)?.unwrap_or_default(),
        query_sql: r.strf(4)?,
        creation: decode_creation(r.required(6)?)?,
        columns,
        references: std::sync::Arc::from(references.into_boxed_slice()),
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
    envelope(KIND_SEQUENCE, w.out)
}

pub fn decode_sequence(data: &[u8]) -> Result<SequenceDef, DbError> {
    let body = open_envelope(data, KIND_SEQUENCE)?;
    let r = TlvReader::parse(body)?;
    r.reject_unknown(&[1, 2, 3, 4, 5, 6, 7, 8])?;
    Ok(SequenceDef {
        id: r.u32f(1)?,
        schema: r.strf(2)?,
        name: r.strf(3)?,
        start: r.i64f(4)?,
        increment: r.i64f(5)?,
        min_value: r.opt_i64f(6)?,
        max_value: r.opt_i64f(7)?,
        cycle: r.boolf(8)?,
    })
}

const PROGRAM_UNIT_FORMAT_MAGIC: &[u8; 5] = b"TXPU\x01";

/// Encode persisted definition metadata for a program unit (G13.A/B).
/// Legacy stores hold raw UTF-8 source bytes with no magic prefix; the magic
/// is outside the grammar of any legacy source text.
pub fn encode_program_unit(unit: &crate::catalog::ProgramUnitDef) -> Vec<u8> {
    let mut w = TlvWriter::default();
    w.u64f(1, unit.id);
    w.raw(2, &encode_creation(&unit.creation));
    w.u8f(3, unit.rights.tag());
    w.u64f(4, unit.owner_id);
    w.u64f(5, unit.version);
    if !unit.references.is_empty() {
        let refs: Vec<Vec<u8>> = unit
            .references
            .iter()
            .map(encode_dependency)
            .collect();
        w.raw(6, &encode_nested_list(&refs));
    }
    w.strf(7, &unit.source);
    let mut out = Vec::with_capacity(PROGRAM_UNIT_FORMAT_MAGIC.len() + w.out.len());
    out.extend_from_slice(PROGRAM_UNIT_FORMAT_MAGIC);
    out.extend_from_slice(&w.out);
    out
}

fn encode_dependency(dependency: &crate::creation::Dependency) -> Vec<u8> {
    let mut w = TlvWriter::default();
    w.strf(1, &dependency.target_schema);
    w.strf(2, &dependency.target_name);
    w.u8f(3, dependency.kind.tag());
    if let Some(id) = dependency.target_id {
        w.u32f(4, id);
    }
    w.u64f(5, dependency.target_version);
    w.out
}

fn decode_dependency(data: &[u8]) -> Result<crate::creation::Dependency, DbError> {
    let r = TlvReader::parse(data)?;
    r.reject_unknown(&[1, 2, 3, 4, 5])?;
    let kind_tag = r.u8f(3)?;
    let kind = crate::creation::DependencyKind::from_tag(kind_tag)
        .ok_or_else(|| corrupt(format!("unknown dependency kind tag {kind_tag}")))?;
    let target_id = match r.fields.get(&4) {
        None => None,
        Some(_) => Some(r.u32f(4)?),
    };
    Ok(crate::creation::Dependency {
        target_schema: r.strf(1)?,
        target_name: r.strf(2)?,
        target_id,
        target_version: r.u64f(5)?,
        kind,
    })
}

/// Decode a program unit value. Legacy raw-source values decode under their
/// persisted schema with the Oracle defaults (G11/G13.A migration).
pub fn decode_program_unit(
    data: &[u8],
    schema: &str,
    kind: crate::catalog::ProgramUnitKind,
    name: &str,
) -> Result<crate::catalog::ProgramUnitDef, DbError> {
    let Some(body) = data.strip_prefix(PROGRAM_UNIT_FORMAT_MAGIC) else {
        let source = String::from_utf8(data.to_vec())
            .map_err(|_| corrupt("invalid UTF-8 in legacy program unit source"))?;
        let definition_kind = match kind {
            crate::catalog::ProgramUnitKind::Procedure => {
                crate::creation::DefinitionKind::Procedure
            }
            crate::catalog::ProgramUnitKind::Function => {
                crate::creation::DefinitionKind::Function
            }
            crate::catalog::ProgramUnitKind::PackageSpec
            | crate::catalog::ProgramUnitKind::PackageBody => {
                crate::creation::DefinitionKind::Package
            }
            crate::catalog::ProgramUnitKind::Trigger => crate::creation::DefinitionKind::Trigger,
        };
        return Ok(crate::catalog::ProgramUnitDef {
            schema: schema.to_string(),
            name: name.to_string(),
            kind,
            source,
            id: crate::creation::Definition::stable_id(definition_kind, schema, name),
            creation: crate::creation::CreationContext::new(
                trixdb_core::Dialect::Oracle,
                schema,
                true,
            ),
            rights: crate::creation::RightsPolicy::Definer,
            owner_id: 0,
            version: 0,
            references: std::sync::Arc::<[crate::creation::Dependency]>::from(
                Vec::<crate::creation::Dependency>::new(),
            ),
        });
    };
    let r = TlvReader::parse(body)?;
    r.reject_unknown(&[1, 2, 3, 4, 5, 6, 7])?;
    let rights_tag = r.u8f(3)?;
    let rights = crate::creation::RightsPolicy::from_tag(rights_tag)
        .ok_or_else(|| corrupt(format!("unknown rights policy tag {rights_tag}")))?;
    let references = match r.fields.get(&6) {
        None => Vec::new(),
        Some(payload) => decode_nested_list(payload)?
            .iter()
            .map(|item| decode_dependency(item))
            .collect::<Result<Vec<_>, _>>()?,
    };
    Ok(crate::catalog::ProgramUnitDef {
        schema: schema.to_string(),
        name: name.to_string(),
        kind,
        source: r.strf(7)?,
        id: r.u64f(1)?,
        creation: decode_creation(r.required(2)?)?,
        rights,
        owner_id: r.u64f(4)?,
        version: r.u64f(5)?,
        references: std::sync::Arc::from(references.into_boxed_slice()),
    })
}

pub fn encode_partition_meta(partition: &PartitionMeta) -> Vec<u8> {
    let mut w = TlvWriter::default();
    w.u64f(1, partition.id);
    w.strf(2, &partition.name);
    w.i64f(3, partition.low_bound);
    w.i64f(4, partition.high_bound);
    envelope(KIND_PARTITION_META, w.out)
}

pub fn decode_partition_meta(data: &[u8]) -> Result<PartitionMeta, DbError> {
    let body = open_envelope(data, KIND_PARTITION_META)?;
    let r = TlvReader::parse(body)?;
    r.reject_unknown(&[1, 2, 3, 4])?;
    let meta = PartitionMeta {
        id: r.u64f(1)? as PartitionId,
        name: r.strf(2)?,
        low_bound: r.i64f(3)?,
        high_bound: r.i64f(4)?,
    };
    if meta.low_bound > meta.high_bound {
        return Err(corrupt(format!(
            "partition {} has low bound above high bound",
            meta.name
        )));
    }
    Ok(meta)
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
    w.out
}

fn decode_column_extras(data: &[u8]) -> Result<(String, ColumnExtras), DbError> {
    let r = TlvReader::parse(data)?;
    r.reject_unknown(&[1, 2, 3, 4, 5])?;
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
    envelope(KIND_TABLE_EXTRAS, w.out)
}

pub fn decode_table_extras(data: &[u8]) -> Result<TableExtras, DbError> {
    let body = open_envelope(data, KIND_TABLE_EXTRAS)?;
    let r = TlvReader::parse(body)?;
    r.reject_unknown(&[1, 2, 3])?;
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
    Ok(TableExtras {
        temporary,
        columns,
        materialized_query,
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
            },
        );
        let bytes = encode_table_extras(&extras);
        assert_eq!(decode_table_extras(&bytes).unwrap(), extras);

        let mut bad = bytes.clone();
        bad.extend_from_slice(&[99, 0, 0, 0, 1, 0]);
        assert!(decode_table_extras(&bad).is_err());
    }
}
