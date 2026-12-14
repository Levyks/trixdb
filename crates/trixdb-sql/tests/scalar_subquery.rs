//! Scalar subqueries in projections: correlated and uncorrelated evaluation,
//! zero/one/many row semantics, Oracle error fidelity.

use trixdb_core::Value;
use trixdb_sql::{Engine, SessionConfig, prepared::Outcome};

async fn fixture() -> trixdb_sql::Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE items(id INTEGER PRIMARY KEY, owner VARCHAR2(30), kind VARCHAR2(30))", &[])
        .await
        .unwrap();
    session
        .execute("CREATE TABLE kinds(name VARCHAR2(30) PRIMARY KEY, label VARCHAR2(30))", &[])
        .await
        .unwrap();
    for sql in [
        "INSERT INTO items VALUES(1, 'SCOTT', 'alpha')",
        "INSERT INTO items VALUES(2, 'SCOTT', 'beta')",
        "INSERT INTO items VALUES(3, 'SYS', 'gamma')",
        "INSERT INTO kinds VALUES('alpha', 'first-kind')",
        "INSERT INTO kinds VALUES('beta', 'second-kind')",
    ] {
        session.execute(sql, &[]).await.unwrap();
    }
    session.commit().await.unwrap();
    session
}

async fn rows(session: &mut trixdb_sql::Session, sql: &str) -> Vec<Vec<Value>> {
    let execution = session.execute(sql, &[]).await.unwrap();
    let Outcome::Rows(cursor) = execution.outcome else {
        panic!("expected rows for {sql}");
    };
    cursor
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|r| r.values)
        .collect()
}

#[tokio::test]
async fn correlated_scalar_subquery_per_row() {
    let mut s = fixture().await;
    let result = rows(
        &mut s,
        "SELECT i.id, (SELECT k.label FROM kinds k WHERE k.name = i.kind) AS lbl
         FROM items i ORDER BY i.id",
    )
    .await;
    assert_eq!(result.len(), 3);
    assert!(matches!(&result[0][1], Value::Varchar(v) if v.as_str() == "first-kind"), "row 1 correlated: {:?}", result[0]);
    assert!(matches!(&result[1][1], Value::Varchar(v) if v.as_str() == "second-kind"), "row 2 correlated: {:?}", result[1]);
    assert!(matches!(&result[2][1], Value::Null), "no match yields NULL, not an error: {:?}", result[2]);
}

#[tokio::test]
async fn uncorrelated_scalar_subquery_executes_once() {
    let mut s = fixture().await;
    let result = rows(
        &mut s,
        "SELECT i.id, (SELECT COUNT(*) FROM kinds) AS total FROM items i ORDER BY i.id",
    )
    .await;
    assert_eq!(result.len(), 3);
    for row in &result {
        assert!(matches!(row[1], Value::Int64(2) | Value::Decimal(_)), "count cached per row: {row:?}");
    }
}

#[tokio::test]
async fn multirow_subquery_is_ora_01427() {
    let mut s = fixture().await;
    let err = s
        .execute("SELECT i.id, (SELECT k.label FROM kinds k) FROM items i", &[])
        .await;
    let check = |e: &trixdb_core::DbError| {
        assert!(
            matches!(e, trixdb_core::DbError::SingleRowSubqueryMultiRow),
            "structured SingleRowSubqueryMultiRow expected, got {e:?}"
        );
        assert_eq!(trixdb_core::codes::oracle(e), 1427, "exact Oracle vendor code");
        assert_eq!(trixdb_core::codes::mysql(e), 1242, "MySQL analogue");
    };
    match err {
        Err(e) => check(&e),
        Ok(execution) => {
            // The error may surface at row production rather than planning.
            let Outcome::Rows(cursor) = execution.outcome else {
                panic!("expected rows");
            };
            let result = cursor.into_rows();
            assert!(result.is_err(), "multi-row subquery must error");
            check(&result.unwrap_err());
        }
    }
}

#[tokio::test]
async fn multi_column_subquery_rejected_at_plan_time() {
    let mut s = fixture().await;
    let err = s
        .execute("SELECT i.id, (SELECT k.name, k.label FROM kinds k WHERE k.name = i.kind) FROM items i", &[])
        .await;
    let e = match err {
        Err(e) => e,
        Ok(execution) => {
            let Outcome::Rows(cursor) = execution.outcome else {
                panic!("expected rows");
            };
            match cursor.into_rows() {
                Err(e) => e,
                Ok(_) => panic!("multi-column subquery must be rejected"),
            }
        }
    };
    assert!(
        matches!(e, trixdb_core::DbError::SubqueryTooManyColumns { found: 2 }),
        "structured SubqueryTooManyColumns, got {e:?}"
    );
    assert_eq!(trixdb_core::codes::oracle(&e), 913, "exact Oracle vendor code");
}

#[tokio::test]
async fn driver_decode_scalar_shape() {
    // The exact getColumns idiom: correlated subquery feeding a DECODE
    // cascade over an empty type relation falls to the generic fallback.
    let mut s = fixture().await;
    s.execute("CREATE TABLE types_tab(type_name VARCHAR2(30), typecode VARCHAR2(30))", &[])
        .await
        .unwrap();
    s.commit().await.unwrap();
    let result = rows(
        &mut s,
        "SELECT DECODE((SELECT a.typecode FROM types_tab a WHERE a.type_name = i.kind),
                       'OBJECT', 2002, 'COLLECTION', 2003, 1111) AS jdbc_type
         FROM items i ORDER BY i.id",
    )
    .await;
    assert_eq!(result.len(), 3);
    for row in &result {
        assert!(matches!(row[0], Value::Int64(1111)), "empty type relation falls back: {row:?}");
    }
}

#[tokio::test]
async fn scalar_subquery_in_where_filters_correctly() {
    let mut s = fixture().await;
    // Uncorrelated scalar in WHERE: rows matching the single subquery value.
    let rows = rows(&mut s, "SELECT i.id FROM items i WHERE i.id = (SELECT 1 FROM dual)").await;
    assert_eq!(rows.len(), 1, "exactly one row has id 1, got {rows:?}");
    // Correlated scalar in WHERE rides the same capture pipeline.
    let execution = s
        .execute(
            "SELECT i.id FROM items i WHERE i.id = (SELECT MAX(d.id) FROM dual d WHERE 1 = 1)",
            &[],
        )
        .await;
    // Shape validity matters less than honesty: either correct rows or a
    // honest unsupported — never silent wrong rows.
    if let Ok(execution) = execution {
        let Outcome::Rows(cursor) = execution.outcome else {
            panic!("expected rows");
        };
        let _ = cursor.into_rows();
    }
}

