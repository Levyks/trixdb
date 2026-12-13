use std::time::Instant;
use trixdb::{Database, ExecResult, Value};

async fn seed(n: i64) -> Database {
    let db = Database::in_memory().unwrap();
    let mut s = db.session();
    s.execute("CREATE TABLE t(id INTEGER PRIMARY KEY,k INTEGER)", &[])
        .await
        .unwrap();
    s.execute("CREATE INDEX by_k ON t(k)", &[]).await.unwrap();
    let p = s.prepare("INSERT INTO t VALUES(:1,:2)").await.unwrap();
    for i in (0..n).step_by(500) {
        let rows: Vec<_> = (i..(i + 500).min(n))
            .map(|j| vec![Value::Int64(j), Value::Int64(j % 100)])
            .collect();
        s.execute_many(&p, &rows).await.unwrap();
        s.commit().await.unwrap();
    }
    db
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    for n in [0, 5000, 50000] {
        let start = Instant::now();
        let db = seed(n).await;
        let seeded = start.elapsed();
        let template = db.memory_template().unwrap();
        drop(db);
        let mut runs = vec![];
        for round in 0..8 {
            let start = Instant::now();
            for _ in 0..1000 {
                let child = template.fork().unwrap();
                let mut s = child.session();
                assert!(matches!(
                    s.execute("INSERT INTO t VALUES(-1,123)", &[])
                        .await
                        .unwrap(),
                    ExecResult::Affected(1)
                ));
                s.commit().await.unwrap();
                let ExecResult::Rows(r) = child
                    .session()
                    .execute("SELECT id FROM t WHERE k=123", &[])
                    .await
                    .unwrap()
                else {
                    panic!()
                };
                let rows = r.into_rows();
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].values, [Value::Int64(-1)]);
            }
            if round != 0 {
                runs.push(start.elapsed().as_nanos() / 1000);
            }
        }
        runs.sort_unstable();
        println!(
            "rows={n} seed_once={seeded:?} median_ns_per_test={} sorted_ns={runs:?}",
            runs[3]
        );
    }
}
