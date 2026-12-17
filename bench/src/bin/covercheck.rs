use trixdb_core::Value;
use trixdb_sql::EngineExt as _;
use trixdb_sql::{Engine, SessionConfig};

fn main() {
    {
        let engine = Engine::in_memory().unwrap();
        let mut session = engine.session(SessionConfig::oracle());
        session
            .execute(
                "CREATE TABLE t(id INTEGER PRIMARY KEY, account_id INTEGER, amount INTEGER)",
                &[],
            )
            .unwrap();
        session
            .execute("CREATE INDEX idx_t_account ON t(account_id)", &[])
            .unwrap();
        let ins = session.prepare("INSERT INTO t VALUES(?, ?, ?)").unwrap();
        let batch: Vec<Vec<Value>> = (1..=100i64)
            .map(|i| vec![Value::Int64(i), Value::Int64(i), Value::Int64(i)])
            .collect();
        session.execute_many(&ins, &batch).unwrap();
        session.execute("COMMIT", &[]).unwrap();
        let before = session.plan_stats();
        let _ = session
            .execute(
                "SELECT COUNT(account_id) FROM t WHERE account_id >= 1 AND id + 1 > 0",
                &[],
            )
            .unwrap();
        let after = session.plan_stats();
        println!(
            "covering scans: {} -> {}",
            before.covering_index_scans, after.covering_index_scans
        );
        println!(
            "index scans: {} -> {}",
            before.index_scans, after.index_scans
        );
    }
}
