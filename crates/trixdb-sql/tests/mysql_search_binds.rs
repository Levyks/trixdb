use trixdb_core::Value;
use trixdb_sql::{Engine, EngineExt as _, Outcome, SessionConfig};

#[test]
fn rendered_search_rebinds_escaped_unicode_and_null_patterns() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    session
        .execute(
            "CREATE TABLE names (id INT PRIMARY KEY, name VARCHAR(80))",
            &[],
        )
        .unwrap();
    session
        .execute(
            "INSERT INTO names VALUES (1,'A!%_B'),(2,'AxxB'),(3,'ÉCLAIR'),(4,'plain'),(5,NULL)",
            &[],
        )
        .unwrap();
    let query = session.prepare(
        "SELECT id FROM names WHERE LOWER(name) LIKE CONCAT('%', REPLACE(REPLACE(REPLACE(LOWER(?), '!', '!!'), '%', '!%'), '_', '!_'), '%') ESCAPE '!' ORDER BY id",
    ).unwrap();
    for (needle, expected) in [
        (Value::Varchar("!%_".into()), vec![1]),
        (Value::Varchar("éclair".into()), vec![3]),
        (Value::Varchar("PLAIN".into()), vec![4]),
        (Value::Null, vec![]),
        (Value::Varchar("!%_".into()), vec![1]),
    ] {
        let Outcome::Rows(cursor) = session.execute_prepared(&query, &[needle]).unwrap().outcome
        else {
            panic!("expected rows");
        };
        let ids: Vec<_> = cursor
            .into_rows()
            .unwrap()
            .into_iter()
            .map(|r| r.values[0].clone())
            .collect();
        assert_eq!(
            ids,
            expected.into_iter().map(Value::Int64).collect::<Vec<_>>()
        );
    }
}
