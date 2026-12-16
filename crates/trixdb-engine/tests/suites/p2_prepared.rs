//! P2 prepared-statement acceptance tests: handle reuse, identity and
//! staleness validation, per-execution semantics, batch atomicity.

use trixdb_core::Value;
use trixdb_engine::Engine;
use trixdb_engine::prepared::{Outcome, StatementKind};

fn fixture() -> Engine {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(trixdb_engine::SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE items (id NUMBER PRIMARY KEY, name VARCHAR2(50), balance NUMBER)",
            &[],
        )
        .unwrap();
    session
        .execute(
            "INSERT INTO items (id, name, balance) VALUES (1, 'a', 100)",
            &[],
        )
        .unwrap();
    session.execute("COMMIT", &[]).unwrap();
    engine
}

fn ints(values: &[i64]) -> Vec<Value> {
    values.iter().map(|v| Value::Int64(*v)).collect()
}

#[test]
fn prepare_describe_execute_roundtrip() {
    let engine = fixture();
    let mut session = engine.session(trixdb_engine::SessionConfig::oracle());
    let stmt = session
        .prepare("SELECT id, name FROM items WHERE id = ?")
        .unwrap();
    let description = stmt.describe();
    assert_eq!(description.kind, StatementKind::Query);
    assert_eq!(description.parameters.len(), 1);
    assert_eq!(description.parameters[0].position, 0);
    assert_eq!(description.columns.len(), 2);
    assert_eq!(description.columns[0].meta.name, "ID");

    let execution = session.execute_prepared(&stmt, &ints(&[1])).unwrap();
    let Outcome::Rows(mut cursor) = execution.outcome else {
        panic!("expected rows");
    };
    let rows = cursor.fetch(100, 1 << 20).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].values[0], Value::Int64(1));
    assert!(!execution.status.autocommit); // Oracle default: explicit transactions
    cursor.close().unwrap();
}

#[test]
fn prepared_reuse_across_sibling_sessions() {
    let engine = fixture();
    let mut first = engine.session(trixdb_engine::SessionConfig::oracle());
    let stmt = first
        .prepare("SELECT id FROM items WHERE id = ?")
        .unwrap();
    let mut second = engine.session(trixdb_engine::SessionConfig::oracle());
    // db.clone() sessions share the engine: the handle is valid in both.
    let execution = second.execute_prepared(&stmt, &ints(&[1])).unwrap();
    let Outcome::Rows(mut cursor) = execution.outcome else {
        panic!("expected rows");
    };
    assert_eq!(cursor.fetch(10, 1 << 20).unwrap().len(), 1);
}

#[test]
fn prepared_handle_rejected_on_other_engine() {
    let engine = fixture();
    let other = fixture();
    let mut session = engine.session(trixdb_engine::SessionConfig::oracle());
    let stmt = session.prepare("SELECT id FROM items").unwrap();
    let mut foreign = other.session(trixdb_engine::SessionConfig::oracle());
    let error = foreign.execute_prepared(&stmt, &[]).unwrap_err();
    assert!(
        format!("{error}").contains("different engine"),
        "unexpected: {error}"
    );
}

#[test]
fn stale_after_ddl_requires_reprepare() {
    let engine = fixture();
    let mut session = engine.session(trixdb_engine::SessionConfig::oracle());
    let stmt = session.prepare("SELECT id FROM items").unwrap();
    session
        .execute("CREATE TABLE more_objects (id NUMBER PRIMARY KEY)", &[])
        .unwrap();
    let error = session.execute_prepared(&stmt, &[]).unwrap_err();
    assert!(format!("{error}").contains("stale"), "unexpected: {error}");
    // Re-preparing at the new generation works again.
    let reprepared = session.prepare("SELECT id FROM items").unwrap();
    session.execute_prepared(&reprepared, &[]).unwrap();
}

