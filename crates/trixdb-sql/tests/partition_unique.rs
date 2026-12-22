//! Coverage and physical probe counts for partitioned unique indexes.

use trixdb_sql::{Engine, EngineExt as _, EngineOptions, Outcome, Session, SessionConfig};

fn run(session: &mut Session, sql: &str) {
    session.execute(sql, &[]).unwrap();
}

fn fails(session: &mut Session, sql: &str) {
    assert!(session.execute(sql, &[]).is_err(), "{sql}");
    session.rollback().unwrap();
}

fn fails_coverage(session: &mut Session, sql: &str) {
    let error = session.execute(sql, &[]).err().expect(sql);
    assert!(
        error
            .to_string()
            .contains("does not include partitioning column"),
        "{sql}: {error}"
    );
    session.rollback().unwrap();
}

fn engine() -> Engine {
    Engine::in_memory_with_options(EngineOptions {
        retention_janitor_interval: None,
        ..EngineOptions::default()
    })
    .unwrap()
}

#[test]
fn mysql_interval_keys_cover_all_partition_types_and_ddl_routes() {
    for ty in ["DATE", "DATETIME", "TIMESTAMP", "UUID"] {
        let engine = engine();
        let mut mysql = engine.session(SessionConfig::mysql());
        let clause = "PARTITION BY RANGE COLUMNS(ts) INTERVAL 1 DAY";
        fails_coverage(
            &mut mysql,
            &format!("CREATE TABLE bad (id INTEGER PRIMARY KEY, ts {ty} NOT NULL) {clause}"),
        );
        fails_coverage(
            &mut mysql,
            &format!("CREATE TABLE bad (id INTEGER UNIQUE, ts {ty} NOT NULL) {clause}"),
        );
        run(
            &mut mysql,
            &format!("CREATE TABLE t (id INTEGER NOT NULL, ts {ty} NOT NULL) {clause}"),
        );
        // The creation dialect owns the rule even when another frontend alters it.
        let mut oracle = engine.session(SessionConfig::oracle());
        fails_coverage(
            &mut oracle,
            "ALTER TABLE t ADD CONSTRAINT pk PRIMARY KEY(id)",
        );
        fails_coverage(&mut oracle, "ALTER TABLE t ADD CONSTRAINT uq UNIQUE(id)");
        fails_coverage(&mut oracle, "CREATE UNIQUE INDEX ux ON t(id)");
        fails_coverage(&mut mysql, "ALTER TABLE t ADD UNIQUE INDEX uq_bad(id)");
        run(
            &mut oracle,
            "ALTER TABLE t ADD CONSTRAINT pk PRIMARY KEY(id, ts)",
        );
        run(&mut mysql, "ALTER TABLE t ADD UNIQUE INDEX uq(id, ts)");
        run(&mut mysql, "CREATE UNIQUE INDEX ux ON t(ts, id)");
    }
}

#[test]
fn alter_unique_validates_existing_rows_atomically() {
    let engine = engine();
    let mut s = engine.session(SessionConfig::mysql());
    run(
        &mut s,
        "CREATE TABLE t (id INTEGER NOT NULL, ts DATETIME NOT NULL, tag INTEGER, PRIMARY KEY(id,ts)) PARTITION BY RANGE COLUMNS(ts) INTERVAL 1 DAY",
    );
    run(&mut s, "INSERT INTO t VALUES (1, '2025-03-01 00:00:00', 7)");
    run(&mut s, "INSERT INTO t VALUES (2, '2025-03-01 00:00:00', 7)");
    fails(&mut s, "ALTER TABLE t ADD UNIQUE INDEX uq(tag(2),ts)");
    fails(&mut s, "ALTER TABLE t ADD UNIQUE INDEX uq((tag+1),ts)");
    fails(
        &mut s,
        "ALTER TABLE t ADD CONSTRAINT uq_name UNIQUE INDEX other(tag,ts)",
    );
    fails(&mut s, "ALTER TABLE t ADD UNIQUE INDEX uq(tag,ts)");
    run(
        &mut s,
        "DELETE FROM t WHERE id=2 AND ts='2025-03-01 00:00:00'",
    );
    run(&mut s, "ALTER TABLE t ADD UNIQUE INDEX uq(tag,ts)");
    fails(&mut s, "INSERT INTO t VALUES (3, '2025-03-01 00:00:00', 7)");
    run(&mut s, "INSERT INTO t VALUES (3, '2025-03-02 00:00:00', 7)");
}

