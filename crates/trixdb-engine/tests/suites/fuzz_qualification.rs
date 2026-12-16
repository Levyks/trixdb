//! Deterministic malformed-input fuzz checks for lexical extensions, parser,
//! catalog codecs and key/row decoders. Seeds are fixed so failures reproduce.

use std::panic::{AssertUnwindSafe, catch_unwind};
use trixdb_core::{DataType, Dialect, Domain};
use trixdb_engine::catalog::ProgramUnitKind;
use trixdb_engine::catalog_codec::{
    decode_column, decode_domain, decode_partition_meta, decode_program_unit, decode_sequence,
    decode_table, decode_table_extras, decode_view,
};
use trixdb_engine::keyutil::{decode_canonical_key_component, decode_exact_key_component};
use trixdb_engine::parse_statement;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn bytes(&mut self, max: usize) -> Vec<u8> {
        let len = (self.next() as usize) % (max + 1);
        (0..len).map(|_| (self.next() >> 24) as u8).collect()
    }
}

fn no_panic<T>(what: &str, input: &[u8], f: impl FnOnce() -> T) {
    let result = catch_unwind(AssertUnwindSafe(f));
    assert!(
        result.is_ok(),
        "{what} panicked for malformed input {input:02x?}"
    );
}

#[test]
fn catalog_codecs_never_panic_on_malformed_bytes() {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for _ in 0..1500 {
        let bytes = rng.bytes(64);
        no_panic("decode_table", &bytes, || decode_table(&bytes));
        no_panic("decode_view", &bytes, || decode_view(&bytes));
        no_panic("decode_sequence", &bytes, || decode_sequence(&bytes));
        no_panic("decode_column", &bytes, || decode_column(&bytes));
        no_panic("decode_domain", &bytes, || decode_domain(&bytes));
        no_panic("decode_partition_meta", &bytes, || {
            decode_partition_meta(&bytes)
        });
        no_panic("decode_table_extras", &bytes, || {
            decode_table_extras(&bytes)
        });
        no_panic("decode_program_unit", &bytes, || {
            decode_program_unit(&bytes, "S", ProgramUnitKind::Procedure, "P")
        });
    }
}

#[test]
fn parser_and_bind_scanner_never_panic_on_fuzzed_sql() {
    let fragments = [
        "SELECT", ":", "?", "$", "1", "x", "(", ")", ",", "'a'", "\"q\"", "/*", "*/", "--", "\n",
        "FROM", "DUAL", "WHERE", "=", "AND", "NOT", "BETWEEN", "NULL", "OR", "||", "q'[", "]'",
        ";", "`", "N'", "x'00'", "CAST", "AS", "INTERVAL", "DATE", "''", "@",
    ];
    let mut rng = Rng(0x243f_6a88_85a3_08d3);
    for _ in 0..2500 {
        let parts = (rng.next() as usize % 24) + 1;
        let mut sql = String::new();
        for _ in 0..parts {
            sql.push_str(fragments[rng.next() as usize % fragments.len()]);
            if rng.next().is_multiple_of(3) {
                sql.push(' ');
            }
        }
        for dialect in [Dialect::Oracle, Dialect::MySql] {
            no_panic("parse_statement", sql.as_bytes(), || {
                let _ = parse_statement(&sql, dialect);
            });
        }
    }
}

#[test]
fn key_and_row_decoders_never_panic_on_malformed_bytes() {
    let types = [
        DataType::Bool,
        DataType::Int64,
        DataType::Float64,
        DataType::Decimal {
            precision: None,
            scale: None,
        },
        DataType::Varchar { max_len: None },
        DataType::Bytes,
        DataType::Blob,
        DataType::Date,
        DataType::Timestamp { precision: 6 },
        DataType::TimestampTz { precision: 6 },
        DataType::Time { precision: 6 },
        DataType::IntervalYm { precision: 9 },
        DataType::IntervalDs {
            day_precision: 9,
            fraction_precision: 6,
        },
        DataType::Json,
        DataType::Uuid,
        DataType::Enum {
            members: vec!["a".into(), "b".into()],
        },
    ];
    let mut rng = Rng(0x1319_8a2e_0370_7344);
    for _ in 0..1200 {
        let bytes = rng.bytes(48);
        no_panic("decode_row", &bytes, || {
            let _ = trixdb_storage::key_codec::decode_row(&bytes);
        });
        for ty in &types {
            for desc in [false, true] {
                no_panic("decode_exact_key_component", &bytes, || {
                    let _ = decode_exact_key_component(&bytes, 0, ty, desc);
                });
                no_panic("decode_canonical_key_component", &bytes, || {
                    let _ = decode_canonical_key_component(&bytes, 0, ty, desc);
                });
            }
        }
        if let Ok(domain) = decode_domain(&bytes) {
            let _ = domain.validate();
        } else {
            let _ = Domain::from_data_type(&DataType::Int64);
        }
    }
}
