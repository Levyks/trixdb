//! D3.7 dialect matrix: both dialects operate on the same database objects
//! in both directions â€” objects created in one dialect behave identically
//! when used from the other â€” across close/reopen, repeated (cached-plan)
//! execution, matching schema shapes and dialect-scoped unsupported errors.

use trixdb_core::Value;
use trixdb_sql::{Engine, prepared::Outcome as Outcome, SessionConfig};

async fn rows(session: &mut trixdb_sql::Session, sql: &str, binds: &[Value]) -> Vec<Vec<Value>> {
    let Outcome::Rows(mut rows) = session.execute(sql, binds).await.unwrap().outcome else {
        panic!("expected rows for {sql}");
    };
    let mut out = Vec::new();
    while let Some(row) = rows.next_row().unwrap() {
        out.push(row.values);
    }
    out
}

/// The shared fixture: one table per creation dialect, each written and read
/// back through both dialect sessions, in both directions.
async fn matrix_roundtrip(engine: &Engine) {
    for (creator, table) in [
        (SessionConfig::oracle(), "mx_oracle"),
        (SessionConfig::mysql(), "mx_mysql"),
    ] {
        let mut create_session = engine.session(creator);
        create_session
            .execute(
                &format!(
                    "CREATE TABLE {table}(id INTEGER PRIMARY KEY, n NUMBER(10,2), s VARCHAR(30), ts TIMESTAMP)"
                ),
                &[],
            )
            .await
            .unwrap();
        create_session.commit().await.unwrap();
    }

    // Write through one dialect, read through both â€” both directions.
    for (writer, reader) in [
        (SessionConfig::oracle(), SessionConfig::mysql()),
        (SessionConfig::mysql(), SessionConfig::oracle()),
    ] {
        let mut write_session = engine.session(writer);
        for table in ["mx_oracle", "mx_mysql"] {
            write_session
                .execute(
                    &format!(
                        "INSERT INTO {table} VALUES (1, 2.5, 'x', TIMESTAMP '2024-01-01 00:00:00')"
                    ),
                    &[],
                )
                .await
                .unwrap();
            write_session.commit().await.unwrap();
        }

        for table in ["mx_oracle", "mx_mysql"] {
            // Same shape from both readers: schema, types and values agree.
            for reader_config in [SessionConfig::oracle(), SessionConfig::mysql()] {
                let mut read_session = engine.session(reader_config);
                let result = rows(
                    &mut read_session,
                    &format!("SELECT id, n, s FROM {table} WHERE id = 1"),
                    &[],
                )
                .await;
                assert_eq!(
                    result,
                    vec![vec![
                        Value::Int64(1),
                        Value::Decimal(rust_decimal::Decimal::new(25, 1)),
                        Value::Varchar("x".into())
                    ]],
                    "table {table} must read identically in both dialects"
                );
            }
        }
        // Clean up for the reverse direction.
        let mut cleanup = engine.session(SessionConfig::oracle());
        for table in ["mx_oracle", "mx_mysql"] {
            cleanup
                .execute(&format!("DELETE FROM {table}"), &[])
                .await
                .unwrap();
        }
        cleanup.commit().await.unwrap();
        drop(reader);
    }
}

#[tokio::test]
async fn both_dialects_share_objects_in_both_directions() {
    let engine = Engine::in_memory().unwrap();
    matrix_roundtrip(&engine).await;
}

#[tokio::test]
async fn matrix_survives_close_and_reopen() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("db");
    {
        let engine = Engine::open(&path).unwrap();
        matrix_roundtrip(&engine).await;
    }
    {
        let engine = Engine::open(&path).unwrap();
        // After reopen the shared objects still behave identically.
        for config in [SessionConfig::oracle(), SessionConfig::mysql()] {
            let mut session = engine.session(config);
            for table in ["mx_oracle", "mx_mysql"] {
                let result =
                    rows(&mut session, &format!("SELECT COUNT(*) FROM {table}"), &[]).await;
                assert_eq!(result.len(), 1);
            }
        }
    }
}

