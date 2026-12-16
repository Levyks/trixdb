//! Memory template fixture example: seed once, fork an isolated database per
//! test. Run with `cargo run --example memory_template_fixture`.
#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb::{Database, DbError, EngineOptions, MemoryTemplate, Outcome, Value};

fn seed() -> Result<MemoryTemplate, DbError> {
    let db = Database::in_memory_with_options(EngineOptions {
        retention_janitor_interval: None,
        ..Default::default()
    })?;
    let mut s = db.session().unwrap();
    s.execute(
        "CREATE TABLE items(id INTEGER PRIMARY KEY, label VARCHAR2(20))",
        &[],
    )?;
    s.execute("INSERT INTO items VALUES (1, 'seed')", &[])?;
    s.commit()?;
    db.memory_template()
}

fn count_items(db: &Database) -> Result<i64, DbError> {
    let mut session = db.session().unwrap();
    let Outcome::Rows(rows) = session.execute("SELECT COUNT(*) FROM items", &[])?.outcome else {
        panic!("expected rows");
    };
    match rows.into_rows()?.remove(0).values.remove(0) {
        Value::Int64(count) => Ok(count),
        other => panic!("unexpected count value {other:?}"),
    }
}

fn main() -> Result<(), DbError> {
    let template = seed()?;
    // Each child is independent: writes in one never leak into another.
    let first = template.fork()?;
    let mut writer = first.session().unwrap();
    writer.execute("INSERT INTO items VALUES (2, 'first')", &[])?;
    writer.commit()?;
    assert_eq!(count_items(&first)?, 2);

    let second = template.fork()?;
    assert_eq!(count_items(&second)?, 1);
    println!("memory template example: first child sees 2 rows, fresh child sees 1");
    Ok(())
}
