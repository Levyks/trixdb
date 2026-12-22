//! Table of the distinct keys an operator has met.

use trixdb_core::numeric::{NumericDomain, coerce_numeric, finite_hash_bits};
use trixdb_core::{DbError, Value};

use super::KeyDomain;

const EMPTY: u32 = u32::MAX;
const NULL: u8 = 0;
const INTEGER: u8 = 1;

#[derive(Debug, Clone, Copy)]
struct Slot {
    /// The key itself when it is one integer, the hash of its bytes otherwise.
    word: u64,
    id: u32,
    integer: bool,
}

const VACANT: Slot = Slot {
    word: 0,
    id: EMPTY,
    integer: false,
};

/// Numbers distinct keys in order of arrival. Grouping, `DISTINCT`, set
/// operations and hash joins all number their keys here and keep what belongs
/// to a key in an array of their own, indexed by that number.
///
/// Two values are one key when their [`KeyDomain`] says so. A key of a single
/// exact integer lives in the slot; any other key is a run of bytes in one
/// shared buffer, so a new key allocates nothing of its own.
///
/// A lookup is [`Self::start`], one [`Self::push`] for each key position, then
/// [`Self::insert`] or [`Self::find`].
#[derive(Debug)]
pub struct KeyTable {
    domains: Vec<KeyDomain>,
    slots: Vec<Slot>,
    /// End of each key in `bytes`, by key number.
    ends: Vec<usize>,
    bytes: Vec<u8>,
    position: usize,
    integer: Option<i64>,
    has_null: bool,
    scratch: Vec<u8>,
}

impl KeyTable {
    pub fn new(domains: Vec<KeyDomain>) -> Self {
        Self {
            domains,
            slots: Vec::new(),
            ends: Vec::new(),
            bytes: Vec::new(),
            position: 0,
            integer: None,
            has_null: false,
            scratch: Vec::new(),
        }
    }

    /// How many keys the table holds.
    pub fn len(&self) -> usize {
        self.ends.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }

    /// Forget every key and keep the allocations.
    pub fn clear(&mut self) {
        self.slots.fill(VACANT);
        self.ends.clear();
        self.bytes.clear();
    }

    pub fn start(&mut self) {
        self.position = 0;
        self.integer = None;
        self.has_null = false;
        self.scratch.clear();
    }

    /// Whether the key being looked up has a NULL position.
    pub fn has_null(&self) -> bool {
        self.has_null
    }

    /// Memory the key being looked up takes once it is inserted.
    pub fn key_cost(&self) -> u64 {
        (2 * size_of::<Slot>() + size_of::<usize>() + self.scratch.len()) as u64
    }

    pub fn push(&mut self, value: &Value) -> Result<(), DbError> {
        let domain = self.domains[self.position];
        self.position += 1;
        if value.is_null() {
            self.has_null = true;
            self.scratch.push(NULL);
            return Ok(());
        }
        match domain {
            KeyDomain::Numeric(domain) => self.push_number(value, domain),
            KeyDomain::Text(collation) => {
                if let Value::Varchar(text) = value {
                    self.push_sized(12, |out| collation.group_key_into(text, out));
                } else {
                    self.push_opaque(value);
                }
                Ok(())
            }
            KeyDomain::Opaque => {
                self.push_opaque(value);
                Ok(())
            }
        }
    }

    fn push_number(&mut self, value: &Value, domain: NumericDomain) -> Result<(), DbError> {
        let integer = match (value, domain) {
            (Value::Int64(value), NumericDomain::Int | NumericDomain::Decimal) => Some(*value),
            (Value::Decimal(value), NumericDomain::Decimal) => value.to_i64(),
            _ => None,
        };
        if let Some(integer) = integer {
            self.push_integer(integer);
            return Ok(());
        }
        match coerce_numeric(value, domain)? {
            Value::Int64(value) => self.push_integer(value),
            Value::Decimal(value) => match value.to_i64() {
                Some(value) => self.push_integer(value),
                None => self.push_opaque(&Value::Decimal(value)),
            },
            value => self.push_opaque(&value),
        }
        Ok(())
    }

    fn push_integer(&mut self, value: i64) {
        if self.domains.len() == 1 {
            self.integer = Some(value);
        } else {
            self.push_fixed(INTEGER, &value.to_le_bytes());
        }
    }

    fn push_fixed(&mut self, tag: u8, bytes: &[u8]) {
        self.scratch.push(tag);
        self.scratch.extend_from_slice(bytes);
    }

    /// A value of variable size, led by its length so that no two keys of
    /// several positions run into the same bytes.
    fn push_sized(&mut self, tag: u8, write: impl FnOnce(&mut Vec<u8>)) {
        self.scratch.push(tag);
        let at = self.scratch.len();
        self.scratch.extend_from_slice(&[0; 4]);
        write(&mut self.scratch);
        let size = (self.scratch.len() - at - 4) as u32;
        self.scratch[at..at + 4].copy_from_slice(&size.to_le_bytes());
    }

