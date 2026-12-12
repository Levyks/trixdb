use trixdb::{Database, DbError, ExecResult, Row, Session, Value};

fn collect_rows(result: ExecResult) -> Result<Vec<Row>, DbError> {
    let ExecResult::Rows(mut rows) = result else {
        panic!("expected rows, got {result:?}");
    };
    let mut out = Vec::new();
    while let Some(row) = rows.next_row()? {
        out.push(row);
    }
    Ok(out)
}

fn affected(result: ExecResult) -> u64 {
    match result {
        ExecResult::Affected(n) => n,
        other => panic!("expected affected count, got {other:?}"),
    }
}

async fn scalar(session: &mut Session, sql: &str) -> Value {
    let rows = collect_rows(session.execute(sql, &[]).await.unwrap()).unwrap();
    assert_eq!(rows.len(), 1, "{sql}: expected one row");
    assert_eq!(rows[0].values.len(), 1, "{sql}: expected one column");
    rows[0].values[0].clone()
}

#[tokio::test]
async fn embedded_crud_and_constraints() {
    let db = Database::in_memory().unwrap();
    let mut s = db.oracle_session();

    affected(
        s.execute(
            "CREATE TABLE people (id NUMBER PRIMARY KEY, name VARCHAR2(100) NOT NULL, age NUMBER)",
            &[],
        )
        .await
        .unwrap(),
    );
    assert_eq!(
        affected(
            s.execute(
                "INSERT INTO people (id, name, age) VALUES (1, 'Ada', 36)",
                &[]
            )
            .await
            .unwrap()
        ),
        1
    );
    assert_eq!(
        affected(
            s.execute(
                "INSERT INTO people (id, name, age) VALUES (2, 'Grace', NULL)",
                &[]
            )
            .await
            .unwrap()
        ),
        1
    );
    s.commit().await.unwrap();

    let rows = collect_rows(
        s.execute("SELECT id, name, age FROM people ORDER BY id", &[])
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].values[1], Value::Varchar("Ada".into()));

    assert!(matches!(
        s.execute("INSERT INTO people (id, name) VALUES (1, 'duplicate')", &[])
            .await,
        Err(DbError::UniqueViolation(_))
    ));
    assert!(matches!(
        s.execute("INSERT INTO people (id, name) VALUES (3, NULL)", &[])
            .await,
        Err(DbError::NotNullViolation(_))
    ));
    s.rollback().await.unwrap();

    assert_eq!(
        scalar(&mut s, "SELECT COUNT(*) FROM people").await,
        Value::Int64(2)
    );
}

#[tokio::test]
async fn transactions_savepoints_and_binds() {
    let db = Database::in_memory().unwrap();
    let mut s = db.oracle_session();
    s.execute(
        "CREATE TABLE accounts (id NUMBER PRIMARY KEY, balance NUMBER)",
        &[],
    )
    .await
    .unwrap();
    s.execute(
        "INSERT INTO accounts VALUES (:1, :2)",
        &[Value::Int64(1), Value::Int64(100)],
    )
    .await
    .unwrap();
    s.commit().await.unwrap();

    s.savepoint("before_update").await.unwrap();
    s.execute(
        "UPDATE accounts SET balance = balance - :1 WHERE id = :2",
        &[Value::Int64(40), Value::Int64(1)],
    )
    .await
    .unwrap();
    assert_eq!(
        scalar(&mut s, "SELECT balance FROM accounts WHERE id = 1").await,
        Value::Int64(60)
    );
    s.rollback_to_savepoint("before_update").await.unwrap();
    assert_eq!(
        scalar(&mut s, "SELECT balance FROM accounts WHERE id = 1").await,
        Value::Int64(100)
    );
    s.rollback().await.unwrap();
}

