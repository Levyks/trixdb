#[allow(unused_imports)]
use trixdb_core::{DataType, DbError, Value};
use trixdb_engine::result::Execution;
use trixdb_sql::{Engine, EngineOptions, Outcome, SessionConfig};

fn engine() -> Engine {
    Engine::in_memory().unwrap()
}

fn session(engine: &Engine) -> trixdb_sql::Session {
    engine.session(SessionConfig::oracle())
}

fn rows(result: Execution) -> Vec<Vec<Value>> {
    let Outcome::Rows(rows) = result.outcome else {
        panic!("expected rows")
    };
    rows.into_rows()
        .unwrap()
        .into_iter()
        .map(|row| row.values)
        .collect()
}

fn int_rows(result: Execution) -> Vec<i64> {
    rows(result)
        .into_iter()
        .map(|row| match row.first() {
            Some(Value::Int64(value)) => *value,
            other => panic!("expected integer row, got {other:?}"),
        })
        .collect()
}

#[test]
fn nextval_survives_rollback_and_statement_failure() {
    let engine = engine();
    let mut session = session(&engine);
    session.execute("CREATE SEQUENCE s", &[]).unwrap();
    session
        .execute("CREATE TABLE seq_t (id INTEGER PRIMARY KEY)", &[])
        .unwrap();

    session
        .execute("INSERT INTO seq_t VALUES (s.NEXTVAL)", &[])
        .unwrap();
    session.rollback().unwrap();
    assert!(rows(session.execute("SELECT * FROM seq_t", &[]).unwrap()).is_empty());
    assert_eq!(
        int_rows(session.execute("SELECT s.NEXTVAL FROM DUAL", &[]).unwrap()),
        vec![2]
    );

    // Row one receives the next sequence value and row two attempts duplicate
    // key 1 in the same statement. The statement savepoint removes both row
    // writes but must not reclaim the sequence allocation.
    session
        .execute("INSERT INTO seq_t VALUES (1)", &[])
        .unwrap();
    session.commit().unwrap();
    let error = session
        .execute("INSERT INTO seq_t VALUES (s.NEXTVAL), (1)", &[])
        .unwrap_err();
    assert!(matches!(error, DbError::UniqueViolation(_)));
    assert_eq!(
        int_rows(session.execute("SELECT s.NEXTVAL FROM DUAL", &[]).unwrap()),
        vec![4]
    );
}

#[test]
fn currval_is_session_local() {
    let engine = engine();
    let mut first = session(&engine);
    let mut second = session(&engine);
    first.execute("CREATE SEQUENCE sc", &[]).unwrap();

    assert_eq!(
        int_rows(first.execute("SELECT sc.NEXTVAL FROM DUAL", &[]).unwrap()),
        vec![1]
    );
    assert!(second.execute("SELECT sc.CURRVAL FROM DUAL", &[]).is_err());
    assert_eq!(
        int_rows(first.execute("SELECT sc.CURRVAL FROM DUAL", &[]).unwrap()),
        vec![1]
    );
}

#[test]
fn concurrent_nextval_allocations_are_unique_and_do_not_conflict() {
    let engine = engine();
    let mut setup = session(&engine);
    setup.execute("CREATE SEQUENCE cs", &[]).unwrap();

    let mut tasks = Vec::new();
    for _ in 0..4 {
        let engine = engine.clone();
        tasks.push(std::thread::spawn(move || {
            let mut session = engine.session(SessionConfig::oracle());
            let mut values = Vec::new();
            for _ in 0..5 {
                let result = session.execute("SELECT cs.NEXTVAL FROM DUAL", &[])?;
                values.extend(int_rows(result));
            }
            Ok::<Vec<i64>, DbError>(values)
        }));
    }
    let mut values = Vec::new();
    for task in tasks {
        values.extend(task.join().unwrap().unwrap());
    }
    values.sort_unstable();
    assert_eq!(values, (1..=20).collect::<Vec<_>>());
}

#[test]
fn sequence_defaults_are_evaluated_per_insert_not_baked_at_ddl() {
    let engine = engine();
    let mut session = session(&engine);
    session.execute("CREATE SEQUENCE ds", &[]).unwrap();
    session
        .execute(
            "CREATE TABLE seq_default_t (id INTEGER DEFAULT ds.NEXTVAL PRIMARY KEY, v INTEGER)",
            &[],
        )
        .unwrap();
    session
        .execute("INSERT INTO seq_default_t (v) VALUES (10)", &[])
        .unwrap();
    session
        .execute("INSERT INTO seq_default_t (v) VALUES (20)", &[])
        .unwrap();
    assert_eq!(
        rows(
            session
                .execute("SELECT id, v FROM seq_default_t ORDER BY id", &[])
                .unwrap()
        ),
        vec![
            vec![Value::Int64(1), Value::Int64(10)],
            vec![Value::Int64(2), Value::Int64(20)],
        ]
    );
}

