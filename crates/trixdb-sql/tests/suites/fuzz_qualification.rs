//! Deterministic malformed-input fuzz checks for lexical extensions, parser,
//! bind/plan validation, catalog codecs, key/row decoders, numeric/temporal
//! operations and resource limits. Seeds are fixed so failures reproduce; a
//! minimized regression is kept inline beside each characterized edge.

use std::num::NonZeroUsize;
use std::panic::{AssertUnwindSafe, catch_unwind};

use trixdb_core::datetime;
use trixdb_core::numeric::parse_exact_decimal;
use trixdb_core::sqltext::{select_item_sources, skip_leading_comments};
use trixdb_core::{DataType, Dialect, Domain, Number, RoundingStrategy, Value};
use trixdb_sql::catalog::ProgramUnitKind;
use trixdb_sql::catalog_codec::{
    decode_column, decode_domain, decode_partition_meta, decode_program_unit, decode_sequence,
    decode_table, decode_table_extras, decode_view, encode_domain, encode_table,
};
use trixdb_sql::keyutil::{decode_canonical_key_component, decode_exact_key_component};
use trixdb_engine::cursor::FetchLimits;
use trixdb_engine::result::{Outcome};
use trixdb_sql::{Engine, Session, SessionConfig, classify_for_guard, enforce_guard_sql, is_plsql_block, is_program_unit_ddl, parse_statement, split_statements, validate_bound_params};
use trixdb_storage::key_codec::{
    RawV2Row, decode_row, decode_row_v2_complement_into, encode_key_component, encode_row,
    row_column_count,
};

