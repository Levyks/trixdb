use trixdb_core::Value;
use trixdb_sql::EngineExt as _;
use trixdb_sql::{Engine, SessionConfig};

#[tokio::main]
async fn main() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute("CREATE TABLE ol (id NUMBER PRIMARY KEY, k NUMBER)", &[])
        .unwrap();
    session
        .execute("CREATE TABLE orr (id NUMBER PRIMARY KEY, v NUMBER)", &[])
        .unwrap();
    let l = session
        .prepare("INSERT INTO ol (id, k) VALUES (?, ?)")
        .unwrap();
    session
        .execute_many(
            &l,
            &(1..=10i64)
                .map(|i| vec![Value::Int64(i), Value::Int64(i * 3)])
                .collect::<Vec<_>>(),
        )
        .unwrap();
    let r = session
        .prepare("INSERT INTO orr (id, v) VALUES (?, ?)")
        .unwrap();
    session
        .execute_many(
            &r,
            &(1..=5000i64)
                .map(|i| vec![Value::Int64(i), Value::Int64(i)])
                .collect::<Vec<_>>(),
        )
        .unwrap();
    session.commit().unwrap();

    for sql in [
        "SELECT COUNT(*) FROM ol LEFT JOIN orr ON orr.id = ol.k",
        "SELECT COUNT(*) FROM ol JOIN orr ON orr.id = ol.k",
    ] {
        let before = session.plan_stats();
        let mut cursor = session.query(sql, &[]).unwrap();
        while cursor.next_row().unwrap().is_some() {}
        let after = session.plan_stats();
        eprintln!("{sql}");
        eprintln!(
            "  join_lookup: +{} point: +{} full: +{} index: +{} covering: +{}",
            after.join_lookup_scans - before.join_lookup_scans,
            after.point_scans - before.point_scans,
            after.full_scans - before.full_scans,
            after.index_scans - before.index_scans,
            after.covering_index_scans - before.covering_index_scans
        );
    }
}
