#![cfg(feature = "tns")]

use oracle_rs::{Config as OracleConfig, Connection as OracleConnection, Value as OracleValue};
use trixdb::{Credentials, Database, SessionConfig, TnsOptions, Value};

fn row_i64(row: &oracle_rs::Row, index: usize) -> Option<i64> {
    match row.get(index)? {
        OracleValue::Integer(value) => Some(*value),
        OracleValue::Number(value) => value.to_i64().ok(),
        OracleValue::String(value) => value.parse().ok(),
        _ => None,
    }
}

async fn connect_as(port: u16, user: &str, password: &str) -> oracle_rs::Result<OracleConnection> {
    OracleConnection::connect_with_config(OracleConfig::new(
        "127.0.0.1",
        port,
        "TRIXDB",
        user,
        password,
    ))
    .await
}

async fn connect_retry(port: u16, user: &str, password: &str) -> OracleConnection {
    let mut last = None;
    for _ in 0..40 {
        match connect_as(port, user, password).await {
            Ok(conn) => return conn,
            Err(e) => {
                last = Some(e);
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        }
    }
    panic!("oracle-rs could not connect as {user}: {last:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bootstrap_admin_creates_once_and_preserves_rotated_password_across_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("bootstrap.db");

    // 1. Fresh DB with bootstrap_admin creates ADMIN (with DBA) using initial password.
    {
        let db = Database::open(&db_path).unwrap();
        let listener = db
            .serve_tns_with_options(
                "127.0.0.1:0",
                TnsOptions {
                    credentials: Credentials::default(),
                    bootstrap_admin: Some(("admin".into(), "init_pw".into())),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let port = listener.local_addr().port();

        let conn = connect_retry(port, "admin", "init_pw").await;
        conn.execute(
            "CREATE TABLE admin_items (id NUMBER PRIMARY KEY, label VARCHAR2(50))",
            &[],
        )
        .await
        .unwrap();
        conn.execute("INSERT INTO admin_items VALUES (1, 'boot')", &[])
            .await
            .unwrap();
        conn.commit().await.unwrap();

        // Rotate the admin password over SQL.
        conn.execute("ALTER USER admin IDENTIFIED BY rotated_pw", &[])
            .await
            .unwrap();
        conn.close().await.unwrap();
        listener.stop().await;
    }

    // 2. Reopen with the exact same initial bootstrap_admin config:
    //    existing ADMIN is NOT overwritten; old password is rejected, rotated password succeeds.
    {
        let db = Database::open(&db_path).unwrap();
        let listener = db
            .serve_tns_with_options(
                "127.0.0.1:0",
                TnsOptions {
                    credentials: Credentials::default(),
                    bootstrap_admin: Some(("admin".into(), "init_pw".into())),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let port = listener.local_addr().port();

        let old_err = match connect_as(port, "admin", "init_pw").await {
            Err(e) => e,
            Ok(_) => panic!("old bootstrap password must not be restored on reopen"),
        };
        let old_text = old_err.to_string();
        assert!(
            old_text.contains("1017") || old_text.contains("invalid username"),
            "expected ORA-01017 for old password, got: {old_text}"
        );

        let conn = connect_retry(port, "admin", "rotated_pw").await;
        let res = conn
            .query("SELECT label FROM admin_items WHERE id = 1", &[])
            .await
            .unwrap();
        assert_eq!(res.rows.len(), 1);
        assert_eq!(res.rows[0].get_string(0), Some("boot"));

        conn.close().await.unwrap();
        listener.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_verifiers_and_privileges_and_rotation_work_over_tns() {
    let db = Database::in_memory().unwrap();
    {
        let mut owner = db.session_with(SessionConfig {
            schema: "APP".into(),
            ..SessionConfig::oracle()
        });
        owner
            .execute(
                "CREATE TABLE sim_data (id NUMBER PRIMARY KEY, val VARCHAR2(50))",
                &[],
            )
            .unwrap();
        owner
            .execute("INSERT INTO sim_data VALUES (1, 'visible')", &[])
            .unwrap();
        owner
            .execute("CREATE VIEW sim_view AS SELECT id, val FROM sim_data", &[])
            .unwrap();
        owner.commit().unwrap();

        owner
            .execute("CREATE USER reader IDENTIFIED BY pw1", &[])
            .unwrap();
        owner
            .execute("GRANT CREATE SESSION TO reader", &[])
            .unwrap();
        owner
            .execute("GRANT SELECT ON sim_view TO reader", &[])
            .unwrap();
        owner
            .execute("CREATE USER locked_user IDENTIFIED BY pw_locked", &[])
            .unwrap();
        owner.execute("CREATE USER nopass_user", &[]).unwrap();
    }

    // Serve with empty Credentials (no plaintext passwords or dev fallback).
    let listener = db
        .serve_tns_with_options(
            "127.0.0.1:0",
            TnsOptions {
                credentials: Credentials::default(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let port = listener.local_addr().port();

    // Wait until listener accepts.
    let reader = connect_retry(port, "reader", "pw1").await;

    // Can read the granted view.
    let res = reader
        .query("SELECT id, val FROM app.sim_view", &[])
        .await
        .unwrap();
    assert_eq!(res.rows.len(), 1);
    assert_eq!(row_i64(&res.rows[0], 0), Some(1));
    assert_eq!(res.rows[0].get_string(1), Some("visible"));

    // DML on base table or view is rejected with ORA-01031 / ORA-00942 (table not visible or insufficient privileges).
    let dml_err = reader
        .execute("INSERT INTO app.sim_view VALUES (2, 'nope')", &[])
        .await
        .unwrap_err();
    let dml_text = dml_err.to_string();
    assert!(
        dml_text.contains("1031") || dml_text.contains("insufficient privileges"),
        "expected ORA-01031 on unpermitted DML, got: {dml_text}"
    );
    reader.close().await.unwrap();

    // Unknown user -> rejected at auth phase one (server sends ORA-01017).
    let unknown_err = match connect_as(port, "ghost", "pw1").await {
        Err(e) => e,
        Ok(_) => panic!("unknown user must be rejected"),
    };
    let unknown_text = unknown_err.to_string();
    assert!(
        unknown_text.contains("1017")
            || unknown_text.contains("invalid username")
            || unknown_text.contains("rejected authentication phase one"),
        "expected ORA-01017 / phase-one rejection for unknown user, got: {unknown_text}"
    );

    // Passwordless DB user -> rejected at auth phase one (server sends ORA-01017).
    let nopass_err = match connect_as(port, "nopass_user", "").await {
        Err(e) => e,
        Ok(_) => panic!("passwordless user must be rejected"),
    };
    let nopass_text = nopass_err.to_string();
    assert!(
        nopass_text.contains("1017")
            || nopass_text.contains("invalid username")
            || nopass_text.contains("rejected authentication phase one"),
        "expected ORA-01017 / phase-one rejection for passwordless user, got: {nopass_text}"
    );

    // User without CREATE SESSION -> server returns ORA-01045 at phase two
    // (oracle-rs 0.1.7 surfaces any phase-two Error packet as InvalidCredentials;
    // exact ORA-01045 code is asserted in trixdb-server-tns/tests/backend.rs).
    let locked_err = match connect_as(port, "locked_user", "pw_locked").await {
        Err(e) => e,
        Ok(_) => panic!("user without CREATE SESSION must be rejected"),
    };
    assert!(
        matches!(locked_err, oracle_rs::Error::InvalidCredentials)
            || locked_err.to_string().contains("1045"),
        "expected login rejection for locked_user, got: {locked_err}"
    );

    // Password rotation via ALTER USER takes effect immediately for new TNS logins.
    {
        let mut owner = db.session();
        owner
            .execute("ALTER USER reader IDENTIFIED BY pw2", &[])
            .unwrap();
    }
    let old_pw_err = match connect_as(port, "reader", "pw1").await {
        Err(e) => e,
        Ok(_) => panic!("old password pw1 must fail after rotation"),
    };
    assert!(
        old_pw_err.to_string().contains("1017")
            || old_pw_err.to_string().contains("invalid username"),
        "expected ORA-01017 after password rotation, got: {old_pw_err}"
    );

    let rotated = connect_retry(port, "reader", "pw2").await;
    let res = rotated
        .query("SELECT val FROM app.sim_view WHERE id = 1", &[])
        .await
        .unwrap();
    assert_eq!(res.rows[0].get_string(0), Some("visible"));
    rotated.close().await.unwrap();

    listener.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_only_listener_blocks_mutations_even_for_dba_admin() {
    let db = Database::in_memory().unwrap();
    {
        let mut s = db.session_with(SessionConfig {
            schema: "APP".into(),
            ..SessionConfig::oracle()
        });
        s.execute("CREATE TABLE sim_tbl (id NUMBER PRIMARY KEY, n NUMBER)", &[])
            .unwrap();
        s.execute("INSERT INTO sim_tbl VALUES (1, 42)", &[])
            .unwrap();
        s.execute("CREATE VIEW sim_view AS SELECT id, n FROM sim_tbl", &[])
            .unwrap();
        s.commit().unwrap();
        assert_eq!(
            s.query("SELECT n FROM sim_view", &[])
                .unwrap()
                .into_rows()
                .unwrap()[0]
                .values[0],
            Value::Int64(42)
        );
    }

    let listener = db
        .serve_tns_with_options(
            "127.0.0.1:0",
            TnsOptions {
                credentials: Credentials::default(),
                read_only: true,
                bootstrap_admin: Some(("ro_admin".into(), "admin_pw".into())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let port = listener.local_addr().port();

    let conn = connect_retry(port, "ro_admin", "admin_pw").await;

    // SELECT on compatibility view works.
    let res = conn
        .query("SELECT id, n FROM app.sim_view", &[])
        .await
        .unwrap();
    assert_eq!(res.rows.len(), 1);
    assert_eq!(row_i64(&res.rows[0], 1), Some(42));

    // Read-only PL/SQL & session statements work.
    conn.execute("BEGIN NULL; END;", &[]).await.unwrap();
    conn.execute("ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY-MM-DD'", &[])
        .await
        .unwrap();
    conn.commit().await.unwrap();

    // Mutating DML & DDL are blocked with ORA-01031 despite DBA role.
    for sql in [
        "INSERT INTO app.sim_tbl VALUES (2, 99)",
        "CREATE TABLE should_fail (id NUMBER)",
        "DROP TABLE app.sim_tbl",
        "ALTER USER ro_admin IDENTIFIED BY other_pw",
    ] {
        let err = conn
            .execute(sql, &[])
            .await
            .expect_err(&format!("read-only listener must block `{sql}`"));
        let text = err.to_string();
        assert!(
            text.contains("1031") || text.contains("read-only") || text.contains("insufficient"),
            "expected ORA-01031 for `{sql}`, got: {text}"
        );
    }

    conn.close().await.unwrap();
    listener.stop().await;
}

#[test]
fn database_ensure_bootstrap_admin_is_idempotent() {
    let db = Database::in_memory().unwrap();
    db.ensure_bootstrap_admin("admin", "pw_one").unwrap();
    // Second call does not overwrite or error.
    db.ensure_bootstrap_admin("ADMIN", "pw_two").unwrap();
    let mut s = db.session_with(SessionConfig {
        schema: "APP".into(),
        ..SessionConfig::oracle()
    });
    s.execute("CREATE TABLE check_tbl (id NUMBER)", &[])
        .unwrap();
    s.commit().unwrap();

    let mut admin = db
        .login(SessionConfig {
            schema: "ADMIN".into(),
            ..SessionConfig::oracle()
        })
        .unwrap();
    admin
        .execute("SELECT COUNT(*) FROM app.check_tbl", &[])
        .unwrap();
}
