//! F1 public contract. Copy into crates/trixdb/tests/memory_template.rs at implementation.
use std::sync::Arc;
use tokio::sync::Barrier;
use trixdb::{Database, DbError, EngineOptions, ExecResult, MemoryTemplate, Value};

fn empty_db() -> Result<Database, DbError> {
    Database::in_memory_with_options(EngineOptions {
        retention_janitor_interval: None,
        ..Default::default()
    })
}

async fn seed_image() -> Result<(Database, MemoryTemplate), DbError> {
    let db = empty_db()?;
    let mut s = db.oracle_session();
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
    let ExecResult::Rows(r) = db.oracle_session().execute(sql, &[]).await? else {
        panic!("query returned no result set: {sql}");
    };
    let mut rows = r.into_rows();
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
    let mut writer = alias.oracle_session();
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
        let mut s = child.oracle_session();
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
            let mut s = child.oracle_session();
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
        let mut s = db.oracle_session();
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