const CATALOG_SEED: u64 = 0x9e37_79b9_7f4a_7c15;
const PARSER_SEED: u64 = 0x243f_6a88_85a3_08d3;
const KEY_ROW_SEED: u64 = 0x1319_8a2e_0370_7344;
const LEXICAL_SEED: u64 = 0x4528_21e6_38d0_1377;
const BIND_SEED: u64 = 0xa409_3822_299f_31d0;
const NUMERIC_SEED: u64 = 0x082e_fa98_ec4e_6c89;
const TEMPORAL_SEED: u64 = 0x1319_8a2e_0370_7345;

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

    fn text(&mut self, alphabet: &[char], max: usize) -> String {
        let len = (self.next() as usize) % (max + 1);
        (0..len)
            .map(|_| alphabet[(self.next() as usize) % alphabet.len()])
            .collect()
    }

    fn fragments(&mut self, fragments: &[&str], max_parts: usize) -> String {
        let parts = (self.next() as usize) % (max_parts + 1);
        let mut out = String::new();
        for _ in 0..parts {
            out.push_str(fragments[(self.next() as usize) % fragments.len()]);
            if self.next() & 3 == 0 {
                out.push(' ');
            }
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

fn no_panic_text<T>(what: &str, input: &str, f: impl FnOnce() -> T) {
    let result = catch_unwind(AssertUnwindSafe(f));
    assert!(
        result.is_ok(),
        "{what} panicked for malformed input {input:?}"
    );
}

fn fuzz_value(rng: &mut Rng) -> Value {
    match rng.next() % 14 {
        0 => Value::Null,
        1 => Value::Bool(rng.next() & 1 == 0),
        2 => Value::Int64(match rng.next() % 5 {
            0 => i64::MIN,
            1 => i64::MAX,
            2 => -1,
            3 => 0,
            _ => rng.next() as i64,
        }),
        3 => Value::Float64(f64::from_bits(match rng.next() % 5 {
            0 => f64::NAN.to_bits(),
            1 => f64::INFINITY.to_bits(),
            2 => (-0.0f64).to_bits(),
            3 => f64::MIN.to_bits(),
            _ => rng.next(),
        })),
        4 => Value::Decimal(
            [
                "0",
                "-1",
                "1.5",
                "99999999999999999999999999999999999999",
                "1E-130",
                "1E125",
            ][rng.next() as usize % 6]
                .parse::<Number>()
                .unwrap(),
        ),
        5 => Value::Varchar(match rng.next() % 4 {
            0 => String::new(),
            1 => "a\0b".into(),
            2 => "é😀".repeat(20),
            _ => format!("v{}", rng.next()),
        }),
        6 => Value::Timestamp(rng.next() as i64),
        7 => Value::Bytes(vec![(rng.next() >> 24) as u8; rng.next() as usize % 24]),
        8 => Value::TimestampTz {
            utc_micros: rng.next() as i64,
            offset_minutes: rng.next() as i16,
        },
        9 => Value::Time(rng.next() as i64),
        10 => Value::IntervalYm(rng.next() as i32),
        11 => Value::IntervalDs(rng.next() as i64),
        12 => Value::Varchar(format!("{}", rng.next() as i64)),
        _ => Value::Null,
    }
}

#[test]
fn catalog_codecs_never_panic_on_malformed_bytes() {
    let mut rng = Rng(CATALOG_SEED);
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
fn catalog_decoders_never_panic_on_mutated_valid_records() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE fuzz_catalog (id INTEGER PRIMARY KEY, note VARCHAR2(20))",
            &[],
        )
        .unwrap();
    let table = engine
        .catalog()
        .table("DEFAULT", "FUZZ_CATALOG")
        .unwrap()
        .as_ref()
        .clone();
    let bytes = encode_table(&table);

    for len in 0..=bytes.len() {
        let prefix = &bytes[..len];
        no_panic("decode_table prefix", prefix, || decode_table(prefix));
    }
    for index in 0..bytes.len() {
        for mask in [0x01u8, 0x80, 0xff] {
            let mut mutated = bytes.clone();
            mutated[index] ^= mask;
            no_panic("decode_table bit flip", &mutated, || decode_table(&mutated));
        }
    }
    let mut trailing = bytes.clone();
    trailing.extend_from_slice(&[0xff, 0x00, 0x7f]);
    no_panic("decode_table trailing", &trailing, || {
        decode_table(&trailing)
    });

    // Targeted malformed TLV bodies: empty, truncated lengths, huge lengths,
    // invalid UTF-8, unknown tags and duplicate tags all return errors.
    let mut corpus: Vec<Vec<u8>> = vec![
        vec![],
        vec![0xff; 1],
        vec![0xff; 5],
        vec![0x01, 0xff, 0xff, 0xff, 0xff],
        vec![0x01, 0x00, 0x00, 0x00, 0x02, 0xff],
        vec![0x01, 0x00, 0x00, 0x00, 0xff],
        vec![0x63, 0x00, 0x00, 0x00, 0x00],
    ];
    for tag in 0..=32u8 {
        for len in [0usize, 1, 4, 8] {
            let mut body = vec![tag];
            body.extend_from_slice(&(len as u32).to_be_bytes());
            body.extend(std::iter::repeat_n(0xffu8, len));
            corpus.push(body);
        }
        let mut duplicate = vec![tag, 0, 0, 0, 1, b'x', tag, 0, 0, 0, 1, b'y'];
        corpus.push(duplicate.clone());
        duplicate.extend_from_slice(&[0, 0, 0, 0, 0]);
        corpus.push(duplicate);
    }
    for body in &corpus {
        no_panic("decode_column corpus", body, || {
            let _ = decode_column(body);
        });
        no_panic("decode_domain corpus", body, || {
            let _ = decode_domain(body);
        });
        no_panic("decode_table corpus", body, || {
            let _ = decode_table(body);
        });
    }
    let mut domain = encode_domain(&Domain::Text {
        limit: Some(8),
        unit: trixdb_core::LengthUnit::Bytes,
        padding: trixdb_core::domain::Pad::SpaceRight,
        collation: trixdb_core::domain::CollationId::Binary,
    });
    domain[0] = 0xff;
    no_panic("decode_domain invalid", &domain, || {
        let _ = decode_domain(&domain);
    });
}

#[test]
fn parser_and_bind_scanner_never_panic_on_fuzzed_sql() {
    let fragments = [
        "SELECT", ":", "?", "$", "1", "x", "(", ")", ",", "'a'", "\"q\"", "/*", "*/", "--", "\n",
        "FROM", "DUAL", "WHERE", "=", "AND", "NOT", "BETWEEN", "NULL", "OR", "||", "q'[", "]'",
        ";", "`", "N'", "x'00'", "CAST", "AS", "INTERVAL", "DATE", "''", "@",
    ];
    let mut rng = Rng(PARSER_SEED);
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
fn lexical_extensions_and_script_scanners_never_panic_on_fuzzed_text() {
    let fragments = [
        "SELECT",
        " ",
        ":",
        ":1",
        ":a",
        "?",
        "'",
        "\"",
        "q'[",
        "]'",
        "/*",
        "*/",
        "--",
        "\n",
        "#",
        "N'",
        "x'",
        "0x",
        "e",
        "E",
        "+",
        "-",
        ".",
        "||",
        ";",
        "/",
        "$",
        "\\",
        "(",
        ")",
        ",",
        "@",
        "BEGIN",
        "END",
        "DECLARE",
        "CREATE",
        "PROCEDURE",
        "é",
        "😀",
        "\0",
    ];
    let alphabet: Vec<char> = "abcXYZ0123 :?';\"`[]{}()/*-+\n\r\0é😀\\$.,#@"
        .chars()
        .collect();
    let mut rng = Rng(LEXICAL_SEED);
    for case in 0..3000 {
        let sql = if rng.next() & 1 == 0 {
            rng.fragments(&fragments, 20)
        } else {
            rng.text(&alphabet, 80)
        };
        no_panic_text("skip_leading_comments", &sql, || {
            let _ = skip_leading_comments(&sql);
        });
        no_panic_text("select_item_sources", &sql, || {
            let _ = select_item_sources(&sql);
        });
        no_panic_text("split_statements", &sql, || {
            let _ = split_statements(&sql);
        });
        no_panic_text("is_plsql_block", &sql, || {
            let _ = is_plsql_block(&sql);
        });
        no_panic_text("is_program_unit_ddl", &sql, || {
            let _ = is_program_unit_ddl(&sql);
        });
        for dialect in [Dialect::Oracle, Dialect::MySql] {
            no_panic_text("parse_statement", &sql, || {
                if let Ok(parsed) = parse_statement(&sql, dialect) {
                    let _ = parsed.is_ddl();
                    let _ = parsed.is_tx_control();
                    let _ = parsed.is_session_state();
                    let _ = parsed.has_returning();
                    let _ = parsed.is_dml();
                    let _ = parsed.effects();
                    let _ = parsed.is_read_only();
                    for occurrence in &parsed.bind_layout.occurrences {
                        assert!(
                            occurrence.byte_start <= occurrence.byte_end
                                && occurrence.byte_end <= sql.len(),
                            "case {case}: bind range out of bounds in {sql:?}"
                        );
                        assert!(
                            sql.is_char_boundary(occurrence.byte_start)
                                && sql.is_char_boundary(occurrence.byte_end),
                            "case {case}: bind range splits UTF-8 in {sql:?}"
                        );
                    }
                }
            });
            no_panic_text("classify_for_guard", &sql, || {
                let _ = classify_for_guard(&sql, dialect);
            });
            no_panic_text("enforce_guard_sql", &sql, || {
                let _ = enforce_guard_sql(&sql, dialect);
            });
        }
    }

    // Fixed lexical extension regressions: q-quotes, comments, alternative
    // quoting and bind spans must parse without corrupting the scanner.
    for sql in [
        "SELECT q'[a ' :b ;]' FROM dual",
        "SELECT q'{''}', q'!x'!' FROM dual",
        "SELECT 'it''s :x', :x FROM dual",
        "SELECT /* :hidden */ :shown FROM dual",
        "SELECT \"a :b\", :c FROM dual",
        "SELECT 1e3, .5, 5., -0.0e-3 FROM dual",
        "SELECT DATE '2024-01-01', INTERVAL '1' DAY FROM dual",
    ] {
        let parsed =
            parse_statement(sql, Dialect::Oracle).unwrap_or_else(|error| panic!("{sql}: {error}"));
        for occurrence in &parsed.bind_layout.occurrences {
            assert!(sql.is_char_boundary(occurrence.byte_start));
            assert!(sql.is_char_boundary(occurrence.byte_end));
        }
    }
    assert!(parse_statement("SELECT FROM", Dialect::Oracle).is_err());
    assert!(parse_statement("SELECT 1 /* unterminated", Dialect::Oracle).is_err());
    assert!(parse_statement("SELECT q'[unterminated", Dialect::Oracle).is_err());
    // Minimized scanner regression: keyword length looked past a multibyte
    // character boundary while testing the EXPLAIN prefix.
    let _ = parse_statement(";Z[(\0[é:\0c😀/é\n]", Dialect::Oracle);
}

fn seed_bind_fixture(session: &mut Session) {
    session
        .execute(
            "CREATE TABLE fuzz_bind (id NUMBER PRIMARY KEY, n NUMBER, s VARCHAR(80), d DATE)",
            &[],
        )
        .unwrap();
    let insert = session
        .prepare("INSERT INTO fuzz_bind VALUES (?, ?, ?, ?)")
        .unwrap();
    let rows: Vec<Vec<Value>> = (0..4)
        .map(|id| {
            vec![
                Value::Int64(id),
                Value::Int64(if id == 0 { i64::MIN } else { id * 100 }),
                Value::Varchar(format!("row-{id}-{}", if id == 2 { "😀" } else { "x" })),
                Value::Timestamp(if id == 3 { i64::MAX } else { id * 1_000_000 }),
            ]
        })
        .collect();
    session.execute_many(&insert, &rows).unwrap();
    session.commit().unwrap();
}

#[test]
fn bind_validation_plans_and_expressions_never_panic_on_fuzzed_inputs() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    seed_bind_fixture(&mut session);

    let statements = [
        "SELECT id, n, s FROM fuzz_bind WHERE id = :1",
        "SELECT id FROM fuzz_bind WHERE n = :1 OR s = :2",
        "SELECT CAST(:1 AS NUMBER), TO_CHAR(:2), NVL(:3, :4) FROM dual",
        "SELECT :1 + :2, :1 || :2 FROM dual",
        "SELECT TO_DATE(:1, 'YYYY-MM-DD'), TO_NUMBER(:2) FROM dual",
        "SELECT TO_TIMESTAMP(:1, 'YYYY-MM-DD HH24:MI:SS') FROM dual",
        "INSERT INTO fuzz_bind VALUES (:1, :2, :3, :4)",
        "UPDATE fuzz_bind SET n = :1 WHERE id = :2",
        "DELETE FROM fuzz_bind WHERE id = :1",
    ];
    let mut prepared = Vec::new();
    for sql in statements {
        let result = catch_unwind(AssertUnwindSafe(|| session.prepare(sql)));
        match result {
            Ok(Ok(stmt)) => prepared.push(stmt),
            Ok(Err(_)) => {}
            Err(_) => panic!("prepare panicked for {sql}"),
        }
    }
    assert!(!prepared.is_empty());

    let mut rng = Rng(BIND_SEED);
    for _ in 0..700 {
        let stmt = &prepared[(rng.next() as usize) % prepared.len()];
        let arity = stmt.describe().parameters.len();
        let count = match rng.next() % 5 {
            0 => arity,
            1 => arity.saturating_sub(1),
            2 => arity + 2,
            3 => 0,
            _ => (rng.next() as usize) % 6,
        };
        let args: Vec<Value> = (0..count).map(|_| fuzz_value(&mut rng)).collect();
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            let _ = stmt.validate_arguments(args.len());
            let _ = validate_bound_params(
                stmt.describe(),
                &args
                    .iter()
                    .cloned()
                    .map(trixdb_engine::result::BoundParam::value)
                    .collect::<Vec<_>>(),
            );
            if let Ok(execution) = session.execute_prepared(stmt, &args)
                && let Outcome::Rows(mut cursor) = execution.outcome
            {
                for _ in 0..200 {
                    match cursor.next_row() {
                        Ok(Some(_)) => {}
                        _ => break,
                    }
                }
            }
            let _ = session.rollback();
        }));
        assert!(outcome.is_ok(), "prepared execution panicked for {args:?}");
    }

    // Fuzz planner/binder/expression evaluation through real queries.
    let expr_fragments = [
        "1",
        "0",
        "-1",
        "99999999999999999999999999999999999999",
        "1.5",
        "1e3",
        "NULL",
        "'a'",
        "''",
        "id",
        "n",
        "s",
        "d",
        "CAST(",
        " AS NUMBER)",
        " AS DATE)",
        " AS VARCHAR(10))",
        "CASE",
        " WHEN ",
        " THEN ",
        " ELSE ",
        " END",
        "COALESCE(",
        "NVL(",
        "TO_CHAR(",
        "TO_NUMBER(",
        "TO_DATE(",
        "TO_TIMESTAMP(",
        "COUNT(*)",
        "SUM(",
        "AVG(",
        "MIN(",
        "MAX(",
        "ROW_NUMBER()",
        " OVER (ORDER BY id)",
        " + ",
        " - ",
        " * ",
        " / ",
        " || ",
        " = ",
        " <> ",
        " < ",
        " > ",
        " AND ",
        " OR ",
        " NOT ",
        " IS NULL",
        " IN (SELECT id FROM fuzz_bind)",
        "BETWEEN",
        "(",
        ")",
        ",",
        " ",
        "DATE '2024-01-01'",
        "INTERVAL '1' DAY",
    ];
    let sql_fragments = [
        "SELECT",
        " ",
        "id",
        "n",
        "s",
        "d",
        "COUNT(*)",
        "*",
        "DISTINCT",
        "FROM",
        "fuzz_bind",
        "WHERE",
        "id",
        "=",
        "1",
        "ORDER",
        "BY",
        "n",
        "GROUP",
        "HAVING",
        "LIMIT",
        "10",
        "OFFSET",
        "1",
        "UNION",
        "ALL",
        "SELECT",
        "FROM",
        "DUAL",
        "CASE",
        "WHEN",
        "THEN",
        "ELSE",
        "END",
        "CAST",
        "(",
        ")",
        ",",
        "NVL",
        "NULL",
        "JOIN",
        "ON",
        "a.id",
        "b.id",
        " WITH",
        "AS",
    ];
    for case in 0..600 {
        let expr = rng.fragments(&expr_fragments, 14);
        let sql = if rng.next() & 3 == 0 {
            rng.fragments(&sql_fragments, 18)
        } else {
            format!("SELECT {expr} FROM fuzz_bind")
        };
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            if let Ok(mut cursor) = session.query(&sql, &[]) {
                for _ in 0..500 {
                    match cursor.next_row() {
                        Ok(Some(_)) => {}
                        _ => break,
                    }
                }
            }
        }));
        assert!(outcome.is_ok(), "case {case}: query panicked for {sql:?}");
        if rng.next() & 7 == 0 {
            let _ = session.rollback();
        }
    }
}

