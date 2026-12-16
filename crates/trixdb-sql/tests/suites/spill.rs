//! Opt-in private spill through the session API: bounded external sort,
//! checked runs, quota enforcement, unavailable directories and cleanup.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb_core::{DbError, Row, Value};
use trixdb_sql::{Engine, Session, SessionConfig, SpillPolicy};

fn spill_config(directory: &std::path::Path) -> SessionConfig {
    let mut policy = SpillPolicy::new(directory);
    policy.max_file_bytes = 180;
    policy.max_total_bytes = 1_000_000;
    policy.max_files = 256;
    policy.merge_fan_in = 4;
    let mut config = SessionConfig::oracle();
    config.operator_budget_bytes = 256;
    config.spill = Some(policy);
    config
}

fn fixture(config: SessionConfig, rows: i64) -> Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(config);
    session
        .execute(
            "CREATE TABLE items (id NUMBER PRIMARY KEY, v VARCHAR2(80))",
            &[],
        )
        .unwrap();
    let insert = session.prepare("INSERT INTO items VALUES (?, ?)").unwrap();
    let batch: Vec<Vec<Value>> = (0..rows)
        .map(|id| {
            vec![
                Value::Int64(id),
                Value::Varchar(format!("value-{id:03}-{}", "x".repeat(32))),
            ]
        })
        .collect();
    session.execute_many(&insert, &batch).unwrap();
    session.commit().unwrap();
    session
}

fn root_entries(directory: &std::path::Path) -> Vec<String> {
    std::fs::read_dir(directory)
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn external_sort_spills_bounded_runs_and_cleans_up() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = fixture(spill_config(temp.path()), 64);
    let mut cursor = session
        .query("SELECT id, v FROM items ORDER BY v DESC", &[])
        .unwrap();
    let mut ids = Vec::new();
    while let Some(row) = cursor.next_row().unwrap() {
        ids.push(match &row.values[0] {
            Value::Int64(id) => *id,
            other => panic!("unexpected id {other:?}"),
        });
    }
    assert_eq!(ids, (0..64).rev().collect::<Vec<_>>());
    drop(cursor);
    assert!(
        root_entries(temp.path()).is_empty(),
        "private spill directory must be removed after the cursor drops: {:?}",
        root_entries(temp.path())
    );

    // Ties preserve input order (id ascending from the primary-key scan), even
    // when intermediate run merges combine many bounded runs.
    let temp = tempfile::tempdir().unwrap();
    let mut session = Engine::in_memory()
        .unwrap()
        .session(spill_config(temp.path()));
    session
        .execute(
            "CREATE TABLE t (id NUMBER PRIMARY KEY, k NUMBER, v VARCHAR2(40))",
            &[],
        )
        .unwrap();
    let insert = session.prepare("INSERT INTO t VALUES (?, ?, ?)").unwrap();
    let batch: Vec<Vec<Value>> = (0..48)
        .map(|id| {
            vec![
                Value::Int64(id),
                Value::Int64(id % 5),
                Value::Varchar(format!("v-{}", "y".repeat(24))),
            ]
        })
        .collect();
    session.execute_many(&insert, &batch).unwrap();
    session.commit().unwrap();
    let mut expected: Vec<(i64, i64)> = (0..48).map(|id| (id % 5, id)).collect();
    expected.sort();
    let mut cursor = session
        .query("SELECT k, id FROM t ORDER BY k", &[])
        .unwrap();
    let mut got = Vec::new();
    while let Some(row) = cursor.next_row().unwrap() {
        match (&row.values[0], &row.values[1]) {
            (Value::Int64(k), Value::Int64(id)) => got.push((*k, *id)),
            other => panic!("unexpected row {other:?}"),
        }
    }
    assert_eq!(got, expected);
    drop(cursor);
    assert!(root_entries(temp.path()).is_empty());
}