    /// A value compared within its own type. Values of different types are
    /// different keys.
    fn push_opaque(&mut self, value: &Value) {
        match value {
            Value::Null => self.scratch.push(NULL),
            Value::Int64(value) => self.push_fixed(INTEGER, &value.to_le_bytes()),
            Value::Bool(value) => self.push_fixed(2, &[u8::from(*value)]),
            Value::Decimal(value) => {
                self.push_sized(3, |out| value.write_compact(out));
            }
            Value::Float64(value) => {
                let bits = if value.is_finite() {
                    finite_hash_bits(*value)
                } else {
                    value.to_bits()
                };
                self.push_fixed(4, &bits.to_le_bytes());
            }
            Value::Varchar(value) => {
                self.push_sized(5, |out| out.extend_from_slice(value.as_bytes()));
            }
            Value::Bytes(value) => self.push_sized(6, |out| out.extend_from_slice(value)),
            Value::Timestamp(value) => self.push_fixed(7, &value.to_le_bytes()),
            // Grouping and DISTINCT see the instant, not the offset.
            Value::TimestampTz { utc_micros, .. } => self.push_fixed(8, &utc_micros.to_le_bytes()),
            Value::Time(value) => self.push_fixed(9, &value.to_le_bytes()),
            Value::IntervalYm(value) => self.push_fixed(10, &value.to_le_bytes()),
            Value::IntervalDs(value) => self.push_fixed(11, &value.to_le_bytes()),
            Value::Uuid(value) => self.push_fixed(13, value),
        }
    }

    /// Hash of the key being looked up; equal keys hash alike in any table of
    /// the same domains.
    pub fn hash(&self) -> u64 {
        spread(self.word().0)
    }

    fn word(&self) -> (u64, bool) {
        match self.integer {
            Some(value) => (value as u64, true),
            None => (hash_bytes(&self.scratch), false),
        }
    }

    fn key(&self, id: u32) -> &[u8] {
        let id = id as usize;
        let start = if id == 0 { 0 } else { self.ends[id - 1] };
        &self.bytes[start..self.ends[id]]
    }

    /// The slot holding the key, or the vacant one it belongs in.
    fn slot(&self, word: u64, integer: bool) -> usize {
        let mask = self.slots.len() - 1;
        let mut at = spread(word) as usize & mask;
        loop {
            let slot = self.slots[at];
            if slot.id == EMPTY
                || (slot.word == word
                    && slot.integer == integer
                    && (integer || self.key(slot.id) == self.scratch))
            {
                return at;
            }
            at = (at + 1) & mask;
        }
    }

    /// The number of the key, if the table holds it.
    pub fn find(&self) -> Option<usize> {
        if self.slots.is_empty() {
            return None;
        }
        let (word, integer) = self.word();
        let id = self.slots[self.slot(word, integer)].id;
        (id != EMPTY).then_some(id as usize)
    }

    /// The number of the key, and whether this call added it.
    pub fn insert(&mut self) -> Result<(usize, bool), DbError> {
        if self.ends.len() * 4 >= self.slots.len() * 3 {
            self.grow();
        }
        let (word, integer) = self.word();
        let at = self.slot(word, integer);
        if self.slots[at].id != EMPTY {
            return Ok((self.slots[at].id as usize, false));
        }
        let id = u32::try_from(self.ends.len())
            .ok()
            .filter(|id| *id != EMPTY)
            .ok_or_else(|| DbError::ResourceExceeded("more distinct keys than 2^32".into()))?;
        if !integer {
            self.bytes.extend_from_slice(&self.scratch);
        }
        self.ends.push(self.bytes.len());
        self.slots[at] = Slot { word, id, integer };
        Ok((id as usize, true))
    }

    fn grow(&mut self) {
        let size = (self.slots.len() * 2).max(16);
        let old = std::mem::replace(&mut self.slots, vec![VACANT; size]);
        for slot in old {
            if slot.id == EMPTY {
                continue;
            }
            let mut at = spread(slot.word) as usize & (size - 1);
            while self.slots[at].id != EMPTY {
                at = (at + 1) & (size - 1);
            }
            self.slots[at] = slot;
        }
    }
}

/// The product of two words folded onto itself, so that every input bit
/// reaches the low bits a table is indexed by.
#[inline]
fn fold(a: u64, b: u64) -> u64 {
    let product = u128::from(a) * u128::from(b);
    product as u64 ^ (product >> 64) as u64
}

