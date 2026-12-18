//! Deterministic malformed-frame fuzz coverage for the TNS/TTC wire decoders
//! exposed by `tnswire` and the adapter-facing bind/row encoders. Seeds are
//! fixed so every failure reproduces from the printed payload bytes.

#[allow(unused_imports)]
use std::panic::{AssertUnwindSafe, catch_unwind};

use tnswire::bind::BindLayout;
use tnswire::wire::{self, BindValue};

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

    fn text(&mut self, alphabet: &[&str], max_parts: usize) -> String {
        let parts = (self.next() as usize) % (max_parts + 1);
        let mut out = String::new();
        for _ in 0..parts {
            out.push_str(alphabet[(self.next() as usize) % alphabet.len()]);
        }
        out
    }
}

fn no_panic<T>(what: &str, input: &[u8], f: impl FnOnce() -> T) {
    let result = catch_unwind(AssertUnwindSafe(f));
    assert!(
        result.is_ok(),
        "{what} panicked for malformed input {input:02x?}"
    );
}

fn fuzz_bind_values(bytes: &[u8]) -> Vec<BindValue> {
    let text = String::from_utf8_lossy(bytes).into_owned();
    vec![
        BindValue::Null,
        BindValue::String(text.clone()),
        BindValue::Number(text.clone()),
        BindValue::Temporal(text.clone()),
        BindValue::Temporal(format!("TIMESTAMP '{text}'")),
        BindValue::Temporal(format!("TIMESTAMPTZ '{text}'")),
        BindValue::Bytes(bytes.to_vec()),
        BindValue::Boolean(bytes.first().is_some_and(|b| b & 1 != 0)),
        BindValue::BinaryDouble(f64::from_bits(u64::from_le_bytes([
            0,
            0,
            0,
            0,
            bytes.first().copied().unwrap_or(0),
            bytes.get(1).copied().unwrap_or(0),
            0,
            0,
        ]))),
        BindValue::RefCursor,
    ]
}

#[test]
fn tns_wire_frame_decoders_never_panic_on_fuzzed_payloads() {
    const SEED: u64 = 0x243f_6a88_85a3_08d3;
    let mut rng = Rng(SEED);
    for _ in 0..2500 {
        let payload = rng.bytes(128);
        let sql_text = String::from_utf8_lossy(&payload).into_owned();
        let binds = fuzz_bind_values(&payload);
        let national = wire::BindType {
            oracle_type: 1,
            national: true,
        };
        let bind_types: [Vec<wire::BindType>; 5] = [
            Vec::new(),
            vec![1.into()],
            vec![2.into(), 1.into()],
            vec![1.into(), 23.into(), 12.into(), 102.into()],
            vec![national, 23.into()],
        ];
        let func_code = payload.get(3).copied().unwrap_or(0);

        no_panic("wire::is_ano_negotiation", &payload, || {
            let _ = wire::is_ano_negotiation(&payload);
        });
        no_panic("wire::parse_ano_request", &payload, || {
            if let Ok(request) = wire::parse_ano_request(&payload) {
                let _ = request.unsatisfiable_requirement();
            }
        });
        no_panic("wire::strip_piggyback", &payload, || {
            let _ = wire::strip_piggyback(&payload);
        });
        no_panic("wire::piggyback_closed_cursors", &payload, || {
            let _ = wire::piggyback_closed_cursors(&payload);
        });
        no_panic("wire::parse_protocol_request", &payload, || {
            let _ = wire::parse_protocol_request(&payload);
        });
        no_panic("wire::parse_data_types_caps", &payload, || {
            let _ = wire::parse_data_types_caps(&payload);
        });
        no_panic("wire::build_data_types_response", &payload, || {
            let _ = wire::build_data_types_response(&payload);
        });
        no_panic("wire::echo_data_types_response", &payload, || {
            let _ = wire::echo_data_types_response(&payload);
        });
        no_panic("wire::parse_oci_auth", &payload, || {
            let _ = wire::parse_oci_auth(&payload);
        });
        no_panic("wire::parse_auth_phase_one_request", &payload, || {
            let _ = wire::parse_auth_phase_one_request(&payload);
        });
        no_panic("wire::parse_auth_phase_two_request", &payload, || {
            let _ = wire::parse_auth_phase_two_request(&payload);
        });
        no_panic(
            "wire::parse_auth_phase_two_request_na_no_verlist",
            &payload,
            || {
                let _ = wire::parse_auth_phase_two_request_na_no_verlist(&payload);
            },
        );
        no_panic("wire::execute_frame_has_no_sql", &payload, || {
            let _ = wire::execute_frame_has_no_sql(&payload);
        });
        no_panic("wire::execute_commit_requested", &payload, || {
            for oci in [false, true] {
                let _ = wire::execute_commit_requested(&payload, func_code, oci);
            }
        });
        no_panic("wire::execute_declared_sql_len", &payload, || {
            let _ = wire::execute_declared_sql_len(&payload);
        });
        no_panic("wire::parse_execute_cursor_id", &payload, || {
            let _ = wire::parse_execute_cursor_id(&payload);
        });
        no_panic("wire::parse_execute_request", &payload, || {
            let _ = wire::parse_execute_request(&payload);
        });
        no_panic("wire::parse_execute_request_oci", &payload, || {
            let _ = wire::parse_execute_request_oci(&payload);
        });
        no_panic("wire::execute_frame_incomplete", &payload, || {
            let _ = wire::execute_frame_incomplete(&payload);
        });
        no_panic("wire::parse_reexecute_cursor_id_oci", &payload, || {
            let _ = wire::parse_reexecute_cursor_id_oci(&payload, func_code);
        });
        no_panic("wire::parse_reparse_cursor_id_oci", &payload, || {
            let _ = wire::parse_reparse_cursor_id_oci(&payload);
        });
        no_panic("wire::parse_reexecute_cursor_id", &payload, || {
            let _ = wire::parse_reexecute_cursor_id(&payload);
        });
        no_panic("wire::reexecute_prefetch", &payload, || {
            let _ = wire::reexecute_prefetch(&payload);
        });
        no_panic("wire::parse_fetch_request", &payload, || {
            let _ = wire::parse_fetch_request(&payload);
        });
        no_panic("wire::parse_fetch_request_oci", &payload, || {
            let _ = wire::parse_fetch_request_oci(&payload);
        });
        for types in &bind_types {
            no_panic("wire::parse_reexecute_request", &payload, || {
                let _ = wire::parse_reexecute_request(&payload, "SELECT :a FROM DUAL", types);
            });
            no_panic("wire::parse_reexecute_request_oci_ex", &payload, || {
                let _ = wire::parse_reexecute_request_oci_ex(
                    &payload,
                    "SELECT :a FROM DUAL",
                    types,
                    false,
                );
                let _ = wire::parse_reexecute_request_oci_ex(
                    &payload,
                    "SELECT :a FROM DUAL",
                    types,
                    true,
                );
            });
            no_panic("wire::parse_execute_values_scan", &payload, || {
                let _ = wire::parse_execute_values_scan(&payload, "SELECT :a FROM DUAL", types);
            });
        }
        no_panic("wire::substitute_bind_values", &payload, || {
            let _ = wire::substitute_bind_values(&sql_text, &binds);
        });
        no_panic("wire::split_returning_into", &payload, || {
            let _ = wire::split_returning_into(&sql_text);
        });
        no_panic("wire::temporal_bind_text", &payload, || {
            let _ = wire::temporal_bind_text(&sql_text);
        });
        no_panic("wire::encode_oracle_number_decimal", &payload, || {
            let _ = wire::encode_oracle_number_decimal(&sql_text);
        });
        no_panic("lob::parse_define_request", &payload, || {
            let _ = tnswire::lob::parse_define_request(&payload);
        });
        no_panic("lob::parse_lob_request", &payload, || {
            let _ = tnswire::lob::parse_lob_request(&payload);
        });
        no_panic("tns::parse_connect_payload", &payload, || {
            let _ = tnswire::tns::parse_connect_payload(&payload);
        });
        let prefix = [0u8, 0, 0, 0, 0, 0].map(|_| payload.first().copied().unwrap_or(0));
        let _ = tnswire::tns::looks_like_tls_client_hello(prefix);
    }
}

