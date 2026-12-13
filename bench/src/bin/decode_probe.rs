//! E9c baseline: per-row scan/decode cost by row shape — narrow vs wide,
//! projection width, binary vs text payloads, variable-length columns.
//! The candidate work (borrowed decode, copy elimination) must be measured
//! against these controls.

use std::time::Instant;

async fn scan_us(sql: &str, session: &mut trixdb::Session, rows_expect: usize) -> f64 {
    // Warm once, then measure best-of-5 full scans.
    for _ in 0..2 {
        let result = session.execute(sql, &[]).await.unwrap();
        let rows = match result.outcome {
            trixdb::Outcome::Rows(rows) => rows.into_rows().unwrap(),
            other => panic!("expected rows: {other:?}"),
        };
        assert_eq!(rows.len(), rows_expect, "{sql}");
    }
    let mut best = f64::MAX;
    for _ in 0..5 {
        let start = Instant::now();
        let result = session.execute(sql, &[]).await.unwrap();
        let trixdb::Outcome::Rows(rows) = result.outcome else { panic!() };
        let count = rows.into_rows().unwrap().len();
        let elapsed = start.elapsed().as_nanos() as f64;
        best = best.min(elapsed / count as f64);
    }
    best
}

#[tokio::main]
async fn main() {
    let db = trixdb::Database::in_memory().unwrap();
    let mut session = db.session();
    // Narrow rows: 3 int columns. Wide rows: 12 mixed columns with text.
    session
        .execute("CREATE TABLE dec_narrow(a NUMBER PRIMARY KEY, b NUMBER, c NUMBER)", &[])
        .await
        .unwrap();
    session
        .execute(
            "CREATE TABLE dec_wide(a NUMBER PRIMARY KEY, b NUMBER, c VARCHAR(40), d NUMBER, e VARCHAR(40), f NUMBER, g VARCHAR(40), h NUMBER, i VARCHAR(40), j NUMBER, k VARCHAR(40), l NUMBER)",
            &[],
        )
        .await
        .unwrap();
    let n = 2000i64;
    let insert = session.prepare("INSERT INTO dec_narrow VALUES(?, ?, ?)").await.unwrap();
    let rows: Vec<Vec<trixdb::Value>> = (1..=n)
        .map(|i| vec![trixdb::Value::Int64(i), trixdb::Value::Int64(i * 2), trixdb::Value::Int64(i * 3)])
        .collect();
    session.execute_many(&insert, &rows).await.unwrap();
    let insert = session
        .prepare("INSERT INTO dec_wide VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)")
        .await
        .unwrap();
    let rows: Vec<Vec<trixdb::Value>> = (1..=n)
        .map(|i| {
            let text = format!("text-value-{i}");
            let mut v = vec![trixdb::Value::Int64(i)];
            for k in 0..5 {
                v.push(trixdb::Value::Int64(i * (k + 2)));
                v.push(trixdb::Value::Varchar(text.clone().into()));
            }
            v.push(trixdb::Value::Int64(i * 7));
            v
        })
        .collect();
    session.execute_many(&insert, &rows).await.unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    let n = n as usize;

    println!("shape,projection,ns_per_row");
    for (table, width) in [("dec_narrow", "narrow"), ("dec_wide", "wide")] {
        let full = scan_us(&format!("SELECT * FROM {table}"), &mut session, n).await;
        println!("{width},full,{full:.0}");
        let one = scan_us(&format!("SELECT a FROM {table}"), &mut session, n).await;
        println!("{width},pk-only,{one:.0}");
        let count = scan_us(&format!("SELECT COUNT(*) FROM {table}"), &mut session, 1).await;
        println!("{width},count,{count:.0}");
    }
}
