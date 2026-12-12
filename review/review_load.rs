use std::{sync::Arc, time::Instant};
use trixdb::{Database, ExecResult, Session, Value::Int64 as I};
const READ: &str = "SELECT v FROM accounts WHERE id=$1";
const WRITE: &str = "UPDATE accounts SET v=v+1 WHERE id=$1";
async fn value(s: &mut Session, id: i64) -> i64 {
    let ExecResult::Rows(r) = s.execute(READ, &[I(id)]).await.unwrap() else {
        panic!()
    };
    let rows = r.into_rows();
    assert_eq!(rows.len(), 1);
    let I(v) = rows[0].values[0] else { panic!() };
    v
}
async fn increment(s: &mut Session, id: i64) {
    assert!(matches!(
        s.execute(WRITE, &[I(id)]).await.unwrap(),
        ExecResult::Affected(1)
    ));
    s.commit().await.unwrap();
}
async fn run(file: bool) {
    let dir = tempfile::tempdir().unwrap();
    let db = if file {
        Database::open(dir.path())
    } else {
        Database::in_memory()
    }
    .unwrap();
    let mut s = db.oracle_session();
    for sql in [
        "CREATE TABLE accounts(id INTEGER PRIMARY KEY, branch INTEGER, v INTEGER)",
        "CREATE INDEX by_branch ON accounts(branch)",
    ] {
        s.execute(sql, &[]).await.unwrap();
    }
    for id in 1..=5000 {
        s.execute(
            "INSERT INTO accounts VALUES($1,$2,0)",
            &[I(id), I(id % 100)],
        )
        .await
        .unwrap();
        if id % 100 == 0 {
            s.commit().await.unwrap();
        }
    }
    for refresh in [false, true, false, true] {
        let mut reader = db.oracle_session();
        let mut times = vec![];
        for i in 0..55 {
            if refresh {
                assert_eq!(value(&mut reader, 5000).await, 0);
            }
            let t = Instant::now();
            increment(&mut s, 4999).await;
            if i >= 5 {
                times.push(t.elapsed().as_nanos());
            }
            reader.commit().await.unwrap();
        }
        times.sort_unstable();
        println!("reader {file} {refresh} {} {}", times[25], times[47]);
    }
    for workers in [1, 4, 16] {
        let mut tasks = vec![];
        let gate = Arc::new(tokio::sync::Barrier::new(workers + 1));
        let ops = if file { 160 } else { 320 };
        let mut expected = vec![];
        for id in 1..=workers as i64 {
            let mut client = db.oracle_session();
            let gate = gate.clone();
            expected.push(value(&mut client, id).await + ops / workers as i64);
            client.commit().await.unwrap();
            tasks.push(tokio::spawn(async move {
                gate.wait().await;
                let mut timings = vec![];
                for _ in 0..ops / workers as i64 {
                    let t = Instant::now();
                    increment(&mut client, id).await;
                    timings.push(t.elapsed().as_nanos());
                }
                timings
            }));
        }
        let seq = db.engine().storage().current_seq();
        let t = Instant::now();
        gate.wait().await;
        let mut latencies = vec![];
        for task in tasks {
            latencies.extend(task.await.unwrap());
        }
        let elapsed = t.elapsed().as_secs_f64();
        let groups = db.engine().storage().current_seq() - seq;
        latencies.sort_unstable();
        println!(
            "writers {file} {workers} {:.0} {groups} {} {}",
            ops as f64 / elapsed,
            latencies[ops as usize / 2],
            latencies[ops as usize * 95 / 100]
        );
        for (i, want) in expected.iter().enumerate() {
            assert_eq!(value(&mut s, i as i64 + 1).await, *want);
        }
        s.commit().await.unwrap();
    }
}
#[tokio::main(worker_threads = 4)]
async fn main() {
    for _ in 0..3 {
        run(false).await;
        run(true).await;
    }
}
