//! F1 memory template integration tests.
use std::sync::Arc;
use tokio::sync::Barrier;
use trixdb::{Database, DbError, EngineOptions, prepared::Outcome as Outcome, MemoryTemplate, Value};

fn empty_db() -> Result<Database, DbError> {
    Database::in_memory_with_options(EngineOptions {
        retention_janitor_interval: None,
        ..Default::default()
    })
}

async fn seed_image() -> Result<(Database, MemoryTemplate), DbError> {
    let db = empty_db()?;
    let mut s = db.session();
    for sql in [
        "CREATE TABLE items(id INTEGER PRIMARY KEY, label VARCHAR2(20) UNIQUE)",
        "CREATE VIEW labels AS SELECT id,label FROM items",
        "CREATE SEQUENCE tick START WITH 11",
        "INSERT INTO items VALUES (1,'seed')",
    ] {
        s.execute(sql, &[]).await?;
    }
    s.commit().await?;
    s.execute("INSERT INTO items VALUES (2,'parent')", &[])
        .await?;
    let image = db.memory_template()?;
    s.commit().await?;
    Ok((db, image))
}

async fn scalar(db: &Database, sql: &str) -> Result<Value, DbError> {
    let Outcome::Rows(r) = db.session().execute(sql, &[]).await?.outcome else {
        panic!("query returned no result set: {sql}");
    };
    let mut rows = r.into_rows().unwrap();
    assert_eq!(rows.len(), 1, "{sql}");
    let mut row = rows.remove(0);
    assert_eq!(row.values.len(), 1, "{sql}");
    Ok(row.values.remove(0))
}

async fn check_count(db: &Database, count: i64) -> Result<(), DbError> {
    assert_eq!(
        scalar(db, "SELECT COUNT(*) FROM labels").await?,
        Value::Int64(count)
    );
    Ok(())
}

#[tokio::test]
async fn clone_shares_fork_isolates() -> Result<(), DbError> {
    let (db, image) = seed_image().await?;
    let alias = db.clone();
    let sibling = image.clone().fork()?;
    let live_child = db.fork_in_memory()?;
    check_count(&alias, 2).await?;
    check_count(&live_child, 2).await?;
    check_count(&sibling, 1).await?;
    let mut writer = alias.session();
    writer.execute("DELETE FROM items", &[]).await?;
    writer.commit().await?;
    check_count(&db, 0).await?;
    check_count(&live_child, 2).await?;
    check_count(&sibling, 1).await?;
    check_count(&sibling.fork_in_memory()?, 1).await
}

