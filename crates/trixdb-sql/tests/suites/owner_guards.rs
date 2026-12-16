//! K3.3 owner-bearing guard tests: guard values carry the owning row's
//! identity, corruption fails closed, and validation distinguishes live
//! owners from reclaimable retired-owner debt.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb_sql::keyutil::{decode_guard_owner, encode_guard_owner, unique_index_guard_key};
use trixdb_sql::{Engine, SessionConfig};

#[test]
fn guard_owner_roundtrip_and_bounds() {
    let value = encode_guard_owner(7, 0, &[0x01, 0x02, 0x03]);
    let (partition, generation, suffix) = decode_guard_owner(&value).unwrap();
    assert_eq!(partition, 7);
    assert_eq!(generation, 0);
    assert_eq!(suffix, &[0x01, 0x02, 0x03]);

    // Empty payload, truncated headers, bad versions all fail closed.
    assert!(decode_guard_owner(&[]).is_err());
    assert!(decode_guard_owner(&[1]).is_err());
    assert!(decode_guard_owner(&value[..16]).is_err());
    // Header without any PK suffix is malformed.
    assert!(decode_guard_owner(&value[..17]).is_err());
    let mut bad_version = value.clone();
    bad_version[0] = 99;
    assert!(decode_guard_owner(&bad_version).is_err());
}

#[test]
fn malformed_guard_owner_fails_closed() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE og(id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .unwrap();
    session
        .execute("CREATE UNIQUE INDEX og_v ON og(v)", &[])
        .unwrap();
    session
        .execute("INSERT INTO og VALUES (1, 100)", &[])
        .unwrap();
    session.commit().unwrap();

    // Corrupt the guard for value 100 with garbage owner bytes, written
    // through a direct metadata transaction exactly as corruption would sit.
    let table = engine
        .catalog()
        .table("DEFAULT", "OG")
        .expect("table exists");
    let index = table
        .physical_indexes()
        .find(|index| index.unique)
        .expect("unique index exists");
    let guard_key = unique_index_guard_key(
        table.id,
        index.id,
        // Oracle INTEGER is NUMBER(38,0): keys use the decimal form.
        &[trixdb_core::Value::Decimal(100.into())],
    );
    {
        let mut txn = engine.storage().begin().unwrap();
        txn.put(0, guard_key, vec![0xde, 0xad]);
        txn.commit().unwrap();
    }

    // Inserting the same unique value must not get a clean UniqueViolation Ã¢â‚¬â€
    // the malformed owner is corruption and fails closed as a storage error.
    let result = session.execute("INSERT INTO og VALUES (2, 100)", &[]);
    let error = result.expect_err("corrupt owner must error");
    assert!(
        error.to_string().contains("malformed guard owner"),
        "expected fail-closed corruption error, got: {error}"
    );
}

#[test]
fn normal_unique_conflicts_still_report_cleanly() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE og2(id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .unwrap();
    session
        .execute("CREATE UNIQUE INDEX og2_v ON og2(v)", &[])
        .unwrap();
    session
        .execute("INSERT INTO og2 VALUES (1, 100)", &[])
        .unwrap();
    session.commit().unwrap();
    // A live owner produces the ordinary constraint error.
    let dup = session.execute("INSERT INTO og2 VALUES (2, 100)", &[]);
    assert!(dup.is_err(), "live owner must violate");
    assert!(
        dup.unwrap_err().to_string().contains("unique index"),
        "violation must name the constraint"
    );
}

#[test]
fn same_value_delete_and_reinsert_in_one_transaction() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE og3(id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .unwrap();
    session
        .execute("CREATE UNIQUE INDEX og3_v ON og3(v)", &[])
        .unwrap();
    session
        .execute("INSERT INTO og3 VALUES (1, 100)", &[])
        .unwrap();
    session.commit().unwrap();
    // Delete then reinsert the same unique value in one transaction: the
    // delete retires the guard, so the reinsert must not conflict.
    session
        .execute("DELETE FROM og3 WHERE id = 1", &[])
        .unwrap();
    session
        .execute("INSERT INTO og3 VALUES (2, 100)", &[])
        .expect("reinsert after delete in one txn must succeed");
    session.commit().unwrap();
}

#[test]
fn update_keeping_unique_value_does_not_self_conflict() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE og4(id INTEGER PRIMARY KEY, v INTEGER, w INTEGER)",
            &[],
        )
        .unwrap();
    session
        .execute("CREATE UNIQUE INDEX og4_v ON og4(v)", &[])
        .unwrap();
    session
        .execute("INSERT INTO og4 VALUES (1, 100, 5)", &[])
        .unwrap();
    session.commit().unwrap();
    // Updating an unrelated column keeps the unique value: the delete+insert
    // update path must not conflict with its own retired guard.
    session
        .execute("UPDATE og4 SET w = 6 WHERE id = 1", &[])
        .expect("update keeping the unique value must not self-conflict");
    session.commit().unwrap();
}


use trixdb_sql::EngineExt as _;