#[test]
fn spill_quota_failure_cleans_up_all_files() {
    let temp = tempfile::tempdir().unwrap();
    let mut policy = SpillPolicy::new(temp.path());
    policy.max_file_bytes = 180;
    policy.max_total_bytes = 220;
    policy.max_files = 256;
    policy.merge_fan_in = 4;
    let mut config = SessionConfig::oracle();
    config.operator_budget_bytes = 128;
    config.spill = Some(policy);
    let mut session = fixture(config, 32);
    let execution = session
        .query("SELECT id FROM items ORDER BY v", &[])
        .expect("query planning succeeds");
    let error = execution
        .into_rows()
        .expect_err("spill byte quota must fail the query");
    assert!(
        matches!(error, DbError::ResourceExceeded(_)),
        "got {error:?}"
    );
    assert!(
        root_entries(temp.path()).is_empty(),
        "failed spill must remove every owned file: {:?}",
        root_entries(temp.path())
    );
}

#[test]
fn spill_file_quota_and_unavailable_directory_fail_predictably() {
    let temp = tempfile::tempdir().unwrap();
    let mut policy = SpillPolicy::new(temp.path());
    policy.max_file_bytes = 180;
    policy.max_total_bytes = 1_000_000;
    policy.max_files = 2;
    policy.merge_fan_in = 4;
    let mut config = SessionConfig::oracle();
    config.operator_budget_bytes = 128;
    config.spill = Some(policy);
    let mut session = fixture(config, 24);
    let execution = session
        .query("SELECT id FROM items ORDER BY v", &[])
        .expect("query planning succeeds");
    let error = execution
        .into_rows()
        .expect_err("file quota must fail the query");
    assert!(
        matches!(error, DbError::ResourceExceeded(_)),
        "got {error:?}"
    );
    assert!(root_entries(temp.path()).is_empty());

    let temp = tempfile::tempdir().unwrap();
    let blocked = temp.path().join("not-a-directory");
    std::fs::write(&blocked, b"x").unwrap();
    let mut policy = SpillPolicy::new(&blocked);
    policy.max_file_bytes = 180;
    policy.max_total_bytes = 1_000_000;
    policy.max_files = 16;
    policy.merge_fan_in = 4;
    let mut config = SessionConfig::oracle();
    config.operator_budget_bytes = 128;
    config.spill = Some(policy);
    let mut session = fixture(config, 16);
    let execution = session
        .query("SELECT id FROM items ORDER BY v", &[])
        .expect("query planning succeeds");
    let error = execution
        .into_rows()
        .expect_err("unavailable spill directory must fail the query");
    assert!(
        matches!(error, DbError::ResourceExceeded(_)),
        "got {error:?}"
    );
}

#[test]
fn invalid_spill_policy_is_rejected_at_session_boundary() {
    let mut config = SessionConfig::oracle();
    config.spill = Some(SpillPolicy::new(""));
    let error = config
        .validate()
        .expect_err("empty spill directory must fail validation");
    assert!(matches!(error, DbError::TypeMismatch(_)), "got {error:?}");
}

#[test]
fn competing_spill_queries_use_private_directories_and_clean_up() {
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::in_memory().unwrap();
    let seed = engine.session(spill_config(temp.path()));
    let mut seed = seed;
    seed.execute(
        "CREATE TABLE items (id NUMBER PRIMARY KEY, v VARCHAR2(80))",
        &[],
    )
    .unwrap();
    let insert = seed.prepare("INSERT INTO items VALUES (?, ?)").unwrap();
    let batch: Vec<Vec<Value>> = (0..96)
        .map(|id| {
            vec![
                Value::Int64(id),
                Value::Varchar(format!("value-{id:03}-{}", "z".repeat(24))),
            ]
        })
        .collect();
    seed.execute_many(&insert, &batch).unwrap();
    seed.commit().unwrap();
    drop(seed);
    let left = engine.session(spill_config(temp.path()));
    let right = engine.session(spill_config(temp.path()));
    let a = std::thread::spawn(move || {
        let mut session = left;
        let rows = session
            .query("SELECT id FROM items ORDER BY v DESC", &[])
            .unwrap()
            .into_rows()
            .unwrap();
        rows.iter()
            .map(|row| match &row.values[0] {
                Value::Int64(id) => *id,
                other => panic!("unexpected value {other:?}"),
            })
            .collect::<Vec<_>>()
    });
    let b = std::thread::spawn(move || {
        let mut session = right;
        let rows = session
            .query("SELECT id FROM items ORDER BY v DESC", &[])
            .unwrap()
            .into_rows()
            .unwrap();
        rows.len()
    });
    let left_ids = a.join().unwrap();
    let right_count = b.join().unwrap();
    assert_eq!(left_ids, (0..96).rev().collect::<Vec<_>>());
    assert_eq!(right_count, 96);
    assert!(
        root_entries(temp.path()).is_empty(),
        "competing queries must leave no spill files: {:?}",
        root_entries(temp.path())
    );
}

