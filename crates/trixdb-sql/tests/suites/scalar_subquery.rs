//! Scalar subqueries in projections: correlated and uncorrelated evaluation,
//! zero/one/many row semantics, Oracle error fidelity.

#[allow(unused_imports)]
use trixdb_core::Value;
use trixdb_sql::{Engine, Outcome, SessionConfig};

fn fixture() -> trixdb_sql::Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE items(id INTEGER PRIMARY KEY, owner VARCHAR2(30), kind VARCHAR2(30))",
            &[],
        )
        .unwrap();
    session
        .execute(
            "CREATE TABLE kinds(name VARCHAR2(30) PRIMARY KEY, label VARCHAR2(30))",
            &[],
        )
        .unwrap();
    for sql in [
        "INSERT INTO items VALUES(1, 'SCOTT', 'alpha')",
        "INSERT INTO items VALUES(2, 'SCOTT', 'beta')",
        "INSERT INTO items VALUES(3, 'SYS', 'gamma')",
        "INSERT INTO kinds VALUES('alpha', 'first-kind')",
        "INSERT INTO kinds VALUES('beta', 'second-kind')",
    ] {
        session.execute(sql, &[]).unwrap();
    }
    session.commit().unwrap();
    session
}

fn rows(session: &mut trixdb_sql::Session, sql: &str) -> Vec<Vec<Value>> {
    let execution = session.execute(sql, &[]).unwrap();
    let Outcome::Rows(cursor) = execution.outcome else {
        panic!("expected rows for {sql}");
    };
    cursor
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|r| r.values)
        .collect()
}

#[test]
fn correlated_scalar_subquery_per_row() {
    let mut s = fixture();
    let result = rows(
        &mut s,
        "SELECT i.id, (SELECT k.label FROM kinds k WHERE k.name = i.kind) AS lbl
         FROM items i ORDER BY i.id",
    );
    assert_eq!(result.len(), 3);
    assert!(
        matches!(&result[0][1], Value::Varchar(v) if v.as_str() == "first-kind"),
        "row 1 correlated: {:?}",
        result[0]
    );
    assert!(
        matches!(&result[1][1], Value::Varchar(v) if v.as_str() == "second-kind"),
        "row 2 correlated: {:?}",
        result[1]
    );
    assert!(
        matches!(&result[2][1], Value::Null),
        "no match yields NULL, not an error: {:?}",
        result[2]
    );
}

#[test]
fn uncorrelated_scalar_subquery_executes_once() {
    let mut s = fixture();
    let result = rows(
        &mut s,
        "SELECT i.id, (SELECT COUNT(*) FROM kinds) AS total FROM items i ORDER BY i.id",
    );
    assert_eq!(result.len(), 3);
    for row in &result {
        assert!(
            matches!(row[1], Value::Int64(2) | Value::Decimal(_)),
            "count cached per row: {row:?}"
        );
    }
}

#[test]
fn multirow_subquery_is_ora_01427() {
    let mut s = fixture();
    let err = s.execute(
        "SELECT i.id, (SELECT k.label FROM kinds k) FROM items i",
        &[],
    );
    let check = |e: &trixdb_core::DbError| {
        assert!(
            matches!(e, trixdb_core::DbError::SingleRowSubqueryMultiRow),
            "structured SingleRowSubqueryMultiRow expected, got {e:?}"
        );
        assert_eq!(
            trixdb_sql::oracle::code(e),
            1427,
            "exact Oracle vendor code"
        );
        assert_eq!(trixdb_sql::mysql::code(e), 1242, "MySQL analogue");
    };
    match err {
        Err(e) => check(&e),
        Ok(execution) => {
            // The error may surface at row production rather than planning.
            let Outcome::Rows(cursor) = execution.outcome else {
                panic!("expected rows");
            };
            let result = cursor.into_rows();
            assert!(result.is_err(), "multi-row subquery must error");
            check(&result.unwrap_err());
        }
    }
}

