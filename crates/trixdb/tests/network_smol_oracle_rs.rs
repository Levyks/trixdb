#![cfg(feature = "tns-smol")]
//! End-to-end proof that TrixDB serves Oracle clients over TNS on the `smol`
//! async runtime (`SmolRuntime`) without any Tokio runtime driving the server.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use std::sync::mpsc;
use std::time::Duration;

use oracle_rs::{Config as OracleConfig, Connection as OracleConnection, Value as OracleValue};
use trixdb::SmolRuntime;

#[path = "support/facade.rs"]
mod facade;

fn row_i64(row: &oracle_rs::Row, index: usize) -> Option<i64> {
    match row.get(index)? {
        OracleValue::Integer(value) => Some(*value),
        OracleValue::Number(value) => value.to_i64().ok(),
        OracleValue::String(value) => value.parse().ok(),
        _ => None,
    }
}

async fn connect(port: u16) -> OracleConnection {
    let mut last = None;
    for _ in 0..40 {
        match OracleConnection::connect_with_config(OracleConfig::new(
            "127.0.0.1",
            port,
            "TRIXDB",
            facade::accounts::DEVELOPER,
            facade::accounts::DEVELOPER_PASSWORD,
        ))
        .await
        {
            Ok(conn) => return conn,
            Err(e) => {
                last = Some(e);
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
    panic!("oracle-rs could not connect to smol server: {last:?}");
}

#[test]
fn smol_runtime_serves_oracle_rs_end_to_end() {
    let (addr_tx, addr_rx) = mpsc::channel::<u16>();
    let (stop_tx, stop_rx) = smol::channel::bounded::<()>(1);

    let server_thread = std::thread::spawn(move || {
        // Drive the TrixDB server purely on smol's executor (multiple worker
        // threads or LocalExecutor+block_on; smol::spawn uses the global multi-threaded
        // smol executor automatically).
        smol::block_on(async move {
            let db = facade::developer_database();
            let handle = db
                .serve_tns_with_runtime("127.0.0.1:0", SmolRuntime)
                .await
                .unwrap();
            let port = handle.local_addr().port();
            addr_tx.send(port).unwrap();
            let _ = stop_rx.recv().await;
            let report = handle.shutdown(Duration::from_millis(500)).await.unwrap();
            assert_eq!(report.timed_out, 0, "smol shutdown timed out: {report}");
        });
    });

    let port = addr_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    // Client driver (`oracle-rs`) runs on its own Tokio runtime over TCP against the smol server.
    let client_rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    client_rt.block_on(async move {
        let conn = connect(port).await;
        let dual = conn.query("SELECT 1 FROM DUAL", &[]).await.unwrap();
        assert_eq!(dual.rows.len(), 1);
        assert_eq!(row_i64(&dual.rows[0], 0), Some(1));

        conn.execute(
            "CREATE TABLE smol_items (id NUMBER PRIMARY KEY, label VARCHAR2(50))",
            &[],
        )
        .await
        .unwrap();
        conn.execute("INSERT INTO smol_items VALUES (1, 'smol-one')", &[])
            .await
            .unwrap();
        conn.execute("INSERT INTO smol_items VALUES (2, 'smol-two')", &[])
            .await
            .unwrap();
        conn.commit().await.unwrap();

        let rows = conn
            .query("SELECT id, label FROM smol_items ORDER BY id", &[])
            .await
            .unwrap();
        assert_eq!(rows.rows.len(), 2);
        assert_eq!(row_i64(&rows.rows[0], 0), Some(1));
        assert_eq!(
            rows.rows[0].get(1).and_then(|v| v.as_str()),
            Some("smol-one")
        );
        assert_eq!(row_i64(&rows.rows[1], 0), Some(2));
        assert_eq!(
            rows.rows[1].get(1).and_then(|v| v.as_str()),
            Some("smol-two")
        );

        conn.close().await.unwrap();
    });

    stop_tx.try_send(()).unwrap();
    server_thread.join().expect("smol server thread panicked");
}
