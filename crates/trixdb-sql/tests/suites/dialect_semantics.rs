use trixdb_core::Value;
use trixdb_sql::{Execution, Engine, prepared::Outcome as Outcome, SessionConfig};

fn engine_session() -> (Engine, trixdb_sql::Session) {
    let engine = Engine::in_memory().unwrap();
    let session = engine.session(SessionConfig::oracle());
    (engine, session)
}

fn rows(result: Execution) -> Vec<Vec<Value>> {
    let Outcome::Rows(rows) = result.outcome else {
        panic!("expected rows")
    };
    rows.into_rows().unwrap().into_iter().map(|row| row.values).collect()
}

#[tokio::test]
async fn oracle_in_case_nvl_and_string_functions_return_expected_rows() {
    let (_engine, mut session) = engine_session();
    session
        .execute(
            "CREATE TABLE x (id INTEGER PRIMARY KEY, v INTEGER, s VARCHAR2(30))",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("INSERT INTO x VALUES (1,10,'abc'),(2,NULL,'def')", &[])
        .await
        .unwrap();

    assert_eq!(
        rows(
            session
                .execute("SELECT id FROM x WHERE id IN (1,2) ORDER BY id", &[])
                .await
                .unwrap()
        ),
        vec![vec![Value::Int64(1)], vec![Value::Int64(2)]]
    );
    assert_eq!(
        rows(
            session
                .execute(
                    "SELECT CASE WHEN v IS NULL THEN 'null' ELSE 'num' END FROM x ORDER BY id",
                    &[]
                )
                .await
                .unwrap()
        ),
        vec![
            vec![Value::Varchar("num".into())],
            vec![Value::Varchar("null".into())]
        ]
    );
    assert_eq!(
        rows(
            session
                .execute("SELECT NVL(v,0)+1 FROM x ORDER BY id", &[])
                .await
                .unwrap()
        ),
        vec![vec![Value::Int64(11)], vec![Value::Int64(1)]]
    );
    assert_eq!(
        rows(
            session
                .execute("SELECT LENGTH(s),UPPER(s) FROM x ORDER BY id", &[])
                .await
                .unwrap()
        ),
        vec![
            vec![Value::Int64(3), Value::Varchar("ABC".into())],
            vec![Value::Int64(3), Value::Varchar("DEF".into())]
        ]
    );
}

#[tokio::test]
async fn mysql_mode_order_and_limit_return_expected_rows() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    session
        .execute("CREATE TABLE m (id INT PRIMARY KEY, s VARCHAR(10))", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO m VALUES (1,'a'),(2,'b')", &[])
        .await
        .unwrap();

    assert_eq!(
        rows(
            session
                .execute("SELECT id FROM m ORDER BY id", &[])
                .await
                .unwrap()
        ),
        vec![vec![Value::Int64(1)], vec![Value::Int64(2)]]
    );
    assert_eq!(
        rows(
            session
                .execute("SELECT id FROM m ORDER BY id DESC LIMIT 1", &[])
                .await
                .unwrap()
        ),
        vec![vec![Value::Int64(2)]]
    );
}

#[tokio::test]
async fn oracle_sequence_option_order_and_cycle_are_honored() {
    let (_engine, mut session) = engine_session();
    for sql in [
        "CREATE SEQUENCE a START WITH 1 INCREMENT BY 2 MAXVALUE 5 CYCLE",
        "CREATE SEQUENCE b START WITH -1 INCREMENT BY -1 MINVALUE -5 NOMAXVALUE NOCACHE",
        "CREATE SEQUENCE c INCREMENT BY 1 MINVALUE 1 MAXVALUE 10 START WITH 1 CACHE 2 NO CYCLE",
    ] {
        session.execute(sql, &[]).await.unwrap();
    }

    assert_eq!(
        rows(
            session
                .execute("SELECT a.NEXTVAL FROM DUAL", &[])
                .await
                .unwrap()
        ),
        vec![vec![Value::Int64(1)]]
    );
    assert_eq!(
        rows(
            session
                .execute("SELECT a.NEXTVAL FROM DUAL", &[])
                .await
                .unwrap()
        ),
        vec![vec![Value::Int64(3)]]
    );
    assert_eq!(
        rows(
            session
                .execute("SELECT a.NEXTVAL FROM DUAL", &[])
                .await
                .unwrap()
        ),
        vec![vec![Value::Int64(5)]]
    );
    assert_eq!(
        rows(
            session
                .execute("SELECT a.NEXTVAL FROM DUAL", &[])
                .await
                .unwrap()
        ),
        vec![vec![Value::Int64(1)]]
    );
    assert_eq!(
        rows(
            session
                .execute("SELECT b.NEXTVAL FROM DUAL", &[])
                .await
                .unwrap()
        ),
        vec![vec![Value::Int64(-1)]]
    );
    assert_eq!(
        rows(
            session
                .execute("SELECT b.NEXTVAL FROM DUAL", &[])
                .await
                .unwrap()
        ),
        vec![vec![Value::Int64(-2)]]
    );
    assert_eq!(
        rows(
            session
                .execute("SELECT c.NEXTVAL FROM DUAL", &[])
                .await
                .unwrap()
        ),
        vec![vec![Value::Int64(1)]]
    );
}
