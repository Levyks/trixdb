use trixdb_sql::EngineExt as _;
fn main() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let engine = trixdb_engine::Engine::in_memory().unwrap();
        let mut session = engine.session(trixdb_engine::SessionConfig::oracle());
        session
            .execute("CREATE TABLE d(id NUMBER PRIMARY KEY, v NUMBER(10,2))", &[])
            .unwrap();
        session
            .execute("INSERT INTO d VALUES(1, 1.00)", &[])
            .unwrap();
        session
            .execute("INSERT INTO d VALUES(2, 1.0)", &[])
            .unwrap();
        session.execute("INSERT INTO d VALUES(3, 1)", &[]).unwrap();
        let result = session.execute("SELECT v FROM d ORDER BY id", &[]).unwrap();
        if let trixdb_engine::Outcome::Rows(mut rows) = result.outcome {
            while let Some(row) = rows.next_row().unwrap() {
                println!("{:?}", row);
            }
        }
    });
}
