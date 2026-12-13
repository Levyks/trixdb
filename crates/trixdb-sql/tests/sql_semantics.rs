use trixdb_core::Value;
use trixdb_sql::{Execution, Engine, prepared::Outcome as Outcome, SessionConfig};

fn engine_session() -> (Engine, trixdb_sql::Session) {
    let engine = Engine::in_memory().unwrap();
    (engine.clone(), engine.session(SessionConfig::oracle()))
}

async fn values(result: Execution) -> Vec<Vec<Value>> {
    let Outcome::Rows(mut rows) = result.outcome else {
        panic!("expected rows")
    };
    let mut out = Vec::new();
    while let Some(row) = rows.next_row().unwrap() {
        out.push(row.values);
    }
    out
}

async fn ordered_fixture() -> trixdb_sql::Session {
    let (_engine, mut session) = engine_session();
    session.execute("CREATE TABLE sem (id INTEGER PRIMARY KEY, grp VARCHAR2(10), v INTEGER, s VARCHAR2(30))", &[]).await.unwrap();
    session.execute("INSERT INTO sem VALUES (1,'a',10,'abc'),(2,'a',NULL,'a_c'),(3,'b',30,NULL),(4,'b',5,'100%')", &[]).await.unwrap();
    session
}

#[tokio::test]
async fn order_by_alias_ordinal_expression_and_unprojected_input() {
    let mut session = ordered_fixture().await;
    assert_eq!(
        values(
            session
                .execute("SELECT id AS ident FROM sem ORDER BY ident DESC", &[])
                .await
                .unwrap()
        )
        .await,
        vec![
            vec![Value::Int64(4)],
            vec![Value::Int64(3)],
            vec![Value::Int64(2)],
            vec![Value::Int64(1)]
        ]
    );
    assert_eq!(
        values(
            session
                .execute("SELECT id FROM sem ORDER BY 1 DESC", &[])
                .await
                .unwrap()
        )
        .await[0],
        vec![Value::Int64(4)]
    );
    assert_eq!(
        values(
            session
                .execute("SELECT id FROM sem ORDER BY v DESC NULLS LAST", &[])
                .await
                .unwrap()
        )
        .await,
        vec![
            vec![Value::Int64(3)],
            vec![Value::Int64(1)],
            vec![Value::Int64(4)],
            vec![Value::Int64(2)]
        ]
    );
    // v+1 is not projected; the planner must carry input values through sorting
    // and strip them before returning public rows.
    let rows = values(
        session
            .execute("SELECT id FROM sem ORDER BY v + 1 DESC NULLS LAST", &[])
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(rows[0], vec![Value::Int64(3)]);
    assert!(rows.iter().all(|row| row.len() == 1));
}

#[tokio::test]
async fn grouping_having_aggregates_and_empty_inputs() {
    let mut session = ordered_fixture().await;
    let rows = values(session.execute(
        "SELECT grp, COUNT(*), COUNT(v), SUM(v), MIN(v), MAX(v), AVG(v) FROM sem GROUP BY grp HAVING COUNT(*) > 1 ORDER BY grp",
        &[],
    ).await.unwrap()).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows[0][..4],
        [
            Value::Varchar("a".into()),
            Value::Int64(2),
            Value::Int64(1),
            Value::Int64(10)
        ]
    );
    assert_eq!(
        rows[1][..4],
        [
            Value::Varchar("b".into()),
            Value::Int64(2),
            Value::Int64(2),
            Value::Int64(35)
        ]
    );
    assert!(
        session
            .execute("SELECT grp, v, COUNT(*) FROM sem GROUP BY grp", &[])
            .await
            .is_err()
    );
    assert_eq!(
        values(
            session
                .execute("SELECT COUNT(*), SUM(v) FROM sem WHERE id > 99", &[])
                .await
                .unwrap()
        )
        .await,
        vec![vec![Value::Int64(0), Value::Null]]
    );
}

#[tokio::test]
async fn predicates_null_semantics_like_escape_and_concat() {
    let mut session = ordered_fixture().await;
    assert_eq!(
        values(
            session
                .execute(
                    "SELECT id FROM sem WHERE v BETWEEN 5 AND 10 ORDER BY id",
                    &[]
                )
                .await
                .unwrap()
        )
        .await,
        vec![vec![Value::Int64(1)], vec![Value::Int64(4)]]
    );
    assert!(
        values(
            session
                .execute("SELECT id FROM sem WHERE id NOT IN (1, NULL)", &[])
                .await
                .unwrap()
        )
        .await
        .is_empty()
    );
    assert_eq!(
        values(
            session
                .execute(r"SELECT id FROM sem WHERE s LIKE 'a\_c' ESCAPE '\'", &[])
                .await
                .unwrap()
        )
        .await,
        vec![vec![Value::Int64(2)]]
    );
    assert_eq!(
        values(
            session
                .execute(r"SELECT id FROM sem WHERE s LIKE '100\%%' ESCAPE '\'", &[])
                .await
                .unwrap()
        )
        .await,
        vec![vec![Value::Int64(4)]]
    );
    assert_eq!(
        values(
            session
                .execute("SELECT s || 'x' FROM sem WHERE id = 3", &[])
                .await
                .unwrap()
        )
        .await,
        vec![vec![Value::Varchar("x".into())]]
    );
    assert_eq!(
        values(
            session
                .execute("SELECT NULL || NULL FROM DUAL", &[])
                .await
                .unwrap()
        )
        .await,
        vec![vec![Value::Null]]
    );
}

