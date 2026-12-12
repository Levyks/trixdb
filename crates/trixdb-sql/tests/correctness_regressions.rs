use trixdb_core::{DataType, DbError, Value};
use trixdb_sql::{Engine, EngineOptions, ExecResult, SessionConfig};

fn engine() -> Engine {
    Engine::in_memory().unwrap()
}

fn session(engine: &Engine) -> trixdb_sql::Session {
    engine.session(SessionConfig::oracle())
}

fn rows(result: ExecResult) -> Vec<Vec<Value>> {
    let ExecResult::Rows(rows) = result else {
        panic!("expected rows")
    };
    rows.into_rows().into_iter().map(|row| row.values).collect()
}

fn int_rows(result: ExecResult) -> Vec<i64> {
    rows(result)
        .into_iter()
        .map(|row| match row.first() {
            Some(Value::Int64(value)) => *value,
            other => panic!("expected integer row, got {other:?}"),
        })
        .collect()
}

#[tokio::test]
async fn nextval_survives_rollback_and_statement_failure() {
    let engine = engine();
    let mut session = session(&engine);
    session.execute("CREATE SEQUENCE s", &[]).await.unwrap();
    session
        .execute("CREATE TABLE seq_t (id INTEGER PRIMARY KEY)", &[])
        .await
        .unwrap();

    session
        .execute("INSERT INTO seq_t VALUES (s.NEXTVAL)", &[])
        .await
        .unwrap();
    session.rollback().await.unwrap();
    assert!(rows(session.execute("SELECT * FROM seq_t", &[]).await.unwrap()).is_empty());
    assert_eq!(
        int_rows(
            session
                .execute("SELECT s.NEXTVAL FROM DUAL", &[])
                .await
                .unwrap()
        ),
        vec![2]
    );

    // Row one receives the next sequence value and row two attempts duplicate
    // key 1 in the same statement. The statement savepoint removes both row
    // writes but must not reclaim the sequence allocation.
    session
        .execute("INSERT INTO seq_t VALUES (1)", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    let error = session
        .execute("INSERT INTO seq_t VALUES (s.NEXTVAL), (1)", &[])
        .await
        .unwrap_err();
    assert!(matches!(error, DbError::UniqueViolation(_)));
    assert_eq!(
        int_rows(
            session
                .execute("SELECT s.NEXTVAL FROM DUAL", &[])
                .await
                .unwrap()
        ),
        vec![4]
    );
}

#[tokio::test]
async fn currval_is_session_local() {
    let engine = engine();
    let mut first = session(&engine);
    let mut second = session(&engine);
    first.execute("CREATE SEQUENCE sc", &[]).await.unwrap();

    assert_eq!(
        int_rows(
            first
                .execute("SELECT sc.NEXTVAL FROM DUAL", &[])
                .await
                .unwrap()
        ),
        vec![1]
    );
    assert!(
        second
            .execute("SELECT sc.CURRVAL FROM DUAL", &[])
            .await
            .is_err()
    );
    assert_eq!(
        int_rows(
            first
                .execute("SELECT sc.CURRVAL FROM DUAL", &[])
                .await
                .unwrap()
        ),
        vec![1]
    );
}

#[tokio::test]
async fn concurrent_nextval_allocations_are_unique_and_do_not_conflict() {
    let engine = engine();
    let mut setup = session(&engine);
    setup.execute("CREATE SEQUENCE cs", &[]).await.unwrap();

    let mut tasks = Vec::new();
    for _ in 0..4 {
        let engine = engine.clone();
        tasks.push(tokio::spawn(async move {
            let mut session = engine.session(SessionConfig::oracle());
            let mut values = Vec::new();
            for _ in 0..5 {
                let result = session.execute("SELECT cs.NEXTVAL FROM DUAL", &[]).await?;
                values.extend(int_rows(result));
            }
            Ok::<Vec<i64>, DbError>(values)
        }));
    }
    let mut values = Vec::new();
    for task in tasks {
        values.extend(task.await.unwrap().unwrap());
    }
    values.sort_unstable();
    assert_eq!(values, (1..=20).collect::<Vec<_>>());
}

#[tokio::test]
async fn sequence_defaults_are_evaluated_per_insert_not_baked_at_ddl() {
    let engine = engine();
    let mut session = session(&engine);
    session.execute("CREATE SEQUENCE ds", &[]).await.unwrap();
    session
        .execute(
            "CREATE TABLE seq_default_t (id INTEGER DEFAULT ds.NEXTVAL PRIMARY KEY, v INTEGER)",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("INSERT INTO seq_default_t (v) VALUES (10)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO seq_default_t (v) VALUES (20)", &[])
        .await
        .unwrap();
    assert_eq!(
        rows(
            session
                .execute("SELECT id, v FROM seq_default_t ORDER BY id", &[])
                .await
                .unwrap()
        ),
        vec![
            vec![Value::Int64(1), Value::Int64(10)],
            vec![Value::Int64(2), Value::Int64(20)],
        ]
    );
}

#[tokio::test]
async fn concurrent_hidden_rowid_inserts_do_not_conflict_on_counter() {
    let engine = engine();
    let mut setup = session(&engine);
    setup
        .execute("CREATE TABLE rowid_t (v INTEGER)", &[])
        .await
        .unwrap();

    let mut tasks = Vec::new();
    for i in 0..16 {
        let engine = engine.clone();
        tasks.push(tokio::spawn(async move {
            let mut session = engine.session(SessionConfig::oracle());
            session
                .execute(&format!("INSERT INTO rowid_t VALUES ({i})"), &[])
                .await?;
            session.commit().await
        }));
    }
    for task in tasks {
        task.await.unwrap().unwrap();
    }

    let mut check = session(&engine);
    let rowids = int_rows(
        check
            .execute("SELECT _rowid FROM rowid_t ORDER BY _rowid", &[])
            .await
            .unwrap(),
    );
    assert_eq!(rowids, (1..=16).collect::<Vec<_>>());
}

#[tokio::test]
async fn concurrent_independent_ddl_and_partition_allocation_do_not_conflict() {
    let engine = engine();
    let mut tasks = Vec::new();
    for i in 0..8 {
        let engine = engine.clone();
        tasks.push(tokio::spawn(async move {
            let mut session = engine.session(SessionConfig::oracle());
            session
                .execute(
                    &format!("CREATE TABLE concurrent_ddl_{i} (id INTEGER PRIMARY KEY)"),
                    &[],
                )
                .await
        }));
    }
    for task in tasks {
        task.await.unwrap().unwrap();
    }

    let mut setup = session(&engine);
    setup
        .execute(
            "CREATE TABLE concurrent_part_t (id INTEGER, ts TIMESTAMP NOT NULL) \
             PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))",
            &[],
        )
        .await
        .unwrap();
    let mut tasks = Vec::new();
    for month in 1..=8u32 {
        let engine = engine.clone();
        tasks.push(tokio::spawn(async move {
            let mut session = engine.session(SessionConfig::oracle());
            session
                .execute(
                    &format!(
                        "INSERT INTO concurrent_part_t VALUES ({month}, TIMESTAMP '2024-{month:02}-15 00:00:00')"
                    ),
                    &[],
                )
                .await?;
            session.commit().await
        }));
    }
    for task in tasks {
        task.await.unwrap().unwrap();
    }

    let mut check = session(&engine);
    assert_eq!(
        int_rows(
            check
                .execute("SELECT COUNT(*) FROM concurrent_part_t", &[])
                .await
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
            .await
            .unwrap()),
        vec![8]
    );
}

#[tokio::test]
async fn partitioned_primary_key_is_unique_across_buckets() {
    let engine = engine();
    let mut session = session(&engine);
    session
        .execute(
            "CREATE TABLE pk_part (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL) \
             PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))",
            &[],
        )
        .await
        .unwrap();
    session
        .execute(
            "INSERT INTO pk_part VALUES (1, TIMESTAMP '2024-01-15 00:00:00')",
            &[],
        )
        .await
        .unwrap();
    session.commit().await.unwrap();

    let error = session
        .execute(
            "INSERT INTO pk_part VALUES (1, TIMESTAMP '2024-02-15 00:00:00')",
            &[],
        )
        .await
        .unwrap_err();
    assert!(matches!(error, DbError::UniqueViolation(_)));
    session.rollback().await.unwrap();
    assert_eq!(
        int_rows(
            session
                .execute("SELECT COUNT(*) FROM pk_part", &[])
                .await
                .unwrap()
        ),
        vec![1]
    );
}

#[tokio::test]
async fn concurrent_partitioned_primary_key_collision_cannot_write_both_rows() {
    let engine = engine();
    let mut setup = session(&engine);
    setup
        .execute(
            "CREATE TABLE pk_part_race (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL) \
             PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))",
            &[],
        )
        .await
        .unwrap();

    let mut tasks = Vec::new();
    for month in 1..=2u32 {
        let engine = engine.clone();
        tasks.push(tokio::spawn(async move {
            let mut session = engine.session(SessionConfig::oracle());
            let result = session
                .execute(
                    &format!(
                        "INSERT INTO pk_part_race VALUES (1, TIMESTAMP '2024-{month:02}-15 00:00:00')"
                    ),
                    &[],
                )
                .await;
            if result.is_ok() {
                session.commit().await?;
            }
            result.map(|_| ())
        }));
    }
    let mut successes = 0;
    for task in tasks {
        match task.await.unwrap() {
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
                .await
                .unwrap(),
        ),
        vec![1]
    );
}

#[tokio::test]
async fn dropped_partition_bucket_can_be_recreated_after_committed_drop() {
    let engine = engine();
    let mut session = session(&engine);
    let ddl = "CREATE TABLE drop_part (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL) \
               PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))";
    session.execute(ddl, &[]).await.unwrap();
    session
        .execute(
            "INSERT INTO drop_part VALUES (1, TIMESTAMP '2024-01-15 00:00:00')",
            &[],
        )
        .await
        .unwrap();
    session.commit().await.unwrap();
    session.execute("DROP TABLE drop_part", &[]).await.unwrap();

    session.execute(ddl, &[]).await.unwrap();
    session
        .execute(
            "INSERT INTO drop_part VALUES (1, TIMESTAMP '2024-01-15 00:00:00')",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        int_rows(
            session
                .execute("SELECT COUNT(*) FROM drop_part", &[])
                .await
                .unwrap()
        ),
        vec![1]
    );
}

#[tokio::test]
async fn committed_allocation_counters_and_sequence_state_survive_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("trixdb-data");

    {
        let engine = Engine::open(&path).unwrap();
        let mut session = session(&engine);
        session
            .execute("CREATE TABLE durable_rows (v INTEGER)", &[])
            .await
            .unwrap();
        session
            .execute("INSERT INTO durable_rows VALUES (10)", &[])
            .await
            .unwrap();
        session
            .execute("CREATE SEQUENCE durable_seq", &[])
            .await
            .unwrap();
        assert_eq!(
            int_rows(
                session
                    .execute("SELECT durable_seq.NEXTVAL FROM DUAL", &[])
                    .await
                    .unwrap(),
            ),
            vec![1]
        );
        session.commit().await.unwrap();
    }

    {
        let engine = Engine::open(&path).unwrap();
        let mut session = session(&engine);
        session
            .execute("INSERT INTO durable_rows VALUES (20)", &[])
            .await
            .unwrap();
        session.commit().await.unwrap();
        assert_eq!(
            int_rows(
                session
                    .execute("SELECT _rowid FROM durable_rows ORDER BY _rowid", &[])
                    .await
                    .unwrap(),
            ),
            vec![1, 2]
        );
        assert_eq!(
            int_rows(
                session
                    .execute("SELECT durable_seq.NEXTVAL FROM DUAL", &[])
                    .await
                    .unwrap(),
            ),
            vec![2]
        );
        session
            .execute(
                "CREATE TABLE durable_second_table (id INTEGER PRIMARY KEY)",
                &[],
            )
            .await
            .unwrap();
        assert_eq!(
            int_rows(
                session
                    .execute("SELECT COUNT(*) FROM durable_rows", &[])
                    .await
                    .unwrap(),
            ),
            vec![2]
        );
    }
}

#[tokio::test]
async fn retention_releases_committed_unique_guard_values() {
    let engine = engine();
    let mut session = session(&engine);
    session
        .execute(
            "CREATE TABLE retention_unique (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL, email VARCHAR2(30) UNIQUE) \
             PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH')) \
             RETENTION (NUMTOYMINTERVAL(1, 'MONTH'))",
            &[],
        )
        .await
        .unwrap();
    session
        .execute(
            "INSERT INTO retention_unique VALUES (1, TIMESTAMP '2020-01-15 00:00:00', 'x')",
            &[],
        )
        .await
        .unwrap();
    session.commit().await.unwrap();
    assert_eq!(engine.run_retention_now().await.unwrap(), 1);
    session
        .execute(
            "INSERT INTO retention_unique VALUES (2, TIMESTAMP '2026-01-15 00:00:00', 'x')",
            &[],
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn sequence_rewrite_preserves_unicode_sql_text() {
    let engine = engine();
    let mut session = session(&engine);
    session
        .execute(
            "CREATE TABLE unicode_t (id INTEGER PRIMARY KEY, s VARCHAR2(100))",
            &[],
        )
        .await
        .unwrap();
    session
        .execute("INSERT INTO unicode_t VALUES (1, 'café 🚀')", &[])
        .await
        .unwrap();
    assert_eq!(
        rows(
            session
                .execute("SELECT s FROM unicode_t", &[])
                .await
                .unwrap()
        ),
        vec![vec![Value::Varchar("café 🚀".into())]]
    );
}

#[tokio::test]
async fn number_precision_accounts_for_scale_and_negative_scale_rounds() {
    let engine = engine();
    let mut session = session(&engine);
    session
        .execute("CREATE TABLE num_precision (v NUMBER(5,2))", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO num_precision VALUES (999.99)", &[])
        .await
        .unwrap();
    session
        .execute("INSERT INTO num_precision VALUES (999.994)", &[])
        .await
        .unwrap();
    for sql in [
        "INSERT INTO num_precision VALUES (1000)",
        "INSERT INTO num_precision VALUES (999.995)",
    ] {
        let error = session.execute(sql, &[]).await.unwrap_err();
        assert!(matches!(error, DbError::Constraint(_)), "{sql}: {error}");
    }

    // sqlparser 0.62 currently rejects a negative type modifier in SQL text
    // before execution (`NUMBER(5,-2)`), and parser.rs is outside this change's
    // ownership. Exercise the negative-scale coercion/precision semantics
    // directly through the type representation instead.
    let negative_scale = DataType::Decimal {
        precision: Some(5),
        scale: Some(-2),
    };
    let Value::Decimal(value) =
        trixdb_sql::values::coerce_value(Value::Int64(123456), &negative_scale).unwrap()
    else {
        panic!("expected decimal negative-scale value")
    };
    assert_eq!(value.to_string(), "123500");
    assert!(matches!(
        trixdb_sql::values::coerce_value(Value::Int64(9999999), &negative_scale),
        Err(DbError::Constraint(_))
    ));
}

#[tokio::test]
async fn background_retention_janitor_drops_expired_partition() {
    let engine = Engine::in_memory_with_options(EngineOptions {
        retention_janitor_interval: Some(std::time::Duration::from_millis(20)),
    })
    .unwrap();
    let mut setup = session(&engine);
    setup
        .execute(
            "CREATE TABLE janitor_events (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL)              PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))              RETENTION (NUMTOYMINTERVAL(1, 'MONTH'))",
            &[],
        )
        .await
        .unwrap();
    setup
        .execute(
            "INSERT INTO janitor_events VALUES (1, TIMESTAMP '2020-01-15 00:00:00')",
            &[],
        )
        .await
        .unwrap();
    setup.commit().await.unwrap();

    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let mut probe = session(&engine);
            let partition_count = int_rows(
                probe
                    .execute(
                        "SELECT COUNT(*) FROM USER_TAB_PARTITIONS WHERE TABLE_NAME = 'JANITOR_EVENTS'",
                        &[],
                    )
                    .await
                    .unwrap(),
            )[0];
            if partition_count == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("background janitor did not drop the expired partition in time");

    let mut probe = session(&engine);
    assert_eq!(
        int_rows(
            probe
                .execute("SELECT COUNT(*) FROM janitor_events", &[])
                .await
                .unwrap(),
        ),
        vec![0]
    );
}

#[tokio::test]
async fn manual_truncate_partition_preserves_metadata_and_releases_unique_guards() {
    let engine = engine();
    let mut session = session(&engine);
    session
        .execute(
            "CREATE TABLE manual_trunc (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL, email VARCHAR2(30) UNIQUE) \
             PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))",
            &[],
        )
        .await
        .unwrap();
    session
        .execute(
            "INSERT INTO manual_trunc VALUES (1, TIMESTAMP '2020-01-15 00:00:00', 'jan@example')",
            &[],
        )
        .await
        .unwrap();
    session
        .execute(
            "INSERT INTO manual_trunc VALUES (2, TIMESTAMP '2020-02-15 00:00:00', 'feb@example')",
            &[],
        )
        .await
        .unwrap();
    session.commit().await.unwrap();

    session
        .execute("ALTER TABLE manual_trunc TRUNCATE PARTITION P_2020_01", &[])
        .await
        .unwrap();
    assert_eq!(
        int_rows(
            session
                .execute("SELECT COUNT(*) FROM manual_trunc", &[])
                .await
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
                .await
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
        .await
        .unwrap();
}

#[tokio::test]
async fn manual_drop_partition_removes_rows_metadata_and_allows_bucket_recreation() {
    let engine = engine();
    let mut session = session(&engine);
    session
        .execute(
            "CREATE TABLE manual_drop (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL, email VARCHAR2(30) UNIQUE) \
             PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))",
            &[],
        )
        .await
        .unwrap();
    session
        .execute(
            "INSERT INTO manual_drop VALUES (1, TIMESTAMP '2020-01-15 00:00:00', 'jan@example')",
            &[],
        )
        .await
        .unwrap();
    session.commit().await.unwrap();

    session
        .execute("ALTER TABLE manual_drop DROP PARTITION P_2020_01", &[])
        .await
        .unwrap();
    assert_eq!(
        int_rows(
            session
                .execute("SELECT COUNT(*) FROM manual_drop", &[])
                .await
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
                .await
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
        .await
        .unwrap();
    session.commit().await.unwrap();
    assert_eq!(
        int_rows(
            session
                .execute("SELECT COUNT(*) FROM manual_drop", &[])
                .await
                .unwrap(),
        ),
        vec![1]
    );
    assert!(
        session
            .execute("ALTER TABLE manual_drop DROP PARTITION P_2020_02", &[])
            .await
            .is_err()
    );
}

#[tokio::test]
async fn oracle_anchor_partition_is_optional_and_transition_anchors_buckets() {
    let engine = engine();
    let mut session = session(&engine);
    session
        .execute(
            "CREATE TABLE anchored_events (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL)              PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))              (PARTITION p0 VALUES LESS THAN (TIMESTAMP '2020-02-01 00:00:00'))              RETENTION (NUMTOYMINTERVAL(6, 'MONTH'))",
            &[],
        )
        .await
        .unwrap();
    session
        .execute(
            "INSERT INTO anchored_events VALUES              (1, TIMESTAMP '2019-05-10 00:00:00'),              (2, TIMESTAMP '2020-01-31 23:59:59')",
            &[],
        )
        .await
        .unwrap();
    session.commit().await.unwrap();
    assert_eq!(
        int_rows(
            session
                .execute(
                    "SELECT COUNT(*) FROM USER_TAB_PARTITIONS WHERE TABLE_NAME = 'ANCHORED_EVENTS'",
                    &[],
                )
                .await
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
        .await
        .unwrap();
    session.commit().await.unwrap();
    let partition_names = rows(
        session
            .execute(
                "SELECT PARTITION_NAME FROM USER_TAB_PARTITIONS                  WHERE TABLE_NAME = 'ANCHORED_EVENTS' ORDER BY PARTITION_POSITION",
                &[],
            )
            .await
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
        .await
        .unwrap();
    assert_eq!(
        int_rows(
            session
                .execute("SELECT COUNT(*) FROM anchored_events", &[])
                .await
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
        .await
        .unwrap();
    session
        .execute(
            "INSERT INTO shifted_anchor VALUES              (1, TIMESTAMP '2020-02-14 23:59:59'),              (2, TIMESTAMP '2020-03-14 23:59:59')",
            &[],
        )
        .await
        .unwrap();
    session.commit().await.unwrap();
    // The March 14 row shares the first automatic bucket [Feb 15, Mar 15),
    // so the table still has only the anchor plus one automatic partition.
    assert_eq!(
        int_rows(
            session
                .execute(
                    "SELECT COUNT(*) FROM USER_TAB_PARTITIONS WHERE TABLE_NAME = 'SHIFTED_ANCHOR'",
                    &[],
                )
                .await
                .unwrap(),
        ),
        vec![2]
    );
    session
        .execute(
            "INSERT INTO shifted_anchor VALUES (3, TIMESTAMP '2020-03-15 00:00:00')",
            &[],
        )
        .await
        .unwrap();
    session.commit().await.unwrap();
    assert_eq!(
        int_rows(
            session
                .execute(
                    "SELECT COUNT(*) FROM USER_TAB_PARTITIONS WHERE TABLE_NAME = 'SHIFTED_ANCHOR'",
                    &[],
                )
                .await
                .unwrap(),
        ),
        vec![3]
    );
}

#[tokio::test]
async fn update_partition_key_moves_row_to_target_interval_partition() {
    let engine = engine();
    let mut session = session(&engine);
    session
        .execute(
            "CREATE TABLE moving_events (id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL, email VARCHAR2(30) UNIQUE) \
             PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))",
            &[],
        )
        .await
        .unwrap();
    session
        .execute(
            "INSERT INTO moving_events VALUES (1, TIMESTAMP '2020-01-15 00:00:00', 'move@example')",
            &[],
        )
        .await
        .unwrap();
    session.commit().await.unwrap();

    let result = session
        .execute(
            "UPDATE moving_events SET ts = TIMESTAMP '2020-02-20 00:00:00' WHERE id = 1",
            &[],
        )
        .await
        .unwrap();
    assert!(matches!(result, ExecResult::Affected(1)));
    session.commit().await.unwrap();

    assert_eq!(
        int_rows(
            session
                .execute("SELECT COUNT(*) FROM moving_events", &[])
                .await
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
                .await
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
                .await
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
                .await
                .unwrap(),
        ),
        vec![2]
    );
}
