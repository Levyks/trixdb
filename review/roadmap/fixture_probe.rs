use std::{sync::Arc, time::Instant};
use trixdb::{
    Database, DbError, EngineOptions, ExecResult, Session, SessionConfig, Value,
    storage::{InMemoryKv, Storage},
};

fn wrap(kv: InMemoryKv) -> Result<Database, DbError> {
    Database::from_storage_with_options(
        Storage::new(Arc::new(kv))?,
        EngineOptions {
            retention_janitor_interval: None,
            ..Default::default()
        },
    )
}
async fn rows(s: &mut Session, q: &str) -> Result<Vec<Vec<Value>>, DbError> {
    match s.execute(q, &[]).await? {
        ExecResult::Rows(r) => Ok(r.into_rows().into_iter().map(|r| r.values).collect()),
        _ => panic!("expected rows"),
    }
}
async fn count(db: &Database, q: &str, want: i64) -> Result<(), DbError> {
    assert_eq!(
        rows(&mut db.oracle_session(), q).await?,
        vec![vec![Value::Int64(want)]],
        "{q}"
    );
    Ok(())
}
async fn migrate(db: &Database, n: i64) -> Result<(), DbError> {
    let mut s = db.oracle_session();
    for q in [
        "CREATE TABLE items (id INTEGER PRIMARY KEY, bucket INTEGER, label VARCHAR2(32))",
        "CREATE INDEX by_bucket ON items(bucket)",
        "CREATE VIEW labels AS SELECT id,label FROM items",
        "CREATE SEQUENCE ticks START WITH 11",
        "CREATE TABLE events(id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL) PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1,'MONTH'))",
        "INSERT INTO events VALUES(1,TIMESTAMP '2020-01-01 00:00:00')",
    ] {
        s.execute(q, &[]).await?;
    }
    for id in 1..=n {
        s.execute(
            "INSERT INTO items VALUES (:1,:2,'seed')",
            &[Value::Int64(id), Value::Int64(id % 100)],
        )
        .await?;
        if id % 100 == 0 {
            s.commit().await?;
        }
    }
    s.commit().await
}
async fn semantics() -> Result<(), DbError> {
    let kv = InMemoryKv::new();
    let base = wrap(kv.clone())?;
    migrate(&base, 100).await?;
    let mut parent = base.oracle_session();
    parent
        .execute("INSERT INTO items VALUES(101,1,'pending')", &[])
        .await?;
    let snapshot = kv.fork();
    let a = wrap(snapshot.fork())?;
    let b = wrap(snapshot.fork())?;
    let alias = base.clone();
    parent.commit().await?;
    count(&alias, "SELECT COUNT(*) FROM items", 101).await?;
    for db in [&a, &b] {
        count(db, "SELECT COUNT(*) FROM labels", 100).await?;
        count(db, "SELECT COUNT(*) FROM items WHERE bucket=1", 1).await?;
        count(db, "SELECT COUNT(*) FROM events", 1).await?;
        count(db, "SELECT ticks.NEXTVAL FROM dual", 11).await?;
    }
    let mut s = a.oracle_session();
    s.execute("DELETE FROM items WHERE id=1", &[]).await?;
    s.execute("DELETE FROM events", &[]).await?;
    s.commit().await?;
    s.execute("CREATE TABLE local_only(id INTEGER PRIMARY KEY)", &[])
        .await?;
    count(&a, "SELECT COUNT(*) FROM items", 99).await?;
    count(&b, "SELECT COUNT(*) FROM items", 100).await?;
    count(&b, "SELECT COUNT(*) FROM events", 1).await?;
    assert!(matches!(
        b.oracle_session()
            .execute("SELECT * FROM local_only", &[])
            .await,
        Err(DbError::TableNotFound(_))
    ));
    drop((parent, alias, base, s, a, b, kv));
    let c = wrap(snapshot.fork())?;
    count(&c, "SELECT COUNT(*) FROM items", 100).await?;
    count(&c, "SELECT ticks.NEXTVAL FROM dual", 11).await?;
    println!(
        "PASS shared Database::clone, isolated manual KV fork, committed state only, view, index, sequence, partition, child DDL, parent drop"
    );
    let mut m = c.session(SessionConfig::mysql());
    for (sql, binds) in [
        ("SELECT COUNT(*) FROM items", vec![]),
        ("CREATE TABLE items (id INT PRIMARY KEY, v INT)", vec![]),
        ("INSERT INTO items VALUES (1,10),(2,NULL)", vec![]),
        ("SELECT id FROM items ORDER BY v", vec![]),
        ("SELECT id FROM items ORDER BY v+1", vec![]),
        ("SELECT NVL(NULL,5)", vec![]),
        ("SELECT IFNULL(NULL,5)", vec![]),
        ("SELECT NOW()", vec![]),
        (
            "SELECT ? AS x FROM items WHERE id = ?",
            vec![Value::Int64(42), Value::Int64(1)],
        ),
        (
            "SELECT id FROM items WHERE id = ? LIMIT 1",
            vec![Value::Int64(1)],
        ),
        ("SELECT ''", vec![]),
        ("START TRANSACTION", vec![]),
        ("ROLLBACK", vec![]),
    ] {
        let out = match m.execute(sql, &binds).await {
            Ok(ExecResult::Rows(r)) => format!(
                "{:?}",
                r.into_rows()
                    .into_iter()
                    .map(|r| r.values)
                    .collect::<Vec<_>>()
            ),
            Ok(ExecResult::Affected(n)) => format!("affected {n}"),
            Err(e) => format!("error {e}"),
        };
        println!("MySql {sql} {binds:?} => {out}");
    }
    count(&c, "SELECT COUNT(*) FROM items", 100).await?;
    Ok(())
}
fn report(s: &str, mut times: Vec<u128>) {
    times.sort_unstable();
    println!(
        "{s} n={} p50={:.2}us p95={:.2}us",
        times.len(),
        times[times.len() / 2] as f64 / 1000.,
        times[times.len() * 95 / 100] as f64 / 1000.
    );
}
#[tokio::main(worker_threads = 2)]
async fn main() -> Result<(), DbError> {
    semantics().await?;
    let mut open = vec![];
    let mut close = vec![];
    let mut setup = vec![];
    for _ in 0..100 {
        let t = Instant::now();
        let db = Database::in_memory()?;
        open.push(t.elapsed().as_nanos());
        let t = Instant::now();
        drop(db);
        close.push(t.elapsed().as_nanos());
        let t = Instant::now();
        let db = wrap(InMemoryKv::new())?;
        migrate(&db, 0).await?;
        setup.push(t.elapsed().as_nanos());
    }
    report("Database::in_memory", open);
    report("drop empty", close);
    report("new + migrate + one event (janitor off)", setup);
    for n in [0, 5000, 50000] {
        let kv = InMemoryKv::new();
        let db = wrap(kv.clone())?;
        migrate(&db, n).await?;
        drop(db);
        println!("seed rows {n}");
        let mut f = vec![];
        let mut create = vec![];
        let mut read = vec![];
        let mut write = vec![];
        let mut close = vec![];
        let mut total = vec![];
        for _ in 0..50 {
            let start = Instant::now();
            let child = kv.fork();
            f.push(start.elapsed().as_nanos());
            let t = Instant::now();
            let db = wrap(child)?;
            create.push(t.elapsed().as_nanos());
            let t = Instant::now();
            let mut s = db.oracle_session();
            let data = rows(&mut s, "SELECT label FROM items WHERE id=1").await?;
            assert_eq!(data.len(), usize::from(n > 0));
            read.push(t.elapsed().as_nanos());
            let t = Instant::now();
            s.execute("INSERT INTO items VALUES(100001,1,'fresh')", &[])
                .await?;
            s.commit().await?;
            write.push(t.elapsed().as_nanos());
            let t = Instant::now();
            drop((s, db));
            close.push(t.elapsed().as_nanos());
            total.push(start.elapsed().as_nanos());
        }
        for (k, v) in [
            ("kv fork", f),
            ("wrap", create),
            ("session + first read", read),
            ("insert + commit", write),
            ("drop", close),
            ("total", total),
        ] {
            report(k, v);
        }
    }
    Ok(())
}