#[tokio::test]
async fn distinct_limit_offset_fetch_and_outer_joins() {
    let mut session = ordered_fixture().await;
    session
        .execute(
            "CREATE TABLE sem2 (id INTEGER PRIMARY KEY, z VARCHAR2(10))",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("INSERT INTO sem2 VALUES (1,'one'),(5,'five')", &[])
        .await
        .unwrap();
    let rows = values(
        session
            .execute("SELECT DISTINCT grp FROM sem ORDER BY grp", &[])
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        rows,
        vec![
            vec![Value::Varchar("a".into())],
            vec![Value::Varchar("b".into())]
        ]
    );
    assert_eq!(
        values(
            session
                .execute(
                    "SELECT id FROM sem ORDER BY id OFFSET 1 ROWS FETCH NEXT 2 ROWS ONLY",
                    &[]
                )
                .await
                .unwrap()
        )
        .await,
        vec![vec![Value::Int64(2)], vec![Value::Int64(3)]]
    );
    let rows = values(session.execute(
        "SELECT sem.id, z FROM sem FULL OUTER JOIN sem2 ON sem.id = sem2.id ORDER BY sem.id NULLS LAST, z",
        &[],
    ).await.unwrap()).await;
    assert_eq!(rows.len(), 5);
    assert!(
        rows.iter()
            .any(|row| row[0] == Value::Null && row[1] == Value::Varchar("five".into()))
    );
}

#[tokio::test]
async fn exact_scan_predicates_and_redundant_bounds_stay_correct() {
    let mut session = ordered_fixture().await;
    session
        .execute("CREATE INDEX sem_grp_idx ON sem(grp)", &[])
        .await
        .unwrap();

    assert_eq!(
        values(
            session
                .execute(
                    "SELECT id FROM sem WHERE id >= 2 AND id < 4 ORDER BY id",
                    &[]
                )
                .await
                .unwrap()
        )
        .await,
        vec![vec![Value::Int64(2)], vec![Value::Int64(3)]]
    );
    assert_eq!(
        values(
            session
                .execute(
                    "SELECT id FROM sem WHERE id BETWEEN 2 AND 3 ORDER BY id",
                    &[]
                )
                .await
                .unwrap()
        )
        .await,
        vec![vec![Value::Int64(2)], vec![Value::Int64(3)]]
    );
    assert_eq!(
        values(
            session
                .execute("SELECT id FROM sem WHERE grp = 'a' ORDER BY id", &[])
                .await
                .unwrap()
        )
        .await,
        vec![vec![Value::Int64(1)], vec![Value::Int64(2)]]
    );

    // Repeated/contradictory bounds are deliberately not treated as exactly
    // enforced by one KV range; the residual predicate must still be applied.
    assert_eq!(
        values(
            session
                .execute(
                    "SELECT id FROM sem WHERE id > 1 AND id > 2 ORDER BY id",
                    &[]
                )
                .await
                .unwrap()
        )
        .await,
        vec![vec![Value::Int64(3)], vec![Value::Int64(4)]]
    );
    assert!(
        values(
            session
                .execute("SELECT id FROM sem WHERE id = 2 AND id = 3", &[])
                .await
                .unwrap()
        )
        .await
        .is_empty()
    );
}

#[tokio::test]
async fn inner_join_single_table_where_pushdown_preserves_results() {
    let (_engine, mut session) = engine_session();
    session
        .execute(
            "CREATE TABLE push_a (id INTEGER PRIMARY KEY, grp VARCHAR2(10), v INTEGER)",
            &[],
        )
        .await
        .unwrap();
    session
        .execute(
            "CREATE TABLE push_b (id INTEGER PRIMARY KEY, a_id INTEGER, w INTEGER)",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("CREATE INDEX push_a_grp_idx ON push_a(grp)", &[])
        .await
        .unwrap();
    session
        .execute(
            "INSERT INTO push_a VALUES (1,'x',10),(2,'y',20),(3,'x',30)",
            &[],
        )
        .await
        .unwrap();
    session
        .execute(
            "INSERT INTO push_b VALUES (1,1,100),(2,1,200),(3,2,300),(4,3,400)",
            &[],
        )
        .await
        .unwrap();

    let rows = values(
        session
            .execute(
                "SELECT a.id, b.w FROM push_a a JOIN push_b b ON b.a_id = a.id WHERE a.grp = 'x' ORDER BY a.id, b.w",
                &[],
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        rows,
        vec![
            vec![Value::Int64(1), Value::Int64(100)],
            vec![Value::Int64(1), Value::Int64(200)],
            vec![Value::Int64(3), Value::Int64(400)],
        ]
    );

    // Scan extraction may use only part of the WHERE clause for an access
    // path; non-extractable conjuncts must remain in the joined residual.
    let rows = values(
        session
            .execute(
                "SELECT a.id, b.w FROM push_a a JOIN push_b b ON b.a_id = a.id WHERE b.w > 150 AND a.grp || '' = 'x' ORDER BY a.id, b.w",
                &[],
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        rows,
        vec![
            vec![Value::Int64(1), Value::Int64(200)],
            vec![Value::Int64(3), Value::Int64(400)],
        ]
    );
}

#[tokio::test]
async fn exclusive_and_contradictory_scan_bounds_return_exact_rows() {
    let mut session = ordered_fixture().await;
    assert_eq!(
        values(
            session
                .execute(
                    "SELECT id FROM sem WHERE id > 1 AND id < 3 ORDER BY id",
                    &[]
                )
                .await
                .unwrap()
        )
        .await,
        vec![vec![Value::Int64(2)]]
    );
    assert!(
        values(
            session
                .execute("SELECT id FROM sem WHERE id > 3 AND id < 3", &[])
                .await
                .unwrap()
        )
        .await
        .is_empty()
    );
    assert!(
        values(
            session
                .execute("SELECT id FROM sem WHERE id >= 3 AND id < 3", &[])
                .await
                .unwrap()
        )
        .await
        .is_empty()
    );
}
