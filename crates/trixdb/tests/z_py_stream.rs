#![cfg(feature = "tns")]
#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
#[path = "support/facade.rs"]
mod facade;

/// Wire-streaming proof with the reference thin driver (P3.1.3 end-to-end):
/// python-oracledb fetches a 1000-row result in exact 100-row round-trips
/// and a cursor abandoned mid-stream leaves the session healthy. Skips
/// gracefully where python/oracledb is unavailable.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn python_oracledb_streams_many_rows() {
    let db = facade::developer_database();
    let listener = db.serve_tns("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().port();
    let output = std::process::Command::new("python")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/py_stream_probe.py"
        ))
        .arg(port.to_string())
        .arg(facade::accounts::DEVELOPER)
        .arg(facade::accounts::DEVELOPER_PASSWORD)
        .output();
    let Ok(output) = output else {
        eprintln!("python not available — skipping");
        listener.stop().await;
        return;
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    println!("stdout: {stdout}\nstderr: {stderr}");
    if stdout.contains("SKIP:") {
        eprintln!("oracledb not installed — skipping");
        listener.stop().await;
        return;
    }
    assert!(
        stdout.contains("MANYROWS OK"),
        "streaming rows: {stdout} {stderr}"
    );
    assert!(stdout.contains("ABANDON OK"), "abandon: {stdout} {stderr}");
    listener.stop().await;
}
