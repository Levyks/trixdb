//! MySQL embedded fixes: audit-b10419b repair coverage.
//!
//! Original defects from the independent audit:
//! - information_schema.COLUMNS had no rows for views.
//! - SHOW CREATE TABLE omitted column defaults and secondary indexes.
//! - MySQL DATE kept time-of-day; DATETIME(6) dropped fractional seconds
//!   (both mapped to Oracle-style whole-second DATE).
//! - CONNECT BY in a MySQL session died with internal error 600 instead of
//!   a dialect feature error.

#[allow(unused_imports)]
use trixdb_core::Value;
use trixdb_sql::{Engine, Outcome, Session, SessionConfig};

fn rows_of(session: &mut Session, sql: &str) -> Vec<Vec<Value>> {
    let execution = session
        .execute(sql, &[])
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

fn fixture() -> Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    session
        .execute(
            "CREATE TABLE mysql_dt(id INTEGER PRIMARY KEY, d DATE, t datetime(6))",
            &[],
        )
        .unwrap();
    session
        .execute(
            "INSERT INTO mysql_dt VALUES(1,'2022-04-05 18:30:31','2022-04-05 18:30:31.123456')",
            &[],
        )
        .unwrap();
    session.execute("COMMIT", &[]).unwrap();
    session
}

fn micros_of(value: &Value) -> i64 {
    match value {
        Value::Timestamp(v) => *v,
        other => panic!("timestamp expected, got {other:?}"),
    }
}

#[test]
fn mysql_date_discards_time_datetime_keeps_fractions() {
    let mut session = fixture();
    let rows = rows_of(&mut session, "SELECT d, t FROM mysql_dt");
    assert_eq!(rows.len(), 1);
    let d = micros_of(&rows[0][0]);
    let t = micros_of(&rows[0][1]);
    // DATE discards time-of-day: midnight-aligned exactly.
    assert_eq!(
        d % 86_400_000_000,
        0,
        "DATE must be midnight-aligned, got {d}"
    );
    // DATETIME(6) preserves the full microsecond fraction.
    assert_eq!(
        t % 1_000_000,
        123_456,
        "DATETIME(6) must preserve fractions, got {t}"
    );
    // Sanity: same calendar day, time component present in t.
    assert_eq!(t / 1_000_000 % 86_400, 18 * 3600 + 30 * 60 + 31);
}

#[test]
fn mysql_columns_report_date_and_datetime() {
    let mut session = fixture();
    let rows = rows_of(
        &mut session,
        "SELECT COLUMN_NAME, DATA_TYPE FROM information_schema.columns WHERE table_name='mysql_dt' ORDER BY ordinal_position",
    );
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
            ("id".to_string(), "int".to_string()),
            ("d".to_string(), "date".to_string()),
            ("t".to_string(), "datetime".to_string()),
        ],
    );
}

#[test]
fn mysql_show_create_renders_date_type_and_indexes() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    session
        .execute(
            "CREATE TABLE constraints_test(id INTEGER PRIMARY KEY, email VARCHAR(40) UNIQUE, name VARCHAR(30) DEFAULT 'none', d DATE)",
            &[],
        )
        .unwrap();
    session
        .execute("CREATE INDEX name_ix ON constraints_test (name)", &[])
        .unwrap();
    session.execute("COMMIT", &[]).unwrap();
    let rows = rows_of(&mut session, "SHOW CREATE TABLE constraints_test");
    let Value::Varchar(ddl) = &rows[0][1] else {
        panic!("ddl text expected");
    };
    assert!(ddl.contains("`d` date"), "DATE renders as date: {ddl}");
    assert!(ddl.contains("DEFAULT"), "column defaults render: {ddl}");
    assert!(ddl.contains("PRIMARY KEY (`id`)"), "pk renders: {ddl}");
    assert!(ddl.contains("UNIQUE KEY"), "unique indexes render: {ddl}");
    assert!(ddl.contains("KEY `name_ix`"), "plain indexes render: {ddl}");
}

#[test]
fn mysql_view_columns_appear_in_information_schema() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    session
        .execute("CREATE TABLE a (id INTEGER PRIMARY KEY, k INTEGER)", &[])
        .unwrap();
    session
        .execute("CREATE VIEW v_probe AS SELECT id, k FROM a", &[])
        .unwrap();
    session.execute("COMMIT", &[]).unwrap();
    let rows = rows_of(
        &mut session,
        "SELECT COLUMN_NAME FROM information_schema.columns WHERE table_name='v_probe' ORDER BY ordinal_position",
    );
    let names: Vec<String> = rows
        .iter()
        .map(|r| match &r[0] {
            Value::Varchar(n) => n.clone(),
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    // View columns keep their written spelling (reference MariaDB 11.8.10 and
    // MySQL 8.4.13 report `id`, `k`); the audit defect was their total absence.
    assert_eq!(
        names,
        vec!["id".to_string(), "k".to_string()],
        "view columns must appear"
    );
}

#[test]
fn mysql_connect_by_is_dialect_error_not_internal() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    session
        .execute("CREATE TABLE a (id INTEGER PRIMARY KEY)", &[])
        .unwrap();
    let result = session.execute("SELECT LEVEL FROM a CONNECT BY LEVEL <= 1", &[]);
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
        trixdb_sql::mysql::code(&err),
        1105,
        "never the internal-error bucket"
    );
}