#[test]
fn spilled_sort_applies_top_window_and_ties() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = fixture(spill_config(temp.path()), 64);
    let mut cursor = session
        .query(
            "SELECT id FROM items ORDER BY v DESC FETCH FIRST 3 ROWS ONLY",
            &[],
        )
        .unwrap();
    let mut ids = Vec::new();
    while let Some(row) = cursor.next_row().unwrap() {
        if let Value::Int64(id) = row.values[0] {
            ids.push(id);
        }
    }
    assert_eq!(ids, vec![63, 62, 61]);
    drop(cursor);
    assert!(root_entries(temp.path()).is_empty());

    let mut cursor = session
        .query(
            "SELECT id FROM items ORDER BY v DESC OFFSET 5 ROWS FETCH NEXT 4 ROWS ONLY",
            &[],
        )
        .unwrap();
    let mut ids = Vec::new();
    while let Some(row) = cursor.next_row().unwrap() {
        if let Value::Int64(id) = row.values[0] {
            ids.push(id);
        }
    }
    assert_eq!(ids, vec![58, 57, 56, 55]);
    drop(cursor);
    assert!(root_entries(temp.path()).is_empty());

    let temp = tempfile::tempdir().unwrap();
    let mut session = Engine::in_memory()
        .unwrap()
        .session(spill_config(temp.path()));
    session
        .execute(
            "CREATE TABLE t (id NUMBER PRIMARY KEY, k NUMBER, v VARCHAR2(40))",
            &[],
        )
        .unwrap();
    let insert = session.prepare("INSERT INTO t VALUES (?, ?, ?)").unwrap();
    let batch: Vec<Vec<Value>> = (0..48)
        .map(|id| {
            vec![
                Value::Int64(id),
                Value::Int64(id % 5),
                Value::Varchar(format!("v-{}", "q".repeat(24))),
            ]
        })
        .collect();
    session.execute_many(&insert, &batch).unwrap();
    session.commit().unwrap();

    let rows = session
        .query(
            "SELECT id FROM t ORDER BY k FETCH FIRST 2 ROWS WITH TIES",
            &[],
        )
        .unwrap()
        .into_rows()
        .unwrap();
    let ids: Vec<i64> = rows
        .iter()
        .map(|row| match row.values[0] {
            Value::Int64(id) => id,
            _ => panic!("expected integer"),
        })
        .collect();
    assert_eq!(ids, vec![0, 5, 10, 15, 20, 25, 30, 35, 40, 45]);

    let rows = session
        .query(
            "SELECT id FROM t ORDER BY k FETCH FIRST 25 PERCENT ROWS ONLY",
            &[],
        )
        .unwrap()
        .into_rows()
        .unwrap();
    let ids: Vec<i64> = rows
        .iter()
        .map(|row| match row.values[0] {
            Value::Int64(id) => id,
            _ => panic!("expected integer"),
        })
        .collect();
    assert_eq!(ids, vec![0, 5, 10, 15, 20, 25, 30, 35, 40, 45, 1, 6]);
    assert!(
        root_entries(temp.path()).is_empty(),
        "spilled window output must clean up: {:?}",
        root_entries(temp.path())
    );
}

