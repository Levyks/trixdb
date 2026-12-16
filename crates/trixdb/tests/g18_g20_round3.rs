//! Round 3 verification (G18-G20):
//! - Fallible Database::builder() and TransactionGuard (commit + drop rollback)
//! - Bounded query_one / query_optional cardinality helpers
//! - G04 CatalogOnly default and loopback bind validation on MySQL listener

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb::{Database, TransactionGuard, Value, query_one, query_optional};

#[test]
fn embedded_builder_transaction_guard_and_cardinality_helpers() {
    let db = Database::builder().in_memory().unwrap();
    let mut s = db.session().unwrap();
    s.execute(
        "CREATE TABLE kv (k NUMBER PRIMARY KEY, v VARCHAR2(32))",
        &[],
    )
    .unwrap();

    // Commit via TransactionGuard
    {
        let mut tx = TransactionGuard::begin(&mut s).unwrap();
        tx.execute(
            "INSERT INTO kv VALUES (:1, :2)",
            &[Value::Int64(1), Value::Varchar("one".into())],
        )
        .unwrap();
        tx.commit().unwrap();
    }

    // Uncommitted TransactionGuard rolls back on drop
    {
        let mut tx = TransactionGuard::begin(&mut s).unwrap();
        tx.execute(
            "INSERT INTO kv VALUES (:1, :2)",
            &[Value::Int64(2), Value::Varchar("two".into())],
        )
        .unwrap();
        // dropped without commit
    }

    // query_one finds row 1
    let row = query_one(&mut s, "SELECT v FROM kv WHERE k = :1", &[Value::Int64(1)]).unwrap();
    assert_eq!(row.values, vec![Value::Varchar("one".into())]);

    // query_optional returns None for rolled-back row 2
    let missing =
        query_optional(&mut s, "SELECT v FROM kv WHERE k = :1", &[Value::Int64(2)]).unwrap();
    assert!(missing.is_none());

    // query_one fails on 0 rows
    assert!(query_one(&mut s, "SELECT v FROM kv WHERE k = :1", &[Value::Int64(99)]).is_err());
}