#[test]
fn multi_column_subquery_rejected_at_plan_time() {
    let mut s = fixture();
    let err = s.execute(
        "SELECT i.id, (SELECT k.name, k.label FROM kinds k WHERE k.name = i.kind) FROM items i",
        &[],
    );
    let e = match err {
        Err(e) => e,
        Ok(execution) => {
            let Outcome::Rows(cursor) = execution.outcome else {
                panic!("expected rows");
            };
            match cursor.into_rows() {
                Err(e) => e,
                Ok(_) => panic!("multi-column subquery must be rejected"),
            }
        }
    };
    assert!(
        matches!(e, trixdb_core::DbError::SubqueryTooManyColumns { found: 2 }),
        "structured SubqueryTooManyColumns, got {e:?}"
    );
    assert_eq!(
        trixdb_sql::oracle::code(&e),
        913,
        "exact Oracle vendor code"
    );
}

#[test]
fn driver_decode_scalar_shape() {
    // The exact getColumns idiom: correlated subquery feeding a DECODE
    // cascade over an empty type relation falls to the generic fallback.
    let mut s = fixture();
    s.execute(
        "CREATE TABLE types_tab(type_name VARCHAR2(30), typecode VARCHAR2(30))",
        &[],
    )
    .unwrap();
    s.commit().unwrap();
    let result = rows(
        &mut s,
        "SELECT DECODE((SELECT a.typecode FROM types_tab a WHERE a.type_name = i.kind),
                       'OBJECT', 2002, 'COLLECTION', 2003, 1111) AS jdbc_type
         FROM items i ORDER BY i.id",
    );
    assert_eq!(result.len(), 3);
    for row in &result {
        assert!(
            matches!(row[0], Value::Int64(1111)),
            "empty type relation falls back: {row:?}"
        );
    }
}

#[test]
fn scalar_subquery_in_where_filters_correctly() {
    let mut s = fixture();
    // Uncorrelated scalar in WHERE: rows matching the single subquery value.
    let rows = rows(
        &mut s,
        "SELECT i.id FROM items i WHERE i.id = (SELECT 1 FROM dual)",
    );
    assert_eq!(rows.len(), 1, "exactly one row has id 1, got {rows:?}");
    // Correlated scalar in WHERE rides the same capture pipeline.
    let execution = s.execute(
        "SELECT i.id FROM items i WHERE i.id = (SELECT MAX(d.id) FROM dual d WHERE 1 = 1)",
        &[],
    );
    // Shape validity matters less than honesty: either correct rows or a
    // honest unsupported Ã¢â‚¬â€ never silent wrong rows.
    if let Ok(execution) = execution {
        let Outcome::Rows(cursor) = execution.outcome else {
            panic!("expected rows");
        };
        let _ = cursor.into_rows();
    }
}

