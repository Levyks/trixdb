//! Packed, owned row batches for managed bindings. Version 1 uses little-endian
//! fixed-width cells followed by a byte payload. Offsets are absolute.
//!
//! Header: magic (TRB1), row count u32, column count u32, EOF u32,
//! logical byte count u64. Each cell is tag u32, auxiliary u32, value u64.
//! Variable values use auxiliary as byte length and value as offset. LOB
//! payloads contain two u64s (id, byte length); the tag distinguishes text.
use trixdb::Value;

use crate::TrixError;

const HEADER: usize = 24;
const CELL: usize = 16;

pub(crate) struct PackedBatch {
    bytes: Vec<u8>,
    next: usize,
    cells_end: usize,
}

impl PackedBatch {
    pub(crate) fn new(
        rows: usize,
        columns: usize,
        logical: usize,
        eof: bool,
    ) -> Result<Self, TrixError> {
        let rows32 =
            u32::try_from(rows).map_err(|_| TrixError::internal("packed row count overflow"))?;
        let cols32 = u32::try_from(columns)
            .map_err(|_| TrixError::internal("packed column count overflow"))?;
        let size = rows
            .checked_mul(columns)
            .and_then(|n| n.checked_mul(CELL))
            .and_then(|n| n.checked_add(HEADER))
            .ok_or_else(|| TrixError::internal("packed batch size overflow"))?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(size)
            .map_err(|_| TrixError::internal("packed batch allocation failed"))?;
        bytes.resize(size, 0);
        bytes[..4].copy_from_slice(b"TRB1");
        bytes[4..8].copy_from_slice(&rows32.to_le_bytes());
        bytes[8..12].copy_from_slice(&cols32.to_le_bytes());
        bytes[12..16].copy_from_slice(&u32::from(eof).to_le_bytes());
        bytes[16..24].copy_from_slice(&(logical as u64).to_le_bytes());
        Ok(Self {
            bytes,
            next: HEADER,
            cells_end: size,
        })
    }

    fn cell(&mut self, tag: u32, aux: u32, value: u64) -> Result<(), TrixError> {
        if self.next >= self.cells_end {
            return Err(TrixError::internal("too many packed cells"));
        }
        let slot = self
            .bytes
            .get_mut(self.next..self.next + CELL)
            .ok_or_else(|| TrixError::internal("inconsistent packed row width"))?;
        slot[..4].copy_from_slice(&tag.to_le_bytes());
        slot[4..8].copy_from_slice(&aux.to_le_bytes());
        slot[8..].copy_from_slice(&value.to_le_bytes());
        self.next += CELL;
        Ok(())
    }

    fn payload(&mut self, tag: u32, bytes: &[u8]) -> Result<(), TrixError> {
        let length = u32::try_from(bytes.len())
            .map_err(|_| TrixError::internal("packed value exceeds 4 GiB"))?;
        let offset = self.bytes.len() as u64;
        self.bytes
            .try_reserve(bytes.len())
            .map_err(|_| TrixError::internal("packed payload allocation failed"))?;
        self.bytes.extend_from_slice(bytes);
        self.cell(tag, length, offset)
    }

    pub(crate) fn value(&mut self, value: &Value) -> Result<(), TrixError> {
        match value {
            Value::Null => self.cell(0, 0, 0),
            Value::Bool(v) => self.cell(1, 0, u64::from(*v)),
            Value::Int64(v) => self.cell(2, 0, *v as u64),
            Value::Float64(v) => self.cell(3, 0, v.to_bits()),
            Value::Decimal(v) => self.payload(4, v.to_string().as_bytes()),
            Value::Varchar(v) => self.payload(5, v.as_bytes()),
            Value::Timestamp(v) => self.cell(6, 0, *v as u64),
            Value::Bytes(v) => self.payload(7, v),
            Value::TimestampTz {
                utc_micros,
                offset_minutes,
            } => self.cell(8, *offset_minutes as i32 as u32, *utc_micros as u64),
            Value::Time(v) => self.cell(9, 0, *v as u64),
            Value::IntervalYm(v) => self.cell(10, 0, *v as i64 as u64),
            Value::IntervalDs(v) => self.cell(11, 0, *v as u64),
            Value::Uuid(v) => self.payload(12, v),
        }
    }

    pub(crate) fn lob(&mut self, id: u64, length: u64, text: bool) -> Result<(), TrixError> {
        let mut descriptor = [0; 16];
        descriptor[..8].copy_from_slice(&id.to_le_bytes());
        descriptor[8..].copy_from_slice(&length.to_le_bytes());
        self.payload(if text { 13 } else { 14 }, &descriptor)
    }

    pub(crate) fn finish(self) -> Result<Vec<u8>, TrixError> {
        if self.next != self.cells_end {
            return Err(TrixError::internal("incomplete packed batch"));
        }
        Ok(self.bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_batch_matches_shared_golden() {
        let mut batch = PackedBatch::new(1, 15, 123, true).unwrap();
        for value in [
            Value::Null,
            Value::Bool(true),
            Value::Int64(-2),
            Value::Float64(1.5),
            Value::Decimal("123.45".parse().unwrap()),
            Value::Varchar("héllo".into()),
            Value::Timestamp(-100),
            Value::Bytes(vec![0, 255]),
            Value::TimestampTz {
                utc_micros: -123,
                offset_minutes: -60,
            },
            Value::Time(456),
            Value::IntervalYm(-12),
            Value::IntervalDs(-789),
            Value::Uuid(std::array::from_fn(|i| i as u8)),
        ] {
            batch.value(&value).unwrap();
        }
        batch.lob(42, 70000, true).unwrap();
        batch.lob(43, 90000, false).unwrap();
        let expected = include_str!("../tests/data/packed-v1.hex").trim();
        let actual: String = batch
            .finish()
            .unwrap()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn rejects_incomplete_and_excess_cells() {
        assert!(PackedBatch::new(usize::MAX, 2, 0, false).is_err());
        let batch = PackedBatch::new(1, 1, 0, false).unwrap();
        assert!(batch.finish().is_err());
        let mut batch = PackedBatch::new(1, 1, 0, false).unwrap();
        batch.value(&Value::Null).unwrap();
        assert!(batch.value(&Value::Null).is_err());
    }
}