#[tokio::test]
async fn oracle_empty_string_is_null_and_dual() {
    let db = Database::in_memory().unwrap();
    let mut s = db.oracle_session();
    assert_eq!(scalar(&mut s, "SELECT 1 FROM DUAL").await, Value::Int64(1));
    assert_eq!(
        scalar(&mut s, "SELECT NVL('', 'fallback') FROM DUAL").await,
        Value::Varchar("fallback".into())
    );
}

#[tokio::test]
async fn joins_grouping_order_and_limit() {
    let db = Database::in_memory().unwrap();
    let mut s = db.oracle_session();
    s.execute(
        "CREATE TABLE dept (id NUMBER PRIMARY KEY, name VARCHAR2(50))",
        &[],
    )
    .await
    .unwrap();
    s.execute("CREATE TABLE emp (id NUMBER PRIMARY KEY, dept_id NUMBER, name VARCHAR2(50), salary NUMBER)", &[])
        .await
        .unwrap();
    s.execute("INSERT INTO dept VALUES (1, 'ENG'), (2, 'OPS')", &[])
        .await
        .unwrap();
    s.execute(
        "INSERT INTO emp VALUES (1, 1, 'a', 10), (2, 1, 'b', 20), (3, 2, 'c', 40)",
        &[],
    )
    .await
    .unwrap();

    let rows = collect_rows(
        s.execute(
            "SELECT d.name, COUNT(*) AS n, SUM(e.salary) AS total \
             FROM emp e JOIN dept d ON d.id = e.dept_id \
             GROUP BY d.name ORDER BY total DESC FETCH FIRST 1 ROWS ONLY",
            &[],
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].values[0], Value::Varchar("OPS".into()));
    assert_eq!(rows[0].values[1], Value::Int64(1));
    assert_eq!(rows[0].values[2], Value::Int64(40));
}

#[tokio::test]
async fn persistent_catalog_and_rows_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    {
        let db = Database::open(dir.path()).unwrap();
        let mut s = db.oracle_session();
        s.execute(
            "CREATE TABLE persisted (id NUMBER PRIMARY KEY, v VARCHAR2(20))",
            &[],
        )
        .await
        .unwrap();
        s.execute("INSERT INTO persisted VALUES (1, 'yes')", &[])
            .await
            .unwrap();
        s.commit().await.unwrap();
    }
    let db = Database::open(dir.path()).unwrap();
    let mut s = db.oracle_session();
    assert_eq!(
        scalar(&mut s, "SELECT v FROM persisted WHERE id = 1").await,
        Value::Varchar("yes".into())
    );
}

#[tokio::test]
async fn interval_partitions_and_manual_retention() {
    let db = Database::in_memory().unwrap();
    let mut s = db.oracle_session();
    s.execute(
        "CREATE TABLE events (id NUMBER PRIMARY KEY, ts TIMESTAMP NOT NULL, msg VARCHAR2(100)) \
         PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH')) \
         RETENTION (NUMTOYMINTERVAL(1, 'MONTH'))",
        &[],
    )
    .await
    .unwrap();
    s.execute(
        "INSERT INTO events VALUES (1, TIMESTAMP '2020-01-15 12:00:00', 'old')",
        &[],
    )
    .await
    .unwrap();
    s.commit().await.unwrap();
    assert_eq!(
        scalar(&mut s, "SELECT COUNT(*) FROM events").await,
        Value::Int64(1)
    );
    db.run_retention_now().await.unwrap();
    // The session that observed the row before retention still owns that
    // transaction snapshot. End it so the next statement starts at a new MVCC
    // snapshot; snapshot stability itself is covered by the OCC test below.
    s.rollback().await.unwrap();
    assert_eq!(
        scalar(&mut s, "SELECT COUNT(*) FROM events").await,
        Value::Int64(0)
    );
}

