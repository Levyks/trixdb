#![cfg(feature = "test-support")]

use trixdb_core::Value;
use trixdb_sql::{Engine, EngineExt as _, Outcome, Session, SessionConfig};

fn rows(s: &mut Session, sql: &str, binds: &[Value]) -> Vec<Vec<Value>> {
    let Outcome::Rows(cursor) = s.execute(sql, binds).unwrap().outcome else {
        panic!("expected rows: {sql}");
    };
    cursor
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|row| row.values)
        .collect()
}

#[test]
fn oracle_date_view_uses_composite_key_without_changing_cast_semantics() {
    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    mysql.execute("CREATE TABLE readings (data_id VARCHAR(32) NOT NULL, tv DATETIME NOT NULL, v BIGINT, PRIMARY KEY (data_id, tv)) PARTITION BY RANGE COLUMNS(tv) INTERVAL 1 MONTH", &[]).unwrap();
    let insert = mysql
        .prepare("INSERT INTO readings VALUES (?, ?, ?)")
        .unwrap();
    const START: i64 = 1_735_689_600_000_000;
    for id in 0..8 {
        for second in 0..120 {
            mysql
                .execute_prepared(
                    &insert,
                    &[
                        Value::Varchar(format!("meter{id}")),
                        Value::Timestamp(START + second * 1_000_000),
                        Value::Int64(second),
                    ],
                )
                .unwrap();
        }
    }
    mysql.commit().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    oracle
        .execute(
            "CREATE VIEW readings_date AS SELECT data_id, CAST(tv AS DATE) AS tv, v FROM readings",
            &[],
        )
        .unwrap();
    oracle.commit().unwrap();
    let query = oracle.prepare("SELECT tv, v FROM readings_date WHERE data_id = :1 AND tv BETWEEN :2 AND :3 ORDER BY tv").unwrap();
    oracle.reset_plan_stats();
    let Outcome::Rows(cursor) = oracle
        .execute_prepared(
            &query,
            &[
                Value::Varchar("meter3".into()),
                Value::Timestamp(START + 20_000_000),
                Value::Timestamp(START + 30_000_000),
            ],
        )
        .unwrap()
        .outcome
    else {
        panic!("expected rows")
    };
    let result: Vec<_> = cursor
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|row| row.values)
        .collect();
    let expected: Vec<_> = (20..=30)
        .map(|s| vec![Value::Timestamp(START + s * 1_000_000), Value::Int64(s)])
        .collect();
    assert_eq!(result, expected);
    let stats = oracle.plan_stats();
    assert_eq!(stats.full_scans, 0, "{stats:?}");
    assert!(stats.index_scans > 0, "{stats:?}");
    assert!(
        stats.projected_row_decodes + stats.full_row_decodes < 50,
        "{stats:?}"
    );

    let bounds = [
        Value::Timestamp(START + 20_000_000),
        Value::Timestamp(START + 30_000_000),
    ];
    let by_ids = oracle.prepare("SELECT data_id, tv, v FROM readings_date WHERE data_id IN (:1, :2) AND tv BETWEEN :3 AND :4 ORDER BY data_id, tv").unwrap();
    oracle.reset_plan_stats();
    let Outcome::Rows(cursor) = oracle
        .execute_prepared(
            &by_ids,
            &[
                Value::Varchar("meter1".into()),
                Value::Varchar("meter3".into()),
                bounds[0].clone(),
                bounds[1].clone(),
            ],
        )
        .unwrap()
        .outcome
    else {
        panic!("expected rows")
    };
    let result: Vec<_> = cursor
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|row| row.values)
        .collect();
    assert_eq!(result.len(), 22);
    let stats = oracle.plan_stats();
    assert_eq!(stats.full_scans, 0, "{stats:?}");
    assert!(
        stats.index_scans > 0 && stats.projected_row_decodes + stats.full_row_decodes < 70,
        "{stats:?}"
    );

    mysql
        .execute("CREATE INDEX readings_by_tv ON readings(tv)", &[])
        .unwrap();
    let expected = rows(
        &mut mysql,
        "SELECT data_id, tv, v FROM readings WHERE tv BETWEEN ? AND ? ORDER BY data_id, tv",
        &bounds,
    );
    oracle.reset_plan_stats();
    let actual = rows(
        &mut oracle,
        "SELECT data_id, tv, v FROM readings_date WHERE tv BETWEEN :1 AND :2 ORDER BY data_id, tv",
        &bounds,
    );
    assert_eq!(actual, expected);
    assert_eq!(actual.len(), 88);
    let stats = oracle.plan_stats();
    assert_eq!(stats.full_scans, 0, "{stats:?}");
    assert!(
        stats.index_scans > 0 && stats.projected_row_decodes + stats.full_row_decodes < 140,
        "{stats:?}"
    );

    // Compare fractional bounds against the expression-evaluated form, which
    // cannot be pushed through the cast as a direct scan predicate.
    let fractional = [
        Value::Varchar("meter3".into()),
        Value::Timestamp(START + 20_500_000),
        Value::Timestamp(START + 30_500_000),
    ];
    let reference = rows(
        &mut oracle,
        "SELECT CAST(tv AS DATE) AS tv, v FROM readings WHERE data_id = :1 AND CAST(tv AS DATE) BETWEEN :2 AND :3 ORDER BY tv",
        &fractional,
    );
    let actual = rows(
        &mut oracle,
        "SELECT tv, v FROM readings_date WHERE data_id = :1 AND tv BETWEEN :2 AND :3 ORDER BY tv",
        &fractional,
    );
    assert_eq!(actual, reference);

    // A fractional source cannot be treated as an identity cast.
    mysql
        .execute(
            "CREATE TABLE precise (id INT, tv DATETIME(6), PRIMARY KEY(id, tv))",
            &[],
        )
        .unwrap();
    mysql.execute("INSERT INTO precise VALUES (1, '2025-01-01 00:00:00.000100'), (1, '2025-01-01 00:00:00.900000'), (1, '2025-01-01 00:00:01.000000')", &[]).unwrap();
    mysql.commit().unwrap();
    oracle
        .execute(
            "CREATE VIEW precise_date AS SELECT id, CAST(tv AS DATE) AS tv FROM precise",
            &[],
        )
        .unwrap();
    oracle.commit().unwrap();
    let result = rows(
        &mut oracle,
        "SELECT tv FROM precise_date WHERE id = 1 AND tv = :1",
        &[Value::Timestamp(START)],
    );
    assert_eq!(
        result,
        vec![vec![Value::Timestamp(START)], vec![Value::Timestamp(START)]]
    );
}

