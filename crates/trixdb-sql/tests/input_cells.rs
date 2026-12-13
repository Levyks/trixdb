//! Q2.1 input-cell semantics: omitted columns and the DEFAULT keyword receive
//! defaults; supplied NULL stays NULL even when a default exists.

use trixdb_core::Value;
use trixdb_sql::{Engine, prepared::Outcome as Outcome, SessionConfig};

async fn scalar(session: &mut trixdb_sql::Session, sql: &str) -> Value {
    let Outcome::Rows(mut rows) = session.execute(sql, &[]).await.unwrap().outcome else {
        panic!("expected rows for {sql}");
    };
    rows.next_row().unwrap().unwrap().values[0].clone()
}

#[tokio::test]
async fn default_matrix_omitted_keyword_supplied_null_zero_seven() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE dm(id INTEGER, v INTEGER DEFAULT 42)", &[])
        .await
        .unwrap();
    // omitted -> 42
    session
        .execute("INSERT INTO dm(id) VALUES (1)", &[])
        .await
        .unwrap();
    // DEFAULT keyword -> 42
    session
        .execute("INSERT INTO dm(id, v) VALUES (2, DEFAULT)", &[])
        .await
        .unwrap();
    // explicit NULL -> NULL (the pre-Q2.1 fill-everywhere bug would write 42)
    session
        .execute("INSERT INTO dm(id, v) VALUES (3, NULL)", &[])
        .await
        .unwrap();
    // NULL bind -> NULL
    session
        .execute("INSERT INTO dm(id, v) VALUES (4, ?)", &[Value::Null])
        .await
        .unwrap();
    // 0 and 7 pass through
    session
        .execute("INSERT INTO dm(id, v) VALUES (5, 0)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO dm(id, v) VALUES (6, 7)", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();

    let expected = [
        (1, Value::Int64(42)),
        (2, Value::Int64(42)),
        (3, Value::Null),
        (4, Value::Null),
        (5, Value::Int64(0)),
        (6, Value::Int64(7)),
    ];
    for (id, want) in expected {
        let got = scalar(&mut session, &format!("SELECT v FROM dm WHERE id = {id}")).await;
        assert_eq!(got, want, "row id={id}");
    }
}

#[tokio::test]
async fn not_null_rejects_supplied_null_even_with_default_semantics() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE nn(id INTEGER, v INTEGER NOT NULL)", &[])
        .await
        .unwrap();
    let supplied = session
        .execute("INSERT INTO nn VALUES (1, NULL)", &[])
        .await;
    assert!(supplied.is_err(), "supplied NULL must violate NOT NULL");
}

#[tokio::test]
async fn insert_select_cells_are_all_supplied() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE isrc(id INTEGER, v INTEGER)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO isrc VALUES (1, NULL)", &[])
        .await
        .unwrap();
    session
        .execute("CREATE TABLE idst(id INTEGER, v INTEGER DEFAULT 42)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO idst SELECT * FROM isrc", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    // INSERT SELECT supplies the NULL explicitly: no default substitution.
    let got = scalar(&mut session, "SELECT v FROM idst WHERE id = 1").await;
    assert_eq!(got, Value::Null);
}

#[tokio::test]
async fn multi_values_rows_share_no_default_state() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE mv(id INTEGER, v INTEGER DEFAULT 42)", &[])
        .await
        .unwrap();
    session
        .execute(
            "INSERT INTO mv(id, v) VALUES (1, DEFAULT), (2, NULL), (3, 9)",
            &[],
        )
        .await
        .unwrap();
    session.commit().await.unwrap();
    assert_eq!(
        scalar(&mut session, "SELECT v FROM mv WHERE id = 1").await,
        Value::Int64(42)
    );
    assert_eq!(
        scalar(&mut session, "SELECT v FROM mv WHERE id = 2").await,
        Value::Null
    );
    assert_eq!(
        scalar(&mut session, "SELECT v FROM mv WHERE id = 3").await,
        Value::Int64(9)
    );
}

#[tokio::test]
async fn default_semantics_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session(SessionConfig::oracle());
        session
            .execute("CREATE TABLE ro(id INTEGER, v INTEGER DEFAULT 42)", &[])
            .await
            .unwrap();
        session.commit().await.unwrap();
    }
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("INSERT INTO ro(id, v) VALUES (1, NULL)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO ro(id) VALUES (2)", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    assert_eq!(
        scalar(&mut session, "SELECT v FROM ro WHERE id = 1").await,
        Value::Null
    );
    assert_eq!(
        scalar(&mut session, "SELECT v FROM ro WHERE id = 2").await,
        Value::Int64(42)
    );
}

#[tokio::test]
async fn default_on_null_rejected_or_unsupported() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    let result = session
        .execute(
            "CREATE TABLE don(id INTEGER, v INTEGER DEFAULT ON NULL 42)",
            &[],
        )
        .await;
    assert!(
        result.is_err(),
        "DEFAULT ON NULL must be rejected until its stored flag exists"
    );
}
