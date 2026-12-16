//! Prepared-plan validity, pinned-cut invalidation, unique-index program path
//! and cross-session runtime-slot isolation. Source-only regression cases;
//! not executed during the source pass.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb::{Database, DbError, Outcome, SessionConfig, Value};

fn rows(session: &mut trixdb::Session, sql: &str, binds: &[Value]) -> Vec<trixdb::Row> {
    let execution = session.execute(sql, binds).unwrap();
    let Outcome::Rows(cursor) = execution.outcome else {
        panic!("query must return rows");
    };
    cursor.into_rows().unwrap()
}

fn prepared_rows(
    session: &mut trixdb::Session,
    statement: &trixdb::Prepared,
    binds: &[Value],
) -> Vec<trixdb::Row> {
    let execution = session.execute_prepared(statement, binds).unwrap();
    let Outcome::Rows(cursor) = execution.outcome else {
        panic!("prepared query must return rows");
    };
    cursor.into_rows().unwrap()
}

#[test]
fn prepared_primary_and_unique_index_reads_reuse_programs_and_reject_changed_cut() {
    let db = Database::in_memory().unwrap();
    let mut session = db.session_with(SessionConfig::oracle()).unwrap();
    session
        .execute(
            "CREATE TABLE items (id NUMBER PRIMARY KEY, email VARCHAR2(64) UNIQUE)",
            &[],
        )
        .unwrap();
    session
        .execute("INSERT INTO items VALUES (1, 'a@example.com')", &[])
        .unwrap();
    session
        .execute("INSERT INTO items VALUES (2, 'b@example.com')", &[])
        .unwrap();
    session.commit().unwrap();

    let by_id = session
        .prepare("SELECT email FROM items WHERE id = :1")
        .unwrap();
    let by_email = session
        .prepare("SELECT id FROM items WHERE email = :1")
        .unwrap();
    for _ in 0..4 {
        let hit_id = prepared_rows(&mut session, &by_id, &[Value::Int64(2)]);
        assert_eq!(hit_id.len(), 1);
        assert_eq!(hit_id[0].values[0], Value::Varchar("b@example.com".into()));
        let hit_email = prepared_rows(
            &mut session,
            &by_email,
            &[Value::Varchar("a@example.com".into())],
        );
        assert_eq!(hit_email.len(), 1);
        assert_eq!(hit_email[0].values[0], Value::Int64(1));
    }
    let miss = prepared_rows(
        &mut session,
        &by_email,
        &[Value::Varchar("missing@example.com".into())],
    );
    assert!(miss.is_empty());

    // A catalog change invalidates both prepared handles against the new cut.
    session
        .execute("CREATE TABLE unrelated (id NUMBER)", &[])
        .unwrap();
    session.commit().unwrap();
    let stale_id = session
        .execute_prepared(&by_id, &[Value::Int64(1)])
        .unwrap_err();
    assert!(
        matches!(
            stale_id,
            DbError::StaleStatement(trixdb_core::StaleReason::CatalogChanged { .. })
        ),
        "{stale_id:?}"
    );
    let stale_email = session
        .execute_prepared(&by_email, &[Value::Varchar("a@example.com".into())])
        .unwrap_err();
    assert!(
        matches!(
            stale_email,
            DbError::StaleStatement(trixdb_core::StaleReason::CatalogChanged { .. })
        ),
        "{stale_email:?}"
    );

    // A binding-context change invalidates the handle before any row access.
    let fresh = session
        .prepare("SELECT id FROM items WHERE email = :1")
        .unwrap();
    session
        .execute("ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY-MM-DD'", &[])
        .unwrap();
    let context_stale = session
        .execute_prepared(&fresh, &[Value::Varchar("a@example.com".into())])
        .unwrap_err();
    assert!(
        matches!(
            context_stale,
            DbError::StaleStatement(trixdb_core::StaleReason::ContextChanged)
        ),
        "{context_stale:?}"
    );
    // Re-preparing under the new settings recovers; the original search path
    // cache was cleared through the single session-config setter.
    let recovered = session
        .prepare("SELECT id FROM items WHERE email = :1")
        .unwrap();
    assert_eq!(
        prepared_rows(
            &mut session,
            &recovered,
            &[Value::Varchar("a@example.com".into())]
        )[0]
        .values[0],
        Value::Int64(1)
    );
}