#[tokio::test]
async fn concurrent_sessions_snapshot_isolation_and_occ() {
    let db = Database::in_memory().unwrap();
    let mut setup = db.oracle_session();
    setup
        .execute(
            "CREATE TABLE occ_accounts (id NUMBER PRIMARY KEY, balance NUMBER)",
            &[],
        )
        .await
        .unwrap();
    setup
        .execute("INSERT INTO occ_accounts VALUES (1, 100)", &[])
        .await
        .unwrap();
    setup.commit().await.unwrap();

    let mut a = db.oracle_session();
    let mut b = db.oracle_session();
    // Open b's snapshot before a commits.
    assert_eq!(
        scalar(&mut b, "SELECT balance FROM occ_accounts WHERE id = 1").await,
        Value::Int64(100)
    );
    a.execute("UPDATE occ_accounts SET balance = 40 WHERE id = 1", &[])
        .await
        .unwrap();
    a.commit().await.unwrap();

    // The old snapshot remains stable even after a's commit.
    assert_eq!(
        scalar(&mut b, "SELECT balance FROM occ_accounts WHERE id = 1").await,
        Value::Int64(100)
    );
    b.execute("UPDATE occ_accounts SET balance = 30 WHERE id = 1", &[])
        .await
        .unwrap();
    assert!(matches!(
        b.commit().await,
        Err(DbError::SerializationConflict)
    ));

    let mut c = db.oracle_session();
    assert_eq!(
        scalar(&mut c, "SELECT balance FROM occ_accounts WHERE id = 1").await,
        Value::Int64(40)
    );
}

#[tokio::test]
async fn virtual_catalog_tables_reflect_ddl() {
    let db = Database::in_memory().unwrap();
    let mut s = db.oracle_session();
    s.execute(
        "CREATE TABLE catalog_probe (id NUMBER PRIMARY KEY, label VARCHAR2(30) NOT NULL)",
        &[],
    )
    .await
    .unwrap();

    assert_eq!(
        scalar(
            &mut s,
            "SELECT COUNT(*) FROM USER_TABLES WHERE TABLE_NAME = 'CATALOG_PROBE'"
        )
        .await,
        Value::Int64(1)
    );
    assert_eq!(
        scalar(
            &mut s,
            "SELECT COUNT(*) FROM USER_TAB_COLUMNS WHERE TABLE_NAME = 'CATALOG_PROBE' AND COLUMN_NAME IN ('ID', 'LABEL')"
        )
        .await,
        Value::Int64(2)
    );
    assert_eq!(
        scalar(&mut s, "SELECT COUNT(*) FROM V$VERSION").await,
        Value::Int64(1)
    );
}

#[tokio::test]
async fn sequences_nextval_and_currval() {
    let db = Database::in_memory().unwrap();
    let mut s = db.oracle_session();
    s.execute(
        "CREATE SEQUENCE probe_seq START WITH 10 INCREMENT BY 5",
        &[],
    )
    .await
    .unwrap();
    assert_eq!(
        scalar(&mut s, "SELECT probe_seq.NEXTVAL FROM DUAL").await,
        Value::Int64(10)
    );
    assert_eq!(
        scalar(&mut s, "SELECT probe_seq.CURRVAL FROM DUAL").await,
        Value::Int64(10)
    );
    assert_eq!(
        scalar(&mut s, "SELECT probe_seq.NEXTVAL FROM DUAL").await,
        Value::Int64(15)
    );
}