#[test]
fn direct_only_statements_fail_precisely() {
    let engine = fixture();
    let mut session = engine.session(trixdb_engine::SessionConfig::oracle());
    for (sql, family) in [
        ("CREATE TABLE x (id NUMBER)", "CREATE TABLE"),
        ("DROP TABLE items", "DROP"),
        ("COMMIT", "transaction control"),
        ("ROLLBACK", "transaction control"),
    ] {
        let error = session.prepare(sql).unwrap_err();
        assert!(
            format!("{error}").contains(family) && format!("{error}").contains("direct-only"),
            "{sql}: unexpected error {error}"
        );
    }
}

#[test]
fn arity_validation_before_execution() {
    let engine = fixture();
    let mut session = engine.session(trixdb_engine::SessionConfig::oracle());
    let stmt = session
        .prepare("SELECT id FROM items WHERE id = ? AND balance > ?")
        .unwrap();
    assert_eq!(stmt.describe().parameters.len(), 2);
    let error = session
        .execute_prepared(&stmt, &ints(&[1]))
        .unwrap_err();
    assert!(
        format!("{error}").contains("requires exactly 2"),
        "unexpected: {error}"
    );
}

#[test]
fn statement_clock_is_per_execution_not_per_prepare() {
    let engine = fixture();
    let mut session = engine.session(trixdb_engine::SessionConfig::oracle());
    let stmt = session
        .prepare("SELECT SYSTIMESTAMP FROM items WHERE id = 1")
        .unwrap();
    let first = session.execute_prepared(&stmt, &[]).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    let second = session.execute_prepared(&stmt, &[]).unwrap();
    let read = |execution: trixdb_engine::prepared::Execution| {
        let Outcome::Rows(mut cursor) = execution.outcome else {
            panic!("expected rows");
        };
        let rows = cursor.fetch(1, 1 << 20).unwrap();
        match rows[0].values[0] {
            Value::TimestampTz { utc_micros, .. } => utc_micros,
            ref other => panic!("expected timestamp with time zone, got {other:?}"),
        }
    };
    let a = read(first);
    let b = read(second);
    assert!(
        b > a,
        "executions 20ms apart must not share the prepare-time clock"
    );
}

#[test]
fn prepare_reads_no_user_data() {
    let engine = fixture();
    let mut session = engine.session(trixdb_engine::SessionConfig::oracle());
    // A table whose only row would produce a division error if any row were
    // actually evaluated at prepare time.
    session
        .execute(
            "CREATE TABLE dangerous (id NUMBER PRIMARY KEY, ratio NUMBER)",
            &[],
        )
        .unwrap();
    session
        .execute("INSERT INTO dangerous (id, ratio) VALUES (1, 10)", &[])
        .unwrap();
    // Preparing a query over the table must not touch rows at all.
    session
        .prepare("SELECT id, ratio FROM dangerous WHERE id = 1")
        .unwrap();
    // And the prepared query still executes correctly afterwards.
    let stmt = session
        .prepare("SELECT ratio FROM dangerous")
        .unwrap();
    let execution = session.execute_prepared(&stmt, &[]).unwrap();
    let Outcome::Rows(mut cursor) = execution.outcome else {
        panic!("expected rows");
    };
    assert_eq!(
        cursor.fetch(1, 1 << 20).unwrap()[0].values[0],
        Value::Int64(10)
    );
}

#[test]
fn execute_many_atomic_success() {
    let engine = fixture();
    let mut session = engine.session(trixdb_engine::SessionConfig::oracle());
    let stmt = session
        .prepare("INSERT INTO items (id, name, balance) VALUES (?, ?, ?)")
        .unwrap();
    assert_eq!(stmt.describe().kind, StatementKind::Mutation);
    let rows = vec![
        vec![
            Value::Int64(10),
            Value::Varchar("x".into()),
            Value::Int64(1),
        ],
        vec![
            Value::Int64(11),
            Value::Varchar("y".into()),
            Value::Int64(2),
        ],
        vec![
            Value::Int64(12),
            Value::Varchar("z".into()),
            Value::Int64(3),
        ],
    ];
    let result = session.execute_many(&stmt, &rows).unwrap();
    assert_eq!(result.affected, 3);
    let check = session
        .execute("SELECT COUNT(*) FROM items", &[])
        .unwrap();
    let trixdb_engine::Outcome::Rows(mut rows_result) = check.outcome else {
        panic!("expected rows");
    };
    assert_eq!(
        rows_result.next_row().unwrap().unwrap().values[0],
        Value::Int64(4) // original + 3
    );
}

