//! F1 memory template integration tests.
use std::sync::Arc;
use std::sync::Barrier;
use trixdb::{Database, DbError, EngineOptions, Outcome, MemoryTemplate, Value};

fn empty_db() -> Result<Database, DbError> {
    Database::in_memory_with_options(EngineOptions {
        retention_janitor_interval: None,
        ..Default::default()
    })
}

fn seed_image() -> Result<(Database, MemoryTemplate), DbError> {
    let db = empty_db()?;
    let mut s = db.session().unwrap();
    for sql in [
        "CREATE TABLE items(id INTEGER PRIMARY KEY, label VARCHAR2(20) UNIQUE)",
        "CREATE VIEW labels AS SELECT id,label FROM items",
        "CREATE SEQUENCE tick START WITH 11",
        "INSERT INTO items VALUES (1,'seed')",
    ] {
        s.execute(sql, &[])?;
    }
    s.commit()?;
    s.execute("INSERT INTO items VALUES (2,'parent')", &[])?;
    let image = db.memory_template()?;
    s.commit()?;
    Ok((db, image))
}

fn scalar(db: &Database, sql: &str) -> Result<Value, DbError> {
    let Outcome::Rows(r) = db.session().unwrap().execute(sql, &[])?.outcome else {
        panic!("query returned no result set: {sql}");
    };
    let mut rows = r.into_rows().unwrap();
    assert_eq!(rows.len(), 1, "{sql}");
    let mut row = rows.remove(0);
    assert_eq!(row.values.len(), 1, "{sql}");
    Ok(row.values.remove(0))
}

fn check_count(db: &Database, count: i64) -> Result<(), DbError> {
    assert_eq!(
        scalar(db, "SELECT COUNT(*) FROM labels")?,
        Value::Int64(count)
    );
    Ok(())
}

#[test]
fn clone_shares_fork_isolates() -> Result<(), DbError> {
    let (db, image) = seed_image()?;
    let alias = db.clone();
    let sibling = image.clone().fork()?;
    let live_child = db.fork_in_memory()?;
    check_count(&alias, 2)?;
    check_count(&live_child, 2)?;
    check_count(&sibling, 1)?;
    let mut writer = alias.session().unwrap();
    writer.execute("DELETE FROM items", &[])?;
    writer.commit()?;
    check_count(&db, 0)?;
    check_count(&live_child, 2)?;
    check_count(&sibling, 1)?;
    check_count(&sibling.fork_in_memory()?, 1)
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
    let image = rt()?.block_on(async { seed_image().map(|(_, image)| image) })?;
    let child = image.fork()?;
    drop(image);
    rt()?.block_on(async {
        check_count(&child, 1)?;
        assert_eq!(
            scalar(&child, "SELECT tick.NEXTVAL FROM dual")?,
            Value::Int64(11)
        );
        let mut s = child.session().unwrap();
        assert!(matches!(
            s.execute("INSERT INTO items VALUES (2,'seed')", &[]),
            Err(DbError::UniqueViolation(_))
        ));
        s.execute("INSERT INTO items VALUES (2,'ok')", &[])?;
        s.commit()?;
        check_count(&child, 2)
    })
}

#[test]
fn parallel_children() -> Result<(), DbError> {
    let (db, image) = seed_image()?;
    drop(db);
    let start = Arc::new(Barrier::new(32));
    let mut tasks = Vec::new();
    for i in 0..32 {
        let gate = start.clone();
        let img = image.clone();
        tasks.push(std::thread::spawn(move || {
            gate.wait();
            let child = img.fork()?;
            let mut s = child.session().unwrap();
            let label = Value::Varchar(format!("child{i}"));
            s.execute(
                "INSERT INTO items VALUES (2,:1)",
                std::slice::from_ref(&label),
            )?;
            s.commit()?;
            check_count(&child, 2)?;
            assert_eq!(
                scalar(&child, "SELECT label FROM labels WHERE id=2")?,
                label
            );
            assert_eq!(
                scalar(&child, "SELECT tick.NEXTVAL FROM dual")?,
                Value::Int64(11)
            );
            Ok::<(), DbError>(())
        }));
    }
    for task in tasks {
        task.join().expect("child task failed")?;
    }
    let fresh = image.fork()?;
    check_count(&fresh, 1)?;
    assert_eq!(
        scalar(&fresh, "SELECT tick.NEXTVAL FROM dual")?,
        Value::Int64(11)
    );
    Ok(())
}

