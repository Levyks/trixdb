//! P3.3 join-cliff probe: INNER JOIN of N distinct left keys against a
//! 100k-row right table. Before the batched indexed nested loop, the
//! planner's scan restriction cut off beyond 128 keys and the hash join
//! scanned the entire right table; after it, each distinct key is a point
//! probe.

use std::time::Instant;
use trixdb_core::Value;
use trixdb_sql::{Engine, SessionConfig};

fn main() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let engine = Engine::in_memory().unwrap();
        let mut session = engine.session(SessionConfig::oracle());
        session
            .execute("CREATE TABLE r (id NUMBER PRIMARY KEY, v NUMBER)", &[])
            .await
            .unwrap();
        session
            .execute("CREATE TABLE l (id NUMBER PRIMARY KEY, k NUMBER)", &[])
            .await
            .unwrap();
        let insert = session
            .prepare("INSERT INTO r (id, v) VALUES (?, ?)")
            .await
            .unwrap();
        let batch: Vec<Vec<Value>> = (1..=100_000i64)
            .map(|i| vec![Value::Int64(i), Value::Int64(i * 10)])
            .collect();
        session.execute_many(&insert, &batch).await.unwrap();
        let insert = session
            .prepare("INSERT INTO l (id, k) VALUES (?, ?)")
            .await
            .unwrap();
        // 10k distinct keys spread across the right table's keyspace.
        let batch: Vec<Vec<Value>> = (1..=10_000i64)
            .map(|i| vec![Value::Int64(i), Value::Int64(i * 7 % 100_000 + 1)])
            .collect();
        session.execute_many(&insert, &batch).await.unwrap();
        session.execute("COMMIT", &[]).await.unwrap();

        let sql = "SELECT COUNT(*) FROM l WHERE 1=1";
        let _ = sql;
        // Spec cliff sweep: median throughput must not drop >20% from 128
        // to 129 distinct keys (the legacy restriction cutoff).
        for distinct in [128i64, 129, 1024, 10_000] {
            // Rebuild the left table at each size.
            session.execute("DELETE FROM l", &[]).await.unwrap();
            let insert = session
                .prepare("INSERT INTO l (id, k) VALUES (?, ?)")
                .await
                .unwrap();
            let batch: Vec<Vec<Value>> = (1..=distinct)
                .map(|i| vec![Value::Int64(i), Value::Int64(i * 7 % 100_000 + 1)])
                .collect();
            session.execute_many(&insert, &batch).await.unwrap();
            session.execute("COMMIT", &[]).await.unwrap();
            let join = "SELECT COUNT(*) FROM l JOIN r ON r.id = l.k";
            let mut times = Vec::new();
            for round in 0..6 {
                let start = Instant::now();
                let result = session.execute(join, &[]).await.unwrap();
                let elapsed = start.elapsed();
                if round >= 1 {
                    times.push(elapsed);
                    let rows = match result.outcome {
                        trixdb_sql::Outcome::Rows(rows) => rows.into_rows().unwrap(),
                        _ => panic!(),
                    };
                    assert_eq!(rows[0].values[0], Value::Int64(distinct.min(100_000)));
                }
            }
            times.sort();
            let median = times[times.len() / 2];
            println!(
                "distinct={distinct}: median {:?} ({:.2}us/key)",
                median,
                median.as_secs_f64() * 1e6 / distinct as f64
            );
        }
    });
}
