//! MySQL automatic time partitions share the durable interval runtime.

use trixdb_core::Value;
use trixdb_sql::{Engine, EngineExt as _, EngineOptions, Outcome, Session, SessionConfig};

fn options() -> EngineOptions {
    EngineOptions {
        retention_janitor_interval: None,
        ..EngineOptions::default()
    }
}

fn run(session: &mut Session, sql: &str) {
    session.execute(sql, &[]).unwrap();
}

fn count(session: &mut Session, sql: &str) -> i64 {
    let Outcome::Rows(rows) = session.execute(sql, &[]).unwrap().outcome else {
        panic!("expected rows");
    };
    match rows.into_rows().unwrap()[0].values[0] {
        Value::Int64(n) => n,
        ref value => panic!("unexpected count {value:?}"),
    }
}

const CREATE: &str = "CREATE TABLE readings (id BIGINT NOT NULL, ts DATETIME NOT NULL, tag VARCHAR(32), PRIMARY KEY(id, ts), UNIQUE(tag, ts)) PARTITION BY RANGE COLUMNS (ts) INTERVAL 1 MONTH RETENTION 1 MONTH";
const MARCH_2025: i64 = 1_740_787_200_000_000;

#[test]
fn mysql_auto_partition_retirement_releases_only_expired_guards() {
    let engine = Engine::in_memory_with_options(options()).unwrap();
    let mut s = engine.session(SessionConfig::mysql());
    run(&mut s, CREATE);
    run(
        &mut s,
        "INSERT INTO readings VALUES (1, '2020-01-15 00:00:00', 'expired')",
    );
    run(
        &mut s,
        "INSERT INTO readings VALUES (2, '2025-03-15 00:00:00', 'retained')",
    );
    s.commit().unwrap();
    assert_eq!(engine.run_retention_at(MARCH_2025).unwrap(), 1);
    assert_eq!(count(&mut s, "SELECT COUNT(*) FROM readings"), 1);
    // Expired guards are logically free even before physical sweeping.
    run(
        &mut s,
        "INSERT INTO readings VALUES (1, '2025-04-15 00:00:00', 'expired')",
    );
    s.commit().unwrap();
    assert!(
        s.execute(
            "INSERT INTO readings VALUES (2, '2025-03-15 00:00:00', 'other')",
            &[]
        )
        .is_err()
    );
    s.rollback().unwrap();
    assert!(
        s.execute(
            "INSERT INTO readings VALUES (3, '2025-03-15 00:00:00', 'retained')",
            &[]
        )
        .is_err()
    );
    s.rollback().unwrap();
    engine.sweep_guards_now().unwrap();
    assert!(
        s.execute(
            "INSERT INTO readings VALUES (1, '2025-04-15 00:00:00', 'other')",
            &[]
        )
        .is_err()
    );
    s.rollback().unwrap();
    assert_eq!(count(&mut s, "SELECT COUNT(*) FROM readings"), 2);
}

#[test]
fn mysql_auto_partition_prepared_reuse_and_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    {
        let engine = Engine::open_with_options(&path, options()).unwrap();
        let mut s = engine.session(SessionConfig::mysql());
        run(&mut s, CREATE);
        let insert = s.prepare("INSERT INTO readings VALUES (?, ?, ?)").unwrap();
        for (id, ts, tag) in [
            (1, 1_578_873_600_000_000, "old"),
            (2, MARCH_2025, "new"),
            (3, 1_581_811_200_000_000, "gap"),
        ] {
            s.execute_prepared(
                &insert,
                &[
                    Value::Int64(id),
                    Value::Timestamp(ts),
                    Value::Varchar(tag.into()),
                ],
            )
            .unwrap();
        }
        s.commit().unwrap();
        assert_eq!(count(&mut s, "SELECT COUNT(*) FROM readings"), 3);
        assert_eq!(engine.run_retention_at(MARCH_2025).unwrap(), 2);
        s.rollback().unwrap();
    }
    {
        let engine = Engine::open_with_options(&path, options()).unwrap();
        let mut s = engine.session(SessionConfig::mysql());
        assert_eq!(count(&mut s, "SELECT COUNT(*) FROM readings"), 1);
        run(
            &mut s,
            "INSERT INTO readings VALUES (1, '2025-05-01 00:00:00', 'old')",
        );
        s.commit().unwrap();
        engine.sweep_guards_now().unwrap();
        assert!(
            s.execute(
                "INSERT INTO readings VALUES (2, '2025-03-01 00:00:00', 'x')",
                &[]
            )
            .is_err()
        );
        s.rollback().unwrap();
        assert_eq!(count(&mut s, "SELECT COUNT(*) FROM readings"), 2);
    }
}