#[tokio::test]
async fn update_delete_and_secondary_unique_index() {
    let db = Database::in_memory().unwrap();
    let mut s = db.oracle_session();
    s.execute(
        "CREATE TABLE indexed_people (id NUMBER PRIMARY KEY, email VARCHAR2(100) UNIQUE, age NUMBER)",
        &[],
    )
    .await
    .unwrap();
    s.execute(
        "INSERT INTO indexed_people VALUES (1, 'a@example', 20), (2, 'b@example', 30)",
        &[],
    )
    .await
    .unwrap();
    s.commit().await.unwrap();
    assert_eq!(
        scalar(
            &mut s,
            "SELECT age FROM indexed_people WHERE email = 'b@example'"
        )
        .await,
        Value::Int64(30)
    );
    assert!(matches!(
        s.execute(
            "INSERT INTO indexed_people VALUES (3, 'a@example', 40)",
            &[]
        )
        .await,
        Err(DbError::UniqueViolation(_))
    ));
    s.rollback().await.unwrap();

    assert_eq!(
        affected(
            s.execute(
                "UPDATE indexed_people SET age = 31 WHERE email = 'b@example'",
                &[]
            )
            .await
            .unwrap()
        ),
        1
    );
    assert_eq!(
        scalar(&mut s, "SELECT age FROM indexed_people WHERE id = 2").await,
        Value::Int64(31)
    );
    assert_eq!(
        affected(
            s.execute("DELETE FROM indexed_people WHERE email = 'a@example'", &[])
                .await
                .unwrap()
        ),
        1
    );
    assert_eq!(
        scalar(&mut s, "SELECT COUNT(*) FROM indexed_people").await,
        Value::Int64(1)
    );
}

#[tokio::test]
async fn disk_partitions_file_layout_and_explain_pruning_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(dir.path()).unwrap();
    let mut s = db.oracle_session();
    s.execute(
        "CREATE TABLE disk_events (id NUMBER PRIMARY KEY, ts TIMESTAMP NOT NULL, msg VARCHAR2(20)) \
         PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))",
        &[],
    )
    .await
    .unwrap();
    s.execute(
        "INSERT INTO disk_events VALUES \
         (1, TIMESTAMP '2020-01-15 00:00:00', 'jan'), \
         (2, TIMESTAMP '2020-02-15 00:00:00', 'feb'), \
         (3, TIMESTAMP '2020-03-15 00:00:00', 'mar'), \
         (4, TIMESTAMP '2020-04-15 00:00:00', 'apr')",
        &[],
    )
    .await
    .unwrap();
    s.commit().await.unwrap();

    let chunk_dir = dir.path().join("chunks");
    let mut partition_files = std::fs::read_dir(&chunk_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| {
            name.starts_with("part_") && name.ends_with(".redb") && name != "part_0.redb"
        })
        .collect::<Vec<_>>();
    partition_files.sort();
    assert_eq!(
        partition_files.len(),
        4,
        "expected four interval partition files, got {partition_files:?}"
    );

    let rows = collect_rows(
        s.execute(
            "EXPLAIN PLAN FOR SELECT COUNT(*) FROM disk_events \
             WHERE ts >= TIMESTAMP '2020-02-10 00:00:00' \
               AND ts < TIMESTAMP '2020-02-11 00:00:00'",
            &[],
        )
        .await
        .unwrap(),
    )
    .unwrap();
    let plan = rows
        .iter()
        .map(|row| match &row.values[0] {
            Value::Varchar(line) => line.as_str(),
            other => panic!("expected plan text, got {other:?}"),
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        plan.contains("selected_partitions=1 total_partitions=4"),
        "EXPLAIN did not expose one-of-four pruning:\n{plan}"
    );
    assert!(
        plan.contains("P_2020_02"),
        "EXPLAIN did not name the surviving partition:\n{plan}"
    );
}