#[test]
fn oracle_date_still_keeps_seconds() {
    // Cross-check the canonical split: Oracle DATE semantics unchanged.
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session.execute("CREATE TABLE od (d DATE)", &[]).unwrap();
    session
        .execute(
            "INSERT INTO od VALUES (TIMESTAMP '2022-04-05 18:30:31.999')",
            &[],
        )
        .unwrap();
    let rows = rows_of(&mut session, "SELECT d FROM od");
    let v = micros_of(&rows[0][0]);
    assert_eq!(v % 1_000_000, 0, "Oracle DATE truncates to seconds");
    assert_ne!(v % 86_400_000_000, 0, "Oracle DATE keeps time-of-day");
}

#[test]
fn mysql_show_columns_works_for_views_and_show_create_renders_fk_and_check() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    session
        .execute(
            "CREATE TABLE parent_t (id INT PRIMARY KEY, name VARCHAR(20) NOT NULL)",
            &[],
        )
        .unwrap();
    session
        .execute(
            "CREATE TABLE child_t (\
             id INT PRIMARY KEY, \
             pid INT, \
             qty INT, \
             CONSTRAINT chk_qty CHECK (qty > 0), \
             CONSTRAINT fk_pid FOREIGN KEY (pid) REFERENCES parent_t(id) ON DELETE SET NULL)",
            &[],
        )
        .unwrap();
    session
        .execute(
            "CREATE VIEW v_child AS SELECT id, CAST(qty AS DECIMAL(10, 2)) AS qty_dec FROM child_t",
            &[],
        )
        .unwrap();
    session.commit().unwrap();

    let view_cols = rows_of(&mut session, "SHOW COLUMNS FROM v_child");
    assert_eq!(view_cols.len(), 2);
    assert_eq!(view_cols[1][0], Value::Varchar("qty_dec".into()));
    assert_eq!(view_cols[1][1], Value::Varchar("decimal(10,2)".into()));

    let ddl_rows = rows_of(&mut session, "SHOW CREATE TABLE child_t");
    let Value::Varchar(ddl) = &ddl_rows[0][1] else {
        panic!("ddl text expected");
    };
    assert!(
        ddl.contains("CONSTRAINT `fk_pid` FOREIGN KEY (`pid`) REFERENCES `parent_t` (`id`) ON DELETE SET NULL"),
        "missing FK in SHOW CREATE TABLE: {ddl}"
    );
    assert!(
        ddl.contains("CONSTRAINT `chk_qty` CHECK (qty > 0)"),
        "missing CHECK in SHOW CREATE TABLE: {ddl}"
    );
}

#[test]
fn mysql_create_table_like_copies_schema_and_identity() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    session
        .execute(
            "CREATE TABLE ai (id INT AUTO_INCREMENT PRIMARY KEY, name VARCHAR(10))",
            &[],
        )
        .unwrap();
    session
        .execute("INSERT INTO ai (name) VALUES ('a')", &[])
        .unwrap();
    session.execute("CREATE TABLE ai2 LIKE ai", &[]).unwrap();
    session
        .execute("INSERT INTO ai2 (name) VALUES ('b')", &[])
        .unwrap();
    let rows = rows_of(&mut session, "SELECT id FROM ai2");
    assert_eq!(rows, vec![vec![Value::Int64(1)]]);
    let rows = rows_of(&mut session, "SELECT COUNT(*) FROM ai");
    assert_eq!(rows, vec![vec![Value::Int64(1)]]);
}

#[test]
fn mysql_rename_table_applies_entries_in_order_and_swaps_via_temporary() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    session
        .execute("CREATE TABLE a (id INT PRIMARY KEY)", &[])
        .unwrap();
    session
        .execute("CREATE TABLE b (id INT PRIMARY KEY)", &[])
        .unwrap();
    session.execute("INSERT INTO a VALUES (1)", &[]).unwrap();
    session.execute("INSERT INTO b VALUES (2)", &[]).unwrap();
    // A direct two-entry swap conflicts on its first target in MySQL 8.4 and
    // rolls the whole statement back.
    let error = session
        .execute("RENAME TABLE a TO b, b TO a", &[])
        .unwrap_err();
    assert_eq!(trixdb_sql::mysql::code(&error), 1050);
    assert_eq!(
        rows_of(&mut session, "SELECT id FROM a"),
        vec![vec![Value::Int64(1)]]
    );
    assert_eq!(
        rows_of(&mut session, "SELECT id FROM b"),
        vec![vec![Value::Int64(2)]]
    );
    // The three-entry form frees each target before it is used.
    session
        .execute("RENAME TABLE a TO swap_tmp, b TO a, swap_tmp TO b", &[])
        .unwrap();
    assert_eq!(
        rows_of(&mut session, "SELECT id FROM a"),
        vec![vec![Value::Int64(2)]]
    );
    assert_eq!(
        rows_of(&mut session, "SELECT id FROM b"),
        vec![vec![Value::Int64(1)]]
    );
}

#[test]
fn mysql_coalesce_untyped_null_keeps_numeric_type() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    let rows = rows_of(&mut session, "SELECT COALESCE(NULL, NULL, 3)");
    assert_eq!(rows, vec![vec![Value::Int64(3)]]);
    let execution = session
        .execute("SELECT COALESCE(NULL, NULL, 3)", &[])
        .unwrap();
    let Outcome::Rows(cursor) = execution.outcome else {
        panic!("rows expected");
    };
    assert!(matches!(
        cursor.schema()[0].data_type,
        trixdb_core::DataType::Int64
    ));
}

use trixdb_sql::EngineExt as _;
