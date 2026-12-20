use trixdb_core::{Value, stage};
use trixdb_sql::{Engine, EngineExt, Session, SessionConfig};

fn key_bytes() -> u64 {
    stage::counters()
        .into_iter()
        .find(|(counter, _)| *counter == stage::Counter::KeyBytes)
        .map_or(0, |(_, bytes)| bytes)
}

fn rows(session: &mut Session, sql: &str) -> Vec<Vec<Value>> {
    session
        .query(sql, &[])
        .unwrap()
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|row| row.values)
        .collect()
}

#[test]
fn full_row_updates_keep_unchanged_keys_without_losing_changed_keys() {
    let dir = tempfile::tempdir().unwrap();
    for engine in [
        Engine::in_memory().unwrap(),
        Engine::open(dir.path().join("items.redb")).unwrap(),
    ] {
        let mut session = engine.session(SessionConfig::mysql());
        for sql in [
            "CREATE TABLE items (id BIGINT UNSIGNED PRIMARY KEY, a VARCHAR(32) UNIQUE, b INT, c INT, payload INT, KEY by_b (b), KEY by_c (c))",
            "INSERT INTO items VALUES (1,'alpha',10,20,0),(2,'beta',11,21,0)",
        ] {
            session.execute(sql, &[]).unwrap();
        }
        let update = session
            .prepare("UPDATE items SET id=?, a=?, b=?, c=?, payload=? WHERE id=?")
            .unwrap();
        let values = |id, a: &str, b, c, payload| {
            vec![
                Value::Int64(id),
                Value::Varchar(a.into()),
                Value::Int64(b),
                Value::Int64(c),
                Value::Int64(payload),
                Value::Int64(id),
            ]
        };
        stage::reset();
        session
            .execute_prepared(&update, &values(1, "alpha", 10, 20, 1))
            .unwrap();
        let unchanged = key_bytes();
        stage::reset();
        session
            .execute_prepared(&update, &values(2, "beta", 12, 21, 2))
            .unwrap();
        let changed = key_bytes();
        if stage::ENABLED {
            eprintln!("unchanged index key bytes: {unchanged}, changed: {changed}");
            assert!(
                unchanged > 0 && changed > 2 * unchanged,
                "unchanged wrote {unchanged} key bytes, changed wrote {changed}"
            );
        }
        // A duplicate unique key must still fail without changing either row.
        assert!(
            session
                .execute_prepared(&update, &values(2, "alpha", 12, 21, 3))
                .is_err()
        );
        assert_eq!(
            rows(
                &mut session,
                "SELECT id,a,b,c,payload FROM items ORDER BY id"
            ),
            vec![
                vec![
                    Value::Int64(1),
                    Value::Varchar("alpha".into()),
                    Value::Int64(10),
                    Value::Int64(20),
                    Value::Int64(1)
                ],
                vec![
                    Value::Int64(2),
                    Value::Varchar("beta".into()),
                    Value::Int64(12),
                    Value::Int64(21),
                    Value::Int64(2)
                ],
            ]
        );
        assert_eq!(
            rows(&mut session, "SELECT id FROM items WHERE b=12"),
            vec![vec![Value::Int64(2)]]
        );
        assert!(rows(&mut session, "SELECT id FROM items WHERE b=11").is_empty());
        // Case-insensitive key equivalence must not hide a changed stored value.
        session
            .execute_prepared(&update, &values(1, "ALPHA", 10, 20, 4))
            .unwrap();
        assert_eq!(
            rows(&mut session, "SELECT a FROM items WHERE id=1"),
            vec![vec![Value::Varchar("ALPHA".into())]]
        );
        assert!(
            session
                .execute_prepared(&update, &values(2, "alpha", 12, 21, 5))
                .is_err()
        );
        session.set_autocommit(false);
        session
            .execute_prepared(&update, &values(1, "ALPHA", 10, 20, 9))
            .unwrap();
        session.rollback().unwrap();
        assert_eq!(
            rows(&mut session, "SELECT payload FROM items WHERE id=1"),
            vec![vec![Value::Int64(4)]]
        );
        session.set_autocommit(true);
        for sql in [
            "CREATE TABLE meters (id BIGINT UNSIGNED PRIMARY KEY, asset VARCHAR(32) UNIQUE, data_id VARCHAR(32) UNIQUE, model INT, protocol INT, class INT, org INT, watched INT, KEY by_model(model,id), KEY by_protocol(protocol,id), KEY by_class(class,id), KEY by_org(org,id), KEY by_watched(watched,id))",
            "INSERT INTO meters VALUES (1,'a','d',2,3,4,5,0),(2,'b',NULL,2,3,4,5,0)",
        ] {
            session.execute(sql, &[]).unwrap();
        }
        let full = session.prepare("UPDATE meters SET id=?, asset=?, data_id=?, model=?, protocol=?, class=?, org=?, watched=? WHERE id=?").unwrap();
        let values = |asset: &str, data: Value, watched| {
            vec![
                Value::Int64(1),
                Value::Varchar(asset.into()),
                data,
                Value::Int64(2),
                Value::Int64(3),
                Value::Int64(4),
                Value::Int64(5),
                Value::Int64(watched),
                Value::Int64(1),
            ]
        };
        stage::reset();
        session
            .execute_prepared(&full, &values("a", Value::Varchar("d".into()), 1))
            .unwrap();
        let watched = key_bytes();
        stage::reset();
        session
            .execute_prepared(&full, &values("new", Value::Varchar("d".into()), 1))
            .unwrap();
        let unique = key_bytes();
        if stage::ENABLED {
            eprintln!("watched delta key bytes: {watched}, unique replacement: {unique}");
            assert!(watched > 0 && unique > 3 * watched);
        }
        // Unique changes still validate guards and roll back on failure.
        assert!(
            session
                .execute_prepared(&full, &values("b", Value::Varchar("d".into()), 0))
                .is_err()
        );
        session.set_autocommit(false);
        session
            .execute_prepared(&full, &values("new", Value::Null, 0))
            .unwrap();
        assert!(
            rows(
                &mut session,
                "SELECT id FROM meters WHERE watched=0 ORDER BY id"
            )
            .len()
                == 2
        );
        session.rollback().unwrap();
        assert_eq!(
            rows(&mut session, "SELECT id FROM meters WHERE watched=1"),
            vec![vec![Value::Int64(1)]]
        );
        assert_eq!(
            rows(&mut session, "SELECT id FROM meters WHERE data_id='d'"),
            vec![vec![Value::Int64(1)]]
        );
    }
}
