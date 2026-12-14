//! TO_CHAR Oracle builtin — no-format numeric conversion. Format models and
//! datetime inputs are honestly rejected until implemented.

use trixdb_core::Value;
use trixdb_sql::{Engine, SessionConfig, prepared::Outcome};

async fn session() -> trixdb_sql::Session {
    let engine = Engine::in_memory().unwrap();
    engine.session(SessionConfig::oracle())
}

async fn scalar(session: &mut trixdb_sql::Session, sql: &str) -> Value {
    let execution = session.execute(sql, &[]).await.unwrap();
    let Outcome::Rows(cursor) = execution.outcome else {
        panic!("expected rows for {sql}");
    };
    let rows = cursor.into_rows().unwrap();
    assert_eq!(rows.len(), 1);
    rows[0].values[0].clone()
}

fn expect_text(v: Value, want: &str) {
    assert!(
        matches!(v, Value::Varchar(ref t) if t.as_str() == want),
        "want {want:?}, got {v:?}"
    );
}

#[tokio::test]
async fn to_char_integer() {
    let mut s = session().await;
    expect_text(scalar(&mut s, "SELECT TO_CHAR(42) FROM dual").await, "42");
    expect_text(scalar(&mut s, "SELECT TO_CHAR(-7) FROM dual").await, "-7");
}

#[tokio::test]
async fn to_char_decimal_strips_trailing_zeros() {
    let mut s = session().await;
    // NUMBER(10,2) storage carries scale; Oracle's no-format TO_CHAR prints
    // the canonical decimal form without trailing zeros.
    s.execute("CREATE TABLE tc (n NUMBER(10,2))", &[]).await.unwrap();
    s.execute("INSERT INTO tc VALUES (1234.56)", &[]).await.unwrap();
    s.execute("INSERT INTO tc VALUES (2.50)", &[]).await.unwrap();
    expect_text(
        scalar(&mut s, "SELECT TO_CHAR(n) FROM tc WHERE n = 1234.56").await,
        "1234.56",
    );
    expect_text(
        scalar(&mut s, "SELECT TO_CHAR(n) FROM tc WHERE n = 2.5").await,
        "2.5",
    );
}

#[tokio::test]
async fn to_char_null_input_yields_null() {
    let mut s = session().await;
    let v = scalar(&mut s, "SELECT TO_CHAR(NULL) FROM dual").await;
    assert!(matches!(v, Value::Null), "got {v:?}");
}

#[tokio::test]
async fn to_char_null_format_yields_null() {
    let mut s = session().await;
    let v = scalar(&mut s, "SELECT TO_CHAR(5, NULL) FROM dual").await;
    assert!(matches!(v, Value::Null), "oracle null-format semantics, got {v:?}");
}

#[tokio::test]
async fn to_char_format_model_rejected_honestly() {
    let mut s = session().await;
    let err = s
        .execute("SELECT TO_CHAR(5, 'FM999') FROM dual", &[])
        .await
        .err()
        .or_else(|| {
            // The unsupported error may surface at row-pull time instead of
            // execute time depending on the pipeline shape.
            None::<trixdb_core::DbError>
        });
    // One of the two honest paths must fire; a silent wrong answer is the bug.
    if err.is_none() {
        let execution = s.execute("SELECT TO_CHAR(5, 'FM999') FROM dual", &[]).await;
        match execution {
            Err(e) => assert!(e.to_string().contains("TO_CHAR"), "got {e}"),
            Ok(ex) => {
                if let Outcome::Rows(cursor) = ex.outcome {
                    assert!(
                        cursor.into_rows().is_err(),
                        "format models must not silently evaluate"
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn to_char_in_nvl_idiom() {
    // The ODP.NET probe shape: NVL(TO_CHAR(nullable_number), 'none').
    let mut s = session().await;
    expect_text(
        scalar(&mut s, "SELECT NVL(TO_CHAR(CAST(NULL AS NUMBER)), 'none') FROM dual")
            .await,
        "none",
    );
}
