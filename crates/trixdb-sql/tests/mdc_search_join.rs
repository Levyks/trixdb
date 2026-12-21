#![cfg(feature = "test-support")]

use trixdb_core::Value;
use trixdb_sql::{Engine, EngineExt as _, Outcome, SessionConfig};

#[test]
fn case_folded_search_drives_join_before_lookup() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    for sql in [
        "CREATE TABLE meters (id BIGINT PRIMARY KEY, asset VARCHAR(40))",
        "CREATE TABLE installations (id BIGINT PRIMARY KEY, meter_id BIGINT)",
        "CREATE UNIQUE INDEX installation_meter ON installations(meter_id)",
        "CREATE TABLE boxes (id BIGINT PRIMARY KEY)",
        "CREATE VIEW catalogue AS SELECT m.id, m.asset, i.id AS installation_id, b.id AS box_id FROM meters m JOIN installations i ON i.meter_id=m.id LEFT JOIN boxes b ON b.id=i.id",
    ] {
        session.execute(sql, &[]).unwrap();
    }
    let meter = session.prepare("INSERT INTO meters VALUES (?, ?)").unwrap();
    let install = session
        .prepare("INSERT INTO installations VALUES (?, ?)")
        .unwrap();
    let meters: Vec<_> = (1..=500)
        .map(|id| {
            vec![
                Value::Int64(id),
                Value::Varchar(if id == 17 {
                    "Needle".into()
                } else {
                    format!("meter{id}")
                }),
            ]
        })
        .collect();
    let installs: Vec<_> = (1..=500)
        .map(|id| vec![Value::Int64(id), Value::Int64(id)])
        .collect();
    session.execute_many(&meter, &meters).unwrap();
    session.execute_many(&install, &installs).unwrap();
    session.commit().unwrap();
    session.reset_plan_stats();
    let Outcome::Rows(cursor) = session
        .execute(
            "SELECT id, installation_id, box_id FROM catalogue WHERE LOWER(asset) LIKE '%needle%'",
            &[],
        )
        .unwrap()
        .outcome
    else {
        panic!("expected rows")
    };
    let rows = cursor.into_rows().unwrap();
    assert_eq!(
        rows[0].values,
        vec![Value::Int64(17), Value::Int64(17), Value::Null]
    );
    assert_eq!(rows.len(), 1);
    let stats = session.plan_stats();
    assert!(stats.join_lookup_scans < 20, "{stats:?}");
}
