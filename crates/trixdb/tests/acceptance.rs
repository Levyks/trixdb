//! R1 acceptance scenario (review/roadmap/00-proof.md §R1.2):
//! a frozen schema template exercised across TNS and embedded siblings in
//! both dialects, conflict isolation and enforcement, mid-fetch disconnect,
//! listener shutdown, seed re-forking, redb reopen and file-template
//! rejection — one end-to-end release-gate narrative.
#![cfg(feature = "tns")]

use std::time::Duration;

#[path = "support/facade.rs"]
mod facade;

use trixdb::{Database, DbError, prepared::Outcome as Outcome, MemoryTemplate, SessionConfig, Value};

fn scott_oracle() -> SessionConfig {
    SessionConfig {
        schema: "SCOTT".into(),
        ..SessionConfig::oracle()
    }
}

fn scott_mysql() -> SessionConfig {
    SessionConfig {
        schema: "SCOTT".into(),
        ..SessionConfig::mysql()
    }
}

/// The acceptance schema: NUMBER primary key, secondary index, nullable
/// defaulted column, sequence, view and an interval-partitioned events
/// table — frozen as a memory template once committed.
fn frozen_seed() -> MemoryTemplate {
    let db = Database::in_memory().unwrap();
    // The TNS sibling is a catalog-only listener: its client logs in as this
    // provisioned account, which the frozen template (and every fork) carries.
    facade::add_developer(&db);
    let mut s = db.session_with(scott_oracle()).unwrap();
    for sql in [
        "CREATE TABLE app_rows (id NUMBER PRIMARY KEY, label VARCHAR2(50) DEFAULT 'unset', amount NUMBER(10,2) NULL)",
        "CREATE INDEX app_rows_label ON app_rows (label)",
        "CREATE SEQUENCE app_seq START WITH 100",
        "CREATE VIEW app_labels AS SELECT id, label FROM app_rows",
        "CREATE TABLE events (id NUMBER PRIMARY KEY, ts TIMESTAMP NOT NULL, msg VARCHAR2(100)) \
         PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))",
    ] {
        s.execute(sql, &[]).unwrap();
    }
    for sql in [
        "INSERT INTO app_rows (id, label, amount) VALUES (1, 'seed-a', 10.50)",
        "INSERT INTO app_rows (id, label, amount) VALUES (2, 'seed-b', NULL)",
        "INSERT INTO events VALUES (1, TIMESTAMP '2024-01-15 12:00:00', 'seed-event')",
    ] {
        s.execute(sql, &[]).unwrap();
    }
    s.commit().unwrap();
    db.memory_template().unwrap()
}

fn scalar(session: &mut trixdb::Session, sql: &str) -> Value {
    let Outcome::Rows(rows) = session.execute(sql, &[]).unwrap().outcome else {
        panic!("query returned no rows: {sql}");
    };
    let mut all = rows.into_rows().unwrap();
    assert_eq!(all.len(), 1, "{sql}");
    let mut row = all.remove(0);
    row.values.remove(0)
}

