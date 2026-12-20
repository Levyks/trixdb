use trixdb::{Database, Outcome, Session, Value};

fn count(session: &mut Session, sql: &str) -> i64 {
    let Outcome::Rows(mut rows) = session.execute(sql, &[]).unwrap().outcome else {
        panic!("expected count result");
    };
    let row = rows.next_row().unwrap().unwrap();
    let Value::Int64(n) = row.values[0] else {
        panic!("expected integer count: {:?}", row.values);
    };
    assert!(rows.next_row().unwrap().is_none());
    n
}

fn exercise(db: Database) {
    let mut writer = db.session().unwrap();
    writer
        .execute(
            "CREATE TABLE counted (id NUMBER PRIMARY KEY, n NUMBER)",
            &[],
        )
        .unwrap();
    assert_eq!(count(&mut writer, "SELECT COUNT(*) FROM counted"), 0);
    for id in 1..=300 {
        writer
            .execute(
                &format!("INSERT INTO counted VALUES ({id}, {})", id % 3),
                &[],
            )
            .unwrap();
    }
    assert_eq!(count(&mut writer, "SELECT COUNT(*) FROM counted"), 300);
    writer.commit().unwrap();
    writer
        .execute("CREATE INDEX counted_n ON counted (n)", &[])
        .unwrap();
    writer.commit().unwrap();
    assert_eq!(
        count(
            &mut writer,
            "SELECT COUNT(*) FROM counted WHERE id >= 40 AND id < 80"
        ),
        40
    );
    assert_eq!(
        count(&mut writer, "SELECT COUNT(*) FROM counted WHERE n = 1"),
        100
    );
    writer
        .execute("DELETE FROM counted WHERE id = 40", &[])
        .unwrap();
    writer
        .execute("INSERT INTO counted VALUES (301, 1)", &[])
        .unwrap();
    assert_eq!(count(&mut writer, "SELECT COUNT(*) FROM counted"), 300);
    assert_eq!(
        count(&mut writer, "SELECT COUNT(*) FROM counted WHERE n = 1"),
        100
    );
    writer.rollback().unwrap();
    assert_eq!(
        count(
            &mut writer,
            "SELECT COUNT(*) FROM counted WHERE id >= 40 AND id < 80"
        ),
        40
    );
    writer.rollback().unwrap();
    writer
        .execute("DELETE FROM counted WHERE id = 40", &[])
        .unwrap();
    writer.commit().unwrap();
    assert_eq!(count(&mut writer, "SELECT COUNT(*) FROM counted"), 299);
    assert_eq!(
        count(&mut writer, "SELECT COUNT(*) FROM counted WHERE n = 1"),
        99
    );
}

#[test]
fn exact_count_memory_and_file() {
    exercise(Database::in_memory().unwrap());
    let dir = tempfile::tempdir().unwrap();
    exercise(Database::open(dir.path()).unwrap());
}
