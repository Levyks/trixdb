//! Release E3 finding E regression tests: JOIN USING/NATURAL semantics.
//! The common key must surface as one output column carrying the correct
//! value for matched and unmatched rows of every outer join type, with
//! unqualified resolution and correct star expansion.

use crate::support;

use support::{Backend, Fixture, rows};
use trixdb_core::Value;
use trixdb_sql::SessionConfig;

async fn fixture_tables() -> Fixture {
    let fixture = Fixture::new(Backend::Memory).await;
    let mut s = fixture.engine.session(SessionConfig::oracle());
    s.execute(
        "CREATE TABLE a(id INTEGER PRIMARY KEY, av VARCHAR(10))",
        &[],
    )
    .await
    .unwrap();
    s.execute(
        "CREATE TABLE b(id INTEGER PRIMARY KEY, bv VARCHAR(10))",
        &[],
    )
    .await
    .unwrap();
    // a has ids 1,2,3 â€” b has ids 2,3,4: every match direction exists.
    for (id, av) in [(1, "a1"), (2, "a2"), (3, "a3")] {
        s.execute(
            "INSERT INTO a VALUES(:1, :2)",
            &[Value::Int64(id), Value::Varchar(av.into())],
        )
        .await
        .unwrap();
    }
    for (id, bv) in [(2, "b2"), (3, "b3"), (4, "b4")] {
        s.execute(
            "INSERT INTO b VALUES(:1, :2)",
            &[Value::Int64(id), Value::Varchar(bv.into())],
        )
        .await
        .unwrap();
    }
    s.execute("COMMIT", &[]).await.unwrap();
    fixture
}

fn ints(rows: &[Vec<Value>], column: usize) -> Vec<Value> {
    rows.iter().map(|row| row[column].clone()).collect()
}

#[tokio::test]
async fn left_join_using_unqualified_resolves_and_carries_left_key() {
    let fixture = fixture_tables().await;
    let mut s = fixture.engine.session(SessionConfig::oracle());
    // Unqualified id must resolve â€” not fail as ambiguous.
    let result = rows(
        s.execute(
            "SELECT id, av, bv FROM a LEFT JOIN b USING(id) ORDER BY id",
            &[],
        )
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(result.len(), 3);
    assert_eq!(
        ints(&result, 0),
        vec![Value::Int64(1), Value::Int64(2), Value::Int64(3)],
        "left join common key is the left value"
    );
    assert_eq!(
        result[0][2],
        Value::Null,
        "unmatched right columns are null"
    );
    assert_eq!(result[1][2], Value::Varchar("b2".into()));
}

#[tokio::test]
async fn full_join_using_coalesces_right_only_keys() {
    let fixture = fixture_tables().await;
    let mut s = fixture.engine.session(SessionConfig::oracle());
    // The reproduced failure: right-only id 4 must appear in the first
    // (common) column, and the output width is three columns, not four.
    let result = rows(
        s.execute(
            "SELECT id, av, bv FROM a FULL OUTER JOIN b USING(id) ORDER BY id",
            &[],
        )
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(result.len(), 4, "one row per distinct key");
    assert!(
        result.iter().all(|row| row.len() == 3),
        "common key appears once: rows must be 3 wide, got {result:?}"
    );
    assert_eq!(
        ints(&result, 0),
        vec![
            Value::Int64(1),
            Value::Int64(2),
            Value::Int64(3),
            Value::Int64(4),
        ],
        "right-only key coalesces into the common column"
    );
    assert_eq!(
        result[3][1],
        Value::Null,
        "right-only row has null left columns"
    );
    assert_eq!(result[3][2], Value::Varchar("b4".into()));
}

#[tokio::test]
async fn right_join_using_carries_right_key_in_common_column() {
    let fixture = fixture_tables().await;
    let mut s = fixture.engine.session(SessionConfig::oracle());
    let result = rows(
        s.execute(
            "SELECT id, av, bv FROM a RIGHT JOIN b USING(id) ORDER BY id",
            &[],
        )
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(result.len(), 3);
    assert_eq!(
        ints(&result, 0),
        vec![Value::Int64(2), Value::Int64(3), Value::Int64(4)],
        "right join common key is the right value"
    );
    assert_eq!(
        result[2][1],
        Value::Null,
        "right-only row has null left columns"
    );
}

#[tokio::test]
async fn star_expansion_shows_common_key_once() {
    let fixture = fixture_tables().await;
    let mut s = fixture.engine.session(SessionConfig::oracle());
    let result = rows(
        s.execute(
            "SELECT * FROM a FULL OUTER JOIN b USING(id) ORDER BY 1",
            &[],
        )
        .await
        .unwrap(),
    )
    .await;
    assert!(
        result.iter().all(|row| row.len() == 3),
        "star expansion: id, av, bv â€” exactly three columns, got {result:?}"
    );
    assert_eq!(
        ints(&result, 0),
        vec![
            Value::Int64(1),
            Value::Int64(2),
            Value::Int64(3),
            Value::Int64(4),
        ]
    );
}

#[tokio::test]
async fn qualified_references_still_reach_physical_copies() {
    let fixture = fixture_tables().await;
    let mut s = fixture.engine.session(SessionConfig::oracle());
    let result = rows(
        s.execute(
            "SELECT a.id, b.id FROM a FULL OUTER JOIN b USING(id) ORDER BY 1",
            &[],
        )
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(result.len(), 4);
    // Right-only row: a.id is NULL, b.id carries 4.
    assert_eq!(result[3][0], Value::Null);
    assert_eq!(result[3][1], Value::Int64(4));
}

#[tokio::test]
async fn explicit_on_equivalence_for_inner_join() {
    let fixture = fixture_tables().await;
    let mut s = fixture.engine.session(SessionConfig::oracle());
    let using = rows(
        s.execute("SELECT id, av, bv FROM a JOIN b USING(id) ORDER BY id", &[])
            .await
            .unwrap(),
    )
    .await;
    let explicit = rows(
        s.execute(
            "SELECT a.id, av, bv FROM a JOIN b ON a.id = b.id ORDER BY a.id",
            &[],
        )
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(
        using, explicit,
        "USING and equivalent ON must agree for inner joins"
    );
}

#[tokio::test]
async fn multi_key_using_coalesces_each_key() {
    let fixture = Fixture::new(Backend::Memory).await;
    let mut s = fixture.engine.session(SessionConfig::oracle());
    s.execute("CREATE TABLE x(k1 INTEGER, k2 INTEGER, xv INTEGER)", &[])
        .await
        .unwrap();
    s.execute("CREATE TABLE y(k1 INTEGER, k2 INTEGER, yv INTEGER)", &[])
        .await
        .unwrap();
    s.execute("INSERT INTO x VALUES(1, 1, 10)", &[])
        .await
        .unwrap();
    s.execute("INSERT INTO y VALUES(1, 1, 20)", &[])
        .await
        .unwrap();
    s.execute("INSERT INTO y VALUES(2, 2, 40)", &[])
        .await
        .unwrap();
    s.execute("COMMIT", &[]).await.unwrap();
    let result = rows(
        s.execute(
            "SELECT k1, k2, xv, yv FROM x FULL OUTER JOIN y USING(k1, k2) ORDER BY k1",
            &[],
        )
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(result.len(), 2);
    assert!(
        result.iter().all(|row| row.len() == 4),
        "both keys appear once"
    );
    assert_eq!(result[1][0], Value::Int64(2), "right-only k1 coalesces");
    assert_eq!(result[1][1], Value::Int64(2), "right-only k2 coalesces");
}
