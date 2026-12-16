//! Semi-join keys on MySQL BOOLEAN columns and bound handling of the index
//! range operator. Source-pass cases, not executed during that campaign.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb_core::Value;
use trixdb_sql::{Engine, Session, SessionConfig};

use crate::support::rows;

fn run(session: &mut Session, sql: &str, binds: &[Value]) -> Vec<Vec<Value>> {
    rows(session.execute(sql, binds).unwrap())
}

#[test]
fn semi_join_on_mysql_boolean_columns_keys_the_stored_integers() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    for sql in [
        "CREATE TABLE flags (id INT PRIMARY KEY, active BOOLEAN)",
        "CREATE TABLE wanted (id INT PRIMARY KEY, active BOOLEAN, KEY (active))",
        "INSERT INTO wanted VALUES (1, TRUE), (2, NULL)",
    ] {
        session.execute(sql, &[]).unwrap();
    }
    // Enough outer rows to pass the eager per-row phase and build the set.
    for id in 0..100i64 {
        session
            .execute(
                "INSERT INTO flags VALUES (?, ?)",
                &[Value::Int64(id), Value::Int64(id % 2)],
            )
            .unwrap();
    }
    session.commit().unwrap();

    let exists = run(
        &mut session,
        "SELECT id FROM flags f WHERE EXISTS \
         (SELECT 1 FROM wanted w WHERE w.active = f.active)",
        &[],
    );
    assert_eq!(exists.len(), 50);
    let within = run(
        &mut session,
        "SELECT id FROM flags WHERE active IN (SELECT active FROM wanted)",
        &[],
    );
    assert_eq!(within.len(), 50);
    let absent = run(
        &mut session,
        "SELECT id FROM flags f WHERE NOT EXISTS \
         (SELECT 1 FROM wanted w WHERE w.active = f.active)",
        &[],
    );
    assert_eq!(absent.len(), 50);
}

#[test]
fn semi_join_keys_a_value_wider_than_the_reported_type() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    for sql in [
        "CREATE TABLE probes (id NUMBER PRIMARY KEY, tag VARCHAR2(20))",
        "CREATE TABLE source (id NUMBER PRIMARY KEY, short VARCHAR2(1), long VARCHAR2(20))",
        "INSERT INTO source VALUES (1, 'a', 'a-long-tag')",
    ] {
        session.execute(sql, &[]).unwrap();
    }
    for id in 0..100i64 {
        session
            .execute(
                "INSERT INTO probes VALUES (:1, 'a-long-tag')",
                &[Value::Int64(id)],
            )
            .unwrap();
    }
    session.commit().unwrap();

    let found = run(
        &mut session,
        "SELECT id FROM probes WHERE tag IN \
         (SELECT CASE WHEN id = 0 THEN short ELSE long END FROM source)",
        &[],
    );
    assert_eq!(found.len(), 100);
}

fn codes() -> Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE codes (id NUMBER PRIMARY KEY, code NUMBER, other NUMBER)",
            &[],
        )
        .unwrap();
    session
        .execute("CREATE INDEX codes_code ON codes(code)", &[])
        .unwrap();
    for id in 0..300i64 {
        let code = if id % 50 == 0 {
            Value::Null
        } else {
            Value::Int64(id)
        };
        session
            .execute(
                "INSERT INTO codes VALUES (:1, :2, :3)",
                &[Value::Int64(id), code, Value::Int64(150)],
            )
            .unwrap();
    }
    session.commit().unwrap();
    session
}

#[test]
fn one_range_plan_serves_empty_reverse_and_streaming_binds() {
    let mut session = codes();
    let sql = "SELECT id FROM codes WHERE code >= :1 AND code < :2";
    assert_eq!(
        run(&mut session, sql, &[Value::Int64(10), Value::Int64(13)]).len(),
        3
    );
    // Contradictory and NULL bounds select nothing with the same plan.
    assert!(run(&mut session, sql, &[Value::Int64(13), Value::Int64(10)]).is_empty());
    assert!(run(&mut session, sql, &[Value::Null, Value::Int64(10)]).is_empty());
    // More rows than the first streaming batch, so the walk resumes.
    assert_eq!(
        run(&mut session, sql, &[Value::Int64(0), Value::Int64(300)]).len(),
        294
    );
    let descending = run(
        &mut session,
        "SELECT code FROM codes WHERE code < :1 ORDER BY code DESC",
        &[Value::Int64(300)],
    );
    assert_eq!(descending.len(), 294);
    assert_eq!(descending[0][0], Value::Int64(299));
    assert_eq!(descending[293][0], Value::Int64(1));
}

#[test]
fn a_column_to_column_comparison_stays_residual() {
    let mut session = codes();
    // `code > other` cannot bound the index; `code` must not be probed with
    // another column's (unavailable) value.
    let above = run(&mut session, "SELECT id FROM codes WHERE code > other", &[]);
    assert_eq!(above.len(), 147);
    let same = run(&mut session, "SELECT id FROM codes WHERE id = other", &[]);
    assert_eq!(same, vec![vec![Value::Int64(150)]]);
}


use trixdb_sql::EngineExt as _;