#[test]
fn mysql_auto_partition_validation_and_ddl_round_trip() {
    let engine = Engine::in_memory_with_options(options()).unwrap();
    let mut s = engine.session(SessionConfig::mysql());
    for ddl in [
        "CREATE TABLE bad (ts DATE NOT NULL) PARTITION BY RANGE COLUMNS(ts) INTERVAL 1 HOUR",
        "CREATE TABLE bad (ts VARCHAR(10) NOT NULL) PARTITION BY RANGE COLUMNS(ts) INTERVAL 1 DAY",
        "CREATE TABLE bad (ts DATETIME NOT NULL) PARTITION BY RANGE COLUMNS(ts) INTERVAL 0 MONTH",
        "CREATE TABLE bad (ts DATETIME NOT NULL) PARTITION BY RANGE COLUMNS(ts) INTERVAL 1 MONTH RETENTION 0 DAY",
    ] {
        assert!(s.execute(ddl, &[]).is_err(), "{ddl}");
        s.rollback().unwrap();
    }
    run(&mut s, CREATE);
    run(
        &mut s,
        "INSERT INTO readings VALUES (1, '2020-01-15 00:00:00', NULL)",
    );
    s.commit().unwrap();
    let Outcome::Rows(rows) = s
        .execute("SHOW CREATE TABLE readings", &[])
        .unwrap()
        .outcome
    else {
        panic!("expected rows");
    };
    let values = rows.into_rows().unwrap();
    let Value::Varchar(ddl) = &values[0].values[1] else {
        panic!("expected DDL")
    };
    assert!(ddl.contains("INTERVAL 1 MONTH RETENTION 1 MONTH"), "{ddl}");
    let copy = ddl.replace("`readings`", "`readings_copy`");
    run(&mut s, &copy);
    run(
        &mut s,
        "INSERT INTO readings_copy VALUES (2, '2021-01-01 00:00:00', 'v')",
    );
    s.commit().unwrap();
    assert_eq!(count(&mut s, "SELECT COUNT(*) FROM readings_copy"), 1);
    assert_eq!(
        count(
            &mut s,
            "SELECT COUNT(*) FROM information_schema.partitions WHERE table_name = 'readings'"
        ),
        1
    );
}

#[test]
fn mysql_auto_partition_date_timestamp_and_late_rows() {
    let engine = Engine::in_memory_with_options(options()).unwrap();
    let mut s = engine.session(SessionConfig::mysql());
    run(
        &mut s,
        "CREATE TABLE dates (id BIGINT NOT NULL, ts DATE NOT NULL, PRIMARY KEY(id, ts)) PARTITION BY RANGE COLUMNS(ts) INTERVAL 1 DAY",
    );
    run(
        &mut s,
        "CREATE TABLE stamps (id BIGINT NOT NULL, ts TIMESTAMP NOT NULL, PRIMARY KEY(id, ts)) PARTITION BY RANGE COLUMNS(ts) INTERVAL 1 DAY RETENTION 1 DAY",
    );
    run(&mut s, "INSERT INTO dates VALUES (1, '2025-03-01')");
    run(
        &mut s,
        "INSERT INTO stamps VALUES (1, '2020-01-01 12:00:00')",
    );
    s.commit().unwrap();
    assert_eq!(engine.run_retention_at(MARCH_2025).unwrap(), 1);
    assert_eq!(count(&mut s, "SELECT COUNT(*) FROM dates"), 1);
    assert_eq!(count(&mut s, "SELECT COUNT(*) FROM stamps"), 0);
    // Late arrivals recreate the retired bucket until a subsequent pass.
    run(
        &mut s,
        "INSERT INTO stamps VALUES (1, '2020-01-01 12:00:00')",
    );
    s.commit().unwrap();
    assert_eq!(count(&mut s, "SELECT COUNT(*) FROM stamps"), 1);
    assert_eq!(engine.run_retention_at(MARCH_2025).unwrap(), 1);
    assert_eq!(count(&mut s, "SELECT COUNT(*) FROM stamps"), 0);
}

#[test]
fn mysql_auto_partition_concurrent_bucket_creation() {
    let engine = Engine::in_memory_with_options(options()).unwrap();
    {
        let mut s = engine.session(SessionConfig::mysql());
        run(&mut s, CREATE);
    }
    let start = std::sync::Arc::new(std::sync::Barrier::new(4));
    let threads: Vec<_> = (0..4)
        .map(|id| {
            let engine = engine.clone();
            let start = start.clone();
            std::thread::spawn(move || {
                let mut s = engine.session(SessionConfig::mysql());
                start.wait();
                s.execute(
                    "INSERT INTO readings VALUES (?, '2025-03-15 00:00:00', ?)",
                    &[Value::Int64(id), Value::Varchar(format!("tag{id}"))],
                )
                .unwrap();
                s.commit().unwrap();
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    let mut s = engine.session(SessionConfig::mysql());
    assert_eq!(count(&mut s, "SELECT COUNT(*) FROM readings"), 4);
    assert_eq!(
        count(
            &mut s,
            "SELECT COUNT(*) FROM information_schema.partitions WHERE table_name = 'readings'"
        ),
        1
    );
}
