//! UUIDv7 interval routing and execution-time boundary pruning in both dialects.

use trixdb_core::{Value, uuid_v7};
use trixdb_sql::{Engine, EngineExt as _, EngineOptions, Outcome, Session, SessionConfig};

const DAY: i64 = 86_400_000_000;
const BASE: i64 = 1_740_787_200_000_000;

fn run(s: &mut Session, sql: &str) {
    s.execute(sql, &[]).unwrap();
}

fn scalar(s: &mut Session, sql: &str, args: &[Value]) -> Value {
    let Outcome::Rows(rows) = s.execute(sql, args).unwrap().outcome else {
        panic!("expected rows");
    };
    rows.into_rows().unwrap()[0].values[0].clone()
}

fn count(s: &mut Session, sql: &str, args: &[Value]) -> i64 {
    scalar(s, sql, args).as_i64_lossless().unwrap()
}

fn id(time: i64, high: bool) -> Value {
    Value::Uuid(uuid_v7::boundary(time, high).unwrap())
}

fn configs() -> [(SessionConfig, &'static str); 2] {
    [
        (
            SessionConfig::mysql(),
            "PARTITION BY RANGE COLUMNS(id) INTERVAL 1 DAY RETENTION 1 DAY",
        ),
        (
            SessionConfig::oracle(),
            "PARTITION BY RANGE(id) INTERVAL (NUMTODSINTERVAL(1, 'DAY')) RETENTION (NUMTODSINTERVAL(1, 'DAY'))",
        ),
    ]
}

#[test]
fn uuid_v7_partition_boundaries_and_prepared_pruning() {
    for (config, clause) in configs() {
        let engine = Engine::in_memory_with_options(EngineOptions {
            retention_janitor_interval: None,
            ..EngineOptions::default()
        })
        .unwrap();
        let mut s = engine.session(config);
        run(
            &mut s,
            &format!("CREATE TABLE events (id UUID PRIMARY KEY, n INTEGER) {clause}"),
        );
        for (n, time, high) in [
            (1, BASE, false),
            (2, BASE + 999, true),
            (3, BASE + DAY, false),
            (4, BASE + DAY + 999, true),
            (5, BASE + 2 * DAY, false),
        ] {
            s.execute(
                "INSERT INTO events VALUES (?, ?)",
                &[id(time, high), Value::Int64(n)],
            )
            .unwrap();
        }
        s.commit().unwrap();
        let mut invalid = uuid_v7::boundary(BASE, false).unwrap();
        invalid[6] = 0x40;
        assert!(
            s.execute("INSERT INTO events VALUES (?, 9)", &[Value::Uuid(invalid)])
                .is_err()
        );
        s.rollback().unwrap();
        invalid = uuid_v7::boundary(BASE, false).unwrap();
        invalid[8] = 0;
        assert!(
            s.execute("INSERT INTO events VALUES (?, 9)", &[Value::Uuid(invalid)])
                .is_err()
        );
        s.rollback().unwrap();
        assert_eq!(scalar(&mut s, "SELECT UUID_V7_MIN(NULL)", &[]), Value::Null);
        assert_eq!(
            scalar(
                &mut s,
                "SELECT UUID_V7_MAX(?)",
                &[Value::Timestamp(BASE + 999)]
            ),
            id(BASE, true)
        );
        let query = s
            .prepare(
                "SELECT COUNT(*) FROM events WHERE id >= UUID_V7_MIN(?) AND id < UUID_V7_MIN(?)",
            )
            .unwrap();
        for (lo, hi, expected) in [
            (BASE, BASE + DAY, 2),
            (BASE + DAY, BASE + 2 * DAY, 2),
            (BASE + 2 * DAY, BASE + 3 * DAY, 1),
        ] {
            let result = s
                .execute_prepared(&query, &[Value::Timestamp(lo), Value::Timestamp(hi)])
                .unwrap();
            let Outcome::Rows(rows) = result.outcome else {
                panic!("expected rows")
            };
            assert_eq!(
                rows.into_rows().unwrap()[0].values[0].as_i64_lossless(),
                Some(expected)
            );
        }
        // Compare strict and inclusive edges inside one millisecond.
        assert_eq!(
            count(
                &mut s,
                "SELECT COUNT(*) FROM events WHERE id < UUID_V7_MIN(?)",
                &[Value::Timestamp(BASE)]
            ),
            0
        );
        assert_eq!(
            count(
                &mut s,
                "SELECT COUNT(*) FROM events WHERE id <= UUID_V7_MAX(?)",
                &[Value::Timestamp(BASE + 999)]
            ),
            2
        );
        assert_eq!(
            count(
                &mut s,
                "SELECT COUNT(*) FROM events WHERE id > UUID_V7_MAX(?)",
                &[Value::Timestamp(BASE)]
            ),
            3
        );
        let plan = scalar(
            &mut s,
            "EXPLAIN SELECT n FROM events WHERE id >= UUID_V7_MIN(?) AND id < UUID_V7_MIN(?)",
            &[
                Value::Timestamp(BASE + DAY),
                Value::Timestamp(BASE + 2 * DAY),
            ],
        );
        let Value::Varchar(plan) = plan else {
            panic!("expected plan")
        };
        assert!(
            plan.contains("selected_partitions=1 total_partitions=3"),
            "{plan}"
        );
        let point = scalar(
            &mut s,
            "EXPLAIN ANALYZE SELECT n FROM events WHERE id = UUID_V7_MIN(?)",
            &[Value::Timestamp(BASE)],
        );
        let Value::Varchar(point) = point else {
            panic!("expected plan")
        };
        assert!(
            point.contains("selected_partitions=1 total_partitions=3"),
            "{point}"
        );
        assert!(point.contains("point_scans=1"), "{point}");
        assert_eq!(engine.run_retention_at(BASE + 2 * DAY).unwrap(), 1);
        assert_eq!(count(&mut s, "SELECT COUNT(*) FROM events", &[]), 3);
    }
}

#[test]
fn uuid_v7_partition_reopen_and_movement() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    {
        let engine = Engine::open(&path).unwrap();
        let mut s = engine.session(SessionConfig::mysql());
        run(
            &mut s,
            "CREATE TABLE events (id UUID PRIMARY KEY, n INTEGER) PARTITION BY RANGE COLUMNS(id) INTERVAL 1 DAY",
        );
        s.execute("INSERT INTO events VALUES (?, 1)", &[id(BASE, false)])
            .unwrap();
        s.commit().unwrap();
        s.execute(
            "UPDATE events SET id = ? WHERE id = ?",
            &[id(BASE + DAY, false), id(BASE, false)],
        )
        .unwrap();
        s.commit().unwrap();
    }
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session(SessionConfig::mysql());
    assert_eq!(
        count(
            &mut s,
            "SELECT COUNT(*) FROM events WHERE id = UUID_V7_MIN(?)",
            &[Value::Timestamp(BASE + DAY)]
        ),
        1
    );
    assert_eq!(
        count(
            &mut s,
            "SELECT COUNT(*) FROM events WHERE id = UUID_V7_MIN(?)",
            &[Value::Timestamp(BASE)]
        ),
        0
    );
}

