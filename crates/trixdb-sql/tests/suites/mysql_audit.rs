//! MySQL embedded fixes: audit-b10419b repair coverage.
//!
//! Original defects from the independent audit:
//! - information_schema.COLUMNS had no rows for views.
//! - SHOW CREATE TABLE omitted column defaults and secondary indexes.
//! - MySQL DATE kept time-of-day; DATETIME(6) dropped fractional seconds
//!   (both mapped to Oracle-style whole-second DATE).
//! - CONNECT BY in a MySQL session died with internal error 600 instead of
//!   a dialect feature error.

use trixdb_core::Value;
use trixdb_sql::{Engine, Session, SessionConfig, prepared::Outcome};

async fn rows_of(session: &mut Session, sql: &str) -> Vec<Vec<Value>> {
    let execution = session
        .execute(sql, &[])
        .await
        .unwrap_or_else(|e| panic!("{sql} failed: {e}"));
    let Outcome::Rows(rows) = execution.outcome else {
        panic!("rows expected for {sql}");
    };
    rows.into_rows()
        .unwrap()
        .into_iter()
        .map(|r| r.values)
        .collect()
}

async fn fixture() -> Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    session
        .execute(
            "CREATE TABLE mysql_dt(id INTEGER PRIMARY KEY, d DATE, t datetime(6))",
            &[],
        )
        .await
        .unwrap();
    session
        .execute(
            "INSERT INTO mysql_dt VALUES(1,'2022-04-05 18:30:31','2022-04-05 18:30:31.123456')",
            &[],
        )
        .await
        .unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    session
}

fn micros_of(value: &Value) -> i64 {
    match value {
        Value::Timestamp(v) => *v,
        other => panic!("timestamp expected, got {other:?}"),
    }
}

#[tokio::test]
async fn mysql_date_discards_time_datetime_keeps_fractions() {
    let mut session = fixture().await;
    let rows = rows_of(&mut session, "SELECT d, t FROM mysql_dt").await;
    assert_eq!(rows.len(), 1);
    let d = micros_of(&rows[0][0]);
    let t = micros_of(&rows[0][1]);
    // DATE discards time-of-day: midnight-aligned exactly.
    assert_eq!(d % 86_400_000_000, 0, "DATE must be midnight-aligned, got {d}");
    // DATETIME(6) preserves the full microsecond fraction.
    assert_eq!(t % 1_000_000, 123_456, "DATETIME(6) must preserve fractions, got {t}");
    // Sanity: same calendar day, time component present in t.
    assert_eq!(t / 1_000_000 % 86_400, 18 * 3600 + 30 * 60 + 31);
}

#[tokio::test]
async fn mysql_columns_report_date_and_datetime() {
    let mut session = fixture().await;
    let rows = rows_of(
        &mut session,
        "SELECT COLUMN_NAME, DATA_TYPE FROM information_schema.columns WHERE table_name='mysql_dt' ORDER BY ordinal_position",
    )
    .await;
    let types: Vec<(String, String)> = rows
        .iter()
        .map(|r| match (&r[0], &r[1]) {
            (Value::Varchar(c), Value::Varchar(t)) => (c.clone(), t.clone()),
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    assert_eq!(
        types,
        vec![
            ("id".to_string(), "bigint".to_string()),
            ("d".to_string(), "date".to_string()),
            ("t".to_string(), "datetime".to_string()),
        ],
    );
}

#[tokio::test]
async fn mysql_show_create_renders_date_type_and_indexes() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    session
        .execute(
            "CREATE TABLE constraints_test(id INTEGER PRIMARY KEY, email VARCHAR(40) UNIQUE, name VARCHAR(30) DEFAULT 'none', d DATE)",
            &[],
        )
        .await
        .unwrap();
    session.execute("CREATE INDEX name_ix ON constraints_test (name)", &[]).await.unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    let rows = rows_of(&mut session, "SHOW CREATE TABLE constraints_test").await;
    let Value::Varchar(ddl) = &rows[0][1] else {
        panic!("ddl text expected");
    };
    assert!(ddl.contains("`d` date"), "DATE renders as date: {ddl}");
    assert!(ddl.contains("DEFAULT"), "column defaults render: {ddl}");
    assert!(ddl.contains("PRIMARY KEY (`id`)"), "pk renders: {ddl}");
    assert!(ddl.contains("UNIQUE KEY"), "unique indexes render: {ddl}");
    assert!(ddl.contains("KEY `name_ix`"), "plain indexes render: {ddl}");
}

#[tokio::test]
async fn mysql_view_columns_appear_in_information_schema() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    session.execute("CREATE TABLE a (id INTEGER PRIMARY KEY, k INTEGER)", &[]).await.unwrap();
    session.execute("CREATE VIEW v_probe AS SELECT id, k FROM a", &[]).await.unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    let rows = rows_of(
        &mut session,
        "SELECT COLUMN_NAME FROM information_schema.columns WHERE table_name='v_probe' ORDER BY ordinal_position",
    )
    .await;
    let names: Vec<String> = rows
        .iter()
        .map(|r| match &r[0] {
            Value::Varchar(n) => n.clone(),
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    // View-inferred column names are canonical keys â€” spelling capture for
    // inferred view columns is a documented fidelity gap (tracked in the
    // acceptance ledger); the audit defect was their total absence.
    assert_eq!(names, vec!["ID".to_string(), "K".to_string()], "view columns must appear");
}

#[tokio::test]
async fn mysql_connect_by_is_dialect_error_not_internal() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    session.execute("CREATE TABLE a (id INTEGER PRIMARY KEY)", &[]).await.unwrap();
    let result = session.execute("SELECT LEVEL FROM a CONNECT BY LEVEL <= 1", &[]).await;
    let err = match result {
        Err(e) => e,
        Ok(execution) => {
            let Outcome::Rows(rows) = execution.outcome else {
                panic!("rows expected");
            };
            match rows.into_rows() {
                Err(e) => e,
                Ok(_) => panic!("CONNECT BY must fail in the MySQL dialect"),
            }
        }
    };
    assert!(
        matches!(err, trixdb_core::DbError::Unsupported(_)),
        "dialect feature error expected, got {err:?}"
    );
    assert_ne!(
        trixdb_core::codes::mysql(&err),
        1105,
        "never the internal-error bucket"
    );
}

#[tokio::test]
async fn oracle_date_still_keeps_seconds() {
    // Cross-check the canonical split: Oracle DATE semantics unchanged.
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session.execute("CREATE TABLE od (d DATE)", &[]).await.unwrap();
    session
        .execute("INSERT INTO od VALUES (TIMESTAMP '2022-04-05 18:30:31.999')", &[])
        .await
        .unwrap();
    let rows = rows_of(&mut session, "SELECT d FROM od").await;
    let v = micros_of(&rows[0][0]);
    assert_eq!(v % 1_000_000, 0, "Oracle DATE truncates to seconds");
    assert_ne!(v % 86_400_000_000, 0, "Oracle DATE keeps time-of-day");
}