#[test]
fn shared_prepared_unique_handle_uses_each_sessions_runtime_slots() {
    let db = Database::in_memory().unwrap();
    let mut admin = db.session_with(SessionConfig::oracle()).unwrap();
    admin
        .execute(
            "CREATE TABLE contacts (id NUMBER PRIMARY KEY, email VARCHAR2(64) UNIQUE)",
            &[],
        )
        .unwrap();
    admin
        .execute("INSERT INTO contacts VALUES (1, 'shared@example.com')", &[])
        .unwrap();
    admin.commit().unwrap();

    let mut cfg1 = SessionConfig::oracle();
    cfg1.user = "ALPHA".into();
    let mut s1 = db.session_with(cfg1).unwrap();
    let mut cfg2 = SessionConfig::oracle();
    cfg2.user = "BETA".into();
    let mut s2 = db.session_with(cfg2).unwrap();

    let shared = s1
        .prepare("SELECT USER, id FROM contacts WHERE email = :1")
        .unwrap();
    let r1 = prepared_rows(
        &mut s1,
        &shared,
        &[Value::Varchar("shared@example.com".into())],
    );
    let r2 = prepared_rows(
        &mut s2,
        &shared,
        &[Value::Varchar("shared@example.com".into())],
    );
    assert_eq!(r1[0].values[0], Value::Varchar("ALPHA".into()));
    assert_eq!(r2[0].values[0], Value::Varchar("BETA".into()));
    assert_eq!(r1[0].values[1], Value::Int64(1));
    assert_eq!(r2[0].values[1], Value::Int64(1));

    // Repeating the text execution in each session continues to isolate slots.
    assert_eq!(
        rows(
            &mut s1,
            "SELECT USER FROM contacts WHERE email = :1",
            &[Value::Varchar("shared@example.com".into())]
        )[0]
        .values[0],
        Value::Varchar("ALPHA".into())
    );
    assert_eq!(
        rows(
            &mut s2,
            "SELECT USER FROM contacts WHERE email = :1",
            &[Value::Varchar("shared@example.com".into())]
        )[0]
        .values[0],
        Value::Varchar("BETA".into())
    );
}

fn run(session: &mut trixdb::Session, sql: &str) {
    session.execute(sql, &[]).unwrap();
}

fn first(session: &mut trixdb::Session, sql: &str, binds: &[Value]) -> Vec<Value> {
    rows(session, sql, binds)[0].values.clone()
}

/// Two schemas holding identically named objects with different contents.
fn twin_schemas(db: &Database) {
    let mut owner = db.session().unwrap();
    for (schema, marker) in [("ONE", 1), ("TWO", 2)] {
        run(
            &mut owner,
            &format!("CREATE TABLE {schema}.t (id NUMBER PRIMARY KEY, k NUMBER, v NUMBER)"),
        );
        run(
            &mut owner,
            &format!("CREATE TABLE {schema}.u (id NUMBER PRIMARY KEY, w NUMBER)"),
        );
        run(
            &mut owner,
            &format!("CREATE INDEX {schema}.t_k ON {schema}.t (k)"),
        );
        run(
            &mut owner,
            &format!("CREATE VIEW {schema}.tv AS SELECT v FROM {schema}.t WHERE id = 1"),
        );
        run(
            &mut owner,
            &format!("INSERT INTO {schema}.t VALUES (1, 7, {marker}0)"),
        );
        run(
            &mut owner,
            &format!("INSERT INTO {schema}.t VALUES (2, 7, {marker}1)"),
        );
        run(
            &mut owner,
            &format!("INSERT INTO {schema}.u VALUES (1, {marker}00)"),
        );
    }
    owner.commit().unwrap();
}