#[test]
fn interval_primary_key_remains_unique_after_delete_and_rollback() {
    let engine = engine();
    let mut s = engine.session(SessionConfig::mysql());
    run(
        &mut s,
        "CREATE TABLE t (id INTEGER NOT NULL, ts DATETIME NOT NULL, v INTEGER, PRIMARY KEY(id,ts)) PARTITION BY RANGE COLUMNS(ts) INTERVAL 1 DAY",
    );
    run(
        &mut s,
        "INSERT INTO t VALUES (1, '2025-03-01 00:00:00', 10)",
    );
    s.commit().unwrap();
    fails(
        &mut s,
        "INSERT INTO t VALUES (1, '2025-03-01 00:00:00', 20)",
    );
    run(
        &mut s,
        "DELETE FROM t WHERE id=1 AND ts='2025-03-01 00:00:00'",
    );
    run(
        &mut s,
        "INSERT INTO t VALUES (1, '2025-03-01 00:00:00', 30)",
    );
    s.rollback().unwrap();
    fails(
        &mut s,
        "INSERT INTO t VALUES (1, '2025-03-01 00:00:00', 40)",
    );
    run(
        &mut s,
        "INSERT INTO t VALUES (1, '2025-03-02 00:00:00', 50)",
    );
    s.commit().unwrap();
}

#[test]
fn interval_primary_key_survives_reopen_and_concurrent_creation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("interval.redb");
    {
        let engine = Engine::open(&path).unwrap();
        let mut s = engine.session(SessionConfig::mysql());
        run(
            &mut s,
            "CREATE TABLE t (id INTEGER NOT NULL, ts DATETIME NOT NULL, PRIMARY KEY(id,ts)) PARTITION BY RANGE COLUMNS(ts) INTERVAL 1 DAY",
        );
        s.commit().unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let workers: Vec<_> = (0..4)
            .map(|_| {
                let engine = engine.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    let mut s = engine.session(SessionConfig::mysql());
                    barrier.wait();
                    s.execute("INSERT INTO t VALUES (1, '2025-03-01 00:00:00')", &[])
                        .and_then(|_| s.commit())
                        .is_ok()
                })
            })
            .collect();
        assert_eq!(
            workers
                .into_iter()
                .map(|w| w.join().unwrap())
                .filter(|won| *won)
                .count(),
            1
        );
    }
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session(SessionConfig::mysql());
    fails(&mut s, "INSERT INTO t VALUES (1, '2025-03-01 00:00:00')");
    run(
        &mut s,
        "UPDATE t SET ts='2025-03-02 00:00:00' WHERE id=1 AND ts='2025-03-01 00:00:00'",
    );
    s.commit().unwrap();
    run(&mut s, "INSERT INTO t VALUES (1, '2025-03-01 00:00:00')");
    s.commit().unwrap();
}

#[cfg(feature = "test-support")]
#[test]
fn covering_keys_probe_one_partition_and_oracle_keeps_global_checks() {
    use trixdb_rowstore::take_unique_partition_probes;

    for clause in [
        "PARTITION BY RANGE COLUMNS(k) (PARTITION p0 VALUES LESS THAN (10), PARTITION p1 VALUES LESS THAN (20), PARTITION p2 VALUES LESS THAN (MAXVALUE))",
        "PARTITION BY LIST COLUMNS(k) (PARTITION p0 VALUES IN (1), PARTITION p1 VALUES IN (2), PARTITION p2 VALUES IN (3))",
        "PARTITION BY HASH(k) PARTITIONS 3",
        "PARTITION BY KEY(k) PARTITIONS 3",
    ] {
        let engine = engine();
        let mut s = engine.session(SessionConfig::mysql());
        run(
            &mut s,
            &format!(
                "CREATE TABLE t (id INTEGER NOT NULL, k INTEGER NOT NULL, tag INTEGER, PRIMARY KEY(id,k), UNIQUE(tag,k)) {clause}"
            ),
        );
        take_unique_partition_probes();
        run(&mut s, "INSERT INTO t VALUES (1, 1, 5)");
        assert_eq!(take_unique_partition_probes(), 1, "{clause}");
        fails(&mut s, "INSERT INTO t VALUES (2, 1, 5)");
        run(&mut s, "INSERT INTO t VALUES (2, 2, 5)");
        s.commit().unwrap();
    }

    let engine = engine();
    let mut oracle = engine.session(SessionConfig::oracle());
    run(
        &mut oracle,
        "CREATE TABLE t (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL, tag INTEGER UNIQUE) PARTITION BY RANGE(ts) INTERVAL (NUMTODSINTERVAL(1, 'DAY')) RETENTION (NUMTODSINTERVAL(1, 'DAY'))",
    );
    for day in [1, 2, 3] {
        run(
            &mut oracle,
            &format!("INSERT INTO t VALUES ({day}, TIMESTAMP '2025-03-0{day} 00:00:00', {day})"),
        );
    }
    oracle.commit().unwrap();
    take_unique_partition_probes();
    run(
        &mut oracle,
        "INSERT INTO t VALUES (4, TIMESTAMP '2025-03-02 00:00:00', 4)",
    );
    assert_eq!(take_unique_partition_probes(), 3);
    fails(
        &mut oracle,
        "INSERT INTO t VALUES (5, TIMESTAMP '2025-03-03 00:00:00', 1)",
    );
    assert_eq!(
        engine
            .run_retention_at(1_740_787_200_000_000 + 5 * 86_400_000_000)
            .unwrap(),
        3
    );
    run(
        &mut oracle,
        "INSERT INTO t VALUES (1, TIMESTAMP '2025-03-05 00:00:00', 1)",
    );
    oracle.commit().unwrap();
    let Outcome::Rows(rows) = oracle
        .execute("SELECT COUNT(*) FROM t", &[])
        .unwrap()
        .outcome
    else {
        panic!("expected rows")
    };
    assert_eq!(
        rows.into_rows().unwrap()[0].values[0].as_i64_lossless(),
        Some(1)
    );
}

