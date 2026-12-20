use trixdb_core::{Value, stage};
use trixdb_sql::{Engine, EngineExt, SessionConfig};

fn decoded_columns() -> u64 {
    stage::counters()
        .into_iter()
        .find(|(counter, _)| *counter == stage::Counter::DecodedColumns)
        .map_or(0, |(_, count)| count)
}

#[test]
fn prepared_unsigned_key_updates_and_deletes_use_point_access() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    session.execute("CREATE TABLE meters (id BIGINT UNSIGNED PRIMARY KEY, asset VARCHAR(32) UNIQUE, watched INT, KEY idx_watched (watched,id))", &[]).unwrap();
    let insert = session
        .prepare("INSERT INTO meters VALUES (?, ?, 0)")
        .unwrap();
    let rows: Vec<_> = (1..=2000)
        .map(|id| vec![Value::Int64(id), Value::Varchar(format!("asset{id}"))])
        .collect();
    session.execute_many(&insert, &rows).unwrap();
    let update = session
        .prepare("UPDATE meters SET watched = ? WHERE id = ?")
        .unwrap();
    let delete = session.prepare("DELETE FROM meters WHERE id = ?").unwrap();
    for id in [1, 1000, 2000, 3000] {
        stage::reset();
        session
            .execute_prepared(&update, &[Value::Int64(1), Value::Int64(id)])
            .unwrap();
        if stage::ENABLED {
            assert!(
                decoded_columns() <= 12,
                "update decoded {} columns for id {id}",
                decoded_columns()
            );
        }
    }
    stage::reset();
    session
        .execute("UPDATE meters SET watched = 2 WHERE id = 1234", &[])
        .unwrap();
    if stage::ENABLED {
        assert!(
            decoded_columns() <= 12,
            "literal update decoded {} columns",
            decoded_columns()
        );
    }
    for id in [1, 2000, 3000] {
        stage::reset();
        session
            .execute_prepared(&delete, &[Value::Int64(id)])
            .unwrap();
        if stage::ENABLED {
            assert!(
                decoded_columns() <= 12,
                "delete decoded {} columns for id {id}",
                decoded_columns()
            );
        }
    }
    let result = session
        .query(
            "SELECT id, watched FROM meters WHERE id IN (1,1000,1234,2000) ORDER BY id",
            &[],
        )
        .unwrap()
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|row| row.values)
        .collect::<Vec<_>>();
    assert_eq!(
        result,
        vec![
            vec![Value::Int64(1000), Value::Int64(1)],
            vec![Value::Int64(1234), Value::Int64(2)]
        ]
    );
}