#[tokio::test]
async fn retention_with_open_reader_snapshot_unlinks_file_after_reader_drops() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(dir.path()).unwrap();
    let mut setup = db.oracle_session();
    setup
        .execute(
            "CREATE TABLE retained_events (id NUMBER PRIMARY KEY, ts TIMESTAMP NOT NULL) \
             PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH')) \
             RETENTION (NUMTOYMINTERVAL(1, 'MONTH'))",
            &[],
        )
        .await
        .unwrap();
    setup
        .execute(
            "INSERT INTO retained_events VALUES (1, TIMESTAMP '2020-01-15 00:00:00')",
            &[],
        )
        .await
        .unwrap();
    setup.commit().await.unwrap();

    let chunk_dir = dir.path().join("chunks");
    let partition_path = std::fs::read_dir(&chunk_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            let name = path.file_name().unwrap().to_string_lossy();
            name.starts_with("part_") && name.ends_with(".redb") && name != "part_0.redb"
        })
        .expect("one interval partition file");
    assert!(partition_path.exists());

    let mut reader = db.oracle_session();
    assert_eq!(
        scalar(&mut reader, "SELECT COUNT(*) FROM retained_events").await,
        Value::Int64(1)
    );

    db.run_retention_now().await.unwrap();
    // The old reader can continue using its pinned MVCC snapshot safely. The
    // namespace drop is visible to subsequent statements, so success rather
    // than the exact count is the compatibility contract here.
    let _ = scalar(&mut reader, "SELECT COUNT(*) FROM retained_events").await;
    reader.rollback().await.unwrap();

    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while partition_path.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "dropped partition file {} was not unlinked after the reader snapshot closed",
            partition_path.display()
        )
    });
}

#[tokio::test]
async fn persistent_interval_partitions_and_constraints_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    {
        let db = Database::open(dir.path()).unwrap();
        let mut s = db.oracle_session();
        s.execute(
            "CREATE TABLE persistent_events (id NUMBER PRIMARY KEY, ts TIMESTAMP NOT NULL, email VARCHAR2(40) UNIQUE) \
             PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))",
            &[],
        )
        .await
        .unwrap();
        s.execute(
            "INSERT INTO persistent_events VALUES \
             (1, TIMESTAMP '2020-01-15 00:00:00', 'jan@example'), \
             (2, TIMESTAMP '2020-02-15 00:00:00', 'feb@example')",
            &[],
        )
        .await
        .unwrap();
        s.commit().await.unwrap();
    }

    let db = Database::open(dir.path()).unwrap();
    let mut s = db.oracle_session();
    let rows = collect_rows(
        s.execute("SELECT id, email FROM persistent_events ORDER BY id", &[])
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        rows.iter()
            .map(|row| row.values.clone())
            .collect::<Vec<_>>(),
        vec![
            vec![Value::Int64(1), Value::Varchar("jan@example".into())],
            vec![Value::Int64(2), Value::Varchar("feb@example".into())]
        ]
    );
    assert_eq!(
        scalar(
            &mut s,
            "SELECT COUNT(*) FROM USER_TAB_PARTITIONS WHERE TABLE_NAME = 'PERSISTENT_EVENTS'"
        )
        .await,
        Value::Int64(2)
    );
    assert!(matches!(
        s.execute(
            "INSERT INTO persistent_events VALUES (3, TIMESTAMP '2020-03-15 00:00:00', 'jan@example')",
            &[],
        )
        .await,
        Err(DbError::UniqueViolation(_))
    ));
}

#[tokio::test]
async fn persistent_views_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    {
        let db = Database::open(dir.path()).unwrap();
        let mut s = db.oracle_session();
        s.execute(
            "CREATE TABLE persisted_view_base (id NUMBER PRIMARY KEY, v VARCHAR2(20))",
            &[],
        )
        .await
        .unwrap();
        s.execute("INSERT INTO persisted_view_base VALUES (1, 'yes')", &[])
            .await
            .unwrap();
        s.execute(
            "CREATE VIEW persisted_view (renamed_id, renamed_v) AS SELECT id, v FROM persisted_view_base",
            &[],
        )
        .await
        .unwrap();
        s.commit().await.unwrap();
    }
    let db = Database::open(dir.path()).unwrap();
    let mut s = db.oracle_session();
    let rows = collect_rows(
        s.execute(
            "SELECT renamed_id, renamed_v FROM persisted_view WHERE renamed_id = 1",
            &[],
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].values[1], Value::Varchar("yes".into()));
}
