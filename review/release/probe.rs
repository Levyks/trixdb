use trixdb_core::Value;
use trixdb_sql::{Engine, ExecResult, Session, SessionConfig};
async fn q(s: &mut Session, sql: &str) {
    let out = match s.execute(sql, &[]).await {
        Ok(ExecResult::Rows(r)) => format!(
            "{:?}",
            r.into_rows()
                .into_iter()
                .map(|r| r.values)
                .collect::<Vec<_>>()
        ),
        Ok(ExecResult::Affected(n)) => format!("{n} affected"),
        Err(e) => format!("ERROR {e:?}"),
    };
    println!("{sql} => {out}");
}
async fn run(e: &Engine) {
    let mut a = e.session(SessionConfig::oracle());
    let mut b = e.session(SessionConfig::oracle());
    for sql in [
        "CREATE TABLE t (id INTEGER PRIMARY KEY,k INTEGER)",
        "INSERT INTO t VALUES (1,10)",
        "COMMIT",
        "CREATE TABLE t(id INTEGER)",
        "INSERT INTO t VALUES(2,20)",
    ] {
        q(&mut a, sql).await;
    }
    q(&mut b, "CREATE UNIQUE INDEX uk ON t(k)").await;
    q(&mut a, "COMMIT").await;
    for sql in [
        "SELECT id FROM t WHERE k=20",
        "SELECT id FROM t WHERE k+0=20",
        "INSERT INTO t VALUES(3,20)",
        "COMMIT",
        "SELECT id,k FROM t ORDER BY id",
    ] {
        q(&mut b, sql).await;
    }
}
async fn extra() {
    let e = Engine::in_memory().unwrap();
    let mut s = e.session(SessionConfig::oracle());
    for sql in [
        "CREATE TABLE nums(id INTEGER PRIMARY KEY, n NUMBER, s VARCHAR2(8))",
        "INSERT INTO nums VALUES(1,1,'a'),(2,2,'b'),(3,3,'c')",
        "COMMIT",
        "SELECT id FROM nums WHERE id BETWEEN 2 AND 2",
        "SELECT id FROM nums WHERE id=1.3",
        "SELECT id FROM nums WHERE id > 1.5",
        "SELECT id FROM nums WHERE ROWNUM <= 2 ORDER BY id DESC",
        "SELECT id FROM nums ORDER BY id DESC FETCH FIRST 1 ROWS WITH TIES",
        "SELECT id FROM nums FOR UPDATE",
        "SELECT COUNT(DISTINCT s) FROM nums",
        "SELECT id, COUNT(*) FROM nums",
        "SELECT id FROM nums UNION SELECT id FROM nums",
        "SELECT id FROM nums WHERE id NOT IN (1,NULL)",
        "CREATE TABLE r(id INTEGER PRIMARY KEY, val INTEGER)",
        "INSERT INTO r VALUES(1,5),(4,7)",
        "SELECT * FROM nums FULL OUTER JOIN r USING(id)",
        "SELECT id FROM nums LEFT JOIN r USING(id)",
        "SELECT * FROM nums JOIN r USING(id)",
        "CREATE TABLE fk(id INTEGER PRIMARY KEY, k INTEGER REFERENCES r(id))",
        "SELECT 0.12345678901234567890123456789 FROM dual",
        "SELECT 1.00000000000000000000000000001 FROM dual",
        "SELECT 1 FROM dual WHERE 1.00000000000000000000000000001 = 1",
        "CREATE TABLE tm(t TIMESTAMP)",
        "INSERT INTO tm VALUES(TIMESTAMP '2020-01-01 12:00:00.1234567')",
        "SELECT t FROM tm",
        "COMMIT",
    ] {
        q(&mut s, sql).await;
    }
    println!(
        "insert 2^63 {:?}",
        s.execute(
            "INSERT INTO nums (id) VALUES(:1)",
            &[Value::Float64(2.0f64.powi(63))]
        )
        .await
    );
    q(&mut s, "SELECT id FROM nums ORDER BY id").await;
    let p = s.prepare("SELECT :1 AS p FROM dual").await.unwrap();
    println!("description {:?}", p.describe());
    println!(
        "bind {:?}",
        s.execute_prepared(&p, &[Value::Int64(1)]).await
    );
    let mut m = e.session(SessionConfig::mysql());
    for sql in [
        "SELECT id FROM nums WHERE 1=0",
        "SELECT id FROM nums WHERE id=2 OR id=3",
        "SELECT id FROM nums ORDER BY id LIMIT 1 OFFSET 1",
        "SELECT id FROM nums ORDER BY id LIMIT 1,2",
        "SELECT id FROM nums WHERE id=1 AND 1=0",
        "SELECT id FROM nums WHERE id NOT IN (1,NULL)",
    ] {
        q(&mut m, sql).await;
    }
}
async fn cancelled_batch() {
    use std::task::{Context, Waker};
    let dir = tempfile::tempdir().unwrap();
    let e = Engine::open(dir.path()).unwrap();
    let mut s = e.session(SessionConfig::oracle());
    for sql in [
        "CREATE TABLE ev(id INTEGER PRIMARY KEY, ts TIMESTAMP NOT NULL) PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1,'MONTH'))",
        "INSERT INTO ev VALUES(1,TIMESTAMP '1970-01-02 00:00:00')",
        "COMMIT",
    ] {
        s.execute(sql, &[]).await.unwrap();
    }
    let mut m = e.session(SessionConfig::mysql());
    let p = m.prepare("INSERT INTO ev VALUES(?,?)").await.unwrap();
    let args = vec![
        vec![Value::Int64(2), Value::Timestamp(86_400_000_000)],
        vec![Value::Int64(3), Value::Timestamp(40 * 86_400_000_000)],
    ];
    {
        let mut f = Box::pin(m.execute_many(&p, &args));
        let poll = f.as_mut().poll(&mut Context::from_waker(Waker::noop()));
        println!("batch first poll {poll:?}");
        assert!(poll.is_pending());
    }
    println!("after drop autocommit={}", m.config().autocommit);
    q(&mut m, "COMMIT").await;
    q(&mut s, "SELECT id FROM ev ORDER BY id").await;
}
use std::sync::{
    Arc, Barrier,
    atomic::{AtomicU8, Ordering},
};
use trixdb_core::DbError;
use trixdb_storage::{InMemoryKv, KvSnapshot, MemoryImage, OrderedKv, PartitionWrites, Storage};
struct Paused {
    kv: InMemoryKv,
    mode: AtomicU8,
    reached: Barrier,
    resume: Barrier,
}
impl Paused {
    fn pause(&self, point: u8) {
        if self
            .mode
            .compare_exchange(point, 0, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            self.reached.wait();
            self.resume.wait();
        }
    }
}
impl OrderedKv for Paused {
    fn snapshot(&self) -> Result<Arc<dyn KvSnapshot>, DbError> {
        self.pause(1);
        self.kv.snapshot()
    }
    fn apply_batch(&self, w: &[PartitionWrites]) -> Result<(), DbError> {
        self.kv.apply_batch(w)?;
        if w.iter().any(|(_, ops)| {
            ops.iter()
                .any(|(k, _)| k.first() == Some(&trixdb_storage::key_codec::META_TABLE_CATALOG))
        }) {
            self.pause(2);
        }
        Ok(())
    }
    fn ensure_partition(&self, p: u64) -> Result<(), DbError> {
        self.kv.ensure_partition(p)
    }
    fn mark_partition_dropped(&self, p: u64) -> Result<(), DbError> {
        self.kv.mark_partition_dropped(p)
    }
    fn memory_image(&self) -> Result<MemoryImage, DbError> {
        self.kv.memory_image()
    }
}
async fn split_snapshot() {
    let kv = Arc::new(Paused {
        kv: InMemoryKv::new(),
        mode: AtomicU8::new(0),
        reached: Barrier::new(2),
        resume: Barrier::new(2),
    });
    let e = Engine::new(Storage::new(kv.clone()).unwrap()).unwrap();
    let mut a = e.session(SessionConfig::oracle());
    let mut b = e.session(SessionConfig::oracle());
    q(
        &mut b,
        "CREATE TABLE items(id INTEGER PRIMARY KEY,k INTEGER)",
    )
    .await;
    println!("A pauses during snapshot after taking catalog pin");
    kv.mode.store(1, Ordering::SeqCst);
    let rt = tokio::runtime::Handle::current();
    let handle = std::thread::spawn(move || {
        rt.block_on(async move {
            a.savepoint("start").await.unwrap();
            a
        })
    });
    kv.reached.wait();
    q(&mut b, "CREATE UNIQUE INDEX item_k ON items(k)").await;
    kv.resume.wait();
    let mut a = handle.join().unwrap();
    q(&mut a, "INSERT INTO items VALUES(1,11)").await;
    q(&mut a, "COMMIT").await;
    q(&mut b, "SELECT id FROM items WHERE k=11").await;
    q(&mut b, "SELECT id FROM items WHERE k+0=11").await;
    println!("B pauses after KV apply before catalog publication");
    kv.mode.store(2, Ordering::SeqCst);
    let rt = tokio::runtime::Handle::current();
    let handle = std::thread::spawn(move || {
        rt.block_on(async move {
            b.execute("CREATE TABLE late(id INTEGER PRIMARY KEY)", &[])
                .await
                .unwrap();
        })
    });
    kv.reached.wait();
    let (image, pin) = e.memory_template_cut().unwrap();
    kv.resume.wait();
    handle.join().unwrap();
    let template_child =
        Engine::from_template_child(image.open_storage().unwrap(), Default::default(), pin)
            .unwrap();
    let decoded = Engine::new(image.open_storage().unwrap()).unwrap();
    println!("template child:");
    q(
        &mut template_child.session(SessionConfig::oracle()),
        "SELECT COUNT(*) FROM late",
    )
    .await;
    println!("reloaded same image:");
    q(
        &mut decoded.session(SessionConfig::oracle()),
        "SELECT COUNT(*) FROM late",
    )
    .await;
}
#[tokio::main]
async fn main() {
    split_snapshot().await;
    extra().await;
    cancelled_batch().await;
    println!("in memory");
    run(&Engine::in_memory().unwrap()).await;
    println!("file");
    let dir = tempfile::tempdir().unwrap();
    run(&Engine::open(dir.path()).unwrap()).await;
    let e = Engine::open(dir.path()).unwrap();
    let mut s = e.session(SessionConfig::oracle());
    for sql in [
        "SELECT id FROM t WHERE k=20",
        "SELECT id FROM t WHERE k+0=20",
    ] {
        q(&mut s, sql).await;
    }
}
