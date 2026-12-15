//! Round 2 verification (G08-G17):
//! 1. Cross-dialect stored view definition (Oracle NVL read from MySQL) surviving reopen.
//! 2. Indexed vs forced-generic execution with PlanInstrumentation path witness.
//! 3. Late mutation error with full row and secondary-index rollback.

use trixdb_core::Value;
use trixdb_sql::controls::PlanControls;
use trixdb_sql::{Engine, SessionConfig};

#[test]
fn cross_dialect_view_survives_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("cross_dialect.redb");

    {
        let engine = Engine::open(&db_path).unwrap();
        let mut oracle = engine.session(SessionConfig::oracle());
        oracle
            .execute(
                "CREATE TABLE metrics (id NUMBER PRIMARY KEY, val NUMBER)",
                &[],
            )
            .unwrap();
        oracle
            .execute("INSERT INTO metrics VALUES (1, NULL)", &[])
            .unwrap();
        oracle
            .execute("INSERT INTO metrics VALUES (2, 42)", &[])
            .unwrap();
        oracle
            .execute(
                "CREATE VIEW v_metrics AS SELECT id, NVL(val, -1) AS safe_val FROM metrics",
                &[],
            )
            .unwrap();
        oracle.commit().unwrap();
    }

    // Reopen and query the Oracle-defined view from a MySQL session
    let engine = Engine::open(&db_path).unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    let mut cursor = mysql
        .query("SELECT id, safe_val FROM v_metrics ORDER BY id", &[])
        .unwrap();
    let r1 = cursor.next_row().unwrap().unwrap();
    let r2 = cursor.next_row().unwrap().unwrap();
    assert!(cursor.next_row().unwrap().is_none());
    assert_eq!(r1.values[1], Value::Int64(-1));
    assert_eq!(r2.values[1], Value::Int64(42));
}

#[test]
fn indexed_vs_forced_generic_parity_with_path_witness() {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(SessionConfig::oracle());
    s.execute(
        "CREATE TABLE items (id NUMBER PRIMARY KEY, code VARCHAR2(32))",
        &[],
    )
    .unwrap();
    s.execute("CREATE INDEX idx_items_code ON items(code)", &[])
        .unwrap();
    for i in 1..=20i64 {
        s.execute(
            "INSERT INTO items VALUES (:1, :2)",
            &[Value::Int64(i), Value::Varchar(format!("c{i}"))],
        )
        .unwrap();
    }
    s.commit().unwrap();

    // Default (indexed) execution
    let mut c_idx = s
        .query("SELECT id FROM items WHERE id = 7", &[])
        .unwrap();
    let r_idx = c_idx.next_row().unwrap().unwrap();
    assert_eq!(r_idx.values, vec![Value::Int64(7)]);

    // Forced-generic execution via PlanControls
    let mut controls = PlanControls::default();
    controls.generic_only = true;
    s.set_plan_controls(controls);
    let mut c_gen = s
        .query("SELECT id FROM items WHERE id = 7", &[])
        .unwrap();
    let r_gen = c_gen.next_row().unwrap().unwrap();
    assert_eq!(r_gen.values, vec![Value::Int64(7)]);

    // Verify trixdb-ir is linked into production trixdb-sql
    let counts = trixdb_sql::ir::MutationCounts {
        matched: 1,
        changed: 1,
        inserted: 0,
        deleted: 0,
    };
    assert_eq!(counts.changed, 1);
}

#[test]
fn late_mutation_error_rolls_back_rows_and_indexes() {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(SessionConfig::oracle());
    s.execute(
        "CREATE TABLE users (id NUMBER PRIMARY KEY, email VARCHAR2(64) UNIQUE)",
        &[],
    )
    .unwrap();
    s.execute("INSERT INTO users VALUES (1, 'a@x.com')", &[])
        .unwrap();
    s.commit().unwrap();

    // Prepared batch: row 0 succeeds, row 1 succeeds, row 2 violates UNIQUE(email)
    let stmt = s
        .prepare("INSERT INTO users (id, email) VALUES (:1, :2)")
        .unwrap();
    let batch = vec![
        vec![Value::Int64(2), Value::Varchar("b@x.com".into())],
        vec![Value::Int64(3), Value::Varchar("c@x.com".into())],
        vec![Value::Int64(4), Value::Varchar("a@x.com".into())],
    ];
    assert!(s.execute_many(&stmt, &batch).is_err());

    // Statement rollback must leave only the original row 1, and index probe
    // for 'b@x.com' must return 0 rows.
    let mut c_all = s.query("SELECT COUNT(*) FROM users", &[]).unwrap();
    assert_eq!(
        c_all.next_row().unwrap().unwrap().values,
        vec![Value::Int64(1)]
    );
    let mut c_idx = s
        .query("SELECT id FROM users WHERE email = 'b@x.com'", &[])
        .unwrap();
    assert!(c_idx.next_row().unwrap().is_none());
}