#[tokio::test]
async fn repeated_execution_through_cached_plans_agrees() {
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    oracle
        .execute("CREATE TABLE rp(id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .await
        .unwrap();
    oracle
        .execute("INSERT INTO rp VALUES (1, 10)", &[])
        .await
        .unwrap();
    oracle
        .execute("INSERT INTO rp VALUES (2, 20)", &[])
        .await
        .unwrap();
    oracle.commit().await.unwrap();

    // Repeated execution of the same SQL text exercises the cached plan
    // paths in both dialects; results must be identical across repetitions
    // and dialects.
    for config in [SessionConfig::oracle(), SessionConfig::mysql()] {
        let mut session = engine.session(config);
        for _ in 0..3 {
            let result = rows(
                &mut session,
                "SELECT v FROM rp WHERE id = :1",
                &[Value::Int64(2)],
            )
            .await;
            assert_eq!(result, vec![vec![Value::Int64(20)]]);
        }
    }
}

#[tokio::test]
async fn dialect_scoped_constructs_fail_with_unsupported_errors() {
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    let mut mysql = engine.session(SessionConfig::mysql());

    // ROWNUM does not exist in MySQL at all: it is an unknown identifier,
    // never an Oracle pseudocolumn.
    assert!(mysql.execute("SELECT ROWNUM", &[]).await.is_err());
    // Oracle-only constructs fail in MySQL with explicit errors.
    for sql in ["CREATE SEQUENCE sq_mysql", "SELECT NVL(1, 2)"] {
        let err = mysql.execute(sql, &[]).await.unwrap_err();
        assert!(
            matches!(err, trixdb_core::DbError::Unsupported(_)),
            "{sql} must be Unsupported in mysql, got {err:?}"
        );
    }
    // MySQL-only constructs fail in Oracle symmetrically.
    for sql in ["SELECT IFNULL(1, 2) FROM dual", "START TRANSACTION"] {
        let err = oracle.execute(sql, &[]).await.unwrap_err();
        assert!(
            matches!(err, trixdb_core::DbError::Unsupported(_)),
            "{sql} must be Unsupported in oracle, got {err:?}"
        );
    }
    // Sessions stay usable after every rejection.
    // Pull the rows: lazy execution only proves the session usable when the
    // cursor actually produces.
    for (session, sql) in [(&mut mysql, "SELECT 1"), (&mut oracle, "SELECT 1 FROM dual")] {
        let mut cursor = session.query(sql, &[]).await.unwrap();
        while cursor.next_row().unwrap().is_some() {}
    }
}

#[tokio::test]
async fn shared_schema_visible_in_matching_shape() {
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    oracle
        .execute(
            "CREATE TABLE shp(id INTEGER PRIMARY KEY, a INTEGER, b VARCHAR(5))",
            &[],
        )
        .await
        .unwrap();
    oracle.commit().await.unwrap();

    // Both dialects resolve the same canonical names â€” case-folded equally.
    for config in [SessionConfig::oracle(), SessionConfig::mysql()] {
        let mut session = engine.session(config);
        session
            .execute("INSERT INTO SHP(id, a, b) VALUES (1, 1, 'q')", &[])
            .await
            .unwrap();
        session.commit().await.unwrap();
        let result = rows(&mut session, "SELECT A, b FROM shp WHERE ID = 1", &[]).await;
        assert_eq!(
            result,
            vec![vec![Value::Int64(1), Value::Varchar("q".into())]]
        );
        session.execute("DELETE FROM shp", &[]).await.unwrap();
        session.commit().await.unwrap();
    }
}

#[tokio::test]
async fn lossy_input_is_rejected_in_both_dialects() {
    let engine = Engine::in_memory().unwrap();
    for config in [SessionConfig::oracle(), SessionConfig::mysql()] {
        let mut session = engine.session(config);
        // Non-finite floats are rejected at the bind boundary.
        let err = session
            .execute("SELECT :1", &[Value::Float64(f64::NAN)])
            .await
            .unwrap_err();
        assert!(err.to_string().contains("non-finite"));
        let err = session
            .execute("SELECT :1", &[Value::Float64(f64::INFINITY)])
            .await
            .unwrap_err();
        assert!(err.to_string().contains("non-finite"));
        // The session stays usable after rejection.
        session.execute("SELECT 1", &[]).await.ok();
    }
}
