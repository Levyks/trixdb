use trixdb_core::Value;
use trixdb_sql::{Engine, SessionConfig};

fn main() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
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
        let batch: Vec<Vec<Value>> = (1..=500i64).map(|i| vec![Value::Int64(i), Value::Int64((i - 1) % 5000 + 1), Value::Int64(i)]).collect();
        session.execute_many(&insert, &batch).await.unwrap();
        session.execute("COMMIT", &[]).await.unwrap();
        let sql = "SELECT COUNT(*) FROM bench_accounts a JOIN bench_audit t ON t.account_id = a.id WHERE a.branch = 7";
        let _ = session.execute(sql, &[]).await.unwrap();
        let stats = session.plan_stats();
        eprintln!("join stats: index={} covering={} full={} proj_dec={} full_dec={} visits={} points={}",
            stats.index_scans, stats.covering_index_scans, stats.full_scans,
            stats.projected_row_decodes, stats.full_row_decodes, stats.scan_visit_calls, stats.point_scans);
    });
}