#[test]
fn concurrent_hidden_rowid_inserts_do_not_conflict_on_counter() {
    let engine = engine();
    let mut setup = session(&engine);
    setup
        .execute("CREATE TABLE rowid_t (v INTEGER)", &[])
        .unwrap();

    let mut tasks = Vec::new();
    for i in 0..16 {
        let engine = engine.clone();
        tasks.push(std::thread::spawn(move || {
            let mut session = engine.session(SessionConfig::oracle());
            session.execute(&format!("INSERT INTO rowid_t VALUES ({i})"), &[])?;
            session.commit()
        }));
    }
    for task in tasks {
        task.join().unwrap().unwrap();
    }

    let mut check = session(&engine);
    let rowids = int_rows(
        check
            .execute("SELECT _rowid FROM rowid_t ORDER BY _rowid", &[])
            .unwrap(),
    );
    assert_eq!(rowids, (1..=16).collect::<Vec<_>>());
}

#[test]
fn concurrent_independent_ddl_and_partition_allocation_do_not_conflict() {
    let engine = engine();
    let mut tasks = Vec::new();
    for i in 0..8 {
        let engine = engine.clone();
        tasks.push(std::thread::spawn(move || {
            let mut session = engine.session(SessionConfig::oracle());
            session.execute(
                &format!("CREATE TABLE concurrent_ddl_{i} (id INTEGER PRIMARY KEY)"),
                &[],
            )
        }));
    }
    for task in tasks {
        task.join().unwrap().unwrap();
    }

    let mut setup = session(&engine);
    setup
        .execute(
            "CREATE TABLE concurrent_part_t (id INTEGER, ts TIMESTAMP NOT NULL) \
             PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))",
            &[],
        )
        .unwrap();
    let mut tasks = Vec::new();
    for month in 1..=8u32 {
        let engine = engine.clone();
        tasks.push(std::thread::spawn(move || {
            let mut session = engine.session(SessionConfig::oracle());
            session
                .execute(
                    &format!(
                        "INSERT INTO concurrent_part_t VALUES ({month}, TIMESTAMP '2024-{month:02}-15 00:00:00')"
                    ),
                    &[],
                )?;
            session.commit()
        }));
    }
    for task in tasks {
        task.join().unwrap().unwrap();
    }

    let mut check = session(&engine);
    assert_eq!(
        int_rows(
            check
                .execute("SELECT COUNT(*) FROM concurrent_part_t", &[])
                .unwrap()
        ),
        vec![8]
    );
    assert_eq!(
        int_rows(check
            .execute(
                "SELECT COUNT(*) FROM USER_TAB_PARTITIONS WHERE TABLE_NAME = 'CONCURRENT_PART_T'",
                &[],
            )
            .unwrap()),
        vec![8]
    );
}

#[test]
fn partitioned_primary_key_is_unique_across_buckets() {
    let engine = engine();
    let mut session = session(&engine);
    session
        .execute(
            "CREATE TABLE pk_part (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL) \
             PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))",
            &[],
        )
        .unwrap();
    session
        .execute(
            "INSERT INTO pk_part VALUES (1, TIMESTAMP '2024-01-15 00:00:00')",
            &[],
        )
        .unwrap();
    session.commit().unwrap();

    let error = session
        .execute(
            "INSERT INTO pk_part VALUES (1, TIMESTAMP '2024-02-15 00:00:00')",
            &[],
        )
        .unwrap_err();
    assert!(matches!(error, DbError::UniqueViolation(_)));
    session.rollback().unwrap();
    assert_eq!(
        int_rows(
            session
                .execute("SELECT COUNT(*) FROM pk_part", &[])
                .unwrap()
        ),
        vec![1]
    );
}

#[test]
fn concurrent_partitioned_primary_key_collision_cannot_write_both_rows() {
    let engine = engine();
    let mut setup = session(&engine);
    setup
        .execute(
            "CREATE TABLE pk_part_race (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL) \
             PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))",
            &[],
        )
        .unwrap();

    let mut tasks = Vec::new();
    for month in 1..=2u32 {
        let engine = engine.clone();
        tasks.push(std::thread::spawn(move || {
            let mut session = engine.session(SessionConfig::oracle());
            let result = session.execute(
                &format!(
                    "INSERT INTO pk_part_race VALUES (1, TIMESTAMP '2024-{month:02}-15 00:00:00')"
                ),
                &[],
            );
            if result.is_ok() {
                session.commit()?;
            }
            result.map(|_| ())
        }));
    }
    let mut successes = 0;
    for task in tasks {
        match task.join().unwrap() {
            Ok(()) => successes += 1,
            Err(DbError::UniqueViolation(_) | DbError::SerializationConflict) => {}
            Err(error) => panic!("unexpected concurrent insert error: {error}"),
        }
    }
    assert_eq!(successes, 1);

    let mut check = session(&engine);
    assert_eq!(
        int_rows(
            check
                .execute("SELECT COUNT(*) FROM pk_part_race", &[])
                .unwrap(),
        ),
        vec![1]
    );
}

