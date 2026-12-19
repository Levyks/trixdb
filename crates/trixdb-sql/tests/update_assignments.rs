use trixdb_core::Value;
use trixdb_sql::{Engine, EngineExt, Outcome, SessionConfig};

fn rows(session: &mut trixdb_sql::Session, sql: &str) -> Vec<Vec<Value>> {
    let Outcome::Rows(mut rows) = session.execute(sql, &[]).unwrap().outcome else {
        panic!("expected rows for {sql}");
    };
    let mut out = Vec::new();
    while let Some(row) = rows.next_row().unwrap() {
        out.push(row.values);
    }
    out
}

fn setup() -> (Engine, trixdb_sql::Session) {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE SEQUENCE s START WITH 11", &[])
        .unwrap();
    session
        .execute("CREATE TABLE t(id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .unwrap();
    session
        .execute("INSERT INTO t VALUES (1, 100)", &[])
        .unwrap();
    session
        .execute("INSERT INTO t VALUES (2, 200)", &[])
        .unwrap();
    session.commit().unwrap();
    (engine, session)
}

#[test]
fn update_nested_sequence_assignments_allocate_only_for_matched_rows() {
    let (_engine, mut session) = setup();
    session
        .execute(
            "CREATE TABLE u(id INTEGER PRIMARY KEY, a INTEGER, b INTEGER)",
            &[],
        )
        .unwrap();
    session
        .execute("INSERT INTO u VALUES (1, 4, 8), (2, 5, 9)", &[])
        .unwrap();
    session
        .execute("UPDATE u SET a = s.NEXTVAL + 1 WHERE id = 99", &[])
        .unwrap();
    session
        .execute("UPDATE u SET a = s.NEXTVAL + 1, b = s.NEXTVAL + 2", &[])
        .unwrap();
    let result = rows(&mut session, "SELECT a, b FROM u ORDER BY id");
    assert_eq!(
        result,
        vec![
            vec![Value::Int64(12), Value::Int64(13)],
            vec![Value::Int64(13), Value::Int64(14)]
        ]
    );
    assert_eq!(
        rows(&mut session, "SELECT s.NEXTVAL FROM DUAL"),
        vec![vec![Value::Int64(13)]]
    );
}

#[test]
fn update_without_sequences_preserves_dialect_assignment_order() {
    let (engine, mut oracle) = setup();
    oracle
        .execute(
            "CREATE TABLE u(id INTEGER PRIMARY KEY, a INTEGER, b INTEGER)",
            &[],
        )
        .unwrap();
    oracle
        .execute("INSERT INTO u VALUES (1, 4, 8)", &[])
        .unwrap();
    oracle
        .execute("UPDATE u SET a = a + 1, b = a + 2 WHERE id = 1", &[])
        .unwrap();
    assert_eq!(
        rows(&mut oracle, "SELECT a, b FROM u"),
        vec![vec![Value::Int64(5), Value::Int64(6)]]
    );
    oracle.commit().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    mysql
        .execute("UPDATE u SET a = a + 1, b = a + 2 WHERE id = 1", &[])
        .unwrap();
    assert_eq!(
        rows(&mut mysql, "SELECT a, b FROM u"),
        vec![vec![Value::Int64(6), Value::Int64(8)]]
    );
}