#[test]
fn joins_views_and_non_unique_index_text_follows_the_current_schema() {
    let db = Database::in_memory().unwrap();
    twin_schemas(&db);
    let mut session = db.session().unwrap();
    let join = "SELECT a.v, b.w FROM t a JOIN u b ON a.id = b.id WHERE a.k = :1";
    let view = "SELECT v FROM tv";
    let ranged = "SELECT v FROM t WHERE k = :1 ORDER BY id";
    // A -> B -> A with identical unqualified text.
    for (schema, marker) in [("one", 1i64), ("two", 2), ("one", 1)] {
        run(
            &mut session,
            &format!("ALTER SESSION SET CURRENT_SCHEMA = {schema}"),
        );
        for _ in 0..3 {
            assert_eq!(
                first(&mut session, join, &[Value::Int64(7)]),
                vec![Value::Int64(marker * 10), Value::Int64(marker * 100)]
            );
            assert_eq!(
                first(&mut session, view, &[]),
                vec![Value::Int64(marker * 10)]
            );
            assert_eq!(rows(&mut session, ranged, &[Value::Int64(7)]).len(), 2);
            assert_eq!(
                first(&mut session, ranged, &[Value::Int64(7)]),
                vec![Value::Int64(marker * 10)]
            );
        }
    }
    // A prepared handle does not survive the schema switch.
    let handle = session.prepare(join).unwrap();
    run(&mut session, "ALTER SESSION SET CURRENT_SCHEMA = two");
    assert!(matches!(
        session
            .execute_prepared(&handle, &[Value::Int64(7)])
            .unwrap_err(),
        DbError::StaleStatement(_)
    ));
}

#[test]
fn same_name_drop_and_recreate_never_runs_the_old_plan() {
    let db = Database::in_memory().unwrap();
    let mut session = db.session().unwrap();
    run(
        &mut session,
        "CREATE TABLE d (id NUMBER PRIMARY KEY, v NUMBER)",
    );
    run(&mut session, "INSERT INTO d VALUES (1, 1)");
    session.commit().unwrap();
    let text = "SELECT v FROM d WHERE id = 1";
    let handle = session.prepare(text).unwrap();
    assert_eq!(first(&mut session, text, &[]), vec![Value::Int64(1)]);
    run(&mut session, "DROP TABLE d");
    run(
        &mut session,
        "CREATE TABLE d (v NUMBER, id NUMBER PRIMARY KEY)",
    );
    run(&mut session, "INSERT INTO d VALUES (2, 1)");
    session.commit().unwrap();
    assert!(matches!(
        session.execute_prepared(&handle, &[]).unwrap_err(),
        DbError::StaleStatement(_)
    ));
    assert_eq!(first(&mut session, text, &[]), vec![Value::Int64(2)]);
}

#[test]
fn reset_returns_settings_and_variables_to_their_opening_values() {
    let db = Database::in_memory().unwrap();
    let mut session = db.session_with(SessionConfig::mysql()).unwrap();
    run(&mut session, "SET @x = 5");
    let variable = session.prepare("SELECT @x").unwrap();
    assert_eq!(
        prepared_rows(&mut session, &variable, &[])[0].values[0],
        Value::Int64(5)
    );
    session.reset().unwrap();
    assert_eq!(first(&mut session, "SELECT @x", &[]), vec![Value::Null]);

    let mut oracle = db.session().unwrap();
    run(&mut oracle, "ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY'");
    let dated = oracle
        .prepare("SELECT TO_CHAR(DATE '2024-02-03') FROM DUAL")
        .unwrap();
    oracle.reset().unwrap();
    assert!(matches!(
        oracle.execute_prepared(&dated, &[]).unwrap_err(),
        DbError::StaleStatement(_)
    ));
}