#[test]
fn dropped_partition_bucket_can_be_recreated_after_committed_drop() {
    let engine = engine();
    let mut session = session(&engine);
    let ddl = "CREATE TABLE drop_part (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL) \
               PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))";
    session.execute(ddl, &[]).unwrap();
    session
        .execute(
            "INSERT INTO drop_part VALUES (1, TIMESTAMP '2024-01-15 00:00:00')",
            &[],
        )
        .unwrap();
    session.commit().unwrap();
    session.execute("DROP TABLE drop_part", &[]).unwrap();

    session.execute(ddl, &[]).unwrap();
    session
        .execute(
            "INSERT INTO drop_part VALUES (1, TIMESTAMP '2024-01-15 00:00:00')",
            &[],
        )
        .unwrap();
    assert_eq!(
        int_rows(
            session
                .execute("SELECT COUNT(*) FROM drop_part", &[])
                .unwrap()
        ),
        vec![1]
    );
}

#[test]
fn committed_allocation_counters_and_sequence_state_survive_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("trixdb-data");

    {
        let engine = Engine::open(&path).unwrap();
        let mut session = session(&engine);
        session
            .execute("CREATE TABLE durable_rows (v INTEGER)", &[])
            .unwrap();
        session
            .execute("INSERT INTO durable_rows VALUES (10)", &[])
            .unwrap();
        session.execute("CREATE SEQUENCE durable_seq", &[]).unwrap();
        assert_eq!(
            int_rows(
                session
                    .execute("SELECT durable_seq.NEXTVAL FROM DUAL", &[])
                    .unwrap(),
            ),
            vec![1]
        );
        session.commit().unwrap();
    }

    {
        let engine = Engine::open(&path).unwrap();
        let mut session = session(&engine);
        session
            .execute("INSERT INTO durable_rows VALUES (20)", &[])
            .unwrap();
        session.commit().unwrap();
        assert_eq!(
            int_rows(
                session
                    .execute("SELECT _rowid FROM durable_rows ORDER BY _rowid", &[])
                    .unwrap(),
            ),
            vec![1, 2]
        );
        assert_eq!(
            int_rows(
                session
                    .execute("SELECT durable_seq.NEXTVAL FROM DUAL", &[])
                    .unwrap(),
            ),
            vec![2]
        );
        session
            .execute(
                "CREATE TABLE durable_second_table (id INTEGER PRIMARY KEY)",
                &[],
            )
            .unwrap();
        assert_eq!(
            int_rows(
                session
                    .execute("SELECT COUNT(*) FROM durable_rows", &[])
                    .unwrap(),
            ),
            vec![2]
        );
    }
}

#[test]
fn retention_releases_committed_unique_guard_values() {
    let engine = engine();
    let mut session = session(&engine);
    session
        .execute(
            "CREATE TABLE retention_unique (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL, email VARCHAR2(30) UNIQUE) \
             PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH')) \
             RETENTION (NUMTOYMINTERVAL(1, 'MONTH'))",
            &[],
        )
        .unwrap();
    session
        .execute(
            "INSERT INTO retention_unique VALUES (1, TIMESTAMP '2020-01-15 00:00:00', 'x')",
            &[],
        )
        .unwrap();
    session.commit().unwrap();
    assert_eq!(engine.run_retention_now().unwrap(), 1);
    session
        .execute(
            "INSERT INTO retention_unique VALUES (2, TIMESTAMP '2026-01-15 00:00:00', 'x')",
            &[],
        )
        .unwrap();
}

#[test]
fn sequence_rewrite_preserves_unicode_sql_text() {
    let engine = engine();
    let mut session = session(&engine);
    session
        .execute(
            "CREATE TABLE unicode_t (id INTEGER PRIMARY KEY, s VARCHAR2(100))",
            &[],
        )
        .unwrap();
    session
        .execute("INSERT INTO unicode_t VALUES (1, 'cafÃ© ðŸš€')", &[])
        .unwrap();
    assert_eq!(
        rows(session.execute("SELECT s FROM unicode_t", &[]).unwrap()),
        vec![vec![Value::Varchar("cafÃ© ðŸš€".into())]]
    );
}