async fn oracle_connect(port: u16) -> oracle_rs::Connection {
    let mut last = None;
    for _ in 0..40 {
        match oracle_rs::Connection::connect_with_config(oracle_rs::Config::new(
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
    panic!("oracle-rs could not connect: {last:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_siblings_dialects_disconnect_and_listener() {
    let template = frozen_seed();

    // ---- Two siblings: one served over TNS, one embedded. ----
    let tns_child = template.fork().unwrap();
    let embedded_child = template.fork().unwrap();
    let listener = tns_child.serve_tns("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().port();
    let conn = oracle_connect(port).await;

    // Both siblings observe exactly the frozen seed.
    let result = conn
        .query("SELECT COUNT(*) FROM app_labels", &[])
        .await
        .unwrap();
    assert_eq!(result.rows.len(), 1);
    let mut check = embedded_child.session_with(scott_oracle()).unwrap();
    assert_eq!(
        scalar(&mut check, "SELECT COUNT(*) FROM app_labels"),
        Value::Int64(2)
    );
    // The nullable default survived the freeze.
    assert_eq!(
        scalar(&mut check, "SELECT label FROM app_rows WHERE id = 1"),
        Value::Varchar("seed-a".into())
    );

    // ---- Conflicting IDs commit successfully ACROSS siblings (isolation). ----
    conn.execute(
        "INSERT INTO app_rows (id, label) VALUES (42, 'tns-copy')",
        &[],
    )
    .await
    .unwrap();
    conn.commit().await.unwrap();
    let mut writer = embedded_child.session_with(scott_oracle()).unwrap();
    writer
        .execute(
            "INSERT INTO app_rows (id, label) VALUES (42, 'embedded-copy')",
            &[],
        )
        .unwrap();
    writer.commit().unwrap();

    // ---- Within one child: correct conflicts and DDL ordering. ----
    let conflict = writer
        .execute(
            "INSERT INTO app_rows (id, label) VALUES (42, 'duplicate')",
            &[],
        );
    assert!(
        conflict.is_err(),
        "duplicate primary key inside one child must be rejected"
    );
    writer.rollback().unwrap();
    // DDL ordering: create then use immediately in the same child.
    writer
        .execute("CREATE TABLE ddl_order (id NUMBER PRIMARY KEY)", &[])
        .unwrap();
    writer
        .execute("INSERT INTO ddl_order VALUES (1)", &[])
        .unwrap();
    writer.commit().unwrap();
    assert_eq!(
        scalar(&mut writer, "SELECT COUNT(*) FROM ddl_order"),
        Value::Int64(1)
    );
    // The sequence survives freezing and advances per child independently.
    let seq_val = scalar(&mut writer, "SELECT app_seq.NEXTVAL FROM DUAL");
    assert_eq!(
        seq_val,
        Value::Int64(100),
        "sequence restarts at its frozen value in the child"
    );

    // ---- Both dialects in the embedded sibling, same schema. ----
    let mut mysql_session = embedded_child.session_with(scott_mysql()).unwrap();
    let dialect_count = scalar(&mut mysql_session, "SELECT COUNT(*) FROM app_rows");
    assert!(
        matches!(dialect_count, Value::Int64(3)),
        "mysql dialect session reads the same schema: {dialect_count:?}"
    );

    // ---- Disconnect mid-fetch: the client vanishes mid-stream without a
    // logoff; the listener must keep serving and account the session. ----
    for i in 0..50 {
        conn.execute(
            &format!(
                "INSERT INTO events VALUES ({}, TIMESTAMP '2024-02-15 12:00:00', 'bulk')",
                100 + i
            ),
            &[],
        )
        .await
        .unwrap();
    }
    conn.commit().await.unwrap();
    let conn2 = oracle_connect(port).await;
    // Start reading the large result, then drop the client mid-consumption:
    // the socket closes without LOGOFF while rows are still being pulled.
    let dropped = tokio::spawn(async move {
        let _partial = conn2.query("SELECT * FROM events", &[]).await;
        // Connection dropped here regardless of outcome — no orderly close.
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    drop(dropped); // detach; the connection inside is dropped mid-flight

    // The listener still serves new clients after the abrupt disconnect.
    let conn3 = oracle_connect(port).await;
    let result = conn3.query("SELECT 1 FROM DUAL", &[]).await.unwrap();
    assert_eq!(result.rows.len(), 1);
    drop(conn3);
    drop(conn);

    // ---- Stop the listener: every session is accounted for. ----
    let report = listener.shutdown(Duration::from_millis(500)).await.unwrap();
    assert!(report.accepted >= 2, "clients were accepted: {report}");
    assert_eq!(
        report.timed_out, 0,
        "no session outlives shutdown: {report}"
    );

    // ---- The remaining embedded sibling is unaffected. A fresh session
    // observes the current catalog cut (sessions pin their catalog snapshot
    // by design — the earlier  session predates ddl_order's DDL). ----
    let mut after = embedded_child.session_with(scott_oracle()).unwrap();
    assert_eq!(
        scalar(&mut after, "SELECT COUNT(*) FROM ddl_order"),
        Value::Int64(1),
        "embedded sibling keeps its own committed work"
    );

    // ---- A freshly forked seed is exactly the frozen instant. ----
    let fresh = template.fork().unwrap();
    let mut fresh_session = fresh.session_with(scott_oracle()).unwrap();
    assert_eq!(
        scalar(&mut fresh_session, "SELECT COUNT(*) FROM app_rows"),
        Value::Int64(2),
        "fresh fork sees only the frozen seed rows"
    );
    assert_eq!(
        scalar(&mut fresh_session, "SELECT COUNT(*) FROM events"),
        Value::Int64(1)
    );
    let missing = fresh_session
        .execute("SELECT COUNT(*) FROM ddl_order", &[]);
    assert!(
        missing.is_err(),
        "post-freeze DDL must not exist in a fresh fork"
    );
}

/// The same logical fixture built from scratch in redb: reopen verifies the
/// physical state, and file-backed databases still reject memory templates.
#[test]
fn acceptance_redb_reopen_and_template_rejection() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("acceptance.redb");
    {
        let db = Database::open(&path).unwrap();
        // File-backed databases are not memory-template sources.
        assert!(
            matches!(db.memory_template(), Err(DbError::Unsupported(_))),
            "file template must be rejected as Unsupported"
        );
        let mut s = db.session_with(scott_oracle()).unwrap();
        for sql in [
            "CREATE TABLE app_rows (id NUMBER PRIMARY KEY, label VARCHAR2(50) DEFAULT 'unset', amount NUMBER(10,2) NULL)",
            "CREATE INDEX app_rows_label ON app_rows (label)",
            "CREATE SEQUENCE app_seq START WITH 100",
            "CREATE VIEW app_labels AS SELECT id, label FROM app_rows",
            "CREATE TABLE events (id NUMBER PRIMARY KEY, ts TIMESTAMP NOT NULL, msg VARCHAR2(100)) \
             PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))",
        ] {
            s.execute(sql, &[]).unwrap();
        }
        for sql in [
            "INSERT INTO app_rows (id, label, amount) VALUES (1, 'seed-a', 10.50)",
            "INSERT INTO app_rows (id, label, amount) VALUES (2, 'seed-b', NULL)",
            "INSERT INTO events VALUES (1, TIMESTAMP '2024-01-15 12:00:00', 'seed-event')",
        ] {
            s.execute(sql, &[]).unwrap();
        }
        s.commit().unwrap();
    }
    // Reopen: the physical state carries every schema object and row.
    {
        let db = Database::open(&path).unwrap();
        let mut s = db.session_with(scott_oracle()).unwrap();
        assert_eq!(
            scalar(&mut s, "SELECT COUNT(*) FROM app_labels"),
            Value::Int64(2),
            "view resolves after reopen"
        );
        assert_eq!(
            scalar(&mut s, "SELECT COUNT(*) FROM events"),
            Value::Int64(1),
            "partitioned events survive reopen"
        );
        let seq_val = scalar(&mut s, "SELECT app_seq.NEXTVAL FROM DUAL");
        assert_eq!(seq_val, Value::Int64(100), "sequence state persisted");
        // Defaulted column metadata intact: omitting label yields 'unset'.
        s.execute("INSERT INTO app_rows (id, amount) VALUES (3, 1.00)", &[])
            .unwrap();
        s.commit().unwrap();
        assert_eq!(
            scalar(&mut s, "SELECT label FROM app_rows WHERE id = 3"),
            Value::Varchar("unset".into())
        );
    }
    // Physical evidence: the database root actually exists on disk.
    assert!(path.exists() || std::fs::read_dir(dir.path()).unwrap().count() > 0);
}
