use trixdb::{Database, Value};

#[tokio::main(flavor = "multi_thread", worker_threads = 3)]
async fn main() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session();
    for sql in [
        "CREATE USER scott IDENTIFIED BY \"fixture-scott-pw\"",
        "GRANT DBA TO scott",
    ] {
        s.execute(sql, &[]).await.unwrap();
    }
    s.execute("CREATE TABLE scott.x(id INTEGER PRIMARY KEY)", &[])
        .await
        .unwrap();
    let p = s.prepare("INSERT INTO scott.x VALUES(:1)").await.unwrap();
    let rows: Vec<_> = (1..=2500).map(|i| vec![Value::Int64(i)]).collect();
    s.execute_many(&p, &rows).await.unwrap();
    s.commit().await.unwrap();
    let listener = db.serve_tns("127.0.0.1:0").await.unwrap();
    let status = std::process::Command::new("python")
        .args(["-B", "-u", "-c", include_str!("cancel.py")])
        .arg(listener.local_addr().port().to_string())
        .arg("scott")
        .arg("fixture-scott-pw")
        .status()
        .unwrap();
    listener.stop().await;
    assert!(status.success());
}