#[test]
fn spilled_distinct_deduplicates_null_and_numeric_keys() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = Engine::in_memory()
        .unwrap()
        .session(spill_config(temp.path()));
    session
        .execute(
            "CREATE TABLE t (id NUMBER PRIMARY KEY, k NUMBER, v VARCHAR2(40))",
            &[],
        )
        .unwrap();
    let insert = session.prepare("INSERT INTO t VALUES (?, ?, ?)").unwrap();
    let batch: Vec<Vec<Value>> = (0..96)
        .map(|id| {
            vec![
                Value::Int64(id),
                if id % 20 == 0 {
                    Value::Null
                } else {
                    Value::Int64(id % 12)
                },
                Value::Varchar(format!("v-{}", "d".repeat(24))),
            ]
        })
        .collect();
    session.execute_many(&insert, &batch).unwrap();
    session.commit().unwrap();
    let rows = session
        .query("SELECT DISTINCT k FROM t", &[])
        .unwrap()
        .into_rows()
        .unwrap();
    let mut values: Vec<Option<i64>> = rows
        .iter()
        .map(|row| match row.values[0] {
            Value::Null => None,
            Value::Int64(value) => Some(value),
            ref other => panic!("unexpected value {other:?}"),
        })
        .collect();
    values.sort();
    let mut expected = vec![None];
    expected.extend((0..12).map(Some));
    assert_eq!(values, expected);
    assert!(
        root_entries(temp.path()).is_empty(),
        "distinct spill must clean up: {:?}",
        root_entries(temp.path())
    );
}

#[test]
fn spilled_hash_aggregate_groups_sorted_runs() {
    let temp = tempfile::tempdir().unwrap();
    let mut config = spill_config(temp.path());
    config.operator_budget_bytes = 768;
    let mut session = Engine::in_memory().unwrap().session(config);
    session
        .execute(
            "CREATE TABLE t (id NUMBER PRIMARY KEY, k NUMBER, v NUMBER)",
            &[],
        )
        .unwrap();
    let insert = session.prepare("INSERT INTO t VALUES (?, ?, ?)").unwrap();
    let batch: Vec<Vec<Value>> = (0..96)
        .map(|id| {
            vec![
                Value::Int64(id),
                if id % 20 == 0 {
                    Value::Null
                } else {
                    Value::Int64(id % 7)
                },
                Value::Int64(id),
            ]
        })
        .collect();
    session.execute_many(&insert, &batch).unwrap();
    session.commit().unwrap();
    let rows = session
        .query("SELECT k, COUNT(*), SUM(v), MAX(v) FROM t GROUP BY k", &[])
        .unwrap()
        .into_rows()
        .unwrap();
    assert_eq!(rows.len(), 8);
    let mut got = std::collections::BTreeMap::new();
    for row in rows {
        let key = match row.values[0] {
            Value::Null => None,
            Value::Int64(value) => Some(value),
            ref other => panic!("unexpected key {other:?}"),
        };
        let count = match row.values[1] {
            Value::Int64(value) => value,
            _ => panic!("count"),
        };
        let sum = match row.values[2] {
            Value::Int64(value) => value,
            _ => panic!("sum"),
        };
        let max = match row.values[3] {
            Value::Int64(value) => value,
            _ => panic!("max"),
        };
        got.insert(key, (count, sum, max));
    }
    let mut expected: std::collections::BTreeMap<Option<i64>, (i64, i64, i64)> =
        std::collections::BTreeMap::new();
    for id in 0..96i64 {
        let key = if id % 20 == 0 { None } else { Some(id % 7) };
        let entry = expected.entry(key).or_insert((0, 0, i64::MIN));
        entry.0 += 1;
        entry.1 += id;
        entry.2 = entry.2.max(id);
    }
    assert_eq!(got, expected);
    assert!(
        root_entries(temp.path()).is_empty(),
        "aggregate spill must clean up: {:?}",
        root_entries(temp.path())
    );
}

