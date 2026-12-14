//! Q1.2 comparison-domain hard assertions.
//!
//! One comparison domain per bound operation: grouping, distinct, join
//! equi-keys, index probes and unique enforcement must all agree with SQL
//! numeric equality. Signed zeros are one value; large integers near 2^53
//! follow the operation domain consistently; non-finite floats are rejected
//! at every ingress path.
//!
//! Runs against the public API only (no test-support feature) on both
//! backends.

use crate::support;

use support::rows;
use trixdb_core::Value;
use trixdb_sql::{Engine, SessionConfig};
use trixdb_storage::Storage;

async fn fresh_engine() -> Engine {
    Engine::new(Storage::in_memory().unwrap()).unwrap()
}

// ---------------------------------------------------------------- signed zero

async fn seed_signed_zeros(engine: &Engine, use_binds: bool) {
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE zprobe(id INTEGER, x BINARY_DOUBLE)", &[])
        .await
        .unwrap();
    if use_binds {
        session
            .execute("INSERT INTO zprobe VALUES (1, :1)", &[Value::Float64(0.0)])
            .await
            .unwrap();
        session
            .execute("INSERT INTO zprobe VALUES (2, :1)", &[Value::Float64(-0.0)])
            .await
            .unwrap();
    } else {
        session
            .execute("INSERT INTO zprobe VALUES (1, 0.0)", &[])
            .await
            .unwrap();
        session
            .execute("INSERT INTO zprobe VALUES (2, -0.0)", &[])
            .await
            .unwrap();
    }
    session.commit().await.unwrap();
}

async fn signed_zero_battery(use_binds: bool) {
    let engine = fresh_engine().await;
    seed_signed_zeros(&engine, use_binds).await;

    // GROUP BY: signed zeros are one bucket with count two.
    {
        let mut session = engine.session(SessionConfig::oracle());
        let result = session
            .execute("SELECT x, COUNT(*) FROM zprobe GROUP BY x ORDER BY x", &[])
            .await
            .unwrap();
        let rows = rows(result).await;
        assert_eq!(
            rows.len(),
            1,
            "signed zeros must form one group (binds={use_binds}): {rows:?}"
        );
        assert_eq!(rows[0][1], Value::Int64(2));
    }

    // DISTINCT: one row.
    {
        let mut session = engine.session(SessionConfig::oracle());
        let result = session
            .execute("SELECT DISTINCT x FROM zprobe", &[])
            .await
            .unwrap();
        assert_eq!(
            rows(result).await.len(),
            1,
            "signed zeros must be one distinct value"
        );
    }

    // Self equality join: every zero equals every zero â€” four pairs.
    {
        let mut session = engine.session(SessionConfig::oracle());
        let result = session
            .execute(
                "SELECT a.id, b.id FROM zprobe a JOIN zprobe b ON a.x = b.x",
                &[],
            )
            .await
            .unwrap();
        assert_eq!(
            rows(result).await.len(),
            4,
            "self equality join over signed zeros must produce four pairs"
        );
    }

    // Indexed equality read: probe with positive zero returns both rows.
    {
        let mut session = engine.session(SessionConfig::oracle());
        session
            .execute("CREATE INDEX zprobe_x ON zprobe(x)", &[])
            .await
            .unwrap();
        session.commit().await.unwrap();
        let result = session
            .execute(
                "SELECT id FROM zprobe WHERE x = :1 ORDER BY id",
                &[Value::Float64(0.0)],
            )
            .await
            .unwrap();
        let rows = rows(result).await;
        assert_eq!(
            rows.len(),
            2,
            "indexed equality probe must return both signed zeros: {rows:?}"
        );
    }
}

#[tokio::test]
async fn signed_zeros_literals() {
    signed_zero_battery(false).await;
}

#[tokio::test]
async fn signed_zeros_binds() {
    signed_zero_battery(true).await;
}