#[test]
fn tns_bind_scanner_and_layout_never_panic_on_fuzzed_sql() {
    const SEED: u64 = 0x1319_8a2e_0370_7344;
    let fragments = [
        "SELECT", " ", ":", ":1", ":2", ":x", ":X", ":0", "::", ":=", "q'[", "]'", "'", "\"", "/*",
        "*/", "--", "\n", "?", "é", "😀", "\0", "FROM", "DUAL", "WHERE", "=", ";", "(", ")", ",",
        "@", "N'", "x'00'", "BEGIN", "DECLARE", "END",
    ];
    let mut rng = Rng(SEED);
    for case in 0..2500 {
        let sql = rng.text(&fragments, 20);
        let value_count = (rng.next() as usize) % 6;
        no_panic("bind::is_plsql_unit", sql.as_bytes(), || {
            let _ = tnswire::bind::is_plsql_unit(&sql);
        });
        no_panic("bind::discover_occurrences", sql.as_bytes(), || {
            let occurrences = tnswire::bind::discover_occurrences(&sql);
            for occurrence in &occurrences {
                assert!(
                    occurrence.bytes.start <= occurrence.bytes.end
                        && occurrence.bytes.end <= sql.len(),
                    "case {case}: occurrence range out of bounds"
                );
                assert!(
                    sql.is_char_boundary(occurrence.bytes.start)
                        && sql.is_char_boundary(occurrence.bytes.end),
                    "case {case}: occurrence range splits UTF-8 in {sql:?}"
                );
                assert_eq!(
                    &sql[occurrence.bytes.clone()],
                    format!(":{}", occurrence.label),
                    "case {case}: occurrence text mismatch in {sql:?}"
                );
            }
        });
        no_panic("bind::BindLayout::resolve", sql.as_bytes(), || {
            if let Ok(layout) = BindLayout::resolve(&sql, value_count) {
                let rendered = layout
                    .render_with(&sql, |slot, label| format!(":{}_{}", slot + 1, label.len()));
                assert!(
                    rendered.is_ok(),
                    "case {case}: resolving produced unrenderable ranges for {sql:?}"
                );
            }
        });
    }
}
