//! What the guide "Replace Testcontainers" says a database for a test costs.
//!
//!   cargo run --release --example test_costs

use std::time::{Duration, Instant};

use mysql_async::prelude::*;
use trixdb::{Database, MysqlOptions, SessionConfig};

const ROUNDS: usize = 200;

fn median(mut times: Vec<Duration>) -> Duration {
    times.sort();
    times[times.len() / 2]
}

/// The time until a client on the network has the answer to its first query.
async fn serve_and_ask(db: &Database) {
    let options = MysqlOptions::development_loopback("test").unwrap();
    let server = db
        .serve_mysql_with_options("127.0.0.1:0", options)
        .await
        .unwrap();
    let url = format!("mysql://app:test@127.0.0.1:{}", server.local_addr().port());
    let mut client = mysql_async::Conn::from_url(url).await.unwrap();
    let one: Option<i64> = client.query_first("SELECT 1").await.unwrap();
    assert_eq!(one, Some(1));
    client.disconnect().await.unwrap();
    server.stop().await;
}

#[tokio::main]
async fn main() {
    let mut fresh = vec![];
    for _ in 0..ROUNDS {
        let start = Instant::now();
        serve_and_ask(&Database::in_memory().unwrap()).await;
        fresh.push(start.elapsed());
    }
    println!(
        "new database, listener, client, first query, stop: {:?}",
        median(fresh)
    );

    for rows in [0, 10_000] {
        let db = Database::in_memory().unwrap();
        let mut session = db.session_with(SessionConfig::mysql()).unwrap();
        for table in 0..50 {
            let columns = "id INT PRIMARY KEY, name VARCHAR(40), at DATETIME, KEY (name)";
            session
                .execute(&format!("CREATE TABLE t{table} ({columns})"), &[])
                .unwrap();
        }
        for id in 0..rows {
            let insert = format!("INSERT INTO t{} VALUES ({id}, 'name {id}', NOW())", id % 50);
            session.execute(&insert, &[]).unwrap();
        }
        let template = db.memory_template().unwrap();
        let (mut copied, mut used) = (vec![], vec![]);
        for _ in 0..ROUNDS {
            let start = Instant::now();
            let copy = template.fork().unwrap();
            copied.push(start.elapsed());
            let mut session = copy.session_with(SessionConfig::mysql()).unwrap();
            session
                .execute("INSERT INTO t1 VALUES (-1, 'x', NOW())", &[])
                .unwrap();
            session
                .query("SELECT * FROM t1 WHERE id = -1", &[])
                .unwrap()
                .into_rows()
                .unwrap();
            drop((session, copy));
            used.push(start.elapsed());
        }
        println!(
            "50 tables, {rows} rows: copy {:?}, copy, insert, read and drop {:?}",
            median(copied),
            median(used)
        );
    }
}
