//! E9d batch fast-path regression tests: the compiled-program execute_many
//! path must preserve exact failure positions, uniqueness against earlier
//! batch inputs, defaults, sequences and generated rowids.

use trixdb_core::Value;
use trixdb_engine::{Execution, Engine, prepared::Outcome as Outcome, SessionConfig};

fn rows_of(result: Execution) -> Vec<trixdb_core::Row> {
    match result.outcome {
        Outcome::Rows(rows) => rows.into_rows().unwrap(),
        other => panic!("expected rows, got {other:?}"),
    }
}

fn session() -> trixdb_engine::Session {
    let engine = Engine::in_memory().unwrap();
    engine.session(SessionConfig::oracle())
}

#[test]
fn repeated_ids_inside_batch_fail_at_second_occurrence() {
    let mut session = session();
    session
        .execute("CREATE TABLE b (id NUMBER PRIMARY KEY, v NUMBER)", &[])
        .unwrap();
    let insert = session
        .prepare("INSERT INTO b VALUES(?, ?)")
        .unwrap();
    let batch = vec![
        vec![Value::Int64(1), Value::Int64(10)],
        vec![Value::Int64(2), Value::Int64(20)],
        vec![Value::Int64(1), Value::Int64(30)],
    ];
    let failure = session
        .execute_many(&insert, &batch)
        .expect_err("duplicate key inside batch must fail");
    assert_eq!(failure.row, 2, "failing input index: {failure:?}");
    // The batch is atomic: nothing survives, not even the valid earlier rows.
    let rows = rows_of(session.execute("SELECT COUNT(*) FROM b", &[]).unwrap());
    assert_eq!(rows[0].values[0], Value::Int64(0));
}

#[test]
fn failure_positions_zero_middle_last() {
    for (rows_values, expected_row) in [
        (
            vec![
                vec![Value::Int64(1), Value::Int64(1)],
                vec![Value::Int64(1), Value::Int64(1)],
            ],
            1usize,
        ),
        (
            vec![
                vec![Value::Int64(1), Value::Int64(1)],
                vec![Value::Int64(2), Value::Int64(2)],
                vec![Value::Int64(2), Value::Int64(2)],
            ],
            2,
        ),
    ] {
        let mut session = session();
        session
            .execute("CREATE TABLE b (id NUMBER PRIMARY KEY, v NUMBER)", &[])
            .unwrap();
        let insert = session
            .prepare("INSERT INTO b VALUES(?, ?)")
            .unwrap();
        let failure = session
            .execute_many(&insert, &rows_values)
            .expect_err("must fail");
        assert_eq!(failure.row, expected_row);
    }
    // Failure at row 0: conflicting with committed state.
    let mut session = session();
    session
        .execute("CREATE TABLE b (id NUMBER PRIMARY KEY, v NUMBER)", &[])
        .unwrap();
    session
        .execute("INSERT INTO b VALUES(1, 1)", &[])
        .unwrap();
    let insert = session
        .prepare("INSERT INTO b VALUES(?, ?)")
        .unwrap();
    let failure = session
        .execute_many(&insert, &[vec![Value::Int64(1), Value::Int64(9)]])
        .expect_err("conflict with committed row");
    assert_eq!(failure.row, 0);
}

#[test]
fn partial_null_unique_keys_oracle_semantics() {
    let mut session = session();
    session
        .execute(
            "CREATE TABLE b (id NUMBER PRIMARY KEY, a NUMBER, c NUMBER)",
            &[],
        )
        .unwrap();
    session
        .execute("CREATE UNIQUE INDEX bu ON b(a, c)", &[])
        .unwrap();
    let insert = session
        .prepare("INSERT INTO b VALUES(?, ?, ?)")
        .unwrap();
    // Oracle semantics: rows with SOME (not all) NULL key components are
    // indexed and DO conflict Ã¢â‚¬â€ repeated (7, NULL) fails at the second row.
    let batch: Vec<Vec<Value>> = (1..=3i64)
        .map(|i| vec![Value::Int64(i), Value::Int64(7), Value::Null])
        .collect();
    let failure = session
        .execute_many(&insert, &batch)
        .expect_err("partial-NULL composite keys conflict in Oracle semantics");
    assert_eq!(failure.row, 1, "second identical partial key: {failure:?}");
    // Rows NULL in EVERY key component are not indexed and never conflict.
    let batch: Vec<Vec<Value>> = (10..=13i64)
        .map(|i| vec![Value::Int64(i), Value::Null, Value::Null])
        .collect();
    let result = session.execute_many(&insert, &batch);
    assert!(
        result.is_ok(),
        "all-NULL composite keys must not conflict: {result:?}"
    );
    let rows = rows_of(session.execute("SELECT COUNT(*) FROM b", &[]).unwrap());
    assert_eq!(rows[0].values[0], Value::Int64(4));
}

#[test]
fn defaults_apply_per_row_not_once() {
    let mut session = session();
    session
        .execute(
            "CREATE TABLE b (id NUMBER PRIMARY KEY, v NUMBER DEFAULT 42)",
            &[],
        )
        .unwrap();
    let insert = session
        .prepare("INSERT INTO b(id) VALUES(?)")
        .unwrap();
    let batch: Vec<Vec<Value>> = (1..=4i64).map(|i| vec![Value::Int64(i)]).collect();
    session.execute_many(&insert, &batch).unwrap();
    let rows = rows_of(
        session
            .execute("SELECT v FROM b ORDER BY id", &[])
            .unwrap(),
    );
    assert_eq!(rows.len(), 4);
    for row in rows {
        assert_eq!(row.values[0], Value::Int64(42), "compiled default per row");
    }
}

#[test]
fn sequences_advance_per_row() {
    let mut session = session();
    session
        .execute("CREATE SEQUENCE seq_b START WITH 100", &[])
        .unwrap();
    session
        .execute("CREATE TABLE b (id NUMBER PRIMARY KEY, v NUMBER)", &[])
        .unwrap();
    let insert = session
        .prepare("INSERT INTO b VALUES(seq_b.NEXTVAL, ?)")
        .unwrap();
    let batch: Vec<Vec<Value>> = (1..=3i64).map(|i| vec![Value::Int64(i)]).collect();
    session.execute_many(&insert, &batch).unwrap();
    let rows = rows_of(
        session
            .execute("SELECT id FROM b ORDER BY id", &[])
            .unwrap(),
    );
    assert_eq!(rows.len(), 3);
    // Each row allocated exactly one fresh sequence value in order.
    assert_eq!(rows[0].values[0], Value::Int64(100));
    assert_eq!(rows[1].values[0], Value::Int64(101));
    assert_eq!(rows[2].values[0], Value::Int64(102));
}

#[test]
fn batch_then_rollback_undoes_everything() {
    let mut session = session();
    session
        .execute("CREATE TABLE b (id NUMBER PRIMARY KEY, v NUMBER)", &[])
        .unwrap();
    session.execute("BEGIN", &[]).ok();
    let insert = session
        .prepare("INSERT INTO b VALUES(?, ?)")
        .unwrap();
    let batch: Vec<Vec<Value>> = (1..=10i64)
        .map(|i| vec![Value::Int64(i), Value::Int64(i)])
        .collect();
    // Explicit transaction: batch does not commit; rollback undoes it.
    session.execute("START TRANSACTION", &[]).ok();
    let _ = session.execute_many(&insert, &batch);
    session.execute("ROLLBACK", &[]).unwrap();
    let rows = rows_of(session.execute("SELECT COUNT(*) FROM b", &[]).unwrap());
    assert_eq!(rows[0].values[0], Value::Int64(0));
}
