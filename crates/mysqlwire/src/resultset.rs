use crate::output;

/// Column definition for the protocol 4.1 result set format.
pub struct Column<'a> {
    pub schema: &'a [u8],
    pub table: &'a [u8],
    pub original_table: &'a [u8],
    pub name: &'a [u8],
    pub original_name: &'a [u8],
    pub collation: u16,
    pub length: u32,
    pub type_code: u8,
    pub flags: u16,
    pub decimals: u8,
}

pub fn column(out: &mut Vec<u8>, c: &Column<'_>) {
    for field in [
        b"def".as_slice(),
        c.schema,
        c.table,
        c.original_table,
        c.name,
        c.original_name,
    ] {
        output::bytes(out, field);
    }
    out.push(0x0c);
    out.extend_from_slice(&c.collation.to_le_bytes());
    out.extend_from_slice(&c.length.to_le_bytes());
    out.push(c.type_code);
    out.extend_from_slice(&c.flags.to_le_bytes());
    out.push(c.decimals);
    out.extend_from_slice(&[0, 0]);
}

pub fn eof(out: &mut Vec<u8>, status: u16, warnings: u16) {
    out.push(0xfe);
    out.extend_from_slice(&warnings.to_le_bytes());
    out.extend_from_slice(&status.to_le_bytes());
}

/// Begin a binary result row. Its null bitmap reserves the first two bits.
pub struct BinaryRow<'a> {
    out: &'a mut Vec<u8>,
    bitmap: usize,
    width: usize,
    index: usize,
}

impl<'a> BinaryRow<'a> {
    pub fn new(out: &'a mut Vec<u8>, width: usize) -> Self {
        out.push(0);
        let bitmap = out.len();
        out.resize(bitmap + (width + 2).div_ceil(8), 0);
        Self {
            out,
            bitmap,
            width,
            index: 0,
        }
    }

    pub fn null(&mut self) {
        assert!(self.index < self.width);
        let bit = self.index + 2;
        self.out[self.bitmap + bit / 8] |= 1 << (bit % 8);
        self.index += 1;
    }

    /// Write the already encoded non-null field directly into the row.
    pub fn value(&mut self, write: impl FnOnce(&mut Vec<u8>)) {
        assert!(self.index < self.width);
        write(self.out);
        self.index += 1;
    }

    pub fn complete(self) -> bool {
        self.index == self.width
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_null_bitmap_uses_two_bit_offset() {
        let mut out = Vec::new();
        let mut row = BinaryRow::new(&mut out, 9);
        row.null();
        for _ in 0..7 {
            row.value(|v| v.push(42));
        }
        row.null();
        assert!(row.complete());
        assert_eq!(out, [0, 4, 4, 42, 42, 42, 42, 42, 42, 42]);
    }

    #[test]
    fn column_definition_golden() {
        let mut out = Vec::new();
        column(
            &mut out,
            &Column {
                schema: b"",
                table: b"",
                original_table: b"",
                name: b"x",
                original_name: b"",
                collation: 63,
                length: 11,
                type_code: 3,
                flags: 1,
                decimals: 0,
            },
        );
        assert_eq!(
            out,
            [
                3, b'd', b'e', b'f', 0, 0, 0, 1, b'x', 0, 12, 63, 0, 11, 0, 0, 0, 3, 1, 0, 0, 0, 0
            ]
        );
    }
}
