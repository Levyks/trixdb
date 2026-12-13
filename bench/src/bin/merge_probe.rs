//! Measure the forced merge join against the default indexed nested loop
//! on the motivating query shape — the J3/J4 evidence probe.

use std::time::Instant;
use trixdb_core::Value;
use trixdb_sql::{Engine, SessionConfig};

fn main() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        for audit_rows in [500i64, 5000] {
            let engine = Engine::in_memory().unwrap();
            let mut session = engine.session(SessionConfig::oracle());
            session.execute("CREATE TABLE bench_accounts(id NUMBER PRIMARY KEY, branch NUMBER, balance NUMBER)", &[]).await.unwrap();
            session.execute("CREATE INDEX idx_accounts_branch ON bench_accounts(branch)", &[]).await.unwrap();
            session.execute("CREATE TABLE bench_audit(id NUMBER PRIMARY KEY, account_id NUMBER, amount NUMBER)", &[]).await.unwrap();
            session.execute("CREATE INDEX idx_audit_account ON bench_audit(account_id)", &[]).await.unwrap();
            let insert = session.prepare("INSERT INTO bench_accounts VALUES(?, ?, ?)").await.unwrap();
            let batch: Vec<Vec<Value>> = (1..=5000i64).map(|i| vec![Value::Int64(i), Value::Int64((i - 1) % 100 + 1), Value::Int64(i * 3)]).collect();
            session.execute_many(&insert, &batch).await.unwrap();
            let insert = session.prepare("INSERT INTO bench_audit VALUES(?, ?, ?)").await.unwrap();
            let batch: Vec<Vec<Value>> = (1..=audit_rows).map(|i| vec![Value::Int64(i), Value::Int64((i - 1) % 5000 + 1), Value::Int64(i)]).collect();
            session.execute_many(&insert, &batch).await.unwrap();
            session.execute("COMMIT", &[]).await.unwrap();

            let sql = "SELECT COUNT(*) FROM bench_accounts a JOIN bench_audit t ON t.account_id = a.id WHERE a.branch = 7";
            // correctness cross-check first
            let stock = session.execute(sql, &[]).await.unwrap();
            let controls = trixdb_sql::controls::PlanControls {
                force_merge_join: true,
                ..Default::default()
            };
            let mut merge_session = engine.session(SessionConfig::oracle());
            merge_session.set_plan_controls(controls);
            let merged = merge_session.execute(sql, &[]).await.unwrap();
            let extract = |r: trixdb_sql::Execution| match r.outcome {
                trixdb_sql::Outcome::Rows(rows) => rows.into_rows().unwrap()[0].values[0].clone(),
                other => panic!("{other:?}"),
            };
            let (stock_count, merge_count) = (extract(stock), extract(merged));
            assert_eq!(stock_count, merge_count, "merge result diverges");
            let stats = merge_session.plan_stats();
            eprintln!("audit={audit_rows} merge scan stats: index={} covering={} full={} projected_decodes={} full_decodes={}",
                stats.index_scans, stats.covering_index_scans, stats.full_scans,
                stats.projected_row_decodes, stats.full_row_decodes);

            // Lazy execution: timings MUST pull the cursor or they measure
            // compilation only — a vacuous measurement.
            for (name, sess) in [("inl", &mut session), ("merge", &mut merge_session)] {
                for _ in 0..5 {
                    let mut cursor = sess.query(sql, &[]).await.unwrap();
                    while cursor.next_row().unwrap().is_some() {}
                }
                let mut times = Vec::new();
                for _ in 0..25 {
                    let start = Instant::now();
                    let mut cursor = sess.query(sql, &[]).await.unwrap();
                    while cursor.next_row().unwrap().is_some() {}
                    times.push(start.elapsed().as_secs_f64() * 1e6);
                }
                times.sort_by(|x, y| x.partial_cmp(y).unwrap());
                println!("audit={audit_rows} {name}: median {:.1}us min {:.1}us", times[times.len()/2], times[0]);
            }
        }
    });
}