#[cfg(feature = "test-support")]
#[test]
fn interval_covering_index_probes_only_destination_and_rollback_preserves_guards() {
    use trixdb_rowstore::take_unique_partition_probes;
    let engine = engine();
    let mut config = SessionConfig::mysql();
    config.autocommit = false;
    let mut s = engine.session(config);
    run(
        &mut s,
        "CREATE TABLE t (id INTEGER NOT NULL, ts DATETIME NOT NULL, tag INTEGER, PRIMARY KEY(id,ts), UNIQUE(tag,ts)) PARTITION BY RANGE COLUMNS(ts) INTERVAL 1 DAY RETENTION 1 DAY",
    );
    for day in [1, 3, 5] {
        run(
            &mut s,
            &format!("INSERT INTO t VALUES ({day}, '2025-03-0{day} 00:00:00', {day})"),
        );
    }
    s.commit().unwrap();
    take_unique_partition_probes();
    run(&mut s, "INSERT INTO t VALUES (4, '2025-03-03 00:00:00', 4)");
    assert_eq!(take_unique_partition_probes(), 1);
    s.rollback().unwrap();
    run(&mut s, "INSERT INTO t VALUES (4, '2025-03-03 00:00:00', 4)");
    s.commit().unwrap();
    fails(
        &mut s,
        "UPDATE t SET tag=3 WHERE id=4 AND ts='2025-03-03 00:00:00'",
    );
    fails(
        &mut s,
        "UPDATE t SET ts='2025-03-01 00:00:00', tag=1 WHERE id=4 AND ts='2025-03-03 00:00:00'",
    );
    assert_eq!(
        engine
            .run_retention_at(1_740_787_200_000_000 + 4 * 86_400_000_000)
            .unwrap(),
        2
    );
    run(&mut s, "INSERT INTO t VALUES (1, '2025-03-01 00:00:00', 1)");
    s.commit().unwrap();
}

#[test]
fn concurrent_covering_unique_claims_have_one_winner() {
    let engine = engine();
    {
        let mut s = engine.session(SessionConfig::mysql());
        run(
            &mut s,
            "CREATE TABLE t (id INTEGER NOT NULL, ts DATETIME NOT NULL, tag INTEGER, PRIMARY KEY(id,ts), UNIQUE(tag,ts)) PARTITION BY RANGE COLUMNS(ts) INTERVAL 1 DAY",
        );
    }
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
    let workers: Vec<_> = (0..4)
        .map(|id| {
            let engine = engine.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                let mut s = engine.session(SessionConfig::mysql());
                barrier.wait();
                let written = s.execute(
                    &format!("INSERT INTO t VALUES ({id}, '2025-03-01 00:00:00', 7)"),
                    &[],
                );
                written.and_then(|_| s.commit()).is_ok()
            })
        })
        .collect();
    assert_eq!(
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .filter(|won| *won)
            .count(),
        1
    );
    let mut s = engine.session(SessionConfig::mysql());
    run(
        &mut s,
        "INSERT INTO t VALUES (10, '2025-03-02 00:00:00', 7)",
    );
    // MySQL unique keys allow multiple NULL values.
    run(
        &mut s,
        "INSERT INTO t VALUES (11, '2025-03-02 00:00:00', NULL)",
    );
    run(
        &mut s,
        "INSERT INTO t VALUES (12, '2025-03-02 00:00:00', NULL)",
    );
    s.commit().unwrap();
}

#[cfg(feature = "test-support")]
#[test]
fn collated_partition_keys_use_the_same_equality_as_unique_keys() {
    use trixdb_rowstore::take_unique_partition_probes;
    let engine = engine();
    let mut s = engine.session(SessionConfig::mysql());
    run(
        &mut s,
        "CREATE TABLE t (id INTEGER NOT NULL, k VARCHAR(12) COLLATE utf8mb4_general_ci NOT NULL, tag INTEGER, PRIMARY KEY(id,k), UNIQUE(tag,k)) PARTITION BY KEY(k) PARTITIONS 3",
    );
    run(&mut s, "INSERT INTO t VALUES (1, 'ABC', 7)");
    s.commit().unwrap();
    take_unique_partition_probes();
    fails(&mut s, "INSERT INTO t VALUES (2, 'abc', 7)");
    run(&mut s, "INSERT INTO t VALUES (2, 'abc', 8)");
    assert_eq!(take_unique_partition_probes(), 1);
}