#[test]
fn explicit_rownum_keeps_its_original_input_order() {
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    oracle
        .execute("CREATE TABLE numbered (id NUMBER PRIMARY KEY)", &[])
        .unwrap();
    oracle
        .execute("INSERT INTO numbered VALUES (1)", &[])
        .unwrap();
    oracle
        .execute("INSERT INTO numbered VALUES (2)", &[])
        .unwrap();
    oracle
        .execute("INSERT INTO numbered VALUES (3)", &[])
        .unwrap();
    oracle
        .execute(
            "CREATE VIEW numbered_view AS SELECT id, ROWNUM AS rn FROM numbered",
            &[],
        )
        .unwrap();
    assert_eq!(
        rows(
            &mut oracle,
            "SELECT id, rn FROM numbered_view WHERE id = 3",
            &[]
        ),
        vec![vec![Value::Int64(3), Value::Int64(3)]]
    );
    oracle
        .execute(
            "CREATE VIEW limited_numbered AS SELECT id FROM numbered WHERE ROWNUM <= 2",
            &[],
        )
        .unwrap();
    assert!(
        rows(
            &mut oracle,
            "SELECT id FROM limited_numbered WHERE id = 3",
            &[]
        )
        .is_empty()
    );
    assert_eq!(
        rows(
            &mut oracle,
            "SELECT id, rn FROM numbered_view WHERE id = 2 ORDER BY rn",
            &[]
        ),
        vec![vec![Value::Int64(2), Value::Int64(2)]]
    );
    assert_eq!(
        rows(
            &mut oracle,
            "SELECT id FROM numbered WHERE ROWNUM <= 2 ORDER BY id",
            &[]
        ),
        vec![vec![Value::Int64(1)], vec![Value::Int64(2)]]
    );
    assert_eq!(
        rows(
            &mut oracle,
            "SELECT id, \"ROWNUM\" FROM numbered ORDER BY id",
            &[]
        )
        .len(),
        3
    );
}
