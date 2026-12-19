//! Disposable loopback listeners for driver integration tests.
#[path = "../tests/support/accounts.rs"]
mod accounts;

#[tokio::main]
async fn main() {
    let db = trixdb::Database::in_memory().unwrap();
    {
        let mut owner = db.session().unwrap();
        accounts::provision_developer(&mut |sql| {
            owner.execute(sql, &[]).unwrap();
        });
    }
    let oracle = db.serve_tns("127.0.0.1:0").await.unwrap();
    let mysql = db.serve_mysql("127.0.0.1:0").await.unwrap();
    println!(
        "ORACLE={} MYSQL={}",
        oracle.local_addr().port(),
        mysql.local_addr().port()
    );
    let _ = std::io::stdin().read_line(&mut String::new());
    oracle.stop().await;
    mysql.stop().await;
}
