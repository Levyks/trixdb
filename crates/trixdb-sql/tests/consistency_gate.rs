//! K3.5/K3.6 consistency-gate tests: the fixture is created once, then the
//! checker must report a perfectly consistent database at every lifecycle
//! gate — fresh, closed, reopened, reopened again — and must classify
//! injected corruption into the right divergence bucket.

#![cfg(feature = "test-support")]

use trixdb_sql::consistency::check_table_consistency;
use trixdb_sql::{Engine, SessionConfig};

fn check_now(engine: &Engine, schema: &str, table_name: &str) {
    let catalog = engine.catalog();
    let table = catalog.table(schema, table_name).expect("table exists");
    let partitions = catalog.partitions(table.id);
    let partitions = if partitions.is_empty() {
        vec![trixdb_core::PartitionMeta {
            id: 0,
            name: "P0".to_string(),
            low_bound: i64::MIN,
            high_bound: i64::MAX,
        }]
    } else {
        partitions
    };
    let txn = engine.storage().begin().expect("read txn");
    let report = check_table_consistency(&txn, &table, &partitions).expect("checker runs");
    assert!(
        report.is_consistent(),
        "consistency violations: {}",
        report.summary()
    );
}

async fn build_fixture(engine: &Engine) {
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE gate(id INTEGER PRIMARY KEY, v INTEGER, w NUMBER)",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("CREATE UNIQUE INDEX gate_v ON gate(v)", &[])
        .await
        .unwrap();
    session
        .execute("CREATE INDEX gate_w ON gate(w)", &[])
        .await
        .unwrap();
    for n in 1..=20 {
        session
            .execute(&format!("INSERT INTO gate VALUES ({n}, {n}0, {n}.5)"), &[])
            .await
            .unwrap();
    }
    // A deleted row leaves retired-owner debt and no residue after the
    // guard is retired.
    session
        .execute("INSERT INTO gate VALUES (99, 990, 99.5)", &[])
        .await
        .unwrap();
    session
        .execute("DELETE FROM gate WHERE id = 99", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    // Updates rewrite keys cleanly.
    session
        .execute("UPDATE gate SET v = 1000 WHERE id = 1", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
}

#[tokio::test]
async fn fixture_consistent_at_every_lifecycle_gate() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    {
        let engine = Engine::open(&path).unwrap();
        build_fixture(&engine).await;
        check_now(&engine, "DEFAULT", "GATE");
    }
    // Reopen twice: WAL replay and catalog reload must not introduce drift.
    for round in 0..2 {
        let engine = Engine::open(&path).unwrap();
        check_now(&engine, "DEFAULT", "GATE");
        if round == 0 {
            // Write more rows through the reopened engine and re-check.
            let mut session = engine.session(SessionConfig::oracle());
            session
                .execute("INSERT INTO gate VALUES (30, 300, 30.5)", &[])
                .await
                .unwrap();
            session.commit().await.unwrap();
            check_now(&engine, "DEFAULT", "GATE");
        }
    }
}

#[tokio::test]
async fn checker_classifies_injected_corruption() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let engine = Engine::open(&path).unwrap();
    build_fixture(&engine).await;

    let catalog = engine.catalog();
    let table = catalog.table("DEFAULT", "GATE").unwrap();
    let partitions = vec![trixdb_core::PartitionMeta {
        id: 0,
        name: "P0".to_string(),
        low_bound: i64::MIN,
        high_bound: i64::MAX,
    }];

    // Inject a stale secondary entry: a key shape no row justifies.
    let mut txn = engine.storage().begin().unwrap();
    let index = table
        .indexes
        .iter()
        .find(|index| index.name == "GATE_W")
        .expect("secondary index");
    let stale = trixdb_storage::key_codec::index_key(
        table.id,
        index.id,
        &[trixdb_core::Value::Decimal(rust_decimal::Decimal::from(
            7777,
        ))],
        &[false],
        &[trixdb_core::Value::Int64(7777)],
    );
    txn.put(0, stale, Vec::new());
    txn.commit().await.unwrap();

    let txn = engine.storage().begin().unwrap();
    let report = check_table_consistency(&txn, &table, &partitions).unwrap();
    assert!(
        !report.stale_secondaries.is_empty(),
        "stale secondary must be reported: {}",
        report.summary()
    );
    assert!(
        !report.dangling_secondaries.is_empty(),
        "a secondary without its row is also dangling: {}",
        report.summary()
    );
    assert!(
        report.stale_guards.is_empty() && report.missing_guards.is_empty(),
        "guard state must be untouched: {}",
        report.summary()
    );
}
