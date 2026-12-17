//! Decisive split of the join floor: probe-side scan cost vs outer-side
//! grouping cost. Same outer cardinality, different distinct-key counts.

use std::time::Instant;
use trixdb_core::Value;
use trixdb_sql::EngineExt as _;
use trixdb_sql::{Engine, SessionConfig};

fn main() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        for (label, key_fn) in [("unique keys", 1i64), ("shared key", 0i64)] {
            let _ = key_fn;
            let engine = Engine::in_memory().unwrap();
            let mut session = engine.session(SessionConfig::oracle());
            session
                .execute(
                    "CREATE TABLE a(id INTEGER PRIMARY KEY, branch INTEGER, joinkey INTEGER)",
                    &[],
                )
                .unwrap();
            session
                .execute(
                    "CREATE TABLE t(id INTEGER PRIMARY KEY, account_id INTEGER, amount INTEGER)",
                    &[],
                )
                .unwrap();
            session
                .execute("CREATE INDEX idx_a_branch ON a(branch)", &[])
                .unwrap();
            session
                .execute("CREATE INDEX idx_t_account ON t(account_id)", &[])
                .unwrap();
            let ins_a = session.prepare("INSERT INTO a VALUES(?, ?, ?)").unwrap();
            let unique = label == "unique keys";
            let batch: Vec<Vec<Value>> = (1..=500i64)
                .map(|i| {
                    // unique keys: joinkey distinct per row; shared: constant.
                    let key = if unique { i } else { 1 };
                    vec![Value::Int64(i), Value::Int64(i % 10), Value::Int64(key)]
                })
                .collect();
            session.execute_many(&ins_a, &batch).unwrap();
            let ins_t = session.prepare("INSERT INTO t VALUES(?, ?, ?)").unwrap();
            // audit rows keyed so probes find nothing — pure overhead measurement.
            let batch: Vec<Vec<Value>> = (1..=10i64)
                .map(|i| vec![Value::Int64(i), Value::Int64(999999), Value::Int64(i)])
                .collect();
            session.execute_many(&ins_t, &batch).unwrap();
            session.execute("COMMIT", &[]).unwrap();
            // branch 7 -> 50 outer rows.
            let sql =
                "SELECT COUNT(*) FROM a JOIN t ON t.account_id = a.joinkey WHERE a.branch = 7";
            let mut times = Vec::new();
            for round in 0..10 {
                let start = Instant::now();
                for _ in 0..30 {
                    let _ = session.execute(sql, &[]).unwrap();
                }
                if round >= 2 {
                    times.push(start.elapsed().as_secs_f64() * 1e6 / 30.0);
                }
            }
            times.sort_by(|a, b| a.partial_cmp(b).unwrap());
            println!("{label}: {:.2}us", times[times.len() / 2]);
        }
    });
}