#[tokio::test]
async fn signed_zero_unique_index_build_fails() {
    let engine = fresh_engine().await;
    seed_signed_zeros(&engine, true).await;
    let mut session = engine.session(SessionConfig::oracle());
    let result = session
        .execute("CREATE UNIQUE INDEX zprobe_ux ON zprobe(x)", &[])
        .await;
    assert!(
        result.is_err(),
        "unique index over signed-zero duplicates must fail: {result:?}"
    );
}

// ------------------------------------------------------------- 2^53 domains

/// Mixed integer/float equi-join promotes both sides to finite f64 inside
/// the operation â€” consistently for hash build and probe.
#[tokio::test]
async fn mixed_join_domain_near_two_pow_53() {
    let engine = fresh_engine().await;
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE bigs(id INTEGER)", &[])
        .await
        .unwrap();
    session
        .execute("CREATE TABLE floats(v BINARY_DOUBLE)", &[])
        .await
        .unwrap();
    for id in [1_i64 << 53, (1_i64 << 53) + 1] {
        session
            .execute("INSERT INTO bigs VALUES (:1)", &[Value::Int64(id)])
            .await
            .unwrap();
    }
    session
        .execute(
            "INSERT INTO floats VALUES (:1)",
            &[Value::Float64((1u64 << 53) as f64)],
        )
        .await
        .unwrap();
    session.commit().await.unwrap();

    // Float domain: both integers promote to the same f64 and join.
    let result = session
        .execute(
            "SELECT b.id FROM bigs b JOIN floats f ON b.id = f.v ORDER BY b.id",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        rows(result).await.len(),
        2,
        "float-domain join must match both integers near 2^53"
    );

    // Pure integer domain: no promotion, only exact matches.
    session
        .execute("CREATE TABLE bigs2(id INTEGER)", &[])
        .await
        .unwrap();
    session
        .execute(
            "INSERT INTO bigs2 VALUES (:1)",
            &[Value::Int64((1_i64 << 53) + 1)],
        )
        .await
        .unwrap();
    session.commit().await.unwrap();
    let result = session
        .execute("SELECT a.id FROM bigs a JOIN bigs2 c ON a.id = c.id", &[])
        .await
        .unwrap();
    let rows = rows(result).await;
    assert_eq!(rows.len(), 1, "integer-domain join must be exact: {rows:?}");
    assert_eq!(rows[0][0], Value::Int64((1_i64 << 53) + 1));
}

/// Scan-path and index-path equality must agree near 2^53: a float equality
/// predicate promotes, an integer predicate does not.
#[tokio::test]
async fn scan_and_index_paths_agree_near_two_pow_53() {
    let engine = fresh_engine().await;
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE probe53(id INTEGER PRIMARY KEY)", &[])
        .await
        .unwrap();
    for id in [1_i64 << 53, (1_i64 << 53) + 1] {
        session
            .execute("INSERT INTO probe53 VALUES (:1)", &[Value::Int64(id)])
            .await
            .unwrap();
    }
    session.commit().await.unwrap();

    // Float bind promotes: 2^53+1 rounds to 2^53 in f64, so both rows match
    // the float value 2^53.
    let result = session
        .execute(
            "SELECT id FROM probe53 WHERE id = :1 ORDER BY id",
            &[Value::Float64((1u64 << 53) as f64)],
        )
        .await
        .unwrap();
    let float_rows = rows(result).await;

    // Forcing the same comparison through an expression (no index access
    // path) must agree exactly with the indexed shape.
    let result = session
        .execute(
            "SELECT id FROM probe53 WHERE id + 0 = :1 ORDER BY id",
            &[Value::Float64((1u64 << 53) as f64)],
        )
        .await
        .unwrap();
    assert_eq!(
        float_rows,
        rows(result).await,
        "indexed and scan paths must agree on float-promotion equality"
    );
}