#[test]
fn numeric_decoders_and_arithmetic_never_panic_on_malformed_text_and_extremes() {
    let alphabet: Vec<char> = "0123456789+-.eE \tNaNInfinityabcdefxyz,é\0"
        .chars()
        .collect();
    let mut rng = Rng(NUMERIC_SEED);
    for case in 0..2500 {
        let text = rng.text(&alphabet, 96);
        no_panic_text("parse::<Number>", &text, || {
            let _ = text.parse::<Number>();
        });
        no_panic_text("parse_exact_decimal", &text, || {
            let _ = parse_exact_decimal(&text);
        });
        no_panic_text("Number display/roundtrip", &text, || {
            if let Ok(number) = text.parse::<Number>() {
                let rendered = number.to_string();
                let _ = rendered.parse::<Number>();
                let _ = number.adjusted();
                let _ = number.parts();
                let _ = number.to_f64();
                let _ = number.to_i128();
                let _ = number.to_i64();
                let _ = number.is_integer();
                let _ = number.scale();
            }
        });
        if case % 2 == 0 {
            let bits = rng.next();
            let value = f64::from_bits(bits);
            no_panic_text("Number::try_from(f64)", &text, || {
                let _ = Number::try_from(value);
            });
        }
    }

    let numbers: Vec<Number> = [
        "0",
        "-0",
        "1",
        "-1",
        "0.1",
        "-0.1",
        "1.5",
        "-1.5",
        "12345678901234567890.123456789012345678",
        "99999999999999999999999999999999999999",
        "-99999999999999999999999999999999999999",
        "1E125",
        "-1E125",
        "1E-130",
        "-1E130",
        "1E-131",
        "1E126",
    ]
    .into_iter()
    .filter_map(|text| text.parse::<Number>().ok())
    .collect();
    assert!(
        numbers.len() >= 14,
        "extreme numeric corpus failed to parse"
    );
    let strategies = [
        RoundingStrategy::MidpointAwayFromZero,
        RoundingStrategy::ToZero,
        RoundingStrategy::ToNegativeInfinity,
        RoundingStrategy::ToPositiveInfinity,
    ];
    let scales = [
        i32::MIN,
        -200,
        -131,
        -84,
        -64,
        -38,
        -1,
        0,
        1,
        38,
        64,
        127,
        200,
        i32::MAX,
    ];
    for (i, a) in numbers.iter().enumerate() {
        no_panic_text("Number unary", &a.to_string(), || {
            let _ = a.to_string();
            let _ = a.to_f64();
            let _ = a.to_i128();
            let _ = a.to_i64();
            let _ = a.adjusted();
            let _ = a.abs();
            let _ = a.trunc();
            let _ = a.floor();
            let _ = a.ceil();
            let _ = a.fract();
            for strategy in strategies {
                for scale in scales {
                    let _ = a.round_to_scale(scale, strategy);
                }
                let _ = a.round_dp_with_strategy(0, strategy);
                let _ = a.round_dp_with_strategy(38, strategy);
                let _ = a.round_dp_with_strategy(u32::MAX, strategy);
            }
            let _ = format!("{:?}", a);
        });
        for b in numbers.iter().skip((i + 1) % numbers.len()).take(4) {
            no_panic_text("Number binary", &format!("{a},{b}"), || {
                let _ = a.checked_add(*b);
                let _ = a.checked_sub(*b);
                let _ = a.checked_mul(*b);
                let _ = a.checked_div(*b);
                let _ = a.checked_rem(*b);
                let _ = a.cmp(b);
            });
        }
    }

    // Fixed minimized malformed inputs.
    for bad in [
        "",
        " ",
        ".",
        "-",
        "+",
        "1e",
        "1e++1",
        "1.2.3",
        "NaN",
        "Infinity",
        "1 2",
        "\0",
        "1e1000000000000000000000",
    ] {
        assert!(bad.parse::<Number>().is_err(), "{bad:?}");
    }
    assert_eq!("1.50".parse::<Number>().unwrap(), "1.5".parse().unwrap());
    assert_eq!("1E-131".parse::<Number>().unwrap(), Number::ZERO);
}