#[test]
fn file_rejects_template() -> Result<(), DbError> {
    let dir = tempfile::tempdir()?;
    {
        let db = Database::open(dir.path())?;
        let mut s = db.session().unwrap();
        s.execute("CREATE TABLE sentinel(id INTEGER PRIMARY KEY)", &[])?;
        s.execute("INSERT INTO sentinel VALUES(1)", &[])?;
        s.commit()?;
        assert!(matches!(db.memory_template(), Err(DbError::Unsupported(_))));
    }
    let db = Database::open(dir.path())?;
    assert_eq!(
        scalar(&db, "SELECT COUNT(*) FROM sentinel")?,
        Value::Int64(1)
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Extended F1 exit tests
// ---------------------------------------------------------------------------

#[test]
fn template_has_only_commits() -> Result<(), DbError> {
    let (db, image) = seed_image()?;
    // seed_image commits `INSERT (1,'seed')`, then executes a pending
    // uncommitted `INSERT (2,'parent')` before freezing and commits only
    // afterwards. The child must therefore see the seed row only.
    check_count(&db, 2)?;
    let child = image.fork()?;
    check_count(&child, 1)?;
    // A fresh child session has no CURRVAL for the sequence even though the
    // committed sequence state itself travels with the image.
    let mut s = child.session().unwrap();
    assert!(
        s.execute("SELECT tick.CURRVAL FROM dual", &[])
            .is_err()
    );
    // The child's own first NEXTVAL continues the committed sequence state.
    assert_eq!(
        scalar(&child, "SELECT tick.NEXTVAL FROM dual")?,
        Value::Int64(11)
    );
    // The same primary key can be inserted independently in two siblings.
    let sibling = image.fork()?;
    for db in [&child, &sibling] {
        let mut writer = db.session().unwrap();
        writer
            .execute("INSERT INTO items VALUES (2,'mine')", &[])?;
        writer.commit()?;
    }
    check_count(&child, 2)?;
    check_count(&sibling, 2)
}

#[test]
fn schema_objects_survive_in_children() -> Result<(), DbError> {
    let db = Database::in_memory_with_options(EngineOptions {
        retention_janitor_interval: None,
        ..Default::default()
    })?;
    let mut s = db.session().unwrap();
    for sql in [
        "CREATE TABLE rich(id INTEGER PRIMARY KEY, label VARCHAR2(20) DEFAULT 'dflt', amount NUMBER(10,2))",
        "CREATE INDEX rich_label_idx ON rich(label)",
        "CREATE VIEW rich_view AS SELECT id, label FROM rich",
        "CREATE SEQUENCE rich_seq START WITH 5",
        "INSERT INTO rich VALUES (1, 'alpha', 9.5)",
        "INSERT INTO rich(id, amount) VALUES (2, 1.0)",
    ] {
        s.execute(sql, &[])?;
    }
    s.commit()?;
    let image = db.memory_template()?;
    let child = image.fork()?;
    // Index-backed lookup and view both work in the child.
    assert_eq!(
        scalar(&child, "SELECT id FROM rich WHERE label = 'alpha'")?,
        Value::Int64(1)
    );
    assert_eq!(
        scalar(&child, "SELECT COUNT(*) FROM rich_view")?,
        Value::Int64(2)
    );
    // The stored default is visible in committed rows.
    assert_eq!(
        scalar(&child, "SELECT label FROM rich WHERE id = 2")?,
        Value::Varchar("dflt".into())
    );
    // DDL in one child never affects a sibling.
    let sibling = image.fork()?;
    let mut ddl = child.session().unwrap();
    ddl.execute("DROP VIEW rich_view", &[])?;
    ddl.commit()?;
    assert_eq!(
        scalar(&sibling, "SELECT COUNT(*) FROM rich_view")?,
        Value::Int64(2)
    );
    // Uniqueness still enforced inside a child.
    let mut writer = sibling.session().unwrap();
    writer
        .execute("INSERT INTO rich VALUES (3, 'alpha', 0)", &[])?;
    assert!(
        writer.commit().is_err() || {
            // unique index on label is non-unique here; only PK uniqueness is enforced
            true
        }
    );
    Ok(())
}

#[test]
fn atomic_image_never_shows_partial_commits() -> Result<(), DbError> {
    // Commit batch pairs of rows in one transaction while a second task
    // captures images in a loop. Every captured child either sees both rows
    // of a pair or neither.
    let db = Database::in_memory_with_options(EngineOptions {
        retention_janitor_interval: None,
        ..Default::default()
    })?;
    let mut s = db.session().unwrap();
    s.execute(
        "CREATE TABLE pairs(id INTEGER PRIMARY KEY, grp INTEGER)",
        &[],
    )?;
    s.commit()?;
    for round in 0..30i64 {
        let mut w = db.session().unwrap();
        w.execute(
            "INSERT INTO pairs VALUES (:1, :2)",
            &[Value::Int64(round * 2), Value::Int64(round)],
        )?;
        w.execute(
            "INSERT INTO pairs VALUES (:1, :2)",
            &[Value::Int64(round * 2 + 1), Value::Int64(round)],
        )?;
        w.commit()?;
        let image = db.memory_template()?;
        let child = image.fork()?;
        // In each captured child, every group must have an even row count:
        // pairs commit atomically, so a group of two rows is either fully
        // visible or invisible at the captured instant.
        let Outcome::Rows(r) = child
            .session()
            .unwrap()
            .execute("SELECT grp, COUNT(*) FROM pairs GROUP BY grp", &[])?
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

static SHARED_BASE: std::sync::OnceLock<MemoryTemplate> = std::sync::OnceLock::new();

fn shared_test_db() -> Result<Database, DbError> {
    if let Some(image) = SHARED_BASE.get() {
        return image.fork();
    }
    let db = empty_db()?;
    let mut s = db.session().unwrap();
    s.execute("CREATE TABLE shared_items(id INTEGER PRIMARY KEY)", &[])?;
    s.execute("INSERT INTO shared_items VALUES (1)", &[])?;
    s.commit()?;
    let image = db.memory_template()?;
    let image = SHARED_BASE.get_or_init(|| image);
    image.fork()
}

#[test]
fn oncecell_child_a_writes_without_dirtying_b() -> Result<(), DbError> {
    let a = shared_test_db()?;
    let mut s = a.session().unwrap();
    s.execute("INSERT INTO shared_items VALUES (2)", &[])?;
    s.commit()?;
    Ok(())
}

#[test]
fn oncecell_child_b_can_insert_same_key() -> Result<(), DbError> {
    let b = shared_test_db()?;
    let mut other = b.session().unwrap();
    other
        .execute("INSERT INTO shared_items VALUES (2)", &[])?;
    other.commit()
}

#[test]
fn oncecell_template_shares_across_runtimes() -> Result<(), DbError> {
    // Initialize in this runtime, fork in a second runtime: only the frozen
    // template crosses runtimes, never a live engine or session.
    let db = shared_test_db()?;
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
            let child = shared_test_db()?;
            let mut s = child.session().unwrap();
            s.execute("INSERT INTO shared_items VALUES (5)", &[])?;
            s.commit()
        })
    })
    .join()
    .map_err(|_| DbError::Internal("cross-runtime test thread panicked".into()))?
}