#[test]
fn uuid_v7_pruning_never_excludes_a_matching_key() {
    use trixdb_ir::CompareOp;
    use trixdb_rowstore::partition_runtime::bounds_from_uuid_comparisons;
    let mut probes = Vec::new();
    for ms in 0..4 {
        let low = uuid_v7::boundary(ms * 1000, false).unwrap();
        let high = uuid_v7::boundary(ms * 1000, true).unwrap();
        probes.extend([low, high]);
        let mut invalid = low;
        invalid[6] = 0x60;
        probes.push(invalid);
        invalid = low;
        invalid[8] = 0xc0;
        probes.push(invalid);
        invalid = low;
        invalid[8] = 0x7f;
        probes.push(invalid);
    }
    for probe in probes {
        for op in [
            CompareOp::Eq,
            CompareOp::Gt,
            CompareOp::GtEq,
            CompareOp::Lt,
            CompareOp::LtEq,
        ] {
            let bounds = bounds_from_uuid_comparisons(&[(op, probe)]);
            for ms in 0..4 {
                for key in [
                    uuid_v7::boundary(ms * 1000, false).unwrap(),
                    uuid_v7::boundary(ms * 1000, true).unwrap(),
                ] {
                    let matches = match op {
                        CompareOp::Eq => key == probe,
                        CompareOp::Gt => key > probe,
                        CompareOp::GtEq => key >= probe,
                        CompareOp::Lt => key < probe,
                        CompareOp::LtEq => key <= probe,
                        CompareOp::NotEq => unreachable!(),
                    };
                    if matches {
                        let t = ms * 1000;
                        assert!(
                            !bounds.is_empty()
                                && bounds.min_incl.is_none_or(|lo| t >= lo)
                                && bounds.max_excl.is_none_or(|hi| t < hi),
                            "lost key {key:?} for {op:?} {probe:?}: {bounds:?}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn uuid_v7_retirement_preserves_pinned_reader() {
    let engine = Engine::in_memory_with_options(EngineOptions {
        retention_janitor_interval: None,
        ..EngineOptions::default()
    })
    .unwrap();
    let mut setup = engine.session(SessionConfig::oracle());
    run(
        &mut setup,
        "CREATE TABLE events (id UUID PRIMARY KEY) PARTITION BY RANGE(id) INTERVAL (NUMTODSINTERVAL(1, 'DAY')) RETENTION (NUMTODSINTERVAL(1, 'DAY'))",
    );
    setup
        .execute("INSERT INTO events VALUES (?)", &[id(BASE, false)])
        .unwrap();
    setup.commit().unwrap();
    let mut reader = engine.session(SessionConfig::oracle());
    run(
        &mut reader,
        "ALTER SESSION SET ISOLATION_LEVEL = SERIALIZABLE",
    );
    assert_eq!(
        count(
            &mut reader,
            "SELECT COUNT(*) FROM events WHERE id = UUID_V7_MIN(?)",
            &[Value::Timestamp(BASE)]
        ),
        1
    );
    assert_eq!(engine.run_retention_at(BASE + 2 * DAY).unwrap(), 1);
    assert_eq!(
        count(
            &mut reader,
            "SELECT COUNT(*) FROM events WHERE id = UUID_V7_MIN(?)",
            &[Value::Timestamp(BASE)]
        ),
        1
    );
    let mut fresh = engine.session(SessionConfig::oracle());
    assert_eq!(count(&mut fresh, "SELECT COUNT(*) FROM events", &[]), 0);
}

#[test]
fn uuid_v7_partition_metadata_describes_uuid_bounds() {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(SessionConfig::mysql());
    run(
        &mut s,
        "CREATE TABLE events (id UUID PRIMARY KEY) PARTITION BY RANGE COLUMNS(id) INTERVAL 1 DAY",
    );
    s.execute("INSERT INTO events VALUES (?)", &[id(BASE, false)])
        .unwrap();
    s.commit().unwrap();
    let Outcome::Rows(rows) = s.execute("SHOW CREATE TABLE events", &[]).unwrap().outcome else {
        panic!("expected rows");
    };
    let Value::Varchar(ddl) = rows.into_rows().unwrap()[0].values[1].clone() else {
        panic!("expected DDL")
    };
    assert!(ddl.contains("INTERVAL 1 DAY"), "{ddl}");
    let Value::Varchar(description) = scalar(
        &mut s,
        "SELECT PARTITION_DESCRIPTION FROM information_schema.partitions WHERE table_name = 'events'",
        &[],
    ) else {
        panic!("expected description")
    };
    let expected =
        trixdb_core::Uuid::from_bytes(uuid_v7::boundary(BASE + DAY, false).unwrap()).to_string();
    assert!(description.contains(&expected), "{description}");
}

#[cfg(feature = "test-support")]
#[test]
fn uuid_v7_reused_plan_visits_only_the_selected_disjoint_buckets() {
    for (config, clause) in configs() {
        let engine = Engine::in_memory_with_options(EngineOptions {
            retention_janitor_interval: None,
            ..EngineOptions::default()
        })
        .unwrap();
        let mut s = engine.session(config);
        run(
            &mut s,
            &format!("CREATE TABLE events (id UUID PRIMARY KEY, n INTEGER) {clause}"),
        );
        for day in [0, 2, 4] {
            s.execute(
                "INSERT INTO events VALUES (?, 1)",
                &[id(BASE + day * DAY, false)],
            )
            .unwrap();
        }
        s.commit().unwrap();
        let query = s
            .prepare("SELECT n FROM events WHERE id >= UUID_V7_MIN(?) AND id <= UUID_V7_MAX(?)")
            .unwrap();
        for (day, selected, rows) in [(2, 1, 1), (1, 0, 0), (4, 1, 1), (0, 1, 1)] {
            let t = Value::Timestamp(BASE + day * DAY);
            s.reset_plan_stats();
            let result = s.execute_prepared(&query, &[t.clone(), t]).unwrap();
            let Outcome::Rows(rows_out) = result.outcome else {
                panic!("expected rows")
            };
            assert_eq!(rows_out.into_rows().unwrap().len(), rows);
            let stats = s.plan_stats();
            assert_eq!(stats.partitions_pruned, 3 - selected, "{stats:?}");
        }
    }
}