#[test]
fn number_precision_accounts_for_scale_and_negative_scale_rounds() {
    let engine = engine();
    let mut session = session(&engine);
    session
        .execute("CREATE TABLE num_precision (v NUMBER(5,2))", &[])
        .unwrap();
    session
        .execute("INSERT INTO num_precision VALUES (999.99)", &[])
        .unwrap();
    session
        .execute("INSERT INTO num_precision VALUES (999.994)", &[])
        .unwrap();
    for sql in [
        "INSERT INTO num_precision VALUES (1000)",
        "INSERT INTO num_precision VALUES (999.995)",
    ] {
        let error = session.execute(sql, &[]).unwrap_err();
        assert!(
            matches!(
                error,
                DbError::OutOfRange {
                    domain: trixdb_core::RangeDomain::Decimal { .. },
                    ..
                }
            ) && trixdb_sql::oracle::code(&error) == 1438,
            "{sql}: {error}"
        );
    }

    // sqlparser 0.62 currently rejects a negative type modifier in SQL text
    // before execution (`NUMBER(5,-2)`), and parser.rs is outside this change's
    // ownership. Exercise the negative-scale coercion/precision semantics
    // directly through the type representation instead.
    let negative_scale = DataType::Decimal {
        precision: Some(5),
        scale: Some(-2),
    };
    let value = trixdb_ir::value::coerce_value(Value::Int64(123456), &negative_scale).unwrap();
    assert_eq!(value, Value::Int64(123_500));
    let overflow =
        trixdb_ir::value::coerce_value(Value::Int64(9999999), &negative_scale).unwrap_err();
    assert!(matches!(overflow, DbError::OutOfRange { .. }));
    assert_eq!(trixdb_sql::oracle::code(&overflow), 1438);
}