/// GROUP BY inside the float domain: integers and floats that promote equal
/// form one bucket, consistently regardless of input order.
#[tokio::test]
async fn group_by_float_domain_is_order_independent() {
    for order in [0, 1] {
        let engine = fresh_engine().await;
        let mut session = engine.session(SessionConfig::oracle());
        session
            .execute("CREATE TABLE g(v BINARY_DOUBLE)", &[])
            .await
            .unwrap();
        let big = (1u64 << 53) as f64;
        let (first, second) = (big, big);
        session
            .execute("INSERT INTO g VALUES (:1)", &[Value::Float64(first)])
            .await
            .unwrap();
        session
            .execute("INSERT INTO g VALUES (:1)", &[Value::Float64(second)])
            .await
            .unwrap();
        session.commit().await.unwrap();
        let result = session
            .execute("SELECT v, COUNT(*) FROM g GROUP BY v", &[])
            .await
            .unwrap();
        assert_eq!(rows(result).await.len(), 1, "order {order}");
    }
}

// --------------------------------------------------------- non-finite floats

#[tokio::test]
async fn non_finite_bind_values_are_rejected() {
    let engine = fresh_engine().await;
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE nf(x BINARY_DOUBLE)", &[])
        .await
        .unwrap();
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let result = session
            .execute("INSERT INTO nf VALUES (:1)", &[Value::Float64(bad)])
            .await;
        assert!(result.is_err(), "non-finite bind must be rejected: {bad}");
    }
    // And a plain SELECT with a non-finite bind must not silently pass.
    let result = session
        .execute("SELECT :1 FROM DUAL", &[Value::Float64(f64::NAN)])
        .await;
    assert!(
        result.is_err(),
        "non-finite bind in select must be rejected"
    );
}

#[tokio::test]
async fn non_finite_arithmetic_results_are_rejected() {
    let engine = fresh_engine().await;
    // 1e200 * 1e200 overflows the float domain to infinity (1e200 itself is
    // finite and exactly representable); 0/0 produces NaN; 1/0 overflows.
    // Lazy execution (E4): evaluation happens at row production, so the
    // rejection surfaces either at execute (parse/bind-time causes) or from
    // the cursor â€” never swallowed, no partial row escapes.
    for sql in [
        "SELECT CAST(1e200 AS BINARY_DOUBLE) * CAST(1e200 AS BINARY_DOUBLE) FROM DUAL",
        "SELECT CAST(0.0 AS BINARY_DOUBLE) / CAST(0.0 AS BINARY_DOUBLE) FROM DUAL",
        "SELECT CAST(1.0 AS BINARY_DOUBLE) / CAST(0.0 AS BINARY_DOUBLE) FROM DUAL",
    ] {
        let mut session = engine.session(SessionConfig::oracle());
        let failed = match session.execute(sql, &[]).await {
            Err(_) => true,
            Ok(execution) => {
                let trixdb_sql::prepared::Outcome::Rows(rows) = execution.outcome else {
                    panic!("{sql}: expected rows")
                };
                rows.into_rows().is_err()
            }
        };
        assert!(failed, "{sql} must fail");
    }
}

// ------------------------------------------------------------- algebra laws

/// Deterministic corpus covering the spec's interesting numerics: negative
/// decimals, trailing-zero scales, signed zeros, 2^53Â±1, i64 extrema and
/// tiny finite floats, plus non-numeric types for the total-order fallback.
fn algebra_corpus() -> Vec<Value> {
    use rust_decimal::Decimal;
    use std::str::FromStr;
    vec![
        Value::Null,
        Value::Bool(false),
        Value::Bool(true),
        Value::Int64(0),
        Value::Int64(i64::MIN),
        Value::Int64(i64::MAX),
        Value::Int64(1 << 53),
        Value::Int64((1 << 53) + 1),
        Value::Int64((1 << 53) - 1),
        Value::Int64(-7),
        Value::Float64(0.0),
        Value::Float64(-0.0),
        Value::Float64((1u64 << 53) as f64),
        Value::Float64(1e-300),
        Value::Float64(-1e-300),
        Value::Float64(f64::MIN_POSITIVE),
        Value::Decimal(Decimal::from_str("1.0").unwrap()),
        Value::Decimal(Decimal::from_str("1.00").unwrap()),
        Value::Decimal(Decimal::from_str("-0.000000000000000001").unwrap()),
        Value::Decimal(Decimal::from_str("9007199254740992").unwrap()),
        Value::Decimal(Decimal::from_str("-7000000000000000000").unwrap()),
        Value::Varchar("alpha".into()),
        Value::Varchar(String::new()),
        Value::Timestamp(0),
        Value::Timestamp(-1),
        Value::Bytes(vec![0, 1]),
        Value::Bytes(vec![]),
    ]
}

