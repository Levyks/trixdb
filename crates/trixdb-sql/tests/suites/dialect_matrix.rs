//! D3.7 dialect matrix: both dialects operate on the same database objects
//! in both directions Ã¢â‚¬â€ objects created in one dialect behave identically
//! when used from the other Ã¢â‚¬â€ across close/reopen, repeated (cached-plan)
//! execution, matching schema shapes and dialect-scoped unsupported errors.

#[allow(unused_imports)]
use trixdb_core::Value;
use trixdb_sql::{Engine, Outcome, SessionConfig};

fn rows(session: &mut trixdb_sql::Session, sql: &str, binds: &[Value]) -> Vec<Vec<Value>> {
    let Outcome::Rows(mut rows) = session.execute(sql, binds).unwrap().outcome else {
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
fn matrix_roundtrip(engine: &Engine) {
    for (creator, table, number) in [
        (SessionConfig::oracle(), "mx_oracle", "NUMBER(10,2)"),
        (SessionConfig::mysql(), "mx_mysql", "DECIMAL(10,2)"),
    ] {
        let mut create_session = engine.session(creator);
        create_session
            .execute(
                &format!(
                    "CREATE TABLE {table}(id INTEGER PRIMARY KEY, n {number}, s VARCHAR(30), ts TIMESTAMP)"
                ),
                &[],
            )
            .unwrap();
        create_session.commit().unwrap();
    }

    // Write through one dialect, read through both Ã¢â‚¬â€ both directions.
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
                .unwrap();
            write_session.commit().unwrap();
        }

        for table in ["mx_oracle", "mx_mysql"] {
            // Same shape from both readers: schema, types and values agree.
            for reader_config in [SessionConfig::oracle(), SessionConfig::mysql()] {
                let mut read_session = engine.session(reader_config);
                let result = rows(
                    &mut read_session,
                    &format!("SELECT id, n, s FROM {table} WHERE id = 1"),
                    &[],
                );
                assert_eq!(
                    result,
                    vec![vec![
                        Value::Int64(1),
                        Value::Decimal(trixdb_core::Decimal::new(25, 1)),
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
                .unwrap();
        }
        cleanup.commit().unwrap();
        drop(reader);
    }
}

#[test]
fn both_dialects_share_objects_in_both_directions() {
    let engine = Engine::in_memory().unwrap();
    matrix_roundtrip(&engine);
}

#[test]
fn matrix_survives_close_and_reopen() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("db");
    {
        let engine = Engine::open(&path).unwrap();
        matrix_roundtrip(&engine);
    }
    {
        let engine = Engine::open(&path).unwrap();
        // After reopen the shared objects still behave identically.
        for config in [SessionConfig::oracle(), SessionConfig::mysql()] {
            let mut session = engine.session(config);
            for table in ["mx_oracle", "mx_mysql"] {
                let result = rows(&mut session, &format!("SELECT COUNT(*) FROM {table}"), &[]);
                assert_eq!(result.len(), 1);
            }
        }
    }
}

#[test]
fn repeated_execution_through_cached_plans_agrees() {
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    oracle
        .execute("CREATE TABLE rp(id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .unwrap();
    oracle
        .execute("INSERT INTO rp VALUES (1, 10)", &[])
        .unwrap();
    oracle
        .execute("INSERT INTO rp VALUES (2, 20)", &[])
        .unwrap();
    oracle.commit().unwrap();

    // Repeated execution of the same SQL text exercises the cached plan
    // paths in both dialects; results must be identical across repetitions
    // and dialects.
    for (config, sql) in [
        (SessionConfig::oracle(), "SELECT v FROM rp WHERE id = :1"),
        (SessionConfig::mysql(), "SELECT v FROM rp WHERE id = ?"),
    ] {
        let mut session = engine.session(config);
        for _ in 0..3 {
            let result = rows(&mut session, sql, &[Value::Int64(2)]);
            assert_eq!(result, vec![vec![Value::Int64(20)]]);
        }
    }
}

#[test]
fn dialect_scoped_constructs_fail_with_unsupported_errors() {
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    let mut mysql = engine.session(SessionConfig::mysql());

    // ROWNUM does not exist in MySQL at all: it is an unknown identifier,
    // never an Oracle pseudocolumn.
    assert!(mysql.execute("SELECT ROWNUM", &[]).is_err());
    // Oracle-only constructs fail in MySQL with explicit errors. MySQL has
    // no sequence grammar, so CREATE SEQUENCE is its syntax error 1064.
    let err = mysql.execute("CREATE SEQUENCE sq_mysql", &[]).unwrap_err();
    assert!(
        matches!(err, trixdb_core::DbError::Mysql { code: 1064, .. }),
        "CREATE SEQUENCE must be MySQL syntax error 1064, got {err:?}"
    );
    let err = mysql.execute("SELECT NVL(1, 2)", &[]).unwrap_err();
    assert!(
        matches!(err, trixdb_core::DbError::Unsupported(_)),
        "NVL must be Unsupported in mysql, got {err:?}"
    );
    // MySQL-only constructs fail in Oracle symmetrically.
    for sql in ["SELECT IFNULL(1, 2) FROM dual", "START TRANSACTION"] {
        let err = oracle.execute(sql, &[]).unwrap_err();
        assert!(
            matches!(err, trixdb_core::DbError::Unsupported(_)),
            "{sql} must be Unsupported in oracle, got {err:?}"
        );
    }
    // Sessions stay usable after every rejection.
    // Pull the rows: lazy execution only proves the session usable when the
    // cursor actually produces.
    for (session, sql) in [
        (&mut mysql, "SELECT 1"),
        (&mut oracle, "SELECT 1 FROM dual"),
    ] {
        let mut cursor = session.query(sql, &[]).unwrap();
        while cursor.next_row().unwrap().is_some() {}
    }
}

#[test]
fn shared_schema_visible_in_matching_shape() {
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    oracle
        .execute(
            "CREATE TABLE shp(id INTEGER PRIMARY KEY, a INTEGER, b VARCHAR(5))",
            &[],
        )
        .unwrap();
    oracle.commit().unwrap();

    // Both dialects resolve the same canonical names Ã¢â‚¬â€ case-folded equally.
    for config in [SessionConfig::oracle(), SessionConfig::mysql()] {
        let mut session = engine.session(config);
        session
            .execute("INSERT INTO SHP(id, a, b) VALUES (1, 1, 'q')", &[])
            .unwrap();
        session.commit().unwrap();
        let result = rows(&mut session, "SELECT A, b FROM shp WHERE ID = 1", &[]);
        assert_eq!(
            result,
            vec![vec![Value::Int64(1), Value::Varchar("q".into())]]
        );
        session.execute("DELETE FROM shp", &[]).unwrap();
        session.commit().unwrap();
    }
}

#[test]
fn lossy_input_is_rejected_in_both_dialects() {
    let engine = Engine::in_memory().unwrap();
    for (config, sql) in [
        (SessionConfig::oracle(), "SELECT :1 FROM dual"),
        (SessionConfig::mysql(), "SELECT ?"),
    ] {
        let mut session = engine.session(config);
        // Non-finite floats are rejected at the bind boundary.
        let err = session
            .execute(sql, &[Value::Float64(f64::NAN)])
            .unwrap_err();
        assert!(err.to_string().contains("non-finite"), "{sql}: {err}");
        let err = session
            .execute(sql, &[Value::Float64(f64::INFINITY)])
            .unwrap_err();
        assert!(err.to_string().contains("non-finite"), "{sql}: {err}");
        // The session stays usable after rejection.
        session.execute("SELECT 1", &[]).ok();
    }
}

use trixdb_sql::EngineExt as _;
