fn main() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let engine = trixdb_sql::Engine::in_memory().unwrap();
        let mut session = engine.session(trixdb_sql::SessionConfig::oracle());
        session.execute("CREATE TABLE d(id NUMBER PRIMARY KEY, v NUMBER(10,2))", &[]).await.unwrap();
        session.execute("INSERT INTO d VALUES(1, 1.00)", &[]).await.unwrap();
        session.execute("INSERT INTO d VALUES(2, 1.0)", &[]).await.unwrap();
        session.execute("INSERT INTO d VALUES(3, 1)", &[]).await.unwrap();
        let result = session.execute("SELECT v FROM d ORDER BY id", &[]).await.unwrap();
        if let trixdb_sql::Outcome::Rows(mut rows) = result.outcome {
            while let Some(row) = rows.next_row().unwrap() {
                println!("{:?}", row);
            }
        }
    });
}
