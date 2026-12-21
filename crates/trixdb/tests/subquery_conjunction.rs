use trixdb::{Database, Session, SessionConfig, Value};

fn ids(session: &mut Session, sql: &str, binds: &[Value]) -> Vec<i64> {
    session
        .query(sql, binds)
        .unwrap()
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|row| match row.values[0] {
            Value::Int64(id) => id,
            ref value => panic!("unexpected id {value:?}"),
        })
        .collect()
}

#[test]
fn qualified_subquery_conjunction() {
    for config in [SessionConfig::mysql(), SessionConfig::oracle()] {
        let db = Database::in_memory().unwrap();
        let mut session = db.session_with(config).unwrap();
        for sql in [
            "CREATE TABLE i (data_id VARCHAR(20) PRIMARY KEY, name VARCHAR(20))",
            "CREATE TABLE m (id VARCHAR(20) PRIMARY KEY, role VARCHAR(20) NOT NULL, data_id VARCHAR(20))",
            "INSERT INTO i VALUES ('da', NULL)",
            "INSERT INTO m VALUES ('a', 's', 'da')",
        ] {
            session.execute(sql, &[]).unwrap();
        }
        for sql in [
            "SELECT id FROM m WHERE m.data_id IN (SELECT data_id FROM i WHERE name = 'zz')",
            "SELECT id FROM m WHERE role = 's' AND data_id IN (SELECT data_id FROM i WHERE name = 'zz')",
            "SELECT id FROM m WHERE m.role = 's' AND m.data_id IN (SELECT data_id FROM i WHERE name = 'zz')",
            "SELECT id FROM m x WHERE x.role = 's' AND x.data_id IN (SELECT data_id FROM i WHERE name = 'zz')",
            "SELECT id FROM m WHERE m.id = 'a' AND m.data_id IN (SELECT data_id FROM i WHERE name = 'zz')",
            "SELECT id FROM m WHERE m.role = 's' AND EXISTS (SELECT 1 FROM i WHERE i.data_id = m.data_id AND i.name = 'zz')",
        ] {
            let rows = session.query(sql, &[]).unwrap().into_rows().unwrap();
            assert!(rows.is_empty(), "{sql}: {rows:?}");
        }
    }
}

#[test]
fn qualified_subqueries_preserve_truth_and_bind_values() {
    for config in [SessionConfig::mysql(), SessionConfig::oracle()] {
        let db = Database::in_memory().unwrap();
        let mut session = db.session_with(config).unwrap();
        for sql in [
            "CREATE TABLE outer_rows (id BIGINT PRIMARY KEY, flag BIGINT, k BIGINT)",
            "CREATE TABLE inner_rows (id BIGINT PRIMARY KEY, k BIGINT)",
            "INSERT INTO outer_rows VALUES (1, 1, 10), (2, 1, 20), (3, 0, 10), (4, 1, NULL)",
            "INSERT INTO inner_rows VALUES (1, 10), (2, NULL)",
        ] {
            session.execute(sql, &[]).unwrap();
        }
        for (sql, expected) in [
            (
                "SELECT o.id FROM outer_rows o WHERE o.flag = 1 AND o.k IN (SELECT i.k FROM inner_rows i) ORDER BY o.id",
                vec![1],
            ),
            (
                "SELECT o.id FROM outer_rows o WHERE o.flag = 1 AND o.k NOT IN (SELECT i.k FROM inner_rows i) ORDER BY o.id",
                vec![],
            ),
            (
                "SELECT o.id FROM outer_rows o WHERE o.flag = 1 AND EXISTS (SELECT 1 FROM inner_rows i WHERE i.k = o.k) ORDER BY o.id",
                vec![1],
            ),
            (
                "SELECT o.id FROM outer_rows o WHERE o.flag = 1 AND NOT EXISTS (SELECT 1 FROM inner_rows i WHERE i.k = o.k) ORDER BY o.id",
                vec![2, 4],
            ),
            (
                "SELECT o.id FROM outer_rows o WHERE o.flag = 1 AND o.k IN (SELECT i.k FROM inner_rows i WHERE i.id = 1) ORDER BY o.id",
                vec![1],
            ),
            (
                "SELECT o.id FROM outer_rows o WHERE o.flag = 1 AND o.k NOT IN (SELECT i.k FROM inner_rows i WHERE i.id = 99) ORDER BY o.id",
                vec![1, 2, 4],
            ),
            (
                "SELECT o.id FROM outer_rows o JOIN inner_rows j ON j.id = 1 WHERE o.flag = 1 AND o.k IN (SELECT i.k FROM inner_rows i WHERE i.id = 1) ORDER BY o.id",
                vec![1],
            ),
        ] {
            assert_eq!(ids(&mut session, sql, &[]), expected, "{sql}");
        }
        let sql = "SELECT o.id FROM outer_rows o WHERE o.flag = ? AND o.k IN (SELECT i.k FROM inner_rows i WHERE i.id = ?) ORDER BY o.id";
        assert_eq!(
            ids(&mut session, sql, &[Value::Int64(1), Value::Int64(1)]),
            vec![1]
        );
        assert!(ids(&mut session, sql, &[Value::Int64(1), Value::Int64(99)]).is_empty());
    }
}
