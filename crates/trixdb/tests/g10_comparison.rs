//! One column domain decides comparison, order, grouping, hashing, uniqueness
//! and keys (G10.C), and every assignment path enforces it (G10.B).

#[allow(unused_imports)]
use trixdb::{Database, Domain, Session, SessionConfig, Value};
use trixdb_core::domain::{FloatWidth, Pad, SpecialPolicy, ZonePolicy};
use trixdb_core::{CollationId, LengthUnit};
use trixdb_storage::key_codec;

fn run(session: &mut Session, sql: &str) {
    session.execute(sql, &[]).unwrap();
}

fn column(session: &mut Session, sql: &str) -> Vec<Value> {
    session
        .query(sql, &[])
        .unwrap()
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|row| row.values.into_iter().next().unwrap())
        .collect()
}

fn key(domain: &Domain, value: &Value) -> Vec<u8> {
    key_codec::encode_composite_key(&[domain.canonical_key(value).unwrap()], &[])
}

#[test]
fn every_admitted_domain_agrees_across_comparison_order_hash_and_keys() {
    let number = |text: &str| Value::Decimal(text.parse().unwrap());
    let cases: Vec<(Domain, Vec<Value>)> = vec![
        (
            Domain::signed(64).unwrap(),
            [i64::MIN, -1, 0, 1, 1 << 53, (1 << 53) + 1, i64::MAX]
                .map(Value::Int64)
                .to_vec(),
        ),
        (
            Domain::unsigned(64).unwrap(),
            vec![
                Value::Int64(0),
                Value::Int64(i64::MAX),
                number("9223372036854775808"),
                number("18446744073709551615"),
            ],
        ),
        (
            Domain::decimal(None, None).unwrap(),
            vec![
                number("-12345678901234567890.5"),
                Value::Int64(-1),
                number("-0.5"),
                Value::Int64(0),
                number("0.00000000000000000000000000000000000001"),
                number("99999999999999999999999999999999999999"),
            ],
        ),
        (
            Domain::binary_float(FloatWidth::F64, SpecialPolicy::Reject),
            [-1.5f64, -0.0, 2.0, 1e300].map(Value::Float64).to_vec(),
        ),
        (
            Domain::text(
                None,
                LengthUnit::Characters,
                Pad::None,
                CollationId::CODE_POINT,
            )
            .unwrap(),
            ["", "a", "a\0", "a\0b", "ab", "é", "\u{10000}"]
                .map(|s| Value::Varchar(s.into()))
                .to_vec(),
        ),
        (
            Domain::binary(None, Pad::None).unwrap(),
            vec![
                Value::Bytes(vec![]),
                Value::Bytes(vec![0]),
                Value::Bytes(vec![0, 0]),
                Value::Bytes(vec![1]),
            ],
        ),
        (
            Domain::date_time(6, ZonePolicy::Local).unwrap(),
            [-86_400_000_000i64, -1, 0, 1]
                .map(Value::Timestamp)
                .to_vec(),
        ),
    ];
    for (domain, values) in cases {
        for a in &values {
            for b in &values {
                let ordering = domain.compare_sql(a, b).unwrap().unwrap();
                assert_eq!(ordering, a.cmp_sql(b).unwrap(), "{domain:?} {a:?} {b:?}");
                assert_eq!(
                    ordering,
                    domain.cmp_sort(a, b, true),
                    "{domain:?} {a:?} {b:?}"
                );
                assert_eq!(
                    ordering,
                    key(&domain, a).cmp(&key(&domain, b)),
                    "{domain:?} {a:?} {b:?}"
                );
                assert_eq!(
                    ordering.is_eq(),
                    domain.eq_grouped(a, b),
                    "{domain:?} {a:?} {b:?}"
                );
                if ordering.is_eq() {
                    assert_eq!(domain.hash_grouped(a), domain.hash_grouped(b));
                }
            }
            assert_eq!(domain.compare_sql(a, &Value::Null).unwrap(), None);
        }
    }
}

#[test]
fn semi_join_and_order_by_use_the_column_domain() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session_with(SessionConfig::mysql()).unwrap();
    run(
        &mut s,
        "CREATE TABLE p (id INT PRIMARY KEY, f FLOAT, d DECIMAL(6,2))",
    );
    run(
        &mut s,
        "CREATE TABLE c (id INT PRIMARY KEY, f DOUBLE, d DECIMAL(10,3))",
    );
    run(
        &mut s,
        "INSERT INTO p VALUES (1, 0.1, 1.50), (2, 0.5, 2.00)",
    );
    run(
        &mut s,
        "INSERT INTO c VALUES (1, 0.1, 1.500), (2, 0.5, 2.001)",
    );
    // FLOAT(0.1) is not DOUBLE(0.1): the probe is compared, never narrowed.
    assert_eq!(
        column(
            &mut s,
            "SELECT c.id FROM c WHERE EXISTS (SELECT 1 FROM p WHERE p.f = c.f) ORDER BY c.id"
        ),
        vec![Value::Int64(2)]
    );
    assert_eq!(
        column(
            &mut s,
            "SELECT c.id FROM c WHERE c.d IN (SELECT d FROM p) ORDER BY c.id"
        ),
        vec![Value::Int64(1)]
    );
    assert_eq!(
        column(&mut s, "SELECT id FROM c ORDER BY d DESC"),
        vec![Value::Int64(2), Value::Int64(1)]
    );
}