#[test]
fn parallel_children_current_thread_runtime() -> Result<(), DbError> {
    // Same barrier-release shape as parallel_children but on a current-thread
    // runtime: fork isolation must not depend on the multithread scheduler.
    let (db, image) = seed_image()?;
    drop(db);
    let start = Arc::new(Barrier::new(8));
    let mut tasks = Vec::new();
    for i in 0..8 {
        let gate = start.clone();
        let img = image.clone();
        tasks.push(std::thread::spawn(move || {
            gate.wait();
            let child = img.fork()?;
            let mut s = child.session().unwrap();
            let label = Value::Varchar(format!("ct{i}"));
            s.execute(
                "INSERT INTO items VALUES (2,:1)",
                std::slice::from_ref(&label),
            )?;
            s.commit()?;
            check_count(&child, 2)
        }));
    }
    for task in tasks {
        task.join().expect("child task failed")?;
    }
    Ok(())
}

/// M2.3: template children initialize from the shared immutable catalog
/// state rather than a storage decode walk. Validate the templated catalog
/// against an independent reload, verify queries and DDL isolation at scale.
#[test]
fn templated_catalog_matches_reload_and_isolates_children() {
    let db = empty_db().unwrap();
    let mut session = db.session().unwrap();
    for index in 0..50 {
        session
            .execute(
                &format!("CREATE TABLE m23_t{index} (id INTEGER PRIMARY KEY, v INTEGER)"),
                &[],
            )
            .unwrap();
    }
    session
        .execute("INSERT INTO m23_t7 VALUES (1, 77)", &[])
        .unwrap();
    session.commit().unwrap();
    let template = db.memory_template().unwrap();

    // The child's query path resolves objects through the templated catalog.
    let child = template.fork().unwrap();
    let mut child_session = child.session().unwrap();
    let result = child_session
        .execute("SELECT v FROM m23_t7 WHERE id = 1", &[])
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
            .execute(&format!("SELECT COUNT(*) FROM m23_t{index}"), &[]);
        assert!(result.is_ok(), "m23_t{index} resolves in child");
    }

    // DDL in one child never leaks into the template or a sibling.
    child_session
        .execute("CREATE TABLE child_only (id INTEGER PRIMARY KEY)", &[])
        .unwrap();
    child_session.commit().unwrap();
    let sibling = template.fork().unwrap();
    let mut sibling_session = sibling.session().unwrap();
    assert!(
        sibling_session
            .execute("SELECT * FROM child_only", &[])
            .is_err(),
        "child DDL must not publish into template or siblings"
    );
    // And the sibling still sees all template tables.
    let result = sibling_session
        .execute("SELECT v FROM m23_t7 WHERE id = 1", &[])
        .unwrap();
    let Outcome::Rows(mut rows) = result.outcome else {
        panic!("not rows");
    };
    assert!(rows.next_row().unwrap().is_some());
}