#[inline]
fn spread(word: u64) -> u64 {
    fold(word ^ 0x243f_6a88_85a3_08d3, 0x9e37_79b9_7f4a_7c15)
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut hash = bytes.len() as u64;
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        let word = u64::from_le_bytes(chunk.try_into().expect("eight bytes"));
        hash = fold(hash ^ word, 0x517c_c1b7_2722_0a95).wrapping_add(word);
    }
    let rest = chunks.remainder();
    if !rest.is_empty() {
        let mut last = [0u8; 8];
        last[..rest.len()].copy_from_slice(rest);
        let word = u64::from_le_bytes(last);
        hash = fold(hash ^ word, 0x517c_c1b7_2722_0a95).wrapping_add(word);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;
    use trixdb_core::CollationId;

    fn insert(table: &mut KeyTable, key: &[Value]) -> (usize, bool) {
        table.start();
        for value in key {
            table.push(value).unwrap();
        }
        table.insert().unwrap()
    }

    fn decimal(text: &str) -> Value {
        Value::Decimal(text.parse().unwrap())
    }

    fn text(value: &str) -> Value {
        Value::Varchar(value.into())
    }

    #[test]
    fn numbers_are_one_key_whatever_their_representation() {
        let mut table = KeyTable::new(vec![KeyDomain::Numeric(NumericDomain::Decimal)]);
        assert_eq!(insert(&mut table, &[Value::Int64(5)]), (0, true));
        assert_eq!(insert(&mut table, &[decimal("5.0")]), (0, false));
        assert_eq!(insert(&mut table, &[decimal("5.5")]), (1, true));
        assert_eq!(insert(&mut table, &[decimal("5.50")]), (1, false));
        assert_eq!(insert(&mut table, &[Value::Null]), (2, true));
        assert_eq!(insert(&mut table, &[Value::Int64(0)]), (3, true));
        assert_eq!(insert(&mut table, &[Value::Null]), (2, false));
        // Past the range of an integer, and either side of zero.
        assert_eq!(
            insert(&mut table, &[decimal("9223372036854775808")]),
            (4, true)
        );
        assert_eq!(insert(&mut table, &[Value::Int64(i64::MIN)]), (5, true));
        assert_eq!(
            insert(&mut table, &[decimal("-9223372036854775808")]),
            (5, false)
        );
        assert_eq!(insert(&mut table, &[decimal("-5.5")]), (6, true));
    }

    #[test]
    fn floats_meet_integers_as_floats() {
        let mut table = KeyTable::new(vec![KeyDomain::Numeric(NumericDomain::Float)]);
        assert_eq!(insert(&mut table, &[Value::Float64(0.0)]), (0, true));
        assert_eq!(insert(&mut table, &[Value::Float64(-0.0)]), (0, false));
        assert_eq!(insert(&mut table, &[Value::Int64(0)]), (0, false));
        assert_eq!(insert(&mut table, &[decimal("0.5")]), (1, true));
        assert_eq!(insert(&mut table, &[Value::Float64(0.5)]), (1, false));
        table.start();
        assert!(table.push(&Value::Float64(f64::NAN)).is_err());
    }

    #[test]
    fn positions_do_not_run_together() {
        let mut table = KeyTable::new(vec![KeyDomain::Opaque; 2]);
        assert_eq!(insert(&mut table, &[text("ab"), text("c")]), (0, true));
        assert_eq!(insert(&mut table, &[text("a"), text("bc")]), (1, true));
        assert_eq!(insert(&mut table, &[Value::Null, text("c")]), (2, true));
        assert_eq!(insert(&mut table, &[text(""), text("c")]), (3, true));
        assert_eq!(insert(&mut table, &[text("ab"), text("c")]), (0, false));
    }

    #[test]
    fn text_follows_its_collation() {
        let general = CollationId::from_name("utf8mb4_general_ci").unwrap();
        let mut table = KeyTable::new(vec![KeyDomain::Text(general)]);
        assert_eq!(insert(&mut table, &[text("Ana")]), (0, true));
        assert_eq!(insert(&mut table, &[text("aNA")]), (0, false));
        assert_eq!(insert(&mut table, &[text("Bia")]), (1, true));
    }

    /// Keys whose low bits are all alike, and every key found again after the
    /// table has grown many times over.
    #[test]
    fn many_keys_keep_their_numbers() {
        let mut table = KeyTable::new(vec![KeyDomain::INT]);
        for key in 0..20_000_i64 {
            assert_eq!(
                insert(&mut table, &[Value::Int64(key << 32)]),
                (key as usize, true)
            );
        }
        for key in 0..20_000_i64 {
            table.start();
            table.push(&Value::Int64(key << 32)).unwrap();
            assert_eq!(table.find(), Some(key as usize));
        }
        table.start();
        table.push(&Value::Int64(1)).unwrap();
        assert_eq!(table.find(), None);
        table.clear();
        assert_eq!(table.find(), None);
        assert_eq!(insert(&mut table, &[Value::Int64(1)]), (0, true));
    }
}
