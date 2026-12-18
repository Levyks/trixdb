//! Seeded datasets, expected results and the shared result fold.
//!
//! Everything the timed regions consume (keys, bind values, expected
//! checksums) is generated here, outside the timed region, from `(seed, id)`
//! alone, so two runs with the same seed see byte-identical inputs and a
//! layer's result can be checked against an oracle that never touched the
//! engine.

use sha2::{Digest, Sha256};
use trixdb_core::{Number, Value};

use crate::report::DatasetEntry;

pub fn hash64(seed: u64, a: u64) -> u64 {
    let mut z = seed
        .wrapping_add(a.wrapping_mul(0x9E37_79B9_7F4A_7C15))
        .wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

pub struct Rng(pub u64);
impl Rng {
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        hash64(self.0, 7)
    }
    pub fn range(&mut self, lo: u64, hi_inclusive: u64) -> u64 {
        lo + self.next_u64() % (hi_inclusive - lo + 1)
    }
}

fn fnv(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Result fold for one value. Integral decimals fold like `Int64` so a
/// column's storage representation cannot change a checksum.
pub fn fold_value(v: &Value) -> u64 {
    match v {
        Value::Null => 0x55,
        Value::Bool(b) => *b as u64 + 2,
        Value::Int64(i) => *i as u64,
        Value::Float64(f) => f.to_bits(),
        Value::Decimal(n) => match n.to_i64().filter(|_| n.is_integer()) {
            Some(i) => i as u64,
            None => fnv(n.normalize().to_string().as_bytes()),
        },
        Value::Varchar(s) => fnv(s.as_bytes()),
        Value::Timestamp(t) | Value::Time(t) | Value::IntervalDs(t) => *t as u64,
        Value::Bytes(b) => fnv(b),
        Value::Uuid(id) => fnv(id),
        Value::TimestampTz { utc_micros, .. } => *utc_micros as u64,
        Value::IntervalYm(m) => *m as i64 as u64,
    }
}

/// Order-dependent fold of a projected row (column order is part of the result).
pub fn fold_row(values: &[Value]) -> u64 {
    values.iter().fold(0x1234_5678u64, |acc, v| {
        acc.rotate_left(7).wrapping_mul(0x0100_0000_01b3) ^ fold_value(v)
    })
}

pub fn fold_i64s(values: &[i64]) -> u64 {
    values.iter().fold(0x1234_5678u64, |acc, v| {
        acc.rotate_left(7).wrapping_mul(0x0100_0000_01b3) ^ (*v as u64)
    })
}

// ---------- pk / write dataset ----------

pub const PK_DDL: [&str; 2] = [
    "CREATE TABLE g07_pk (id INTEGER PRIMARY KEY, grp INTEGER, v INTEGER, s VARCHAR2(24))",
    "CREATE INDEX g07_pk_grp ON g07_pk (grp)",
];

/// The write target: PK row key, a non-unique index key and a unique index
/// (guard) key per row.
pub const WRITE_DDL: [&str; 3] = [
    "CREATE TABLE g07_wr (id INTEGER PRIMARY KEY, grp INTEGER, v INTEGER, s VARCHAR2(24))",
    "CREATE INDEX g07_wr_grp ON g07_wr (grp)",
    "CREATE UNIQUE INDEX g07_wr_s ON g07_wr (s)",
];

pub fn pk_row(seed: u64, id: i64) -> [Value; 4] {
    let h = hash64(seed, id as u64);
    [
        Value::Int64(id),
        Value::Int64((h % 100) as i64),
        Value::Int64((hash64(seed ^ 0xA5, id as u64) % 1_000_000) as i64),
        Value::Varchar(format!("s{id:010}")),
    ]
}

/// The projection every layer returns for a PK read: `(grp, v)`.
pub const PK_PROJECTION: [usize; 2] = [1, 2];

pub fn pk_projection_fold(seed: u64, id: i64) -> u64 {
    let row = pk_row(seed, id);
    fold_row(&[row[1].clone(), row[2].clone()])
}

pub fn pk_query_ids(seed: u64, rows: u64, count: usize) -> Vec<i64> {
    let mut rng = Rng(seed ^ 0x5151);
    (0..count).map(|_| rng.range(1, rows) as i64).collect()
}

pub fn pk_dataset(seed: u64, rows: u64) -> DatasetEntry {
    let mut h = Sha256::new();
    for id in 1..=rows as i64 {
        for v in pk_row(seed, id) {
            h.update(fold_value(&v).to_le_bytes());
        }
    }
    DatasetEntry {
        name: "pk".into(),
        rows,
        seed,
        schema_sql: PK_DDL
            .iter()
            .chain(WRITE_DDL.iter())
            .map(|s| s.to_string())
            .collect(),
        sha256: h.finalize().iter().map(|b| format!("{b:02x}")).collect(),
    }
}

// ---------- wide tables ----------

pub fn wide_ddl(cols: usize) -> Vec<String> {
    let mut defs = vec![
        "c0 INTEGER PRIMARY KEY".to_string(),
        "c1 INTEGER".to_string(),
    ];
    for k in 2..cols {
        defs.push(if k % 3 == 0 {
            format!("c{k} VARCHAR2(16)")
        } else {
            format!("c{k} INTEGER")
        });
    }
    vec![format!("CREATE TABLE g07_w{cols} ({})", defs.join(", "))]
}

/// Column 1 is the survivor selector, uniform on 0..100: `c1 < p` keeps p%.
pub fn wide_row(seed: u64, cols: usize, id: i64) -> Vec<Value> {
    let mut row = Vec::with_capacity(cols);
    row.push(Value::Int64(id));
    row.push(Value::Int64((hash64(seed ^ 0x77, id as u64) % 100) as i64));
    for k in 2..cols {
        let h = hash64(seed ^ (k as u64 * 0x101), id as u64);
        row.push(if k % 3 == 0 {
            Value::Varchar(format!("t{}", h % 100_000))
        } else {
            Value::Int64((h % 1_000_000) as i64)
        });
    }
    row
}

pub fn wide_dataset(seed: u64, cols: usize, rows: u64) -> DatasetEntry {
    let mut h = Sha256::new();
    for id in 1..=rows as i64 {
        for v in wide_row(seed, cols, id) {
            h.update(fold_value(&v).to_le_bytes());
        }
    }
    DatasetEntry {
        name: format!("wide{cols}"),
        rows,
        seed,
        schema_sql: wide_ddl(cols),
        sha256: h.finalize().iter().map(|b| format!("{b:02x}")).collect(),
    }
}

/// SQL projection list and expected `(rows, fold)` of `SELECT <proj> FROM g07_w<cols> WHERE c1 < pct`.
pub fn wide_expected(seed: u64, cols: usize, rows: u64, proj: &[usize], pct: i64) -> (u64, u64) {
    let (mut count, mut sink) = (0u64, 0u64);
    for id in 1..=rows as i64 {
        let row = wide_row(seed, cols, id);
        if matches!(row[1], Value::Int64(sel) if sel < pct) {
            count += 1;
            let projected: Vec<Value> = proj.iter().map(|&c| row[c].clone()).collect();
            sink = sink.wrapping_add(fold_row(&projected));
        }
    }
    (count, sink)
}

// ---------- numeric dataset ----------

/// `(column name, SQL type)` for the numeric axis. `u_big` is created through
/// a MySQL-dialect session because Oracle has no unsigned integer.
pub const NUM_COLUMNS: [(&str, &str); 8] = [
    ("c_signed", "INTEGER"),
    ("c_dec_int", "NUMBER(18,0)"),
    ("c_dec_frac", "NUMBER(14,4)"),
    ("c_text", "VARCHAR2(24)"),
    ("c_time", "TIMESTAMP"),
    ("c_w16", "NUMBER(4,0)"),
    ("c_w32", "NUMBER(9,0)"),
    ("c_f64", "BINARY_DOUBLE"),
];

pub fn num_ddl_oracle() -> String {
    let cols: Vec<String> = NUM_COLUMNS
        .iter()
        .map(|(n, t)| format!("{n} {t}"))
        .collect();
    format!(
        "CREATE TABLE g07_num (id INTEGER PRIMARY KEY, sel INTEGER, {})",
        cols.join(", ")
    )
}

pub const NUM_DDL_UNSIGNED: &str =
    "CREATE TABLE g07_numu (id BIGINT PRIMARY KEY, sel INT, c_unsigned BIGINT UNSIGNED)";

pub fn num_row(seed: u64, id: i64) -> Vec<Value> {
    let h = |k: u64| hash64(seed ^ k, id as u64);
    vec![
        Value::Int64(id),
        Value::Int64((h(1) % 100) as i64),
        Value::Int64((h(2) % 2_000_000) as i64 - 1_000_000),
        Value::Decimal(Number::new((h(3) % 1_000_000_000) as i64, 0)),
        Value::Decimal(Number::new((h(4) % 100_000_000) as i64 - 50_000_000, 4)),
        Value::Varchar(format!("n{:08x}", h(5) % 0xFFFF_FFFF)),
        Value::Timestamp(1_700_000_000_000_000 + (h(6) % 1_000_000_000) as i64 * 1_000),
        Value::Int64((h(7) % 9_000) as i64),
        Value::Int64((h(8) % 900_000_000) as i64),
        Value::Float64((h(9) % 1_000_000) as f64 / 64.0),
    ]
}

/// Large unsigned values exercise the full unsigned range: stored as the bit
/// pattern's decimal in a MySQL session, folded as text-free u64.
pub fn numu_row(seed: u64, id: i64) -> (i64, i64, u64) {
    (
        id,
        (hash64(seed ^ 11, id as u64) % 100) as i64,
        hash64(seed ^ 12, id as u64),
    )
}

pub fn num_dataset(seed: u64, rows: u64) -> DatasetEntry {
    let mut h = Sha256::new();
    for id in 1..=rows as i64 {
        for v in num_row(seed, id) {
            h.update(fold_value(&v).to_le_bytes());
        }
        h.update(numu_row(seed, id).2.to_le_bytes());
    }
    let mut ddl = vec![num_ddl_oracle(), NUM_DDL_UNSIGNED.to_string()];
    ddl.push("-- unsigned table is created in a MySQL-dialect session".into());
    DatasetEntry {
        name: "numeric".into(),
        rows,
        seed,
        schema_sql: ddl,
        sha256: h.finalize().iter().map(|b| format!("{b:02x}")).collect(),
    }
}

/// `g07_num` only (the unsigned table is loaded in separate points).
pub fn num_rows_dataset(seed: u64, rows: u64) -> DatasetEntry {
    let mut h = Sha256::new();
    for id in 1..=rows as i64 {
        for v in num_row(seed, id) {
            h.update(fold_value(&v).to_le_bytes());
        }
    }
    DatasetEntry {
        name: "numeric_rows".into(),
        rows,
        seed,
        schema_sql: vec![num_ddl_oracle()],
        sha256: h.finalize().iter().map(|b| format!("{b:02x}")).collect(),
    }
}

/// `g07_numu` (MySQL-dialect BIGINT UNSIGNED table).
pub fn numu_dataset(seed: u64, rows: u64) -> DatasetEntry {
    let mut h = Sha256::new();
    for id in 1..=rows as i64 {
        let (id, sel, u) = numu_row(seed, id);
        h.update(fold_value(&Value::Int64(id)).to_le_bytes());
        h.update(fold_value(&Value::Int64(sel)).to_le_bytes());
        h.update(u.to_le_bytes());
    }
    DatasetEntry {
        name: "numeric_unsigned".into(),
        rows,
        seed,
        schema_sql: vec![NUM_DDL_UNSIGNED.to_string()],
        sha256: h.finalize().iter().map(|b| format!("{b:02x}")).collect(),
    }
}

/// SHA-256 over the same value fold used by dataset entries, for rows held in memory.
pub fn hash_value_rows<'a>(rows: impl IntoIterator<Item = &'a Vec<Value>>) -> String {
    let mut h = Sha256::new();
    for row in rows {
        for value in row {
            h.update(fold_value(value).to_le_bytes());
        }
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}