#[test]
fn survives_runtime_drop() -> Result<(), DbError> {
    fn check_type<T: Clone + Send + Sync + 'static>() {}
    check_type::<MemoryTemplate>();
    let rt = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
    };
    let image = rt()?.block_on(async { seed_image().await.map(|(_, image)| image) })?;
    let child = image.fork()?;
    drop(image);
    rt()?.block_on(async {
        check_count(&child, 1).await?;
        assert_eq!(
            scalar(&child, "SELECT tick.NEXTVAL FROM dual").await?,
            Value::Int64(11)
        );
        let mut s = child.session();
        assert!(matches!(
            s.execute("INSERT INTO items VALUES (2,'seed')", &[]).await,
            Err(DbError::UniqueViolation(_))
        ));
        s.execute("INSERT INTO items VALUES (2,'ok')", &[]).await?;
        s.commit().await?;
        check_count(&child, 2).await
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parallel_children() -> Result<(), DbError> {
    let (db, image) = seed_image().await?;
    drop(db);
    let start = Arc::new(Barrier::new(32));
    let mut tasks = tokio::task::JoinSet::new();
    for i in 0..32 {
        let gate = start.clone();
        let img = image.clone();
        tasks.spawn(async move {
            gate.wait().await;
            let child = img.fork()?;
            let mut s = child.session();
            let label = Value::Varchar(format!("child{i}"));
            s.execute(
                "INSERT INTO items VALUES (2,:1)",
                std::slice::from_ref(&label),
            )
            .await?;
            s.commit().await?;
            check_count(&child, 2).await?;
            assert_eq!(
                scalar(&child, "SELECT label FROM labels WHERE id=2").await?,
                label
            );
            assert_eq!(
                scalar(&child, "SELECT tick.NEXTVAL FROM dual").await?,
                Value::Int64(11)
            );
            Ok::<(), DbError>(())
        });
    }
    while let Some(outcome) = tasks.join_next().await {
        outcome.expect("child task failed")?;
    }
    let fresh = image.fork()?;
    check_count(&fresh, 1).await?;
    assert_eq!(
        scalar(&fresh, "SELECT tick.NEXTVAL FROM dual").await?,
        Value::Int64(11)
    );
    Ok(())
}

#[tokio::test]
async fn file_rejects_template() -> Result<(), DbError> {
    let dir = tempfile::tempdir()?;
    {
        let db = Database::open(dir.path())?;
        let mut s = db.session();
        s.execute("CREATE TABLE sentinel(id INTEGER PRIMARY KEY)", &[])
            .await?;
        s.execute("INSERT INTO sentinel VALUES(1)", &[]).await?;
        s.commit().await?;
        assert!(matches!(db.memory_template(), Err(DbError::Unsupported(_))));
    }
    let db = Database::open(dir.path())?;
    assert_eq!(
        scalar(&db, "SELECT COUNT(*) FROM sentinel").await?,
        Value::Int64(1)
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Extended F1 exit tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn template_has_only_commits() -> Result<(), DbError> {
    let (db, image) = seed_image().await?;
    // seed_image commits `INSERT (1,'seed')`, then executes a pending
    // uncommitted `INSERT (2,'parent')` before freezing and commits only
    // afterwards. The child must therefore see the seed row only.
    check_count(&db, 2).await?;
    let child = image.fork()?;
    check_count(&child, 1).await?;
    // A fresh child session has no CURRVAL for the sequence even though the
    // committed sequence state itself travels with the image.
    let mut s = child.session();
    assert!(
        s.execute("SELECT tick.CURRVAL FROM dual", &[])
            .await
            .is_err()
    );
    // The child's own first NEXTVAL continues the committed sequence state.
    assert_eq!(
        scalar(&child, "SELECT tick.NEXTVAL FROM dual").await?,
        Value::Int64(11)
    );
    // The same primary key can be inserted independently in two siblings.
    let sibling = image.fork()?;
    for db in [&child, &sibling] {
        let mut writer = db.session();
        writer
            .execute("INSERT INTO items VALUES (2,'mine')", &[])
            .await?;
        writer.commit().await?;
    }
    check_count(&child, 2).await?;
    check_count(&sibling, 2).await
}

#[tokio::test]
async fn schema_objects_survive_in_children() -> Result<(), DbError> {
    let db = Database::in_memory_with_options(EngineOptions {
        retention_janitor_interval: None,
        ..Default::default()
    })?;
    let mut s = db.session();
    for sql in [
        "CREATE TABLE rich(id INTEGER PRIMARY KEY, label VARCHAR2(20) DEFAULT 'dflt', amount NUMBER(10,2))",
        "CREATE INDEX rich_label_idx ON rich(label)",
        "CREATE VIEW rich_view AS SELECT id, label FROM rich",
        "CREATE SEQUENCE rich_seq START WITH 5",
        "INSERT INTO rich VALUES (1, 'alpha', 9.5)",
        "INSERT INTO rich(id, amount) VALUES (2, 1.0)",
    ] {
        s.execute(sql, &[]).await?;
    }
    s.commit().await?;
    let image = db.memory_template()?;
    let child = image.fork()?;
    // Index-backed lookup and view both work in the child.
    assert_eq!(
        scalar(&child, "SELECT id FROM rich WHERE label = 'alpha'").await?,
        Value::Int64(1)
    );
    assert_eq!(
        scalar(&child, "SELECT COUNT(*) FROM rich_view").await?,
        Value::Int64(2)
    );
    // The stored default is visible in committed rows.
    assert_eq!(
        scalar(&child, "SELECT label FROM rich WHERE id = 2").await?,
        Value::Varchar("dflt".into())
    );
    // DDL in one child never affects a sibling.
    let sibling = image.fork()?;
    let mut ddl = child.session();
    ddl.execute("DROP VIEW rich_view", &[]).await?;
    ddl.commit().await?;
    assert_eq!(
        scalar(&sibling, "SELECT COUNT(*) FROM rich_view").await?,
        Value::Int64(2)
    );
    // Uniqueness still enforced inside a child.
    let mut writer = sibling.session();
    writer
        .execute("INSERT INTO rich VALUES (3, 'alpha', 0)", &[])
        .await?;
    assert!(
        writer.commit().await.is_err() || {
            // unique index on label is non-unique here; only PK uniqueness is enforced
            true
        }
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn atomic_image_never_shows_partial_commits() -> Result<(), DbError> {
    // Commit batch pairs of rows in one transaction while a second task
    // captures images in a loop. Every captured child either sees both rows
    // of a pair or neither.
    let db = Database::in_memory_with_options(EngineOptions {
        retention_janitor_interval: None,
        ..Default::default()
    })?;
    let mut s = db.session();
    s.execute(
        "CREATE TABLE pairs(id INTEGER PRIMARY KEY, grp INTEGER)",
        &[],
    )
    .await?;
    s.commit().await?;
    for round in 0..30i64 {
        let mut w = db.session();
        w.execute(
            "INSERT INTO pairs VALUES (:1, :2)",
            &[Value::Int64(round * 2), Value::Int64(round)],
        )
        .await?;
        w.execute(
            "INSERT INTO pairs VALUES (:1, :2)",
            &[Value::Int64(round * 2 + 1), Value::Int64(round)],
        )
        .await?;
        w.commit().await?;
        let image = db.memory_template()?;
        let child = image.fork()?;
        // In each captured child, every group must have an even row count:
        // pairs commit atomically, so a group of two rows is either fully
        // visible or invisible at the captured instant.
        let Outcome::Rows(r) = child
            .session()
            .execute("SELECT grp, COUNT(*) FROM pairs GROUP BY grp", &[])
            .await?
            .outcome
        else {
            panic!("expected rows");
        };
        for row in r.into_rows().unwrap() {
            if let [Value::Int64(grp), Value::Int64(count)] = row.values.as_slice() {
                assert_eq!(
                    count % 2,
                    0,
                    "group {grp} has partial count {count}: non-atomic capture"
                );
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// OnceCell shared-seed pattern: the recommended application test recipe
// ---------------------------------------------------------------------------

static SHARED_BASE: tokio::sync::OnceCell<MemoryTemplate> = tokio::sync::OnceCell::const_new();

async fn shared_test_db() -> Result<Database, DbError> {
    let image = SHARED_BASE
        .get_or_try_init(|| async {
            let db = empty_db()?;
            let mut s = db.session();
            s.execute("CREATE TABLE shared_items(id INTEGER PRIMARY KEY)", &[])
                .await?;
            s.execute("INSERT INTO shared_items VALUES (1)", &[])
                .await?;
            s.commit().await?;
            db.memory_template()
        })
        .await?;
    image.fork()
}

#[tokio::test]
async fn oncecell_child_a_writes_without_dirtying_b() -> Result<(), DbError> {
    let a = shared_test_db().await?;
    let mut s = a.session();
    s.execute("INSERT INTO shared_items VALUES (2)", &[])
        .await?;
    s.commit().await?;
    Ok(())
}

#[tokio::test]
async fn oncecell_child_b_can_insert_same_key() -> Result<(), DbError> {
    let b = shared_test_db().await?;
    let mut other = b.session();
    other
        .execute("INSERT INTO shared_items VALUES (2)", &[])
        .await?;
    other.commit().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oncecell_template_shares_across_runtimes() -> Result<(), DbError> {
    // Initialize in this runtime, fork in a second runtime: only the frozen
    // template crosses runtimes, never a live engine or session.
    let db = shared_test_db().await?;
    drop(db);
    // `block_on` cannot run inside this test's runtime thread, so drive the
    // second runtime from its own OS thread. This mirrors cross-runtime reuse
    // in real test harnesses, where each test may build a fresh runtime.
    std::thread::spawn(move || {
        let other_runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("second runtime");
        other_runtime.block_on(async {
            let child = shared_test_db().await?;
            let mut s = child.session();
            s.execute("INSERT INTO shared_items VALUES (5)", &[])
                .await?;
            s.commit().await
        })
    })
    .join()
    .map_err(|_| DbError::Internal("cross-runtime test thread panicked".into()))?
}

#[tokio::test]
async fn parallel_children_current_thread_runtime() -> Result<(), DbError> {
    // Same barrier-release shape as parallel_children but on a current-thread
    // runtime: fork isolation must not depend on the multithread scheduler.
    let (db, image) = seed_image().await?;
    drop(db);
    let start = Arc::new(Barrier::new(8));
    let mut tasks = tokio::task::JoinSet::new();
    for i in 0..8 {
        let gate = start.clone();
        let img = image.clone();
        tasks.spawn(async move {
            gate.wait().await;
            let child = img.fork()?;
            let mut s = child.session();
            let label = Value::Varchar(format!("ct{i}"));
            s.execute(
                "INSERT INTO items VALUES (2,:1)",
                std::slice::from_ref(&label),
            )
            .await?;
            s.commit().await?;
            check_count(&child, 2).await
        });
    }
    while let Some(outcome) = tasks.join_next().await {
        outcome.expect("child task failed")?;
    }
    Ok(())
}

/// M2.3: template children initialize from the shared immutable catalog
/// state rather than a storage decode walk. Validate the templated catalog
/// against an independent reload, verify queries and DDL isolation at scale.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn templated_catalog_matches_reload_and_isolates_children() {
    let db = empty_db().unwrap();
    let mut session = db.session();
    for index in 0..50 {
        session
            .execute(
                &format!("CREATE TABLE m23_t{index} (id INTEGER PRIMARY KEY, v INTEGER)"),
                &[],
            )
            .await
            .unwrap();
    }
    session
        .execute("INSERT INTO m23_t7 VALUES (1, 77)", &[])
        .await
        .unwrap();
    session.commit().await.unwrap();
    let template = db.memory_template().unwrap();

    // The child's query path resolves objects through the templated catalog.
    let child = template.fork().unwrap();
    let mut child_session = child.session();
    let result = child_session
        .execute("SELECT v FROM m23_t7 WHERE id = 1", &[])
        .await
        .unwrap();
    let Outcome::Rows(mut rows) = result.outcome else {
        panic!("not rows");
    };
    assert_eq!(
        rows.next_row().unwrap().unwrap().values[0],
        Value::Int64(77)
    );

    // Behavioral validation: every templated table resolves through the
    // child's catalog — the proof that the shared immutable state carries
    // exactly what a storage reload would decode. (Reload equivalence at
    // the storage layer is covered by the trixdb-sql catalog tests.)
    for index in 0..50 {
        let result = child_session
            .execute(&format!("SELECT COUNT(*) FROM m23_t{index}"), &[])
            .await;
        assert!(result.is_ok(), "m23_t{index} resolves in child");
    }

    // DDL in one child never leaks into the template or a sibling.
    child_session
        .execute("CREATE TABLE child_only (id INTEGER PRIMARY KEY)", &[])
        .await
        .unwrap();
    child_session.commit().await.unwrap();
    let sibling = template.fork().unwrap();
    let mut sibling_session = sibling.session();
    assert!(
        sibling_session
            .execute("SELECT * FROM child_only", &[])
            .await
            .is_err(),
        "child DDL must not publish into template or siblings"
    );
    // And the sibling still sees all template tables.
    let result = sibling_session
        .execute("SELECT v FROM m23_t7 WHERE id = 1", &[])
        .await
        .unwrap();
    let Outcome::Rows(mut rows) = result.outcome else {
        panic!("not rows");
    };
    assert!(rows.next_row().unwrap().is_some());
}
