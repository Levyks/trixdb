use trixdb_core::Value;
use trixdb_engine::result::Outcome;
use trixdb_sql::{Engine, EngineExt, SessionConfig};

fn run(config: SessionConfig, keyed: bool) -> Vec<Vec<Value>> {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(config);
    for sql in [
        "CREATE TABLE t(id INTEGER PRIMARY KEY, v INTEGER NOT NULL)",
        "CREATE INDEX t_v_idx ON t(id,v)",
        "INSERT INTO t VALUES (1,10)",
        "INSERT INTO t VALUES (2,20)",
        "INSERT INTO t VALUES (3,30)",
    ] {
        session.execute(sql, &[]).unwrap();
    }
    // The non-leading indexed column cannot drive a primary-key point lookup.
    let (move_key, update) = if keyed {
        (
            "UPDATE t SET id=4, v=11 WHERE id=1",
            "UPDATE t SET v=v+1 WHERE id=4",
        )
    } else {
        (
            "UPDATE t SET id=4, v=11 WHERE v=10",
            "UPDATE t SET v=v+1 WHERE v=11",
        )
    };
    session.execute(move_key, &[]).unwrap();
    session.execute(update, &[]).unwrap();
    assert!(
        session
            .execute("UPDATE t SET id=2 WHERE id=4", &[])
            .is_err()
    );
    session
        .execute("UPDATE t SET v=v+100 WHERE v>=20", &[])
        .unwrap();
    let result = session
        .execute("SELECT id,v FROM t ORDER BY id", &[])
        .unwrap();
    let Outcome::Rows(rows) = result.outcome else {
        panic!("expected rows")
    };
    rows.into_rows()
        .unwrap()
        .into_iter()
        .map(|row| row.values)
        .collect()
}

#[test]
fn singleton_update_and_scan_preserve_key_changes_and_failed_writes() {
    for config in [SessionConfig::mysql(), SessionConfig::oracle()] {
        let keyed = run(config.clone(), true);
        let scanned = run(config, false);
        assert_eq!(keyed, scanned);
        assert_eq!(
            keyed,
            vec![
                vec![Value::Int64(2), Value::Int64(120)],
                vec![Value::Int64(3), Value::Int64(130)],
                vec![Value::Int64(4), Value::Int64(12)],
            ]
        );
    }
}
