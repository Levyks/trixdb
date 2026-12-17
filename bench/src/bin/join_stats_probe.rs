use trixdb_core::Value;
use trixdb_sql::EngineExt as _;
use trixdb_sql::{Engine, SessionConfig};

fn main() {
    {
        let engine = Engine::in_memory().unwrap();
        let mut session = engine.session(SessionConfig::oracle());
        session
            .execute(
                "CREATE TABLE bench_accounts(id NUMBER PRIMARY KEY, branch NUMBER, balance NUMBER)",
                &[],
            )
            .unwrap();
        session
            .execute(
                "CREATE INDEX idx_accounts_branch ON bench_accounts(branch)",
                &[],
            )
            .unwrap();
        session
            .execute(
                "CREATE TABLE bench_audit(id NUMBER PRIMARY KEY, account_id NUMBER, amount NUMBER)",
                &[],
            )
            .unwrap();
        session
            .execute(
                "CREATE INDEX idx_audit_account ON bench_audit(account_id)",
                &[],
            )
            .unwrap();
        let insert = session
            .prepare("INSERT INTO bench_accounts VALUES(?, ?, ?)")
            .unwrap();
        let batch: Vec<Vec<Value>> = (1..=5000i64)
            .map(|i| {
                vec![
                    Value::Int64(i),
                    Value::Int64((i - 1) % 100 + 1),
                    Value::Int64(i * 3),
                ]
            })
            .collect();
        session.execute_many(&insert, &batch).unwrap();
        let insert = session
            .prepare("INSERT INTO bench_audit VALUES(?, ?, ?)")
            .unwrap();
        let batch: Vec<Vec<Value>> = (1..=500i64)
            .map(|i| {
                vec![
                    Value::Int64(i),
                    Value::Int64((i - 1) % 5000 + 1),
                    Value::Int64(i),
                ]
            })
            .collect();
        session.execute_many(&insert, &batch).unwrap();
        session.execute("COMMIT", &[]).unwrap();
        let sql = "SELECT COUNT(*) FROM bench_accounts a JOIN bench_audit t ON t.account_id = a.id WHERE a.branch = 7";
        let _ = session.execute(sql, &[]).unwrap();
        let stats = session.plan_stats();
        eprintln!(
            "join stats: index={} covering={} full={} proj_dec={} full_dec={} visits={} points={}",
            stats.index_scans,
            stats.covering_index_scans,
            stats.full_scans,
            stats.projected_row_decodes,
            stats.full_row_decodes,
            stats.scan_visit_calls,
            stats.point_scans
        );
    }
}
