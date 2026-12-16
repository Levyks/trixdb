//! Client `RETURNING` and statement-level uniqueness regression cases (G17.B).
//! Not executed during the source-only campaign.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb::{Database, DbError, SessionConfig, Value, execute_returning, params};

fn first(rows: &[trixdb::OwnedRow]) -> Vec<Value> {
    rows.iter().map(|row| row.values[0].clone()).collect()
}

#[test]
fn clients_receive_returning_rows() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    s.execute("CREATE TABLE t (id NUMBER PRIMARY KEY, v NUMBER)", &[])
        .unwrap();
    s.execute("CREATE TABLE src (id NUMBER PRIMARY KEY)", &[])
        .unwrap();
    s.execute("INSERT INTO src VALUES (7)", &[]).unwrap();
    s.execute(
        "CREATE TRIGGER t_bi BEFORE INSERT ON t FOR EACH ROW \
         BEGIN :NEW.v := :NEW.id * 10; END;",
        &[],
    )
    .unwrap();
    // The trigger-adjusted value is the one returned.
    let rows = execute_returning(
        &mut s,
        "INSERT INTO t VALUES (:1, 0) RETURNING v INTO :2",
        params![1_i64],
    )
    .unwrap();
    assert_eq!(first(&rows), [Value::Int64(10)]);
    let rows = execute_returning(
        &mut s,
        "INSERT INTO t (id) SELECT id FROM src RETURNING v",
        (),
    )
    .unwrap();
    assert_eq!(first(&rows), [Value::Int64(70)]);
    let rows = execute_returning(
        &mut s,
        "MERGE INTO t USING src ON (t.id = src.id) \
         WHEN MATCHED THEN UPDATE SET v = 0 RETURNING v",
        (),
    )
    .unwrap();
    assert_eq!(first(&rows), [Value::Int64(0)]);
    let rows = execute_returning(&mut s, "DELETE FROM t WHERE id = 7 RETURNING id", ()).unwrap();
    assert_eq!(first(&rows), [Value::Int64(7)]);
}

#[test]
fn oracle_checks_keys_at_statement_end_and_mysql_per_row() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    s.execute("CREATE TABLE t (id NUMBER PRIMARY KEY)", &[])
        .unwrap();
    for id in 1..=3 {
        s.execute("INSERT INTO t VALUES (:1)", &[Value::Int64(id)])
            .unwrap();
    }
    s.execute("UPDATE t SET id = id + 1", &[]).unwrap();
    let duplicate = s.execute("UPDATE t SET id = 9", &[]).map(|_| ());
    assert!(matches!(duplicate, Err(DbError::UniqueViolation(_))));
    s.commit().unwrap();
    let mut mysql = db
        .session_with(SessionConfig {
            schema: "DEFAULT".into(),
            ..SessionConfig::mysql()
        })
        .unwrap();
    let per_row = mysql.execute("UPDATE t SET id = id + 1", &[]).map(|_| ());
    assert!(matches!(per_row, Err(DbError::UniqueViolation(_))));
}