#[test]
fn background_retention_janitor_drops_expired_partition() {
    let engine = Engine::in_memory_with_options(EngineOptions {
        retention_janitor_interval: Some(std::time::Duration::from_millis(20)),
        ..Default::default()
    })
    .unwrap();
    let mut setup = session(&engine);
    setup
        .execute(
            "CREATE TABLE janitor_events (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL)              PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))              RETENTION (NUMTOYMINTERVAL(1, 'MONTH'))",
            &[],
        )
        .unwrap();
    setup
        .execute(
            "INSERT INTO janitor_events VALUES (1, TIMESTAMP '2020-01-15 00:00:00')",
            &[],
        )
        .unwrap();
    setup.commit().unwrap();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        let mut probe = session(&engine);
        let partition_count = int_rows(
            probe
                .execute(
                    "SELECT COUNT(*) FROM USER_TAB_PARTITIONS WHERE TABLE_NAME = 'JANITOR_EVENTS'",
                    &[],
                )
                .unwrap(),
        )[0];
        if partition_count == 0 {
            break;
        }
        assert!(
            std::time::Instant::now() <= deadline,
            "background janitor did not drop the expired partition in time"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    let mut probe = session(&engine);
    assert_eq!(
        int_rows(
            probe
                .execute("SELECT COUNT(*) FROM janitor_events", &[])
                .unwrap(),
        ),
        vec![0]
    );
}

#[test]
fn manual_truncate_partition_preserves_metadata_and_releases_unique_guards() {
    let engine = engine();
    let mut session = session(&engine);
    session
        .execute(
            "CREATE TABLE manual_trunc (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL, email VARCHAR2(30) UNIQUE) \
             PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))",
            &[],
        )
        .unwrap();
    session
        .execute(
            "INSERT INTO manual_trunc VALUES (1, TIMESTAMP '2020-01-15 00:00:00', 'jan@example')",
            &[],
        )
        .unwrap();
    session
        .execute(
            "INSERT INTO manual_trunc VALUES (2, TIMESTAMP '2020-02-15 00:00:00', 'feb@example')",
            &[],
        )
        .unwrap();
    session.commit().unwrap();

    session
        .execute("ALTER TABLE manual_trunc TRUNCATE PARTITION P_2020_01", &[])
        .unwrap();
    assert_eq!(
        int_rows(
            session
                .execute("SELECT COUNT(*) FROM manual_trunc", &[])
                .unwrap(),
        ),
        vec![1]
    );
    assert_eq!(
        int_rows(
            session
                .execute(
                    "SELECT COUNT(*) FROM USER_TAB_PARTITIONS WHERE TABLE_NAME = 'MANUAL_TRUNC'",
                    &[],
                )
                .unwrap(),
        ),
        vec![2]
    );

    // The truncated row's partition-zero unique guard must be gone even though
    // the partition itself remains registered.
    session
        .execute(
            "INSERT INTO manual_trunc VALUES (3, TIMESTAMP '2020-03-15 00:00:00', 'jan@example')",
            &[],
        )
        .unwrap();
}

#[test]
fn manual_drop_partition_removes_rows_metadata_and_allows_bucket_recreation() {
    let engine = engine();
    let mut session = session(&engine);
    session
        .execute(
            "CREATE TABLE manual_drop (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL, email VARCHAR2(30) UNIQUE) \
             PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))",
            &[],
        )
        .unwrap();
    session
        .execute(
            "INSERT INTO manual_drop VALUES (1, TIMESTAMP '2020-01-15 00:00:00', 'jan@example')",
            &[],
        )
        .unwrap();
    session.commit().unwrap();

    session
        .execute("ALTER TABLE manual_drop DROP PARTITION P_2020_01", &[])
        .unwrap();
    assert_eq!(
        int_rows(
            session
                .execute("SELECT COUNT(*) FROM manual_drop", &[])
                .unwrap(),
        ),
        vec![0]
    );
    assert_eq!(
        int_rows(
            session
                .execute(
                    "SELECT COUNT(*) FROM USER_TAB_PARTITIONS WHERE TABLE_NAME = 'MANUAL_DROP'",
                    &[],
                )
                .unwrap(),
        ),
        vec![0]
    );

    // Both the deterministic bucket guard and the row's cross-partition unique
    // guard must have been removed, allowing the same logical bucket/value to
    // be recreated.
    session
        .execute(
            "INSERT INTO manual_drop VALUES (2, TIMESTAMP '2020-01-20 00:00:00', 'jan@example')",
            &[],
        )
        .unwrap();
    session.commit().unwrap();
    assert_eq!(
        int_rows(
            session
                .execute("SELECT COUNT(*) FROM manual_drop", &[])
                .unwrap(),
        ),
        vec![1]
    );
    assert!(
        session
            .execute("ALTER TABLE manual_drop DROP PARTITION P_2020_02", &[])
            .is_err()
    );
}

#[test]
fn oracle_anchor_partition_is_optional_and_transition_anchors_buckets() {
    let engine = engine();
    let mut session = session(&engine);
    session
        .execute(
            "CREATE TABLE anchored_events (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL)              PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))              (PARTITION p0 VALUES LESS THAN (TIMESTAMP '2020-02-01 00:00:00'))              RETENTION (NUMTOYMINTERVAL(6, 'MONTH'))",
            &[],
        )
        .unwrap();
    session
        .execute(
            "INSERT INTO anchored_events VALUES              (1, TIMESTAMP '2019-05-10 00:00:00'),              (2, TIMESTAMP '2020-01-31 23:59:59')",
            &[],
        )
        .unwrap();
    session.commit().unwrap();
    assert_eq!(
        int_rows(
            session
                .execute(
                    "SELECT COUNT(*) FROM USER_TAB_PARTITIONS WHERE TABLE_NAME = 'ANCHORED_EVENTS'",
                    &[],
                )
                .unwrap(),
        ),
        vec![1]
    );

    // The transition bound itself belongs to the first automatic interval
    // partition rather than the explicit anchor partition.
    session
        .execute(
            "INSERT INTO anchored_events VALUES (3, TIMESTAMP '2020-02-01 00:00:00')",
            &[],
        )
        .unwrap();
    session.commit().unwrap();
    let partition_names = rows(
        session
            .execute(
                "SELECT PARTITION_NAME FROM USER_TAB_PARTITIONS                  WHERE TABLE_NAME = 'ANCHORED_EVENTS' ORDER BY PARTITION_POSITION",
                &[],
            )
            .unwrap(),
    );
    assert_eq!(
        partition_names,
        vec![
            vec![Value::Varchar("P0".into())],
            vec![Value::Varchar("P_2020_02".into())]
        ]
    );

    // Both pre-transition rows physically live in the anchor: dropping it
    // leaves only the boundary row in the automatic partition.
    session
        .execute("ALTER TABLE anchored_events DROP PARTITION P0", &[])
        .unwrap();
    assert_eq!(
        int_rows(
            session
                .execute("SELECT COUNT(*) FROM anchored_events", &[])
                .unwrap(),
        ),
        vec![1]
    );

    // A transition point need not fall on the epoch/calendar bucket grid:
    // automatic month buckets are anchored at the transition point itself.
    session
        .execute(
            "CREATE TABLE shifted_anchor (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL)              PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))              (PARTITION p0 VALUES LESS THAN (TIMESTAMP '2020-02-15 00:00:00'))",
            &[],
        )
        .unwrap();
    session
        .execute(
            "INSERT INTO shifted_anchor VALUES              (1, TIMESTAMP '2020-02-14 23:59:59'),              (2, TIMESTAMP '2020-03-14 23:59:59')",
            &[],
        )
        .unwrap();
    session.commit().unwrap();
    // The March 14 row shares the first automatic bucket [Feb 15, Mar 15),
    // so the table still has only the anchor plus one automatic partition.
    assert_eq!(
        int_rows(
            session
                .execute(
                    "SELECT COUNT(*) FROM USER_TAB_PARTITIONS WHERE TABLE_NAME = 'SHIFTED_ANCHOR'",
                    &[],
                )
                .unwrap(),
        ),
        vec![2]
    );
    session
        .execute(
            "INSERT INTO shifted_anchor VALUES (3, TIMESTAMP '2020-03-15 00:00:00')",
            &[],
        )
        .unwrap();
    session.commit().unwrap();
    assert_eq!(
        int_rows(
            session
                .execute(
                    "SELECT COUNT(*) FROM USER_TAB_PARTITIONS WHERE TABLE_NAME = 'SHIFTED_ANCHOR'",
                    &[],
                )
                .unwrap(),
        ),
        vec![3]
    );
}

#[test]
fn update_partition_key_moves_row_to_target_interval_partition() {
    let engine = engine();
    let mut session = session(&engine);
    session
        .execute(
            "CREATE TABLE moving_events (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL, email VARCHAR2(30) UNIQUE) \
             PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH')) ENABLE ROW MOVEMENT",
            &[],
        )
        .unwrap();
    session
        .execute(
            "INSERT INTO moving_events VALUES (1, TIMESTAMP '2020-01-15 00:00:00', 'move@example')",
            &[],
        )
        .unwrap();
    session.commit().unwrap();

    let result = session
        .execute(
            "UPDATE moving_events SET ts = TIMESTAMP '2020-02-20 00:00:00' WHERE id = 1",
            &[],
        )
        .unwrap();
    assert!(matches!(result.outcome, Outcome::Mutation(m) if m.affected == 1_u64));
    session.commit().unwrap();

    assert_eq!(
        int_rows(
            session
                .execute("SELECT COUNT(*) FROM moving_events", &[])
                .unwrap(),
        ),
        vec![1]
    );
    assert_eq!(
        int_rows(
            session
                .execute(
                    "SELECT COUNT(*) FROM moving_events WHERE ts >= TIMESTAMP '2020-02-01 00:00:00' AND ts < TIMESTAMP '2020-03-01 00:00:00'",
                    &[],
                )
                .unwrap(),
        ),
        vec![1]
    );
    assert_eq!(
        int_rows(
            session
                .execute(
                    "SELECT COUNT(*) FROM moving_events WHERE ts >= TIMESTAMP '2020-01-01 00:00:00' AND ts < TIMESTAMP '2020-02-01 00:00:00'",
                    &[],
                )
                .unwrap(),
        ),
        vec![0]
    );
    // The original January partition remains registered but empty, and the
    // update created February.
    assert_eq!(
        int_rows(
            session
                .execute(
                    "SELECT COUNT(*) FROM USER_TAB_PARTITIONS WHERE TABLE_NAME = 'MOVING_EVENTS'",
                    &[],
                )
                .unwrap(),
        ),
        vec![2]
    );
}

#[test]
fn cached_simple_selects_rebind_predicates_and_invalidate_on_ddl() {
    let engine = engine();
    let mut session = session(&engine);
    session
        .execute(
            "CREATE TABLE fast_t (id INTEGER PRIMARY KEY, branch INTEGER NOT NULL, name TEXT)",
            &[],
        )
        .unwrap();
    for (id, branch, name) in [(1, 10, "one"), (2, 20, "two"), (3, 20, "three")] {
        session
            .execute(
                "INSERT INTO fast_t (id, branch, name) VALUES (:1, :2, :3)",
                &[
                    Value::Int64(id),
                    Value::Int64(branch),
                    Value::Varchar(name.into()),
                ],
            )
            .unwrap();
    }
    session.commit().unwrap();

    let point_sql = "SELECT id, branch, name FROM fast_t WHERE id = $1";
    assert_eq!(
        rows(session.execute(point_sql, &[Value::Int64(1)]).unwrap()),
        vec![vec![
            Value::Int64(1),
            Value::Int64(10),
            Value::Varchar("one".into())
        ]]
    );
    assert_eq!(
        rows(session.execute(point_sql, &[Value::Int64(2)]).unwrap()),
        vec![vec![
            Value::Int64(2),
            Value::Int64(20),
            Value::Varchar("two".into())
        ]]
    );
    assert!(rows(session.execute(point_sql, &[Value::Null]).unwrap()).is_empty());

    // Dollar placeholders use named-bind first-use order. The cached simple
    // plan must preserve repeated/ordered bind assignment exactly.
    let reordered = "SELECT id FROM fast_t WHERE id = $id_bind AND branch = $branch_bind";
    assert_eq!(
        int_rows(
            session
                .execute(reordered, &[Value::Int64(2), Value::Int64(20)])
                .unwrap()
        ),
        vec![2]
    );

    assert_eq!(
        int_rows(
            session
                .execute("SELECT id FROM fast_t WHERE id <> $1", &[Value::Int64(2)])
                .unwrap()
        ),
        vec![1, 3]
    );
    assert_eq!(
        rows(
            session
                .execute(
                    "SELECT id, id FROM fast_t WHERE id = $1",
                    &[Value::Int64(2)]
                )
                .unwrap()
        ),
        vec![vec![Value::Int64(2), Value::Int64(2)]]
    );
    assert!(
        rows(
            session
                .execute(
                    "SELECT name FROM fast_t WHERE name = $1",
                    &[Value::Varchar(String::new())]
                )
                .unwrap()
        )
        .is_empty()
    );

    session.execute("DROP TABLE fast_t", &[]).unwrap();
    session
        .execute(
            "CREATE TABLE fast_t (branch INTEGER NOT NULL, id INTEGER PRIMARY KEY, name TEXT)",
            &[],
        )
        .unwrap();
    session
        .execute(
            "INSERT INTO fast_t (branch, id, name) VALUES (30, 4, 'four')",
            &[],
        )
        .unwrap();
    session.commit().unwrap();
    assert_eq!(
        rows(session.execute(point_sql, &[Value::Int64(4)]).unwrap()),
        vec![vec![
            Value::Int64(4),
            Value::Int64(30),
            Value::Varchar("four".into())
        ]]
    );
}

#[test]
fn cached_simple_selects_preserve_order_by_alias_and_source_columns() {
    let engine = engine();
    let mut session = session(&engine);
    session
        .execute(
            "CREATE TABLE fast_order_t (id INTEGER PRIMARY KEY, x INTEGER NOT NULL, payload INTEGER)",
            &[],
        )
        .unwrap();
    for (id, x, payload) in [(1, 30, 100), (2, 10, 200), (3, 20, 300)] {
        session
            .execute(
                "INSERT INTO fast_order_t VALUES (:1, :2, :3)",
                &[Value::Int64(id), Value::Int64(x), Value::Int64(payload)],
            )
            .unwrap();
    }
    session.commit().unwrap();

    // The projection alias X shadows the base-table column X in ORDER BY.
    // Execute twice so the second run definitely uses the cached simple plan.
    let alias_sql = "SELECT id AS x FROM fast_order_t ORDER BY x";
    for _ in 0..2 {
        assert_eq!(
            int_rows(session.execute(alias_sql, &[]).unwrap()),
            vec![1, 2, 3]
        );
    }

    let source_sql = "SELECT id FROM fast_order_t ORDER BY x DESC, id ASC";
    for _ in 0..2 {
        assert_eq!(
            int_rows(session.execute(source_sql, &[]).unwrap()),
            vec![1, 3, 2]
        );
    }

    let qualified_sql = "SELECT o.id FROM fast_order_t o ORDER BY o.x DESC";
    for _ in 0..2 {
        assert_eq!(
            int_rows(session.execute(qualified_sql, &[]).unwrap()),
            vec![1, 3, 2]
        );
    }
}

#[test]
fn indexed_inner_join_lookup_preserves_duplicate_and_null_semantics() {
    let engine = engine();
    let mut session = session(&engine);
    session
        .execute(
            "CREATE TABLE lookup_l (id INTEGER PRIMARY KEY, k INTEGER, side INTEGER)",
            &[],
        )
        .unwrap();
    session
        .execute(
            "CREATE TABLE lookup_r (id INTEGER PRIMARY KEY, l_id INTEGER, w INTEGER)",
            &[],
        )
        .unwrap();
    session
        .execute("CREATE INDEX lookup_r_lid_idx ON lookup_r(l_id)", &[])
        .unwrap();
    session
        .execute(
            "INSERT INTO lookup_l VALUES (1, 1, 10), (2, 2, 10), (3, NULL, 10), (4, 2, 20)",
            &[],
        )
        .unwrap();
    session
        .execute(
            "INSERT INTO lookup_r VALUES (1, 1, 100), (2, 1, 200), (3, 2, 300), (4, 3, 400), (5, NULL, 500)",
            &[],
        )
        .unwrap();
    session.commit().unwrap();

    assert_eq!(
        rows(session
            .execute(
                "SELECT l.k, COUNT(*) FROM lookup_l l JOIN lookup_r r ON r.l_id = l.k GROUP BY l.k ORDER BY l.k",
                &[],
            )
            .unwrap()),
        vec![
            vec![Value::Int64(1), Value::Int64(2)],
            vec![Value::Int64(2), Value::Int64(2)],
        ]
    );
    assert_eq!(
        int_rows(
            session
                .execute(
                    "SELECT COUNT(*) FROM lookup_l l JOIN lookup_r r ON r.l_id = l.k WHERE l.k = -1",
                    &[],
                )
                .unwrap(),
        ),
        vec![0]
    );
    assert_eq!(
        int_rows(
            session
                .execute(
                    "SELECT COUNT(*) FROM lookup_l l LEFT JOIN lookup_r r ON r.l_id = l.k",
                    &[],
                )
                .unwrap(),
        ),
        vec![5]
    );
}

#[test]
fn covering_join_lookup_reconstructs_exact_index_values() {
    let engine = engine();
    let mut session = session(&engine);
    session
        .execute(
            "CREATE TABLE cov_l (id INTEGER PRIMARY KEY, k INTEGER)",
            &[],
        )
        .unwrap();
    session
        .execute(
            "CREATE TABLE cov_r (id INTEGER PRIMARY KEY, l_id INTEGER, w INTEGER)",
            &[],
        )
        .unwrap();
    session
        .execute("CREATE INDEX cov_r_lid_idx ON cov_r(l_id)", &[])
        .unwrap();
    session
        .execute("INSERT INTO cov_l VALUES (1, 7), (2, 8), (3, 9)", &[])
        .unwrap();
    session
        .execute(
            "INSERT INTO cov_r VALUES (1, 7, 100), (2, 7, 200), (3, 8, 300), (4, 9, 400)",
            &[],
        )
        .unwrap();
    session.commit().unwrap();

    // The only right-side column needed is the indexed join key itself, so the
    // covering lookup reconstructs rows from index keys without base-row
    // probes. Reconstructed values must be exact: duplicates appear once per
    // matching right row and no unrelated key leaks in.
    assert_eq!(
        int_rows(
            session
                .execute(
                    "SELECT r.l_id FROM cov_l l JOIN cov_r r ON r.l_id = l.k ORDER BY r.l_id",
                    &[],
                )
                .unwrap(),
        ),
        vec![7, 7, 8, 9]
    );

    // VARCHAR keys round-trip through the exact key decoder, including empty
    // strings (NULL under Oracle semantics) and multi-byte UTF-8.
    session
        .execute(
            "CREATE TABLE cov_s (id INTEGER PRIMARY KEY, k VARCHAR(40))",
            &[],
        )
        .unwrap();
    session
        .execute(
            "CREATE TABLE cov_t (id INTEGER PRIMARY KEY, s_id VARCHAR(40), w INTEGER)",
            &[],
        )
        .unwrap();
    session
        .execute("CREATE INDEX cov_t_sid_idx ON cov_t(s_id)", &[])
        .unwrap();
    session
        .execute("INSERT INTO cov_s VALUES (1, 'hÃ©llo'), (2, 'plain')", &[])
        .unwrap();
    session
        .execute(
            "INSERT INTO cov_t VALUES (1, 'hÃ©llo', 1), (2, 'plain', 2), (3, 'other', 3)",
            &[],
        )
        .unwrap();
    session.commit().unwrap();
    let result = rows(
        session
            .execute(
                "SELECT t.s_id FROM cov_s s JOIN cov_t t ON t.s_id = s.k ORDER BY t.s_id",
                &[],
            )
            .unwrap(),
    );
    assert_eq!(
        result,
        vec![
            vec![Value::Varchar("hÃ©llo".into())],
            vec![Value::Varchar("plain".into())],
        ]
    );
}

use trixdb_sql::EngineExt as _;

/// Correlated aggregate subqueries folded per outer row on the direct path
/// agree with the same aggregates grouped over a join, in both dialects:
/// NULL arguments, a group with no rows, a group of only NULLs, text under
/// each dialect's ordering, and decimal sums and averages.
#[test]
fn correlated_aggregate_subqueries_match_grouped_aggregates() {
    for config in [SessionConfig::oracle(), SessionConfig::mysql()] {
        let engine = engine();
        let mut s = engine.session(config);
        s.execute("CREATE TABLE ag_g (id INT PRIMARY KEY)", &[])
            .unwrap();
        s.execute(
            "CREATE TABLE ag_t (id INT PRIMARY KEY, g INT, n DECIMAL(10,2), w VARCHAR(10))",
            &[],
        )
        .unwrap();
        s.execute("CREATE INDEX ag_t_g ON ag_t (g)", &[]).unwrap();
        s.execute("INSERT INTO ag_g VALUES (1), (2), (3), (4)", &[])
            .unwrap();
        s.execute(
            "INSERT INTO ag_t VALUES (1, 1, 2.50, 'b'), (2, 1, NULL, 'A'), (3, 1, 7.25, 'a'), \
             (4, 2, NULL, NULL), (5, 2, NULL, NULL), (6, 4, -1.00, 'Z'), (7, 4, 3.00, 'z')",
            &[],
        )
        .unwrap();
        for aggregate in [
            "MAX(n)", "MIN(n)", "SUM(n)", "AVG(n)", "COUNT(n)", "MAX(w)", "MIN(w)",
        ] {
            let correlated = rows(
                s.execute(
                    &format!(
                        "SELECT g.id, (SELECT {aggregate} FROM ag_t t WHERE t.g = g.id) \
                         FROM ag_g g ORDER BY g.id"
                    ),
                    &[],
                )
                .unwrap(),
            );
            let grouped = rows(
                s.execute(
                    &format!(
                        "SELECT g.id, {} FROM ag_g g LEFT JOIN ag_t t ON t.g = g.id \
                         GROUP BY g.id ORDER BY g.id",
                        aggregate.replace('(', "(t.")
                    ),
                    &[],
                )
                .unwrap(),
            );
            assert_eq!(correlated, grouped, "{aggregate}");
        }
    }
}