#[test]
fn temporal_decoders_and_operations_never_panic_on_malformed_text_and_extremes() {
    let alphabet: Vec<char> = "0123456789+-:./ TZtz(),abcYMDHMSé\0".chars().collect();
    let format_fragments = [
        "YYYY", "MM", "DD", "HH24", "HH", "MI", "SS", "FF6", "FF3", "FF", "MONTH", "MON", "DAY",
        "DY", "-", "/", ":", ".", " ", "%", "%Y", "%m", "T", "Z", "é",
    ];
    let mut rng = Rng(TEMPORAL_SEED);
    for case in 0..2500 {
        let text = rng.text(&alphabet, 64);
        no_panic_text("temporal parsers", &text, || {
            let _ = datetime::parse_timestamp(&text);
            let _ = datetime::parse_timestamp_tz(&text);
            let _ = datetime::parse_time(&text);
            let _ = datetime::parse_interval_ym(&text);
            let _ = datetime::parse_interval_ds(&text);
        });
        let format = rng.fragments(&format_fragments, 5);
        no_panic_text("parse_timestamp_with_format", &format, || {
            let _ = datetime::parse_timestamp_with_format(&text, Some(&format));
            let _ = datetime::parse_timestamp_with_format(&text, None);
        });
        let micros = match rng.next() % 5 {
            0 => i64::MIN,
            1 => i64::MAX,
            2 => 0,
            3 => -1,
            _ => rng.next() as i64,
        };
        let precision = (rng.next() as u8) % 12;
        let months = match rng.next() % 6 {
            0 => i64::MIN,
            1 => i64::MAX,
            2 => 0,
            3 => -1,
            4 => 12 * 400_000,
            _ => (rng.next() as i64) % 10_000_000,
        };
        no_panic_text("temporal operations", &text, || {
            let _ = datetime::round_to_precision(micros, precision);
            let _ = datetime::shift_months(micros, months);
            let _ = datetime::timestamp_to_string(micros);
            let _ = datetime::time_to_string(micros);
            let _ = datetime::interval_ds_to_string(micros);
            let _ = datetime::timestamp_tz_to_string(micros, rng.next() as i16);
        });
        if case % 2 == 0 {
            let bad_months = if case % 4 == 0 {
                i32::MIN
            } else {
                rng.next() as i32
            };
            no_panic_text("interval_ym_to_string", &text, || {
                let _ = datetime::interval_ym_to_string(bad_months);
            });
        }
    }

    // Fixed minimized overflow/shape regressions.
    assert!(datetime::parse_timestamp("").is_err());
    assert!(datetime::parse_timestamp("2024-13-01").is_err());
    assert!(datetime::parse_timestamp("2024-02-30").is_err());
    assert!(datetime::parse_timestamp("2024-01-01 00:00:00.1234567").is_err());
    assert_eq!(
        datetime::parse_timestamp("2024-01-01 00:00:00.1234560").unwrap(),
        datetime::parse_timestamp("2024-01-01 00:00:00.123456").unwrap()
    );
    assert!(datetime::parse_timestamp_tz("2024-01-01 00:00:00 +14:01").is_err());
    assert_eq!(
        datetime::parse_timestamp_tz("2024-01-01 00:00:00 +14:00")
            .unwrap()
            .1,
        840
    );
    assert!(datetime::parse_time("838:59:59.000001").is_err());
    assert!(datetime::parse_time("839:00:00").is_err());
    assert!(datetime::parse_interval_ym("1-12").is_err());
    assert!(datetime::parse_interval_ds("1 24:00:00").is_err());
    let base = datetime::parse_timestamp("2024-01-31").unwrap();
    assert!(datetime::shift_months(base, 1).is_err());
    assert!(matches!(
        datetime::shift_months(base, 1),
        Err(trixdb_core::DbError::InvalidTemporal { .. })
    ));
    // Adding an unbounded month count must be a structured temporal error,
    // not an arithmetic overflow panic.
    assert!(datetime::shift_months(base, i64::MAX).is_err());
    assert!(datetime::shift_months(base, i64::MIN).is_err());
    // Minimized rounding regression: subtracting the positive remainder from
    // the most negative timestamp underflowed.
    assert!(datetime::round_to_precision(i64::MIN, 0).is_err());
    assert_eq!(
        datetime::round_to_precision(1_499_999, 0).unwrap(),
        1_000_000
    );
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
    let mut rng = Rng(KEY_ROW_SEED);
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

#[test]
fn row_decoders_never_panic_on_mutated_valid_encoded_rows() {
    let values = vec![
        Value::Null,
        Value::Bool(true),
        Value::Bool(false),
        Value::Int64(i64::MIN),
        Value::Int64(i64::MAX),
        Value::Int64(0),
        Value::Int64(-1),
        Value::Float64(0.0),
        Value::Float64(-0.0),
        Value::Float64(f64::NAN),
        Value::Float64(f64::INFINITY),
        Value::Float64(f64::MIN),
        Value::Decimal("0".parse().unwrap()),
        Value::Decimal("-1".parse().unwrap()),
        Value::Decimal("1.5".parse().unwrap()),
        Value::Decimal("99999999999999999999999999999999999999".parse().unwrap()),
        Value::Decimal("1E-130".parse().unwrap()),
        Value::Varchar(String::new()),
        Value::Varchar("a\0b".into()),
        Value::Varchar("é😀".repeat(40)),
        Value::Bytes(Vec::new()),
        Value::Bytes(vec![0, 1, 0, 0xff]),
        Value::Timestamp(i64::MIN),
        Value::Timestamp(i64::MAX),
        Value::Timestamp(0),
        Value::TimestampTz {
            utc_micros: i64::MAX,
            offset_minutes: i16::MIN,
        },
        Value::TimestampTz {
            utc_micros: i64::MIN,
            offset_minutes: i16::MAX,
        },
        Value::Time(i64::MIN),
        Value::Time(i64::MAX),
        Value::IntervalYm(i32::MIN),
        Value::IntervalYm(i32::MAX),
        Value::IntervalDs(i64::MIN),
        Value::IntervalDs(i64::MAX),
    ];
    for value in &values {
        for desc in [false, true] {
            let encoded = encode_key_component(value, desc);
            no_panic("encoded key component", &encoded, || {
                let mut out = Vec::new();
                trixdb_storage::key_codec::encode_key_component_into(value, desc, &mut out);
                assert_eq!(out, encoded);
            });
        }
    }
    let mut encoded = encode_row(&values).unwrap();
    let mut scratch = Vec::new();
    trixdb_storage::key_codec::encode_row_into(&values, &mut scratch).unwrap();
    assert_eq!(scratch, encoded);
    assert_eq!(row_column_count(&encoded).unwrap(), values.len());
    // Minimized overflow regression: a V2 row whose varchar length varint
    // decodes to a huge usize must be rejected without `pos + len` overflow.
    let huge_length_row = [
        0x02, 0x01, 0x00, // version v2, one column
        0, 0, 0, 0, // offset 0
        11, 0, 0, 0,    // offset 11
        0x05, // VARCHAR tag
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01,
    ];
    assert!(decode_row(&huge_length_row).is_err());

    let inspect_bytes = |bytes: &[u8]| {
        let result = catch_unwind(AssertUnwindSafe(|| {
            let _ = decode_row(bytes);
            let _ = row_column_count(bytes);
            if let Ok(Some(row)) = RawV2Row::parse(bytes) {
                let count = row.col_count();
                let _ = row.col_is_null(0);
                let _ = row.col_i64(0);
                let _ = row.col_bool(0);
                let _ = row.col_f64(0);
                let _ = row.col_str(0);
                let mut out = Vec::new();
                let _ = row.decode_into(None, &mut out);
                let needed = vec![true; count];
                let _ = row.decode_into(Some(&needed), &mut out);
                let already = vec![false; count];
                let present = Vec::new();
                let _ = decode_row_v2_complement_into(bytes, None, &already, &present, &mut out);
                let _ = decode_row_v2_complement_into(
                    bytes,
                    Some(&needed),
                    &already,
                    &present,
                    &mut out,
                );
            }
        }));
        assert!(
            result.is_ok(),
            "row decoder panicked for mutated input {bytes:02x?}"
        );
    };

    for len in 0..=encoded.len() {
        inspect_bytes(&encoded[..len]);
    }
    for index in 0..encoded.len() {
        for mask in [0x01u8, 0x80, 0xff] {
            let mut mutated = encoded.clone();
            mutated[index] ^= mask;
            inspect_bytes(&mutated);
        }
    }
    let mut rng = Rng(KEY_ROW_SEED ^ 0xbb67_ae85_84ca_a73b);
    for _ in 0..400 {
        let mut mutated = encoded.clone();
        let cut = (rng.next() as usize) % (mutated.len() + 1);
        mutated.truncate(cut);
        mutated.extend_from_slice(&rng.bytes(8));
        inspect_bytes(&mutated);
    }
    encoded.extend_from_slice(&[0xff, 0x00, 0x7f]);
    inspect_bytes(&encoded);
}

#[test]
fn resource_limits_reject_adversarial_inputs_without_panicking() {
    let engine = Engine::in_memory().unwrap();
    let mut admin = engine.session(SessionConfig::oracle());
    admin
        .execute(
            "CREATE TABLE fuzz_limits (id NUMBER PRIMARY KEY, k NUMBER, v VARCHAR(120))",
            &[],
        )
        .unwrap();
    let insert = admin
        .prepare("INSERT INTO fuzz_limits VALUES (?, ?, ?)")
        .unwrap();
    let batch: Vec<Vec<Value>> = (0..64)
        .map(|id| {
            vec![
                Value::Int64(id),
                Value::Int64(id % 7),
                Value::Varchar(format!("value-{id:03}-{}", "x".repeat(20))),
            ]
        })
        .collect();
    admin.execute_many(&insert, &batch).unwrap();
    admin.execute("COMMIT", &[]).unwrap();

    let queries = [
        "SELECT id, v FROM fuzz_limits ORDER BY v",
        "SELECT k, COUNT(*) FROM fuzz_limits GROUP BY k",
        "SELECT DISTINCT k FROM fuzz_limits",
        "SELECT id FROM fuzz_limits UNION SELECT k FROM fuzz_limits",
        "SELECT id, ROW_NUMBER() OVER (ORDER BY v) FROM fuzz_limits",
        "SELECT a.id FROM fuzz_limits a JOIN fuzz_limits b ON a.k = b.k",
        "SELECT id FROM fuzz_limits WHERE id IN (SELECT k FROM fuzz_limits)",
        "SELECT COUNT(*) FROM fuzz_limits",
        "SELECT * FROM (SELECT id FROM fuzz_limits ORDER BY v) WHERE ROWNUM <= 5",
    ];
    for budget in [0u64, 1, 64, 512, 4096] {
        let mut config = SessionConfig::oracle();
        config.operator_budget_bytes = budget;
        let mut session = engine.session(config);
        for sql in queries {
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                if let Ok(mut cursor) = session.query(sql, &[]) {
                    for _ in 0..10_000 {
                        match cursor.next_row() {
                            Ok(Some(_)) => {}
                            Ok(None) => break,
                            Err(error) => {
                                let _ = error.to_string();
                                break;
                            }
                        }
                    }
                }
            }));
            assert!(outcome.is_ok(), "budget {budget}: query panicked: {sql}");
        }
        let _ = session.rollback();
    }

    // FetchLimits validation and bounded fetching at their exact edges.
    for max_rows in [1usize, 2, 5] {
        for max_bytes in [0usize, 1, 1024, usize::MAX] {
            for hard in [0usize, 1, 1024, usize::MAX] {
                let limits = FetchLimits::new(NonZeroUsize::new(max_rows).unwrap(), max_bytes)
                    .with_hard_value_cap(hard);
                let valid = catch_unwind(AssertUnwindSafe(|| limits.validate()));
                match valid {
                    Ok(Ok(())) => assert!(max_bytes > 0 && hard > 0),
                    Ok(Err(error)) => {
                        assert!(max_bytes == 0 || hard == 0);
                        let _ = error.to_string();
                    }
                    Err(_) => panic!("FetchLimits::validate panicked"),
                }
            }
        }
    }

    let mut session = engine.session(SessionConfig::oracle());
    let tiny = FetchLimits::new(NonZeroUsize::new(2).unwrap(), 16).with_hard_value_cap(1024);
    let mut cursor = session
        .query("SELECT id, v FROM fuzz_limits ORDER BY id", &[])
        .unwrap();
    let mut seen = 0usize;
    for _ in 0..1000 {
        let batch = match catch_unwind(AssertUnwindSafe(|| cursor.fetch_bounded(tiny))) {
            Ok(Ok(batch)) => batch,
            Ok(Err(error)) => panic!("valid bounded fetch failed: {error}"),
            Err(_) => panic!("fetch_bounded panicked on tiny limits"),
        };
        seen += batch.rows.len();
        assert!(batch.rows.len() <= 2);
        if batch.eof {
            break;
        }
    }
    assert_eq!(seen, 64, "tiny byte budget must still deliver every row");

    let mut cursor = session
        .query("SELECT id, v FROM fuzz_limits ORDER BY id", &[])
        .unwrap();
    let hard = FetchLimits::new(NonZeroUsize::new(2).unwrap(), 1024).with_hard_value_cap(1);
    let outcome = catch_unwind(AssertUnwindSafe(|| cursor.fetch_bounded(hard)));
    match outcome {
        Ok(Err(trixdb_core::DbError::ResourceExceeded(message))) => {
            assert!(!message.is_empty());
        }
        Ok(other) => panic!("hard cap below one row must be ResourceExceeded, got {other:?}"),
        Err(_) => panic!("fetch_bounded panicked on hard cap"),
    }
}


use trixdb_sql::EngineExt as _;
