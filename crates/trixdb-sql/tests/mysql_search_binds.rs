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
        #[cfg(feature = "test-support")]
        trixdb_ir::expr::work::take();
        #[cfg(feature = "test-support")]
        let non_null = !needle.is_null();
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
        #[cfg(feature = "test-support")]
        if non_null {
            let work = trixdb_ir::expr::work::take();
            assert!(work.folded_text > 0 && work.folded_text < 100, "{work:?}");
        }
    }
}

#[test]
fn nested_replace_respects_packet_limit_without_folding_warnings() {
    let engine = Engine::in_memory().unwrap();
    let mut setup = engine.session(SessionConfig::mysql());
    setup
        .execute("SET GLOBAL max_allowed_packet = 1024", &[])
        .unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    let query = session
        .prepare("SELECT REPLACE(REPLACE(?, 'x', 'xx'), 'x', 'xx')")
        .unwrap();
    let read = |session: &mut trixdb_sql::Session, value: Value| {
        let Outcome::Rows(cursor) = session.execute_prepared(&query, &[value]).unwrap().outcome
        else {
            panic!("expected rows");
        };
        cursor.into_rows().unwrap().remove(0).values.remove(0)
    };
    assert_eq!(
        read(&mut session, Value::Varchar("x".repeat(256))),
        Value::Varchar("x".repeat(1024))
    );
    assert_eq!(
        read(&mut session, Value::Varchar("x".repeat(400))),
        Value::Null
    );
    let Outcome::Rows(warnings) = session.execute("SHOW WARNINGS", &[]).unwrap().outcome else {
        panic!("expected warnings");
    };
    let warnings = warnings.into_rows().unwrap();
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].values[1], Value::Int64(1301));
    assert_eq!(read(&mut session, Value::Null), Value::Null);
}