#[test]
fn every_assignment_path_enforces_the_declared_bounds() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session_with(SessionConfig::mysql()).unwrap();
    run(
        &mut s,
        "CREATE TABLE t (id INT PRIMARY KEY, n TINYINT, s TINYTEXT)",
    );
    // Literal and bind: below, at and above both bounds.
    for (id, value, ok) in [
        (1, -129i64, false),
        (2, -128, true),
        (3, -127, true),
        (4, 126, true),
        (5, 127, true),
        (6, 128, false),
    ] {
        let literal = s.execute(
            &format!("INSERT INTO t (id, n) VALUES ({id}, {value})"),
            &[],
        );
        assert_eq!(literal.is_ok(), ok, "literal {value}");
        let bound = s.execute(
            "INSERT INTO t (id, n) VALUES (?, ?)",
            &[Value::Int64(i64::from(id) + 100), Value::Int64(value)],
        );
        assert_eq!(bound.is_ok(), ok, "bind {value}");
    }
    assert!(
        s.execute(
            "INSERT INTO t (id, s) VALUES (200, ?)",
            &[Value::Varchar("x".repeat(255))]
        )
        .is_ok()
    );
    assert!(
        s.execute(
            "INSERT INTO t (id, s) VALUES (201, ?)",
            &[Value::Varchar("x".repeat(256))]
        )
        .is_err()
    );
    // UPDATE, upsert, default, generated column, CTAS source, backfill, ALTER.
    assert!(
        s.execute("UPDATE t SET n = n + 1 WHERE id = 5", &[])
            .is_err()
    );
    assert!(
        s.execute(
            "INSERT INTO t (id, n) VALUES (5, 1) ON DUPLICATE KEY UPDATE n = 128",
            &[]
        )
        .is_err()
    );
    run(
        &mut s,
        "CREATE TABLE d (id INT PRIMARY KEY, n TINYINT DEFAULT 128)",
    );
    assert!(s.execute("INSERT INTO d (id) VALUES (1)", &[]).is_err());
    run(
        &mut s,
        "CREATE TABLE g (id INT PRIMARY KEY, a INT, n TINYINT AS (a) VIRTUAL)",
    );
    assert!(
        s.execute("INSERT INTO g (id, a) VALUES (1, 128)", &[])
            .is_err()
    );
    run(&mut s, "INSERT INTO g (id, a) VALUES (1, 127)");
    assert!(
        s.execute("ALTER TABLE d ADD COLUMN m TINYINT DEFAULT -129", &[])
            .is_err()
            || s.execute("INSERT INTO d (id, n) VALUES (2, 1)", &[])
                .is_err()
    );
    run(&mut s, "CREATE TABLE w (id INT PRIMARY KEY, n INT)");
    run(&mut s, "INSERT INTO w VALUES (1, 128)");
    assert!(
        s.execute("ALTER TABLE w MODIFY COLUMN n TINYINT", &[])
            .is_err()
    );
    // In non-strict mode MySQL clamps to the stored domain with a warning;
    // the stored value still cannot leave the domain.
    run(&mut s, "SET sql_mode = ''");
    let clamped = s
        .execute("INSERT INTO t (id, n) VALUES (300, 128)", &[])
        .unwrap();
    assert!(clamped.status.warning_count > 0);
    assert_eq!(
        column(&mut s, "SELECT n FROM t WHERE id = 300"),
        vec![Value::Int64(127)]
    );
}

#[test]
fn trigger_new_and_referential_actions_enforce_domains() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    run(&mut s, "CREATE TABLE p (id NUMBER(2) PRIMARY KEY)");
    run(
        &mut s,
        "CREATE TABLE c (id NUMBER(2) PRIMARY KEY, p NUMBER(2) NOT NULL REFERENCES p(id) ON DELETE SET NULL)",
    );
    run(&mut s, "INSERT INTO p VALUES (1)");
    run(&mut s, "INSERT INTO c VALUES (1, 1)");
    assert!(s.execute("DELETE FROM p WHERE id = 1", &[]).is_err());
    run(
        &mut s,
        "CREATE TABLE t (id NUMBER PRIMARY KEY, n NUMBER(2))",
    );
    run(
        &mut s,
        "CREATE TRIGGER t_bi BEFORE INSERT ON t FOR EACH ROW BEGIN :NEW.n := :NEW.n + 1; END;",
    );
    run(&mut s, "INSERT INTO t VALUES (1, 98)");
    assert!(s.execute("INSERT INTO t VALUES (2, 99)", &[]).is_err());
}