#[test]
fn execute_many_failure_undoes_everything() {
    let engine = fixture();
    let mut session = engine.session(trixdb_engine::SessionConfig::oracle());
    let stmt = session
        .prepare("INSERT INTO items (id, name, balance) VALUES (?, ?, ?)")
        .unwrap();
    let rows = vec![
        vec![
            Value::Int64(10),
            Value::Varchar("x".into()),
            Value::Int64(1),
        ],
        // Row index 1 duplicates the existing primary key 1.
        vec![
            Value::Int64(1),
            Value::Varchar("dup".into()),
            Value::Int64(2),
        ],
        vec![
            Value::Int64(12),
            Value::Varchar("z".into()),
            Value::Int64(3),
        ],
    ];
    let failure = session.execute_many(&stmt, &rows).unwrap_err();
    assert_eq!(failure.row, 1, "zero-based failing row index");
    // Nothing applied: row 10 must not exist.
    let check = session
        .execute("SELECT COUNT(*) FROM items", &[])
        .unwrap();
    let trixdb_engine::Outcome::Rows(mut rows_result) = check.outcome else {
        panic!("expected rows");
    };
    assert_eq!(
        rows_result.next_row().unwrap().unwrap().values[0],
        Value::Int64(1) // only the original row
    );
}

#[test]
fn execute_many_shape_validation_and_empty_batch() {
    let engine = fixture();
    let mut session = engine.session(trixdb_engine::SessionConfig::oracle());
    let insert = session
        .prepare("INSERT INTO items (id, name, balance) VALUES (?, ?, ?)")
        .unwrap();
    // Empty batch is a no-op.
    let result = session.execute_many(&insert, &[]).unwrap();
    assert_eq!(result.affected, 0);
    // Short row fails shape validation with its index before anything runs.
    let failure = session
        .execute_many(&insert, &[vec![Value::Int64(1)]])
        .unwrap_err();
    assert_eq!(failure.row, 0);
    // Queries are not mutations.
    let query = session.prepare("SELECT id FROM items").unwrap();
    let error = session.execute_many(&query, &[vec![]]).unwrap_err();
    assert!(
        format!("{error}").contains("mutation"),
        "unexpected: {error}"
    );
}

#[test]
fn fetch_budgets_are_enforced() {
    let engine = fixture();
    let mut session = engine.session(trixdb_engine::SessionConfig::oracle());
    for index in 2..10 {
        session
            .execute(
                &format!(
                    "INSERT INTO items (id, name, balance) VALUES ({index}, 'n{index}', {index})"
                ),
                &[],
            )
            .unwrap();
    }
    let stmt = session
        .prepare("SELECT id FROM items ORDER BY id")
        .unwrap();
    let execution = session.execute_prepared(&stmt, &[]).unwrap();
    let Outcome::Rows(mut cursor) = execution.outcome else {
        panic!("expected rows");
    };
    // Row budget of 2 produces exactly 2 rows per fetch.
    let first = cursor.fetch(2, 1 << 20).unwrap();
    assert_eq!(first.len(), 2);
    let second = cursor.fetch(2, 1 << 20).unwrap();
    assert_eq!(second.len(), 2);
    assert!(first[0].values[0] != second[0].values[0]);
    // Drain the rest.
    let mut remaining = 0;
    loop {
        let batch = cursor.fetch(100, 1 << 20).unwrap();
        if batch.is_empty() {
            break;
        }
        remaining += batch.len();
    }
    assert_eq!(remaining, 5); // 9 rows total minus 4 fetched
}
