//! K1.2 table-id exhaustion tests: the id space is constrained to
//! `1..=0x0fff_ffff` so table-prefixed guard keys in partition zero can never
//! collide with the metadata keyspace (0x10..=0x1a). Allocation must reject
//! exhaustion explicitly and never wrap the counter.

use trixdb_sql::{Engine, SessionConfig};

/// Mirror of the storage-private counter key layout: `[0x15]["TABLE_ID"]`
/// big-endian u64 last-allocated value. Kept in sync with catalog.rs
/// `counter_key` â€” the test seeds allocation state directly because reaching
/// the boundary through SQL alone would allocate 268 million tables.
fn table_id_counter_key() -> Vec<u8> {
    let mut key = vec![0x15u8];
    key.extend_from_slice(b"TABLE_ID");
    key
}

async fn seed_table_id_counter(engine: &Engine, last_allocated: u64) {
    let mut txn = engine.storage().begin().unwrap();
    txn.put(
        0,
        table_id_counter_key(),
        last_allocated.to_be_bytes().to_vec(),
    );
    txn.commit().await.unwrap();
}

#[tokio::test]
async fn last_table_id_allocates_and_the_next_one_fails() {
    let engine = Engine::in_memory().unwrap();
    // Next allocation returns exactly MAX_TABLE_ID (0x0fff_ffff).
    seed_table_id_counter(&engine, 0x0fff_fffe).await;
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE last_allowed(id INTEGER)", &[])
        .await
        .expect("the final id in the space must still allocate");
    session.commit().await.unwrap();

    // The counter is now exactly at the boundary; the following allocation
    // would exceed it and must fail explicitly â€” never wrap, never collide
    // with metadata keys.
    let error = session
        .execute("CREATE TABLE one_too_many(id INTEGER)", &[])
        .await
        .expect_err("allocation past the id space must fail");
    assert!(
        error.to_string().contains("table id space exhausted"),
        "expected exhaustion error, got: {error}"
    );
    // The failed DDL must leave no object behind: the original table is
    // still usable and a fresh table lookup for the rejected name fails.
    session
        .execute("INSERT INTO last_allowed VALUES (1)", &[])
        .await
        .expect("first table must remain usable after failed DDL");
    assert!(
        session
            .execute("INSERT INTO one_too_many VALUES (1)", &[])
            .await
            .is_err(),
        "rejected table must not exist"
    );
}

#[tokio::test]
async fn counter_never_wraps_at_u64_extreme() {
    let engine = Engine::in_memory().unwrap();
    // Even if corruption pushed the counter near u64::MAX, allocation must
    // error rather than wrap to small ids that would reuse live keyspace.
    seed_table_id_counter(&engine, u64::MAX - 1).await;
    let mut session = engine.session(SessionConfig::oracle());
    let error = session
        .execute("CREATE TABLE never_wraps(id INTEGER)", &[])
        .await
        .expect_err("counter near u64::MAX must error, not wrap");
    let text = error.to_string();
    assert!(
        text.contains("exhausted") || text.contains("overflow"),
        "expected exhaustion/overflow error, got: {text}"
    );
}