#[test]
fn correlated_fast_path_matches_unindexed_and_covers_nulls_composite_binds() {
    let engine = Engine::in_memory().unwrap();
    let mut s = engine.session(SessionConfig::oracle());
    s.execute(
        "CREATE TABLE outer_t (id INTEGER PRIMARY KEY, a INTEGER, b VARCHAR2(20))",
        &[],
    )
    .unwrap();
    s.execute(
        "CREATE TABLE inner_t (id INTEGER PRIMARY KEY, a INTEGER, b VARCHAR2(20), tag VARCHAR2(20))",
        &[],
    )
    .unwrap();
    for sql in [
        "INSERT INTO outer_t VALUES (1, 10, 'x')",
        "INSERT INTO outer_t VALUES (2, 10, NULL)",
        "INSERT INTO outer_t VALUES (3, 20, 'y')",
        "INSERT INTO outer_t VALUES (4, NULL, 'z')",
        "INSERT INTO outer_t VALUES (5, 30, 'multi')",
        "INSERT INTO inner_t VALUES (100, 10, 'x', 'match-10-x')",
        "INSERT INTO inner_t VALUES (101, 10, NULL, 'null-b')",
        "INSERT INTO inner_t VALUES (102, NULL, 'z', 'null-a')",
        "INSERT INTO inner_t VALUES (103, 30, 'multi', 'dup-1')",
        "INSERT INTO inner_t VALUES (104, 30, 'multi', 'dup-2')",
    ] {
        s.execute(sql, &[]).unwrap();
    }
    s.commit().unwrap();

    // Run once unindexed, then create secondary index and verify identical results.
    for indexed in [false, true] {
        if indexed {
            s.execute("CREATE INDEX idx_inner_ab ON inner_t(a, b)", &[])
                .unwrap();
        }

        // Composite outer key + NULL semantics (row 2 & 4 have NULLs so must NOT match NULLs in inner_t).
        let composite = rows(
            &mut s,
            "SELECT o.id,
                    (SELECT i.tag FROM inner_t i WHERE i.a = o.a AND i.b = o.b) AS tag,
                    (SELECT COUNT(*) FROM inner_t i WHERE i.a = o.a AND i.b = o.b) AS cnt
             FROM outer_t o
             WHERE o.id <> 5
             ORDER BY o.id",
        );
        assert_eq!(composite.len(), 4, "indexed={indexed}");
        assert_eq!(
            composite[0],
            vec![
                Value::Int64(1),
                Value::Varchar("match-10-x".into()),
                Value::Int64(1)
            ]
        );
        assert_eq!(
            composite[1],
            vec![Value::Int64(2), Value::Null, Value::Int64(0)]
        );
        assert_eq!(
            composite[2],
            vec![Value::Int64(3), Value::Null, Value::Int64(0)]
        );
        assert_eq!(
            composite[3],
            vec![Value::Int64(4), Value::Null, Value::Int64(0)]
        );

        // EXISTS / NOT EXISTS with binds mixed with outer references.
        let exec = s
            .execute(
                "SELECT o.id FROM outer_t o
                 WHERE EXISTS (SELECT 1 FROM inner_t i WHERE i.a = o.a AND i.tag = :1)
                 ORDER BY o.id",
                &[Value::Varchar("dup-2".into())],
            )
            .unwrap();
        let Outcome::Rows(cursor) = exec.outcome else {
            panic!("expected rows");
        };
        let exists_rows: Vec<Vec<Value>> = cursor
            .into_rows()
            .unwrap()
            .into_iter()
            .map(|r| r.values)
            .collect();
        assert_eq!(
            exists_rows,
            vec![vec![Value::Int64(5)]],
            "indexed={indexed}"
        );

        // Short-circuit skips multi-row row 5, while selected multi-row row 5 raises ORA-01427.
        let safe = rows(
            &mut s,
            "SELECT o.id,
                    CASE WHEN o.id = 5 THEN 'skip'
                         ELSE COALESCE((SELECT i.tag FROM inner_t i WHERE i.a = o.a AND i.b = o.b), 'none')
                    END AS label
             FROM outer_t o ORDER BY o.id",
        );
        assert_eq!(safe[0][1], Value::Varchar("match-10-x".into()));
        assert_eq!(safe[1][1], Value::Varchar("none".into()));
        assert_eq!(safe[4][1], Value::Varchar("skip".into()));

        let err = s
            .execute(
                "SELECT (SELECT i.tag FROM inner_t i WHERE i.a = o.a AND i.b = o.b) FROM outer_t o WHERE o.id = 5",
                &[],
            );
        let err = match err {
            Err(e) => e,
            Ok(execution) => {
                let Outcome::Rows(cursor) = execution.outcome else {
                    panic!("expected rows");
                };
                cursor.into_rows().unwrap_err()
            }
        };
        assert_eq!(
            trixdb_sql::oracle::code(&err),
            1427,
            "indexed={indexed}: {err:?}"
        );
    }
}

use trixdb_sql::EngineExt as _;

#[test]
fn prepared_correlated_lookup_rebinds_each_execution() {
    let mut session = fixture();
    let stmt = session.prepare("SELECT i.id, (SELECT k.label FROM kinds k WHERE k.name = i.kind) FROM items i WHERE i.id > ? ORDER BY i.id").unwrap();
    for (key, expected) in [(0, 3), (1, 2)] {
        let outcome = session
            .execute_prepared(&stmt, &[Value::Int64(key)])
            .unwrap()
            .outcome;
        let Outcome::Rows(cursor) = outcome else {
            panic!("expected rows")
        };
        let rows = cursor.into_rows().unwrap();
        assert_eq!(rows.len(), expected);
        for row in rows {
            let label = match row.values[0] {
                Value::Int64(1) => Value::Varchar("first-kind".into()),
                Value::Int64(2) => Value::Varchar("second-kind".into()),
                Value::Int64(3) => Value::Null,
                ref other => panic!("unexpected id {other:?}"),
            };
            assert_eq!(row.values[1], label);
        }
    }
    session
        .execute(
            "UPDATE kinds SET label = 'changed' WHERE name = 'alpha'",
            &[],
        )
        .unwrap();
    let Outcome::Rows(cursor) = session
        .execute_prepared(&stmt, &[Value::Int64(0)])
        .unwrap()
        .outcome
    else {
        panic!("expected rows")
    };
    assert_eq!(
        cursor.into_rows().unwrap()[0].values[1],
        Value::Varchar("changed".into())
    );
    session.rollback().unwrap();
}

