//! Rewrites that need a proof: they must not change any result.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use crate::support;

use support::rows;
use trixdb_core::Value;
use trixdb_sql::{Engine, Session, SessionConfig};
use trixdb_storage::Storage;

fn seeded(engine: &Engine) -> Session {
    let mut session = engine.session(SessionConfig::oracle());
    for sql in [
        "CREATE TABLE l(id NUMBER PRIMARY KEY, k NUMBER)",
        "CREATE TABLE r(id NUMBER PRIMARY KEY, k NUMBER, note VARCHAR2(10))",
        "INSERT INTO l VALUES (1, 10)",
        "INSERT INTO l VALUES (2, 20)",
        "INSERT INTO l VALUES (3, NULL)",
        "INSERT INTO r VALUES (7, 10, 'a')",
        "INSERT INTO r VALUES (8, 30, NULL)",
    ] {
        session.execute(sql, &[]).unwrap();
    }
    session.commit().unwrap();
    session
}

fn pairs(session: &mut Session, sql: &str) -> Vec<Vec<Value>> {
    rows(session.execute(sql, &[]).unwrap())
}

fn count(session: &mut Session, sql: &str) -> usize {
    pairs(session, sql).len()
}

#[test]
fn where_on_the_extended_side_keeps_only_matched_rows() {
    let engine = Engine::new(Storage::in_memory().unwrap()).unwrap();
    let mut session = seeded(&engine);
    let from = "SELECT l.id, r.id FROM l LEFT JOIN r ON l.k = r.k";
    assert_eq!(count(&mut session, from), 3);
    // Rejecting predicates: the extension is dropped with the rows.
    for filter in [
        "r.note = 'a'",
        "r.id > 0",
        "r.k IS NOT NULL",
        "r.k + 1 = 11",
        "r.id IN (7, 8)",
        "r.id = 7 OR r.k = 10",
    ] {
        assert_eq!(
            count(&mut session, &format!("{from} WHERE {filter}")),
            1,
            "{filter}"
        );
    }
    // Predicates that hold over NULL keep the unmatched rows.
    for (filter, expected) in [
        ("r.note IS NULL", 2),
        ("r.id IS NULL OR r.id = 7", 3),
        ("NVL(r.k, 0) = 0", 2),
        ("r.note || 'x' = 'x'", 2),
        ("l.k IS NULL", 1),
    ] {
        assert_eq!(
            count(&mut session, &format!("{from} WHERE {filter}")),
            expected,
            "{filter}"
        );
    }
}

#[test]
fn full_join_filters_keep_the_side_they_do_not_reject() {
    let engine = Engine::new(Storage::in_memory().unwrap()).unwrap();
    let mut session = seeded(&engine);
    let from = "SELECT l.id, r.id FROM l FULL OUTER JOIN r ON l.k = r.k";
    assert_eq!(count(&mut session, from), 4);
    assert_eq!(count(&mut session, &format!("{from} WHERE l.id > 0")), 3);
    assert_eq!(count(&mut session, &format!("{from} WHERE r.id > 0")), 2);
    assert_eq!(
        count(&mut session, &format!("{from} WHERE l.id > 0 AND r.id > 0")),
        1
    );
}

#[test]
fn distinct_over_grouping_columns_returns_each_group_once() {
    let engine = Engine::new(Storage::in_memory().unwrap()).unwrap();
    let mut session = seeded(&engine);
    assert_eq!(
        count(
            &mut session,
            "SELECT DISTINCT k, COUNT(*) FROM l GROUP BY k"
        ),
        3
    );
    assert_eq!(count(&mut session, "SELECT DISTINCT COUNT(*) FROM l"), 1);
    // The group key is not selected, so equal counts must still collapse.
    assert_eq!(
        count(&mut session, "SELECT DISTINCT COUNT(*) FROM l GROUP BY k"),
        1
    );
}


use trixdb_sql::EngineExt as _;