#[test]
fn spilled_window_partitions_and_frames_preserve_rows() {
    let temp = tempfile::tempdir().unwrap();
    let mut config = spill_config(temp.path());
    config.operator_budget_bytes = 512;
    let mut session = Engine::in_memory().unwrap().session(config);
    session
        .execute(
            "CREATE TABLE t (id NUMBER PRIMARY KEY, k NUMBER, v NUMBER)",
            &[],
        )
        .unwrap();
    let insert = session.prepare("INSERT INTO t VALUES (?, ?, ?)").unwrap();
    let batch: Vec<Vec<Value>> = (0..96)
        .map(|id| vec![Value::Int64(id), Value::Int64(id % 32), Value::Int64(id)])
        .collect();
    session.execute_many(&insert, &batch).unwrap();
    session.commit().unwrap();
    let rows = session
        .query(
            "SELECT id, ROW_NUMBER() OVER (PARTITION BY k ORDER BY v) AS rn, \
             SUM(v) OVER (PARTITION BY k ORDER BY v ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) AS s \
             FROM t",
            &[],
        )
        .unwrap()
        .into_rows()
        .unwrap();
    assert_eq!(rows.len(), 96);
    for (position, row) in rows.iter().enumerate() {
        let id = position as i64;
        let expected_rn = id / 32 + 1;
        let expected_sum = id + if id >= 32 { id - 32 } else { 0 };
        assert_eq!(
            row.values,
            vec![
                Value::Int64(id),
                Value::Int64(expected_rn),
                Value::Int64(expected_sum),
            ],
            "row {position}"
        );
    }
    assert!(
        root_entries(temp.path()).is_empty(),
        "window spill must clean up: {:?}",
        root_entries(temp.path())
    );
}

#[test]
fn spilled_hash_join_partitions_inner_and_outer_rows() {
    let temp = tempfile::tempdir().unwrap();
    let mut config = spill_config(temp.path());
    config.operator_budget_bytes = 512;
    let mut session = Engine::in_memory().unwrap().session(config);
    session
        .execute(
            "CREATE TABLE l (id NUMBER PRIMARY KEY, k NUMBER, v NUMBER)",
            &[],
        )
        .unwrap();
    session
        .execute(
            "CREATE TABLE r (id NUMBER PRIMARY KEY, k NUMBER, v NUMBER)",
            &[],
        )
        .unwrap();
    let insert_l = session.prepare("INSERT INTO l VALUES (?, ?, ?)").unwrap();
    let mut left_batch: Vec<Vec<Value>> = (0..32)
        .map(|id| vec![Value::Int64(id), Value::Int64(id % 8), Value::Int64(id)])
        .collect();
    left_batch.push(vec![Value::Int64(99), Value::Int64(99), Value::Int64(99)]);
    session.execute_many(&insert_l, &left_batch).unwrap();
    let insert_r = session.prepare("INSERT INTO r VALUES (?, ?, ?)").unwrap();
    let mut right_batch: Vec<Vec<Value>> = (0..40)
        .map(|id| vec![Value::Int64(id), Value::Int64(id % 8), Value::Int64(id)])
        .collect();
    right_batch.push(vec![
        Value::Int64(100),
        Value::Int64(100),
        Value::Int64(100),
    ]);
    session.execute_many(&insert_r, &right_batch).unwrap();
    session.commit().unwrap();

    let count = |session: &mut Session, sql: &str| -> i64 {
        let rows = session.query(sql, &[]).unwrap().into_rows().unwrap();
        match rows[0].values[0] {
            Value::Int64(value) => value,
            ref other => panic!("expected count, got {other:?}"),
        }
    };
    assert_eq!(
        count(&mut session, "SELECT COUNT(*) FROM l JOIN r ON r.k = l.k"),
        160
    );
    assert_eq!(
        count(
            &mut session,
            "SELECT COUNT(*) FROM l LEFT JOIN r ON r.k = l.k"
        ),
        161
    );
    assert_eq!(
        count(
            &mut session,
            "SELECT COUNT(*) FROM l RIGHT JOIN r ON r.k = l.k"
        ),
        161
    );
    assert_eq!(
        count(
            &mut session,
            "SELECT COUNT(*) FROM l FULL OUTER JOIN r ON r.k = l.k"
        ),
        162
    );
    assert_eq!(
        count(
            &mut session,
            "SELECT COUNT(*) FROM l JOIN r ON r.k = l.k AND r.v > l.v"
        ),
        80
    );
    let unmatched = session
        .query(
            "SELECT l.id, r.id FROM l LEFT JOIN r ON r.k = l.k WHERE l.k = 99",
            &[],
        )
        .unwrap()
        .into_rows()
        .unwrap();
    assert_eq!(unmatched[0].values, vec![Value::Int64(99), Value::Null]);
    assert!(
        root_entries(temp.path()).is_empty(),
        "join spill must clean up: {:?}",
        root_entries(temp.path())
    );
}