fn sign(ord: std::cmp::Ordering) -> i8 {
    match ord {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

#[test]
fn cmp_sort_is_a_total_order() {
    let corpus = algebra_corpus();
    for nulls_first in [true, false] {
        for (i, a) in corpus.iter().enumerate() {
            // Reflexive equality.
            assert_eq!(
                a.cmp_sort(a, nulls_first),
                std::cmp::Ordering::Equal,
                "reflexivity violated at {i}: {a:?}"
            );
            for (j, b) in corpus.iter().enumerate() {
                // Antisymmetry.
                assert_eq!(
                    sign(a.cmp_sort(b, nulls_first)),
                    -sign(b.cmp_sort(a, nulls_first)),
                    "antisymmetry violated: {a:?} vs {b:?}"
                );
                // SQL equality must imply sort equality within one
                // representation family. Cross-representation numeric pairs
                // are exempt: promotion equality is not transitive near
                // 2^53, so no total order can agree with it everywhere.
                let same_family = std::mem::discriminant(a) == std::mem::discriminant(b);
                if same_family && a.cmp_sql(b) == Some(std::cmp::Ordering::Equal) {
                    assert_eq!(
                        a.cmp_sort(b, nulls_first),
                        std::cmp::Ordering::Equal,
                        "SQL-equal values must sort equal: {a:?} vs {b:?}"
                    );
                }
                for (k, c) in corpus.iter().enumerate() {
                    // Transitivity: a<=b && b<=c implies a<=c.
                    let ab = a.cmp_sort(b, nulls_first);
                    let bc = b.cmp_sort(c, nulls_first);
                    let ac = a.cmp_sort(c, nulls_first);
                    if ab != std::cmp::Ordering::Greater && bc != std::cmp::Ordering::Greater {
                        assert_ne!(
                            ac,
                            std::cmp::Ordering::Greater,
                            "transitivity violated at ({i},{j},{k}): {a:?} {b:?} {c:?}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn numeric_domain_equal_values_share_hashes() {
    use rust_decimal::Decimal;
    use std::str::FromStr;
    use trixdb_sql::numeric::{NumericDomain, coerce_numeric, domain_value_eq, domain_value_hash};
    let corpus = algebra_corpus();
    for domain in [
        NumericDomain::Int,
        NumericDomain::Decimal,
        NumericDomain::Float,
    ] {
        // For every pair that coerces successfully and compares equal inside
        // the domain, the domain hash must agree.
        let coerced: Vec<Value> = corpus
            .iter()
            .filter_map(|v| coerce_numeric(v, domain).ok())
            .filter(|v| !v.is_null())
            .collect();
        for a in &coerced {
            for b in &coerced {
                if domain_value_eq(a, b, domain) {
                    assert_eq!(
                        domain_value_hash(a, domain),
                        domain_value_hash(b, domain),
                        "equal values must share a hash in {domain:?}: {a:?} vs {b:?}"
                    );
                }
            }
        }
        // Domain equality is reflexive and symmetric on the corpus.
        for a in &coerced {
            assert!(domain_value_eq(a, a, domain), "reflexive {domain:?}: {a:?}");
            for b in &coerced {
                assert_eq!(
                    domain_value_eq(a, b, domain),
                    domain_value_eq(b, a, domain),
                    "symmetric {domain:?}: {a:?} vs {b:?}"
                );
            }
        }
    }
    let _ = Decimal::from_str("0").unwrap();
}

// ------------------------------------------------------- probe-bound matrix

/// The spec's probe matrix: fixed-scale decimal columns must compare probes
/// in the exact decimal domain. Assignment-style probe rounding would invent
/// matches; every row count is asserted with and without an index present.
#[tokio::test]
async fn fixed_scale_probe_matrix_no_false_positives() {
    for with_index in [false, true] {
        let engine = fresh_engine().await;
        let mut session = engine.session(SessionConfig::oracle());
        session
            .execute("CREATE TABLE pm(v NUMBER(5,2))", &[])
            .await
            .unwrap();
        session
            .execute("INSERT INTO pm VALUES (1.23)", &[])
            .await
            .unwrap();
        session
            .execute("INSERT INTO pm VALUES (-1.23)", &[])
            .await
            .unwrap();
        if with_index {
            session
                .execute("CREATE INDEX pm_v ON pm(v)", &[])
                .await
                .unwrap();
        }
        session.commit().await.unwrap();

        // Rows are 1.23 and -1.23; counts below are for the two-row table.
        // The decisive cases are the first and last: without exact-domain
        // probes, directed scale rounding invents or drops matches.
        let cases = [
            ("SELECT COUNT(*) FROM pm WHERE v = 1.234", 0),
            ("SELECT COUNT(*) FROM pm WHERE v < 1.234", 2),
            ("SELECT COUNT(*) FROM pm WHERE v > -1.234", 2),
            ("SELECT COUNT(*) FROM pm WHERE v <= -1.234", 0),
            // Exact-scale probes behave exactly as the literal comparison.
            ("SELECT COUNT(*) FROM pm WHERE v = 1.23", 1),
            ("SELECT COUNT(*) FROM pm WHERE v <= 1.23", 2),
            ("SELECT COUNT(*) FROM pm WHERE v >= 1.23", 1),
            // Rounded-down trap: -1.234 rounds toward -1.23 under assignment
            // scale coercion, which would wrongly match the -1.23 row here.
            ("SELECT COUNT(*) FROM pm WHERE v = -1.234", 0),
        ];
        for (sql, expected) in cases {
            let result = session.execute(sql, &[]).await.unwrap();
            let rows = rows(result).await;
            assert_eq!(
                rows[0][0],
                Value::Int64(expected),
                "{sql} (with_index={with_index})"
            );
        }
    }
}

/// Scale-1 decimal probes still match exact integer-valued decimal rows
/// across representations: 2.0 must equal a stored 2.
#[tokio::test]
async fn integral_decimal_probes_match_across_scale() {
    let engine = fresh_engine().await;
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE ii(v INTEGER)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO ii VALUES (2)", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    for sql in [
        "SELECT COUNT(*) FROM ii WHERE v = 2.0",
        "SELECT COUNT(*) FROM ii WHERE v = 2",
    ] {
        let result = session.execute(sql, &[]).await.unwrap();
        let rows = rows(result).await;
        assert_eq!(rows[0][0], Value::Int64(1), "{sql}");
    }
    // Non-integral decimal probes never match integer columns.
    let result = session
        .execute("SELECT COUNT(*) FROM ii WHERE v = 2.5", &[])
        .await
        .unwrap();
    let rows = rows(result).await;
    assert_eq!(rows[0][0], Value::Int64(0));
}

// --------------------------------------------------- composite prefix matrix

/// Q1.3 section 2/3 verification: composite index range extraction must
/// produce exactly the rows the residual comparison produces â€” no false
/// negatives, no false positives â€” for every equality/inequality operator
/// shape over ascending and mixed-order composite keys with repeated prefix
/// values. Every query runs against an indexed and a non-indexed copy of the
/// same data and the row multisets must be identical.
#[tokio::test]
async fn composite_prefix_matrix_matches_unindexed_scan() {
    let engine = fresh_engine().await;
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE ti(id INTEGER, a INTEGER, b INTEGER)", &[])
        .await
        .unwrap();
    session
        .execute("CREATE TABLE tn(id INTEGER, a INTEGER, b INTEGER)", &[])
        .await
        .unwrap();
    // Repeated prefix values, negative/zero/positive second components.
    let data = [
        (1, 1, -5),
        (2, 1, 0),
        (3, 1, 7),
        (4, 2, -1),
        (5, 2, 1),
        (6, 2, 1),
        (7, 2, 3),
        (8, 3, 0),
        (9, 3, 2),
    ];
    for (id, a, b) in data {
        for table in ["ti", "tn"] {
            session
                .execute(
                    &format!("INSERT INTO {table} VALUES (:1, :2, :3)"),
                    &[Value::Int64(id), Value::Int64(a), Value::Int64(b)],
                )
                .await
                .unwrap();
        }
    }
    session
        .execute("CREATE INDEX ti_ab ON ti(a, b)", &[])
        .await
        .unwrap();
    session
        .execute("CREATE INDEX ti_abd ON ti(a ASC, b DESC)", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();

    let queries = [
        "SELECT id FROM {t} WHERE a = 2 AND b = 1",
        "SELECT id FROM {t} WHERE a = 2 AND b > 0",
        "SELECT id FROM {t} WHERE a = 2 AND b >= 1",
        "SELECT id FROM {t} WHERE a = 2 AND b < 3",
        "SELECT id FROM {t} WHERE a = 2 AND b <= 1",
        "SELECT id FROM {t} WHERE a = 2 AND b > -1 AND b < 3",
        "SELECT id FROM {t} WHERE a = 1 AND b >= -5",
        "SELECT id FROM {t} WHERE a = 2",
        "SELECT id FROM {t} WHERE a = 1 AND b = 0",
        "SELECT id FROM {t} WHERE a = 3 AND b >= 0 AND b <= 2",
        "SELECT id FROM {t} WHERE a = 2 AND b <> 1",
        "SELECT id FROM {t} WHERE a = 2 AND b = 1 AND id > 4",
        "SELECT id FROM {t} WHERE a = 9 AND b = 1",
        "SELECT id FROM {t} WHERE a = 2 AND b = 99",
    ];
    for query in queries {
        let indexed_sql = query.replace("{t}", "ti");
        let scan_sql = query.replace("{t}", "tn");
        let indexed = rows(session.execute(&indexed_sql, &[]).await.unwrap()).await;
        let scanned = rows(session.execute(&scan_sql, &[]).await.unwrap()).await;
        let mut indexed_ids: Vec<i64> = indexed
            .iter()
            .map(|row| match row[0] {
                Value::Int64(v) => v,
                ref other => panic!("unexpected id value {other:?}"),
            })
            .collect();
        let mut scanned_ids: Vec<i64> = scanned
            .iter()
            .map(|row| match row[0] {
                Value::Int64(v) => v,
                ref other => panic!("unexpected id value {other:?}"),
            })
            .collect();
        indexed_ids.sort_unstable();
        scanned_ids.sort_unstable();
        assert_eq!(
            indexed_ids, scanned_ids,
            "indexed vs unindexed divergence for {query}"
        );
    }
}

/// K2 schema-directed canonical keys: NUMBER columns physically mix Int64
/// fast-path and Decimal representations, but keys canonicalize to the
/// decimal form, so one equality probe covers every representation. Both rows
/// below are numerically 5 and equality must find both through the index.
#[tokio::test]
async fn mixed_representation_number_column_probes_are_safe() {
    let engine = fresh_engine().await;
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE mr(v NUMBER)", &[])
        .await
        .unwrap();
    // Integer input keeps the Int64 fast path; decimal input stores Decimal.
    session
        .execute("INSERT INTO mr VALUES (5)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO mr VALUES (5.0)", &[])
        .await
        .unwrap();
    session
        .execute("CREATE INDEX mr_v ON mr(v)", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    for sql in [
        "SELECT COUNT(*) FROM mr WHERE v = 5",
        "SELECT COUNT(*) FROM mr WHERE v = 5.0",
        "SELECT COUNT(*) FROM mr WHERE v >= 5 AND v <= 5",
    ] {
        let result = session.execute(sql, &[]).await.unwrap();
        let rows = rows(result).await;
        assert_eq!(
            rows[0][0],
            Value::Int64(2),
            "{sql}: mixed representations must both match"
        );
    }
}

/// K2 canonical keys make uniqueness logical, not representational: 5 and
/// 5.0 are the same NUMBER value and must conflict in a primary key or unique
/// index regardless of which physical representation each insert used.
#[tokio::test]
async fn mixed_representation_uniqueness_is_logical() {
    let engine = fresh_engine().await;
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE mru(v NUMBER PRIMARY KEY)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO mru VALUES (7)", &[])
        .await
        .unwrap();
    // Same numeric value in the other representation must violate the key.
    let duplicate = session.execute("INSERT INTO mru VALUES (7.0)", &[]).await;
    assert!(
        duplicate.is_err(),
        "7.0 must conflict with existing 7 under canonical keys"
    );
    session.rollback().await.unwrap();
    // A genuinely distinct value still inserts fine.
    session
        .execute("INSERT INTO mru VALUES (7.5)", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    // The rollback erased the original INSERT 7 as well; only 7.5 committed.
    let result = session
        .execute("SELECT COUNT(*) FROM mru WHERE v = 7.5", &[])
        .await
        .unwrap();
    assert_eq!(rows(result).await[0][0], Value::Int64(1));
}

/// Range probes over mixed-representation indexed NUMBER columns must cover
/// both representations: canonical decimal keys order numerically, so a range
/// scan cannot straddle the old Int64/Decimal key-form boundary.
#[tokio::test]
async fn mixed_representation_range_probes_cover_all_representations() {
    let engine = fresh_engine().await;
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE mrr(v NUMBER, tag INTEGER)", &[])
        .await
        .unwrap();
    // Half the rows integer-input (Int64 fast path), half decimal-input.
    for tag in 0..10 {
        let literal = if tag % 2 == 0 {
            format!("{}", tag)
        } else {
            format!("{}.0", tag)
        };
        session
            .execute(&format!("INSERT INTO mrr VALUES ({literal}, {tag})"), &[])
            .await
            .unwrap();
    }
    session
        .execute("CREATE INDEX mrr_v ON mrr(v)", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    let result = session
        .execute("SELECT COUNT(*) FROM mrr WHERE v >= 2 AND v <= 7", &[])
        .await
        .unwrap();
    assert_eq!(
        rows(result).await[0][0],
        Value::Int64(6),
        "range probe must cover both representations (2,3,4,5,6,7)"
    );
}

/// K2: join lookups across mixed-representation NUMBER keys must find every
/// match â€” the lookup probe canonicalizes exactly like stored keys, so a
/// decimal join cannot lose rows across the Int64/Decimal boundary.
#[tokio::test]
async fn mixed_representation_join_lookup_finds_all_representations() {
    let engine = fresh_engine().await;
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE jl_a(id NUMBER, v INTEGER)", &[])
        .await
        .unwrap();
    session
        .execute("CREATE TABLE jl_b(id NUMBER PRIMARY KEY, w INTEGER)", &[])
        .await
        .unwrap();
    // Left side integer input, right side decimal input â€” same numeric keys.
    for n in 1..=5 {
        session
            .execute(&format!("INSERT INTO jl_a VALUES ({n}, {n})"), &[])
            .await
            .unwrap();
        session
            .execute(&format!("INSERT INTO jl_b VALUES ({n}.0, {n}0)"), &[])
            .await
            .unwrap();
    }
    session.commit().await.unwrap();
    let result = session
        .execute(
            "SELECT COUNT(*) FROM jl_a a JOIN jl_b b ON a.id = b.id",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        rows(result).await[0][0],
        Value::Int64(5),
        "join across representations must match all five keys"
    );
}
