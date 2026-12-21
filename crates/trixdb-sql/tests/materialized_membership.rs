use trixdb_core::Value;
use trixdb_sql::{Engine, EngineExt as _, Outcome, Session, SessionConfig};

fn rows(s: &mut Session, sql: &str) -> Vec<Vec<Value>> {
    let Outcome::Rows(cursor) = s.execute(sql, &[]).unwrap().outcome else {
        panic!("expected rows");
    };
    cursor
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|r| r.values)
        .collect()
}

#[test]
fn membership_preserves_collation_null_empty_and_dml() {
    let db = Engine::in_memory().unwrap();
    let mut s = db.session(SessionConfig::mysql());
    for sql in [
        "CREATE TABLE outer_t (id INT PRIMARY KEY, k VARCHAR(30) COLLATE utf8mb4_general_ci, flag INT)",
        "CREATE TABLE inner_t (id INT PRIMARY KEY, k VARCHAR(30) COLLATE utf8mb4_general_ci)",
        "INSERT INTO outer_t VALUES (1,'Alpha',1),(2,'missing',1),(3,NULL,1),(4,'beta',1)",
        "INSERT INTO inner_t VALUES (1,'alpha'),(2,'beta'),(3,'a'),(4,'b'),(5,'c'),(6,'d'),(7,'e'),(8,'f'),(9,NULL)",
    ] {
        s.execute(sql, &[]).unwrap();
    }
    s.commit().unwrap();
    let ids = |n: i64| vec![Value::Int64(n)];
    assert_eq!(
        rows(
            &mut s,
            "SELECT id FROM outer_t WHERE flag=0 OR k IN (SELECT k FROM inner_t) ORDER BY id"
        ),
        vec![ids(1), ids(4)]
    );
    assert!(
        rows(
            &mut s,
            "SELECT id FROM outer_t WHERE flag=0 OR k NOT IN (SELECT k FROM inner_t) ORDER BY id"
        )
        .is_empty()
    );
    assert_eq!(
        rows(
            &mut s,
            "SELECT id FROM outer_t WHERE k NOT IN (SELECT k FROM inner_t WHERE id<0) ORDER BY id"
        ),
        vec![ids(1), ids(2), ids(3), ids(4)]
    );
    assert_eq!(
        rows(
            &mut s,
            "SELECT id FROM outer_t o WHERE flag=0 OR k IN (SELECT i.k FROM inner_t i WHERE i.id=o.id) ORDER BY id"
        ),
        vec![ids(1)]
    );
    s.execute(
        "UPDATE outer_t SET flag=2 WHERE k IN (SELECT k FROM inner_t WHERE k IS NOT NULL)",
        &[],
    )
    .unwrap();
    assert_eq!(
        rows(&mut s, "SELECT id FROM outer_t WHERE flag=2 ORDER BY id"),
        vec![ids(4)]
    );
}
