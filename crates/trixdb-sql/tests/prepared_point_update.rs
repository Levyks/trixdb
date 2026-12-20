use trixdb_core::{DataType, Value};
use trixdb_engine::{StatementRef, result::BoundParam};
use trixdb_sql::{Engine, EngineExt, SessionConfig};

#[test]
fn prepared_integer_update_preserves_trigger_and_transaction_semantics() {
    for mysql in [true, false] {
        let engine = Engine::in_memory().unwrap();
        let mut config = if mysql {
            SessionConfig::mysql()
        } else {
            SessionConfig::oracle()
        };
        config.autocommit = true;
        let mut session = engine.session(config.clone());
        let mut observer = engine.session(config);
        for sql in [
            "CREATE TABLE items(id INTEGER PRIMARY KEY, v INTEGER NOT NULL)",
            "CREATE TABLE audit(id INTEGER)",
            "INSERT INTO items VALUES (1,10)",
            "INSERT INTO items VALUES (2,20)",
        ] {
            session.execute(sql, &[]).unwrap();
        }
        let trigger = if mysql {
            "CREATE TRIGGER item_audit AFTER UPDATE ON items FOR EACH ROW INSERT INTO audit VALUES (NEW.id)"
        } else {
            "CREATE OR REPLACE TRIGGER item_audit AFTER UPDATE ON items FOR EACH ROW BEGIN INSERT INTO audit VALUES (:NEW.id); END;"
        };
        session.execute(trigger, &[]).unwrap();
        session.set_autocommit(false);
        let sql = if mysql {
            "UPDATE items SET v=v+1 WHERE id=?"
        } else {
            "UPDATE items SET v=v+1 WHERE id=:1"
        };
        let execute = |session: &mut trixdb_engine::Session, value| {
            let param = BoundParam::value(value).with_data_type(DataType::Int64);
            session.execute_statement_ref(StatementRef::Sql(sql), &[param])
        };
        execute(&mut session, Value::Int64(1)).unwrap();
        execute(&mut session, Value::Int64(2)).unwrap();
        execute(&mut session, Value::Null).unwrap();
        let invalid =
            BoundParam::value(Value::Varchar("bad".into())).with_data_type(DataType::Int64);
        assert!(
            session
                .execute_statement_ref(StatementRef::Sql(sql), &[invalid])
                .is_err()
        );
        let values = |session: &mut trixdb_engine::Session, sql| {
            session
                .query(sql, &[])
                .unwrap()
                .into_rows()
                .unwrap()
                .into_iter()
                .map(|row| row.values)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            values(&mut session, "SELECT v FROM items ORDER BY id"),
            vec![vec![Value::Int64(11)], vec![Value::Int64(21)]]
        );
        assert_eq!(
            values(&mut observer, "SELECT v FROM items ORDER BY id"),
            vec![vec![Value::Int64(10)], vec![Value::Int64(20)]]
        );
        assert_eq!(
            values(&mut session, "SELECT id FROM audit ORDER BY id"),
            vec![vec![Value::Int64(1)], vec![Value::Int64(2)]]
        );
        session.rollback().unwrap();
        assert_eq!(
            values(&mut session, "SELECT v FROM items ORDER BY id"),
            vec![vec![Value::Int64(10)], vec![Value::Int64(20)]]
        );
        assert!(values(&mut session, "SELECT id FROM audit").is_empty());
        session.rollback().unwrap();
        session.set_autocommit(true);
        let prepared = session.prepare(sql).unwrap();
        session.execute("DROP TABLE items", &[]).unwrap();
        session
            .execute(
                "CREATE TABLE items(id INTEGER PRIMARY KEY, v INTEGER NOT NULL)",
                &[],
            )
            .unwrap();
        assert!(
            session
                .execute_prepared(&prepared, &[Value::Int64(1)])
                .is_err()
        );
    }
}