#[test]
fn user_variables_and_previous_statement_counters_belong_to_the_executing_session() {
    let db = Database::in_memory().unwrap();
    let mut a = db.session_with(SessionConfig::mysql()).unwrap();
    let mut b = db.session_with(SessionConfig::mysql()).unwrap();
    run(
        &mut a,
        "CREATE TABLE c (id INT AUTO_INCREMENT PRIMARY KEY, v INT)",
    );
    let variable = a.prepare("SELECT @x").unwrap();
    let last_id = a.prepare("SELECT LAST_INSERT_ID()").unwrap();
    let changed = a.prepare("SELECT ROW_COUNT()").unwrap();

    run(&mut a, "SET @x = 1");
    run(&mut b, "SET @x = 2");
    assert_eq!(
        prepared_rows(&mut a, &variable, &[])[0].values[0],
        Value::Int64(1)
    );
    assert_eq!(
        prepared_rows(&mut b, &variable, &[])[0].values[0],
        Value::Int64(2)
    );

    run(&mut a, "INSERT INTO c (v) VALUES (1)");
    run(&mut a, "COMMIT");
    run(&mut b, "INSERT INTO c (v) VALUES (2)");
    run(&mut b, "COMMIT");
    assert_eq!(
        prepared_rows(&mut a, &last_id, &[])[0].values[0],
        Value::Int64(1)
    );
    assert_eq!(
        prepared_rows(&mut b, &last_id, &[])[0].values[0],
        Value::Int64(2)
    );

    run(&mut a, "UPDATE c SET v = v + 1");
    assert_eq!(
        prepared_rows(&mut a, &changed, &[])[0].values[0],
        Value::Int64(2)
    );
    run(&mut b, "UPDATE c SET v = v + 1 WHERE id = 1");
    assert_eq!(
        prepared_rows(&mut b, &changed, &[])[0].values[0],
        Value::Int64(1)
    );
}

#[test]
fn uid_is_the_principal_id_and_revoke_applies_to_a_shared_handle() {
    let db = Database::in_memory().unwrap();
    let mut owner = db.session().unwrap();
    run(&mut owner, "CREATE TABLE app.g (v NUMBER)");
    run(&mut owner, "INSERT INTO app.g VALUES (1)");
    owner.commit().unwrap();
    for name in ["ua", "ub"] {
        run(
            &mut owner,
            &format!("CREATE USER {name} IDENTIFIED BY \"pw\""),
        );
        run(&mut owner, &format!("GRANT CREATE SESSION TO {name}"));
        run(&mut owner, &format!("GRANT SELECT ON app.g TO {name}"));
    }
    let open = |name: &str| {
        let lease = db.authenticate(name, "pw").unwrap();
        let id = lease.principal_id();
        let mut config = SessionConfig::oracle();
        config.schema = "APP".into();
        (db.session_authenticated(lease, config).unwrap(), id as i64)
    };
    let (mut a, a_id) = open("UA");
    let (mut b, b_id) = open("UB");
    assert_ne!(a_id, b_id);

    let who = a.prepare("SELECT UID, v FROM g").unwrap();
    assert_eq!(
        prepared_rows(&mut a, &who, &[])[0].values[0],
        Value::Int64(a_id)
    );
    assert_eq!(
        prepared_rows(&mut b, &who, &[])[0].values[0],
        Value::Int64(b_id)
    );
    assert_eq!(
        first(&mut a, "SELECT UID FROM DUAL", &[]),
        vec![Value::Int64(a_id)]
    );
    assert_eq!(
        first(&mut a, "SELECT user_id FROM user_users", &[]),
        vec![Value::Int64(a_id)]
    );

    run(&mut owner, "REVOKE SELECT ON app.g FROM ub");
    assert!(b.execute_prepared(&who, &[]).is_err());
    assert_eq!(
        prepared_rows(&mut a, &who, &[])[0].values[0],
        Value::Int64(a_id)
    );
}