fn window_spill_config(directory: &std::path::Path, budget: u64) -> SessionConfig {
    let mut policy = SpillPolicy::new(directory);
    policy.max_file_bytes = 512;
    policy.max_total_bytes = 4_000_000;
    policy.max_files = 1024;
    policy.merge_fan_in = 4;
    let mut config = SessionConfig::oracle();
    config.operator_budget_bytes = budget;
    config.spill = Some(policy);
    config
}

fn window_fixture(config: SessionConfig, rows: i64) -> Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(config);
    session
        .execute(
            "CREATE TABLE t (id NUMBER PRIMARY KEY, k NUMBER, v NUMBER)",
            &[],
        )
        .unwrap();
    let insert = session.prepare("INSERT INTO t VALUES (?, ?, ?)").unwrap();
    let batch: Vec<Vec<Value>> = (0..rows)
        .map(|id| vec![Value::Int64(id), Value::Int64(id % 5), Value::Int64(id)])
        .collect();
    session.execute_many(&insert, &batch).unwrap();
    session.commit().unwrap();
    session
}

fn window_row(rows: &[Row], id: i64) -> Vec<Value> {
    rows.iter()
        .find(|row| matches!(row.values.first(), Some(Value::Int64(value)) if *value == id))
        .unwrap_or_else(|| panic!("missing row id {id}"))
        .values
        .clone()
}

#[test]
fn spilled_oversized_window_partition_frames_match_memory() {
    let temp = tempfile::tempdir().unwrap();
    let sql = "SELECT id, \
               ROW_NUMBER() OVER (ORDER BY k, id) AS rn, \
               SUM(v) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) AS normal, \
               SUM(v) OVER (ORDER BY id ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) AS total, \
               SUM(v) OVER (ORDER BY k) AS ordered, \
               SUM(v) OVER (ORDER BY k RANGE BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING) AS ranged \
               FROM t";
    let mut spilled = window_fixture(window_spill_config(temp.path(), 256), 64);
    let spilled_rows = spilled.query(sql, &[]).unwrap().into_rows().unwrap();
    drop(spilled);
    assert!(
        root_entries(temp.path()).is_empty(),
        "window spill must clean up: {:?}",
        root_entries(temp.path())
    );
    let mut memory = window_fixture(SessionConfig::oracle(), 64);
    let memory_rows = memory.query(sql, &[]).unwrap().into_rows().unwrap();
    assert_eq!(spilled_rows, memory_rows);
    assert_eq!(spilled_rows.len(), 64);
    assert_eq!(
        window_row(&spilled_rows, 0),
        vec![
            Value::Int64(0),
            Value::Int64(1),
            Value::Int64(0),
            Value::Int64(2016),
            Value::Int64(390),
            Value::Int64(2016),
        ]
    );
    assert_eq!(
        window_row(&spilled_rows, 31),
        vec![
            Value::Int64(31),
            Value::Int64(20),
            Value::Int64(61),
            Value::Int64(2016),
            Value::Int64(793),
            Value::Int64(1626),
        ]
    );
    assert_eq!(
        window_row(&spilled_rows, 59),
        vec![
            Value::Int64(59),
            Value::Int64(64),
            Value::Int64(117),
            Value::Int64(2016),
            Value::Int64(2016),
            Value::Int64(378),
        ]
    );
}

