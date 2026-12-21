#![cfg(feature = "test-support")]

use trixdb_core::Value;
use trixdb_sql::{Engine, EngineExt as _, Outcome, SessionConfig};

#[test]
fn day_count_prunes_months_and_can_cover_a_time_index() {
    let engine = Engine::in_memory().unwrap();
    let mut setup = engine.session(SessionConfig::mysql());
    setup.execute("CREATE TABLE readings (data_id VARCHAR(32), tv DATETIME NOT NULL, payload VARCHAR(100), PRIMARY KEY(data_id,tv)) PARTITION BY RANGE COLUMNS(tv) INTERVAL 1 MONTH", &[]).unwrap();
    // 2025-01-01, with rows in January, February and March.
    const START: i64 = 1_735_689_600_000_000;
    const DAY: i64 = 86_400_000_000;
    let insert = setup
        .prepare("INSERT INTO readings VALUES (?,?,?)")
        .unwrap();
    let batch: Vec<_> = (0..90i64)
        .flat_map(|day| {
            (0..12i64).map(move |id| {
                vec![
                    Value::Varchar(format!("meter{id}")),
                    Value::Timestamp(START + day * DAY),
                    Value::Varchar("payload".into()),
                ]
            })
        })
        .collect();
    setup.execute_many(&insert, &batch).unwrap();
    setup.commit().unwrap();
    let mut session = engine.session(SessionConfig::oracle());

    let binds = [
        Value::Timestamp(START + 40 * DAY),
        Value::Timestamp(START + 41 * DAY),
    ];
    let run = |session: &mut trixdb_sql::Session| {
        let Outcome::Rows(cursor) = session
            .execute(
                "SELECT COUNT(*) FROM readings WHERE tv >= :1 AND tv < :2",
                &binds,
            )
            .unwrap()
            .outcome
        else {
            panic!("expected rows")
        };
        let rows = cursor.into_rows().unwrap();
        assert_eq!(rows[0].values, vec![Value::Int64(12)]);
    };
    session.reset_plan_stats();
    run(&mut session);
    let before = session.plan_stats();
    assert!(before.partitions_pruned >= 2, "{before:?}");
    // The suffix walk must honor both open and closed endpoints.
    for (predicate, expected) in [
        ("tv > :1 AND tv < :2", 0),
        ("tv >= :1 AND tv <= :2", 24),
        ("tv > :1 AND tv <= :2", 12),
        ("tv >= :1 AND tv < :2", 12),
    ] {
        let sql = format!("SELECT COUNT(*) FROM readings WHERE {predicate}");
        let Outcome::Rows(cursor) = session.execute(&sql, &binds).unwrap().outcome else {
            panic!("expected rows")
        };
        assert_eq!(
            cursor.into_rows().unwrap()[0].values,
            vec![Value::Int64(expected)],
            "{predicate}"
        );
    }
    session
        .execute("CREATE INDEX readings_tv ON readings(tv)", &[])
        .unwrap();
    setup.commit().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session.reset_plan_stats();
    run(&mut session);
    let after = session.plan_stats();
    assert!(after.partitions_pruned >= 2, "{after:?}");
    assert!(after.covering_index_scans > 0, "{after:?}");
}
