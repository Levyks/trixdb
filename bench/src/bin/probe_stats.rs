use trixdb_sql::{Engine, SessionConfig};
use trixdb_core::Value;

#[tokio::main]
async fn main() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session.execute("CREATE TABLE l (id NUMBER PRIMARY KEY, k NUMBER, j NUMBER)", &[]).await.unwrap();
    session.execute("CREATE TABLE r (id NUMBER PRIMARY KEY, v NUMBER)", &[]).await.unwrap();
    for i in 1..=300i64 {
        session.execute("INSERT INTO l (id, k, j) VALUES (?, ?, ?)", &[Value::Int64(i), Value::Int64(i), Value::Int64(0)]).await.unwrap();
        session.execute("INSERT INTO r (id, v) VALUES (?, ?)", &[Value::Int64(i), Value::Int64(i)]).await.unwrap();
    }
    let before = session.plan_stats();
    let mut cursor = session.query("SELECT COUNT(*) FROM l JOIN r ON r.id = l.k", &[]).await.unwrap();
    while cursor.next_row().unwrap().is_some() {}
    let after = session.plan_stats();
    eprintln!("join_lookup: +{}", after.join_lookup_scans - before.join_lookup_scans);
    eprintln!("point_scans: +{}", after.point_scans - before.point_scans);
    eprintln!("full_scans: +{}", after.full_scans - before.full_scans);
    eprintln!("index_scans: +{}", after.index_scans - before.index_scans);
}