#[test]
fn spilled_oversized_window_partition_ranking_and_value_windows_match_memory() {
    let temp = tempfile::tempdir().unwrap();
    let sql = "SELECT id, \
               ROW_NUMBER() OVER (ORDER BY id) AS rn, \
               RANK() OVER (ORDER BY k) AS rnk, \
               DENSE_RANK() OVER (ORDER BY k) AS dense, \
               PERCENT_RANK() OVER (ORDER BY k) AS percent, \
               CUME_DIST() OVER (ORDER BY k) AS cume, \
               NTILE(4) OVER (ORDER BY id) AS tile, \
               LAG(v, 2, -1) OVER (ORDER BY id) AS lagv, \
               LEAD(v, 3, -1) OVER (ORDER BY id) AS leadv, \
               FIRST_VALUE(v) OVER (ORDER BY id ROWS BETWEEN 2 PRECEDING AND CURRENT ROW) AS fv, \
               LAST_VALUE(v) OVER (ORDER BY id ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) AS lv, \
               NTH_VALUE(v, 2) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND 2 FOLLOWING) AS nthv, \
               RATIO_TO_REPORT(v) OVER () AS ratio \
               FROM t";
    let mut spilled = window_fixture(window_spill_config(temp.path(), 512), 50);
    let spilled_rows = spilled.query(sql, &[]).unwrap().into_rows().unwrap();
    drop(spilled);
    assert!(
        root_entries(temp.path()).is_empty(),
        "window spill must clean up: {:?}",
        root_entries(temp.path())
    );
    let mut memory = window_fixture(SessionConfig::oracle(), 50);
    let memory_rows = memory.query(sql, &[]).unwrap().into_rows().unwrap();
    assert_eq!(spilled_rows, memory_rows);
    assert_eq!(spilled_rows.len(), 50);

    let first = window_row(&spilled_rows, 0);
    assert_eq!(
        first[1..4],
        [Value::Int64(1), Value::Int64(1), Value::Int64(1)]
    );
    assert_eq!(
        first[6..12],
        [
            Value::Int64(1),
            Value::Int64(-1),
            Value::Int64(3),
            Value::Int64(0),
            Value::Int64(0),
            Value::Int64(1),
        ]
    );
    let last = window_row(&spilled_rows, 49);
    assert_eq!(
        last[1..4],
        [Value::Int64(50), Value::Int64(41), Value::Int64(5),]
    );
    assert_eq!(
        last[6..12],
        [
            Value::Int64(4),
            Value::Int64(47),
            Value::Int64(-1),
            Value::Int64(47),
            Value::Int64(49),
            Value::Int64(49),
        ]
    );
}

#[test]
fn spilled_window_quota_failure_cleans_up_files() {
    let sql = "SELECT id, \
               SUM(v) OVER (ORDER BY id ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) \
               FROM t";
    let temp = tempfile::tempdir().unwrap();
    let mut config = window_spill_config(temp.path(), 256);
    {
        let policy = config.spill.as_mut().unwrap();
        policy.max_file_bytes = 180;
        policy.max_total_bytes = 180;
    }
    let mut session = window_fixture(config, 64);
    let execution = session.query(sql, &[]).expect("query planning succeeds");
    let error = execution
        .into_rows()
        .expect_err("spill byte quota must fail the window query");
    assert!(
        matches!(error, DbError::ResourceExceeded(_)),
        "got {error:?}"
    );
    assert!(
        root_entries(temp.path()).is_empty(),
        "failed window spill must clean up: {:?}",
        root_entries(temp.path())
    );

    let temp = tempfile::tempdir().unwrap();
    let mut config = window_spill_config(temp.path(), 256);
    config.spill.as_mut().unwrap().max_files = 1;
    let mut session = window_fixture(config, 64);
    let execution = session.query(sql, &[]).expect("query planning succeeds");
    let error = execution
        .into_rows()
        .expect_err("spill file quota must fail the window query");
    assert!(
        matches!(error, DbError::ResourceExceeded(_)),
        "got {error:?}"
    );
    assert!(
        root_entries(temp.path()).is_empty(),
        "failed window spill must clean up: {:?}",
        root_entries(temp.path())
    );
}


use trixdb_sql::EngineExt as _;
