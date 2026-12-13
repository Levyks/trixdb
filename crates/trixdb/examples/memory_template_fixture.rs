//! Memory template fixture example: seed once, fork an isolated database per
//! test. Run with `cargo run --example memory_template_fixture`.
use trixdb::{Database, DbError, EngineOptions, prepared::Outcome as Outcome, MemoryTemplate, Value};

async fn seed() -> Result<MemoryTemplate, DbError> {
    let db = Database::in_memory_with_options(EngineOptions {
        retention_janitor_interval: None,
        ..Default::default()
    })?;
    let mut s = db.session();
    s.execute(
        "CREATE TABLE items(id INTEGER PRIMARY KEY, label VARCHAR2(20))",
        &[],
    )
    .await?;
    s.execute("INSERT INTO items VALUES (1, 'seed')", &[])
        .await?;
    s.commit().await?;
    db.memory_template()
}

async fn count_items(db: &Database) -> Result<i64, DbError> {
    let mut session = db.session();
    let Outcome::Rows(rows) = session.execute("SELECT COUNT(*) FROM items", &[]).await?.outcome else {
        panic!("expected rows");
    };
    match rows.into_rows()?.remove(0).values.remove(0) {
        Value::Int64(count) => Ok(count),
        other => panic!("unexpected count value {other:?}"),
    }
}

#[tokio::main]
async fn main() -> Result<(), DbError> {
    let template = seed().await?;
    // Each child is independent: writes in one never leak into another.
    let first = template.fork()?;
    let mut writer = first.session();
    writer
        .execute("INSERT INTO items VALUES (2, 'first')", &[])
        .await?;
    writer.commit().await?;
    assert_eq!(count_items(&first).await?, 2);

    let second = template.fork()?;
    assert_eq!(count_items(&second).await?, 1);
    println!("memory template example: first child sees 2 rows, fresh child sees 1");
    Ok(())
}
