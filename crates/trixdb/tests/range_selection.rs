use trixdb::{Database, SessionConfig, Value};

#[test]
fn competing_ranges_use_the_composite_secondary() {
    for config in [SessionConfig::mysql(), SessionConfig::oracle()] {
        let db = Database::in_memory().unwrap();
        let mut s = db.session_with(config).unwrap();
        for sql in [
            "CREATE TABLE readings (tv BIGINT NOT NULL, meter BIGINT NOT NULL, v BIGINT, PRIMARY KEY (tv, meter))",
            "CREATE INDEX by_meter ON readings (meter, tv)",
            "INSERT INTO readings VALUES (1,1,11),(1,2,12),(2,1,21),(2,2,22),(3,1,31),(3,2,32),(4,1,41),(4,2,42)",
        ] {
            s.execute(sql, &[]).unwrap();
        }
        let plan = s.query("EXPLAIN ANALYZE SELECT v FROM readings WHERE meter = 2 AND tv BETWEEN 2 AND 3", &[])
            .unwrap().into_rows().unwrap();
        let Value::Varchar(plan) = &plan[0].values[0] else { panic!("invalid plan") };
        assert!(plan.to_lowercase().contains("secondary by_meter"), "{plan}");
        assert!(plan.contains("SCAN ENTRIES examined=2"), "{plan}");
        for sql in [
            "SELECT v FROM readings WHERE meter = 2 AND tv BETWEEN 2 AND 3 AND v <> 99 ORDER BY tv DESC",
            "SELECT v FROM readings WHERE meter = 2 AND tv BETWEEN 2 AND 3 ORDER BY tv DESC FETCH FIRST 2 ROWS ONLY",
        ] {
            let rows = s.query(sql, &[]).unwrap().into_rows().unwrap();
            assert_eq!(rows.iter().map(|row| row.values[0].clone()).collect::<Vec<_>>(), vec![Value::Int64(32), Value::Int64(22)], "{sql}");
        }
        s.execute("UPDATE readings SET v = 77 WHERE meter = 2 AND tv BETWEEN 2 AND 3 AND v <> 99", &[]).unwrap();
        let rows = s.query("SELECT v FROM readings WHERE meter = 2 AND tv BETWEEN 2 AND 3 ORDER BY tv", &[]).unwrap().into_rows().unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row.values[0] == Value::Int64(77)));
    }
}
