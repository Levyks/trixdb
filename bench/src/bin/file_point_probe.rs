//! E7c evidence: file-backend point-read cost per fresh snapshot.

use std::time::Instant;
use trixdb_core::Value;
use trixdb_sql::EngineExt as _;
use trixdb_sql::{Engine, SessionConfig};

fn main() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let dir = std::env::temp_dir().join(format!("e7cprobe{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let engine = Engine::open(dir.join("e7c.redb")).unwrap();
        let mut session = engine.session(SessionConfig::oracle());
        session
            .execute("CREATE TABLE pt (id NUMBER PRIMARY KEY, v NUMBER)", &[])
            .unwrap();
        let insert = session.prepare("INSERT INTO pt VALUES(?, ?)").unwrap();
        let batch: Vec<Vec<Value>> = (1..=1000i64)
            .map(|i| vec![Value::Int64(i), Value::Int64(i)])
            .collect();
        session.execute_many(&insert, &batch).unwrap();
        session.execute("COMMIT", &[]).unwrap();
        // warm
        for i in 0..200i64 {
            let _ = session
                .execute(
                    "SELECT v FROM pt WHERE id = ?",
                    &[Value::Int64(i % 1000 + 1)],
                )
                .unwrap();
        }
        let mut times = Vec::new();
        for round in 0..10 {
            let start = Instant::now();
            for i in 0..500i64 {
                let _ = session
                    .execute(
                        "SELECT v FROM pt WHERE id = ?",
                        &[Value::Int64((i + round) % 1000 + 1)],
                    )
                    .unwrap();
            }
            times.push(start.elapsed().as_secs_f64() * 1e6 / 500.0);
        }
        times.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!(
            "file point select: median {:.2}us min {:.2}us",
            times[times.len() / 2],
            times[0]
        );
        drop(session);
        drop(engine);
        let _ = std::fs::remove_dir_all(&dir);
    });
}