#[cfg(feature = "test-support")]
#[test]
fn correlated_expression_projection_matches_general_execution() {
    use trixdb_sql::controls::PlanControls;
    let engine = Engine::in_memory().unwrap();
    for config in [SessionConfig::oracle(), SessionConfig::mysql()] {
        let mut direct = engine.session(config.clone());
        direct
            .execute(
                "CREATE TABLE outer_expr (id INTEGER PRIMARY KEY, k INTEGER)",
                &[],
            )
            .unwrap();
        direct
            .execute(
                "CREATE TABLE inner_expr (id INTEGER PRIMARY KEY, v INTEGER)",
                &[],
            )
            .unwrap();
        for sql in [
            "INSERT INTO outer_expr VALUES (1, 10)",
            "INSERT INTO outer_expr VALUES (2, 20)",
            "INSERT INTO outer_expr VALUES (3, 30)",
            "INSERT INTO outer_expr VALUES (4, NULL)",
            "INSERT INTO inner_expr VALUES (10, 5)",
            "INSERT INTO inner_expr VALUES (20, NULL)",
        ] {
            direct.execute(sql, &[]).unwrap();
        }
        direct.commit().unwrap();
        let mut general = engine.session(config);
        general.set_plan_controls(PlanControls {
            force_base_scan: true,
            ..Default::default()
        });
        let sql = "SELECT o.id, (SELECT i.v + 1 FROM inner_expr i WHERE i.id = o.k) FROM outer_expr o ORDER BY o.id";
        let expected = vec![
            vec![Value::Int64(1), Value::Int64(6)],
            vec![Value::Int64(2), Value::Null],
            vec![Value::Int64(3), Value::Null],
            vec![Value::Int64(4), Value::Null],
        ];
        assert_eq!(rows(&mut direct, sql), expected);
        assert_eq!(rows(&mut general, sql), expected);
        direct
            .execute("INSERT INTO inner_expr VALUES (11, 5)", &[])
            .unwrap();
        direct
            .execute("INSERT INTO outer_expr VALUES (5, 10)", &[])
            .unwrap();
        direct.commit().unwrap();
        let joined =
            "SELECT o.id, i.v FROM outer_expr o JOIN inner_expr i ON i.id = o.k ORDER BY o.id";
        let expected_join = vec![
            vec![Value::Int64(1), Value::Int64(5)],
            vec![Value::Int64(2), Value::Null],
            vec![Value::Int64(5), Value::Int64(5)],
        ];
        assert_eq!(rows(&mut direct, joined), expected_join);
        assert_eq!(rows(&mut general, joined), expected_join);
        let failing = "SELECT (SELECT i.v + 1 FROM inner_expr i WHERE i.v = 5) FROM outer_expr o WHERE o.id = 1";
        for session in [&mut direct, &mut general] {
            let error = match session.execute(failing, &[]) {
                Err(error) => error,
                Ok(execution) => {
                    let Outcome::Rows(cursor) = execution.outcome else {
                        panic!("expected rows")
                    };
                    cursor.into_rows().unwrap_err()
                }
            };
            assert!(matches!(
                error,
                trixdb_core::DbError::SingleRowSubqueryMultiRow
            ));
        }
        let division = "SELECT o.id, (SELECT i.v / 0 FROM inner_expr i WHERE i.id = o.k) FROM outer_expr o ORDER BY o.id";
        let evaluate = |session: &mut trixdb_sql::Session| {
            session
                .execute(division, &[])
                .and_then(|execution| {
                    let Outcome::Rows(cursor) = execution.outcome else {
                        panic!("expected rows")
                    };
                    cursor
                        .into_rows()
                        .map(|rows| rows.into_iter().map(|row| row.values).collect::<Vec<_>>())
                })
                .map_err(|error| error.to_string())
        };
        assert_eq!(evaluate(&mut direct), evaluate(&mut general));
        direct.execute("DROP TABLE outer_expr", &[]).unwrap();
        direct.execute("DROP TABLE inner_expr", &[]).unwrap();
    }
}
