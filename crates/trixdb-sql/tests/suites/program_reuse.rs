//! A generic query is compiled once per statement and opened once per
//! execution. Bind values still choose the access path, and every execution
//! matches a session that plans from the syntax tree each time.

#[allow(unused_imports)]
use trixdb_core::Value;
use trixdb_engine::result::Outcome;
use trixdb_sql::controls::PlanControls;
use trixdb_sql::{Engine, Session, SessionConfig};

fn rows(session: &mut Session, sql: &str, binds: &[Value]) -> Vec<Vec<Value>> {
    let result = session.execute(sql, binds).unwrap();
    let Outcome::Rows(cursor) = result.outcome else {
        panic!("expected rows");
    };
    cursor
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|row| row.values)
        .collect()
}

fn seed(engine: &Engine) -> Session {
    let mut session = engine.session(SessionConfig::oracle());
    for sql in [
        "CREATE TABLE a(id NUMBER PRIMARY KEY, grp NUMBER, name VARCHAR2(20))",
        "CREATE TABLE b(id NUMBER PRIMARY KEY, aid NUMBER)",
        "CREATE INDEX b_aid ON b(aid)",
    ] {
        session.execute(sql, &[]).unwrap();
    }
    for id in 1..=40i64 {
        session
            .execute(
                "INSERT INTO a VALUES(?, ?, ?)",
                &[
                    Value::Int64(id),
                    Value::Int64(id % 4),
                    Value::Varchar(format!("n{id}")),
                ],
            )
            .unwrap();
        session
            .execute(
                "INSERT INTO b VALUES(?, ?)",
                &[Value::Int64(id), Value::Int64(id % 20 + 1)],
            )
            .unwrap();
    }
    session.execute("COMMIT", &[]).unwrap();
    session
}

/// Join, grouping, a pushed-down conjunct, a filter the binds can make
/// trivially true, and a set operation.
const QUERIES: [&str; 4] = [
    "SELECT a.grp, COUNT(*) FROM a JOIN b ON b.aid = a.id WHERE a.id >= ? GROUP BY a.grp ORDER BY a.grp",
    "SELECT a.id, b.id FROM a, b WHERE a.id = b.aid AND a.id = ? ORDER BY b.id",
    "SELECT a.id, b.id FROM a, b WHERE a.id = b.aid AND ? = 3 ORDER BY a.id, b.id",
    "SELECT id FROM a WHERE grp = ? UNION ALL SELECT aid FROM b WHERE id < 3 ORDER BY 1",
];

fn binds() -> [Value; 4] {
    [
        Value::Int64(1),
        Value::Int64(3),
        Value::Int64(19),
        Value::Null,
    ]
}

#[test]
fn text_and_prepared_executions_reuse_one_program_and_match_fresh_planning() {
    let engine = Engine::in_memory().unwrap();
    let mut cached = seed(&engine);
    let mut fresh = engine.session(SessionConfig::oracle());
    fresh.set_plan_controls(PlanControls {
        disable_cache: true,
        ..PlanControls::default()
    });
    for sql in QUERIES {
        cached.reset_plan_stats();
        for value in binds() {
            let binds = [value];
            assert_eq!(
                rows(&mut cached, sql, &binds),
                rows(&mut fresh, sql, &binds),
                "{sql} {binds:?}"
            );
        }
        let stats = cached.plan_stats();
        assert_eq!(stats.program_compiles, 1, "{sql}");
        assert_eq!(stats.program_opens, 4, "{sql}");

        cached.reset_plan_stats();
        let statement = cached.prepare(sql).unwrap();
        for value in binds() {
            let binds = [value];
            let result = cached.execute_prepared(&statement, &binds).unwrap();
            let Outcome::Rows(cursor) = result.outcome else {
                panic!("expected rows");
            };
            let prepared: Vec<Vec<Value>> = cursor
                .into_rows()
                .unwrap()
                .into_iter()
                .map(|row| row.values)
                .collect();
            assert_eq!(prepared, rows(&mut fresh, sql, &binds), "{sql} {binds:?}");
        }
        let stats = cached.plan_stats();
        // The handle shares the program the text compiled.
        assert_eq!(stats.program_compiles, 0, "{sql}");
        assert_eq!(stats.program_opens, 4, "{sql}");

        // Without it, preparing compiles once and executing never does.
        let mut first = engine.session(SessionConfig::oracle());
        let statement = first.prepare(sql).unwrap();
        for value in binds() {
            first.execute_prepared(&statement, &[value]).unwrap();
        }
        let stats = first.plan_stats();
        assert_eq!(stats.program_compiles, 1, "{sql}");
        assert_eq!(stats.program_opens, 4, "{sql}");
    }
}

/// The statement clock, zoned or not, is a runtime slot of the compiled
/// program.
#[test]
fn the_statement_clock_is_read_by_each_execution_of_one_program() {
    let engine = Engine::in_memory().unwrap();
    let mut session = seed(&engine);
    let sql = "SELECT SYSDATE FROM a WHERE id <= 2 ORDER BY id";
    session.reset_plan_stats();
    let first = rows(&mut session, sql, &[]);
    assert_eq!(first[0], first[1]);
    std::thread::sleep(std::time::Duration::from_millis(1100));
    assert_ne!(rows(&mut session, sql, &[]), first);
    assert_eq!(session.plan_stats().program_compiles, 1);

    for sql in [
        "SELECT CURRENT_TIMESTAMP FROM a WHERE id <= 2 ORDER BY id",
        "SELECT SYSTIMESTAMP FROM a WHERE id <= 2 ORDER BY id",
    ] {
        session.reset_plan_stats();
        let first = rows(&mut session, sql, &[]);
        assert_eq!(first[0], first[1]);
        std::thread::sleep(std::time::Duration::from_millis(1100));
        assert_ne!(rows(&mut session, sql, &[]), first, "{sql}");
        assert_eq!(session.plan_stats().program_compiles, 1, "{sql}");
    }
}

/// Correlated, uncorrelated and lateral subqueries compile their body once;
/// every outer row opens it with that row's values.
const SUBQUERIES: [&str; 4] = [
    "SELECT a.id, (SELECT COUNT(*) FROM b WHERE b.aid = a.id AND b.id >= ?) FROM a ORDER BY a.id",
    "SELECT a.id FROM a WHERE a.id IN (SELECT b.aid FROM b WHERE b.id > a.grp + ?) ORDER BY a.id",
    "SELECT a.id, (SELECT MAX(b.id + a.grp) FROM b WHERE b.aid <= ?) FROM a ORDER BY a.id",
    "SELECT a.id, t.n FROM a CROSS JOIN LATERAL (SELECT COUNT(*) AS n FROM b WHERE b.aid = a.id AND b.id > ?) t ORDER BY a.id",
];

#[test]
fn compiled_subqueries_match_planning_each_outer_row_from_the_syntax_tree() {
    let engine = Engine::in_memory().unwrap();
    let mut cached = seed(&engine);
    let mut fresh = engine.session(SessionConfig::oracle());
    fresh.set_plan_controls(PlanControls {
        disable_cache: true,
        ..PlanControls::default()
    });
    for sql in SUBQUERIES {
        for value in binds() {
            let binds = [value];
            assert_eq!(
                rows(&mut cached, sql, &binds),
                rows(&mut fresh, sql, &binds),
                "{sql} {binds:?}"
            );
        }
    }
}

#[test]
fn view_and_locking_queries_compile_once_and_see_later_rows() {
    let engine = Engine::in_memory().unwrap();
    let mut session = seed(&engine);
    session
        .execute("CREATE VIEW av AS SELECT id, grp FROM a WHERE grp = 1", &[])
        .unwrap();
    for sql in [
        "SELECT COUNT(*) FROM av WHERE id >= ?",
        "SELECT grp FROM a WHERE id >= ? AND id <= 1 FOR UPDATE",
    ] {
        session.reset_plan_stats();
        for _ in 0..3 {
            rows(&mut session, sql, &[Value::Int64(1)]);
            session.execute("COMMIT", &[]).unwrap();
        }
        let stats = session.plan_stats();
        assert_eq!(stats.program_compiles, 1, "{sql}");
        assert_eq!(stats.program_opens, 3, "{sql}");
    }
    let count = "SELECT COUNT(*) FROM av WHERE id >= ?";
    let before = rows(&mut session, count, &[Value::Int64(1)]);
    session
        .execute("INSERT INTO a VALUES(41, 1, 'late')", &[])
        .unwrap();
    assert_ne!(rows(&mut session, count, &[Value::Int64(1)]), before);
}

#[test]
fn repeated_executions_reuse_the_compiled_subquery_body() {
    let engine = Engine::in_memory().unwrap();
    let mut session = seed(&engine);
    for sql in [SUBQUERIES[0], SUBQUERIES[1]] {
        session.reset_plan_stats();
        for value in binds() {
            rows(&mut session, sql, &[value]);
        }
        assert_eq!(session.plan_stats().subquery_compiles, 1, "{sql}");
    }
}

/// Key values that pass the compiled access guard and values that do not
/// (NULL, a string for a number, a fraction for an integral key), over shapes
/// whose sort is eliminated.
#[test]
fn one_physical_plan_serves_values_that_hold_and_fail_its_guards() {
    let engine = Engine::in_memory().unwrap();
    let mut cached = seed(&engine);
    let mut fresh = engine.session(SessionConfig::oracle());
    fresh.set_plan_controls(PlanControls {
        disable_cache: true,
        ..PlanControls::default()
    });
    let values = [
        Value::Int64(3),
        Value::Null,
        Value::Varchar("3".into()),
        Value::Decimal("2.5".parse().unwrap()),
        Value::Int64(39),
    ];
    for sql in [
        "SELECT id, grp + 0 FROM a WHERE id >= ? ORDER BY id DESC",
        "SELECT a.id, b.id FROM a JOIN b ON b.aid = a.id WHERE a.id = ? ORDER BY a.id",
        "SELECT id, aid + 0 FROM b WHERE aid = ? ORDER BY id",
    ] {
        cached.reset_plan_stats();
        for value in &values {
            let binds = std::slice::from_ref(value);
            assert_eq!(
                rows(&mut cached, sql, binds),
                rows(&mut fresh, sql, binds),
                "{sql} {binds:?}"
            );
        }
        assert_eq!(cached.plan_stats().plan_lowerings, 1, "{sql}");
    }
}

/// `DISTINCT` over a projection that keeps the whole primary key changes no
/// row; one that drops it still deduplicates.
#[test]
fn distinct_over_a_unique_key_returns_every_row_once() {
    let engine = Engine::in_memory().unwrap();
    let mut session = seed(&engine);
    for (sql, expected) in [
        ("SELECT DISTINCT id, grp FROM a WHERE grp >= ?", 40),
        ("SELECT DISTINCT grp FROM a WHERE grp >= ?", 4),
        (
            "SELECT DISTINCT id FROM b WHERE aid >= ? ORDER BY id DESC",
            40,
        ),
        ("SELECT DISTINCT aid FROM b WHERE aid >= ? ORDER BY aid", 20),
    ] {
        assert_eq!(
            rows(&mut session, sql, &[Value::Int64(0)]).len(),
            expected,
            "{sql}"
        );
    }
}

/// Dictionary relations and PIVOT / UNPIVOT depend on the catalog only, so
/// they compile; the dictionary rows are still read on every execution.
#[test]
fn dictionary_and_pivot_queries_compile_once() {
    let engine = Engine::in_memory().unwrap();
    let mut session = seed(&engine);
    for (sql, value) in [
        (
            "SELECT COUNT(*) FROM user_tables WHERE table_name >= ?",
            Value::Varchar("A".into()),
        ),
        (
            "SELECT * FROM (SELECT grp, id FROM a) PIVOT (COUNT(id) FOR grp IN (0, 1)) WHERE ? IS NOT NULL",
            Value::Int64(0),
        ),
        (
            "SELECT * FROM (SELECT id, grp FROM a) UNPIVOT (v FOR k IN (id, grp)) WHERE v >= ? ORDER BY v, k",
            Value::Int64(0),
        ),
    ] {
        session.reset_plan_stats();
        let binds = [value];
        let first = rows(&mut session, sql, &binds);
        for _ in 0..2 {
            assert_eq!(rows(&mut session, sql, &binds), first, "{sql}");
        }
        assert_eq!(session.plan_stats().program_compiles, 1, "{sql}");
    }
}

#[test]
fn a_compiled_dictionary_query_sees_later_ddl() {
    let engine = Engine::in_memory().unwrap();
    let mut session = seed(&engine);
    let sql = "SELECT COUNT(*) FROM user_tables";
    let before = rows(&mut session, sql, &[]);
    session.execute("CREATE TABLE c(id NUMBER)", &[]).unwrap();
    assert_ne!(rows(&mut session, sql, &[]), before);
}

/// Recursive `WITH` and `LATERAL` compile once; their rows are produced by each
/// execution from that execution's values and data.
#[test]
fn recursive_and_lateral_queries_compile_once_and_see_later_rows() {
    let engine = Engine::in_memory().unwrap();
    let mut session = seed(&engine);
    let recursive = "WITH r(n) AS (SELECT id FROM a WHERE id = ? UNION ALL SELECT n + 1 FROM r WHERE n < 5) SELECT n FROM r ORDER BY n";
    let lateral = SUBQUERIES[3];
    for sql in [recursive, lateral] {
        session.reset_plan_stats();
        for value in [Value::Int64(1), Value::Int64(3), Value::Null] {
            rows(&mut session, sql, &[value]);
        }
        assert_eq!(session.plan_stats().program_compiles, 1, "{sql}");
    }
    assert_eq!(rows(&mut session, recursive, &[Value::Int64(3)]).len(), 3);
    let before = rows(&mut session, lateral, &[Value::Int64(0)]);
    session
        .execute("INSERT INTO a VALUES(41, 1, 'late')", &[])
        .unwrap();
    assert_eq!(
        rows(&mut session, lateral, &[Value::Int64(0)]).len(),
        before.len() + 1
    );
}

#[test]
fn compiled_write_access_holds_and_fails_its_guards() {
    let engine = Engine::in_memory().unwrap();
    let mut session = seed(&engine);
    let update = session
        .prepare("UPDATE a SET grp = grp + 100 WHERE id = ?")
        .unwrap();
    let delete = session
        .prepare("DELETE FROM b WHERE aid >= ? AND aid <= ?")
        .unwrap();
    // A key, a value no row holds, NULL and an inexact value that both fail
    // the key guard, then a key again.
    for value in [
        Value::Int64(3),
        Value::Int64(400),
        Value::Null,
        Value::Varchar("3".into()),
        Value::Int64(5),
    ] {
        session.execute_prepared(&update, &[value]).unwrap();
    }
    assert_eq!(
        rows(&mut session, "SELECT COUNT(*) FROM a WHERE grp >= 200", &[]),
        vec![vec![Value::Int64(1)]],
    );
    assert_eq!(
        rows(&mut session, "SELECT COUNT(*) FROM a WHERE grp >= 100", &[]),
        vec![vec![Value::Int64(2)]],
    );
    session
        .execute_prepared(&delete, &[Value::Int64(1), Value::Int64(2)])
        .unwrap();
    session
        .execute_prepared(&delete, &[Value::Null, Value::Int64(20)])
        .unwrap();
    assert_eq!(
        rows(&mut session, "SELECT COUNT(*) FROM b", &[]),
        vec![vec![Value::Int64(36)]],
    );
}

/// Prepared UPDATE/DELETE keep their compiled subquery evaluator across
/// executions: the captures are built once by the engine program cache and
/// re-evaluated with each execution's bind values and frozen read view.
#[test]
fn prepared_write_subqueries_reevaluate_each_execution() {
    let engine = Engine::in_memory().unwrap();
    let mut session = seed(&engine);
    let update = session
        .prepare("UPDATE a SET grp = (SELECT ? FROM dual) WHERE id = ?")
        .unwrap();
    for (grp, id) in [(90, 1), (91, 2), (92, 3)] {
        session
            .execute_prepared(&update, &[Value::Int64(grp), Value::Int64(id)])
            .unwrap();
    }
    assert_eq!(
        rows(
            &mut session,
            "SELECT id, grp FROM a WHERE id <= 3 ORDER BY id",
            &[]
        ),
        vec![
            vec![Value::Int64(1), Value::Int64(90)],
            vec![Value::Int64(2), Value::Int64(91)],
            vec![Value::Int64(3), Value::Int64(92)],
        ]
    );
    let delete = session
        .prepare("DELETE FROM a WHERE id = (SELECT MIN(id) FROM b WHERE aid = ?)")
        .unwrap();
    session
        .execute_prepared(&delete, &[Value::Int64(3)])
        .unwrap();
    session
        .execute_prepared(&delete, &[Value::Int64(4)])
        .unwrap();
    assert_eq!(
        rows(
            &mut session,
            "SELECT COUNT(*) FROM a WHERE id IN (2, 3)",
            &[]
        ),
        vec![vec![Value::Int64(0)]]
    );
}

/// `prepare` describes from the compiled plan, which the first execution opens.
#[test]
fn preparing_compiles_the_plan_the_executions_open() {
    let engine = Engine::in_memory().unwrap();
    let mut session = seed(&engine);
    let statement = session.prepare(QUERIES[0]).unwrap();
    session.reset_plan_stats();
    for value in binds() {
        session.execute_prepared(&statement, &[value]).unwrap();
    }
    assert_eq!(session.plan_stats().plan_lowerings, 0);
}

/// Point reads and index walks are recognized from the bound tree, so they
/// decide names, literals and residuals exactly as the query program does.
/// The shapes below are compared with a session that plans every execution
/// generically.
#[test]
fn direct_plans_match_the_generic_program() {
    let engine = Engine::in_memory().unwrap();
    let mut direct = seed(&engine);
    let mut generic = engine.session(SessionConfig::oracle());
    generic.set_plan_controls(PlanControls {
        generic_only: true,
        ..PlanControls::default()
    });
    let cases: [(&str, Vec<Value>); 10] = [
        ("SELECT name FROM a WHERE id = ?", vec![Value::Int64(7)]),
        (
            "SELECT name, grp AS g FROM a WHERE id = ? AND grp > -1",
            vec![Value::Int64(7)],
        ),
        (
            "SELECT a.name FROM a WHERE ? = a.id AND name <> 'n1'",
            vec![Value::Int64(1)],
        ),
        (
            "SELECT id FROM b WHERE aid = ? ORDER BY aid",
            vec![Value::Int64(3)],
        ),
        ("SELECT id, id FROM a WHERE id = ?", vec![Value::Int64(9)]),
        ("SELECT name FROM a WHERE id = ?", vec![Value::Null]),
        (
            "SELECT id, name, grp FROM a WHERE id = ?",
            vec![Value::Int64(7)],
        ),
        ("SELECT name, id FROM a WHERE id = ?", vec![Value::Int64(7)]),
        ("SELECT id, grp FROM a WHERE id = ?", vec![Value::Int64(7)]),
        ("SELECT name FROM a WHERE id = ?", vec![Value::Int64(999)]),
    ];
    for (sql, binds) in &cases {
        direct.reset_plan_stats();
        for _ in 0..2 {
            assert_eq!(
                rows(&mut direct, sql, binds),
                rows(&mut generic, sql, binds),
                "{sql} {binds:?}"
            );
        }
        assert_eq!(direct.plan_stats().simple_selects, 2, "{sql}");
    }
    // A correlated body names its outer column without a qualifier.
    let sql =
        "SELECT id, (SELECT COUNT(*) FROM b WHERE aid = grp) FROM a WHERE id <= ? ORDER BY id";
    assert_eq!(
        rows(&mut direct, sql, &[Value::Int64(6)]),
        rows(&mut generic, sql, &[Value::Int64(6)]),
    );
}

#[test]
fn point_keys_and_projection_match_generic_across_storage_and_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("point.db");
    for file in [false, true] {
        for reopened in 0..=usize::from(file) {
            let engine = if file {
                Engine::open(&path).unwrap()
            } else {
                Engine::in_memory().unwrap()
            };
            let mut direct = engine.session(SessionConfig::mysql());
            if reopened == 0 {
                for sql in [
                    "CREATE TABLE scalar_key(id BIGINT PRIMARY KEY, a BIGINT, b BIGINT)",
                    "CREATE TABLE compound_key(id BIGINT, code VARCHAR(20), v BIGINT, PRIMARY KEY(id, code))",
                    "INSERT INTO scalar_key VALUES (-7, 12, 34)",
                    "INSERT INTO compound_key VALUES (-7, 'ab', 56)",
                ] {
                    direct.execute(sql, &[]).unwrap();
                }
                direct.commit().unwrap();
            }
            let mut generic = engine.session(SessionConfig::mysql());
            generic.set_plan_controls(PlanControls {
                generic_only: true,
                ..PlanControls::default()
            });
            for (sql, binds) in [
                (
                    "SELECT a FROM scalar_key WHERE id = ?",
                    vec![Value::Int64(-7)],
                ),
                (
                    "SELECT id,b FROM scalar_key WHERE id = ?",
                    vec![Value::Int64(-7)],
                ),
                (
                    "SELECT b,id FROM scalar_key WHERE id = ?",
                    vec![Value::Int64(-7)],
                ),
                (
                    "SELECT a,a FROM scalar_key WHERE id = ?",
                    vec![Value::Int64(-7)],
                ),
                (
                    "SELECT a FROM scalar_key WHERE id = ?",
                    vec![Value::Int64(999)],
                ),
                (
                    "SELECT v FROM compound_key WHERE id = ? AND code = ?",
                    vec![Value::Int64(-7), Value::Varchar("ab".into())],
                ),
                (
                    "SELECT v FROM compound_key WHERE id = ? AND code = ?",
                    vec![Value::Int64(-7), Value::Varchar("AB".into())],
                ),
            ] {
                assert_eq!(
                    rows(&mut direct, sql, &binds),
                    rows(&mut generic, sql, &binds),
                    "{sql}"
                );
            }
        }
    }
}

use trixdb_sql::EngineExt as _;

/// Ordered scalar bodies must keep their physical plan as the outer range grows.
/// Each outer row still needs its own execution with the current correlation.
#[test]
fn ordered_correlated_scalar_plans_do_not_grow_with_outer_rows() {
    for oracle in [true, false] {
        let engine = Engine::in_memory().unwrap();
        let mut config = if oracle {
            SessionConfig::oracle()
        } else {
            SessionConfig::mysql()
        };
        config.autocommit = false;
        let mut session = engine.session(config);
        for sql in [
            "CREATE TABLE a(id INTEGER PRIMARY KEY)",
            "CREATE TABLE b(id INTEGER PRIMARY KEY, aid INTEGER, n INTEGER)",
            "CREATE INDEX b_aid ON b(aid)",
        ] {
            session.execute(sql, &[]).unwrap();
        }
        for id in 1..=32i64 {
            session
                .execute("INSERT INTO a VALUES(?)", &[Value::Int64(id)])
                .unwrap();
            for offset in [0, 1] {
                session
                    .execute(
                        "INSERT INTO b VALUES(?, ?, ?)",
                        &[
                            Value::Int64(id * 2 + offset),
                            Value::Int64(id),
                            Value::Int64(id * 10 + offset),
                        ],
                    )
                    .unwrap();
            }
        }
        session.execute("COMMIT", &[]).unwrap();
        let limit = if oracle {
            "FETCH FIRST 1 ROW ONLY"
        } else {
            "LIMIT 1"
        };
        let sql = format!(
            "SELECT a.id, (SELECT b.n + a.id FROM b WHERE b.aid = a.id ORDER BY b.id DESC {limit}) FROM a WHERE a.id <= ? ORDER BY a.id"
        );
        let statement = session.prepare(&sql).unwrap();
        let mut lowering_counts = Vec::new();
        for upper in [2i64, 32] {
            session.reset_plan_stats();
            let result = session
                .execute_prepared(&statement, &[Value::Int64(upper)])
                .unwrap();
            let Outcome::Rows(cursor) = result.outcome else {
                panic!("expected rows")
            };
            let actual: Vec<_> = cursor
                .into_rows()
                .unwrap()
                .into_iter()
                .map(|r| r.values)
                .collect();
            let expected: Vec<_> = (1..=upper)
                .map(|id| vec![Value::Int64(id), Value::Int64(id * 11 + 1)])
                .collect();
            assert_eq!(actual, expected, "{sql}");
            let stats = session.plan_stats();
            assert_eq!(stats.subquery_fallback_plans, 0, "{sql}: {stats:?}");
            assert_eq!(stats.program_opens, upper as u64 + 1, "{sql}: {stats:?}");
            lowering_counts.push(stats.plan_lowerings);
        }
        assert!(
            lowering_counts[1] <= lowering_counts[0],
            "{sql}: {lowering_counts:?}"
        );
    }
}

#[test]
fn correlated_exists_rebinds_and_observes_transaction_changes() {
    for oracle in [true, false] {
        let engine = Engine::in_memory().unwrap();
        let mut config = if oracle {
            SessionConfig::oracle()
        } else {
            SessionConfig::mysql()
        };
        config.autocommit = false;
        let mut session = engine.session(config);
        for sql in [
            "CREATE TABLE a(id INTEGER PRIMARY KEY)",
            "CREATE TABLE b(id INTEGER PRIMARY KEY, aid INTEGER, n INTEGER)",
            "INSERT INTO a VALUES(1)",
            "INSERT INTO a VALUES(2)",
            "INSERT INTO a VALUES(3)",
            "INSERT INTO b VALUES(1, 1, 5)",
            "INSERT INTO b VALUES(2, 1, 8)",
            "INSERT INTO b VALUES(3, 2, NULL)",
            "COMMIT",
        ] {
            session.execute(sql, &[]).unwrap();
        }
        let sql = "SELECT a.id FROM a WHERE EXISTS (SELECT 1 FROM b WHERE b.aid = a.id AND b.n > a.id + ?) ORDER BY a.id";
        let statement = session.prepare(sql).unwrap();
        let check = |session: &mut Session, threshold, expected: Vec<Vec<Value>>| {
            let result = session.execute_prepared(&statement, &[threshold]).unwrap();
            let Outcome::Rows(cursor) = result.outcome else {
                panic!("expected rows")
            };
            let actual: Vec<_> = cursor
                .into_rows()
                .unwrap()
                .into_iter()
                .map(|r| r.values)
                .collect();
            assert_eq!(actual, expected);
        };
        check(&mut session, Value::Int64(0), vec![vec![Value::Int64(1)]]);
        check(&mut session, Value::Int64(10), vec![]);
        check(&mut session, Value::Null, vec![]);
        session
            .execute("UPDATE b SET n = 20 WHERE aid = 2", &[])
            .unwrap();
        check(&mut session, Value::Int64(10), vec![vec![Value::Int64(2)]]);
        session.execute("ROLLBACK", &[]).unwrap();
        check(&mut session, Value::Int64(10), vec![]);
    }
}

#[test]
fn correlated_scalar_rechecks_cardinality_after_data_changes() {
    for oracle in [true, false] {
        let engine = Engine::in_memory().unwrap();
        let mut config = if oracle {
            SessionConfig::oracle()
        } else {
            SessionConfig::mysql()
        };
        config.autocommit = false;
        let mut session = engine.session(config);
        for sql in [
            "CREATE TABLE a(id INTEGER PRIMARY KEY)",
            "CREATE TABLE b(id INTEGER PRIMARY KEY, aid INTEGER, n INTEGER)",
            "INSERT INTO a VALUES(1)",
            "INSERT INTO a VALUES(2)",
            "INSERT INTO b VALUES(1, 1, 7)",
            "COMMIT",
        ] {
            session.execute(sql, &[]).unwrap();
        }
        let sql = "SELECT a.id, (SELECT b.n + a.id FROM b WHERE b.aid = a.id) FROM a ORDER BY a.id";
        let statement = session.prepare(sql).unwrap();
        let result = session.execute_prepared(&statement, &[]).unwrap();
        let Outcome::Rows(cursor) = result.outcome else {
            panic!("expected rows")
        };
        let actual: Vec<_> = cursor
            .into_rows()
            .unwrap()
            .into_iter()
            .map(|r| r.values)
            .collect();
        assert_eq!(
            actual,
            vec![
                vec![Value::Int64(1), Value::Int64(8)],
                vec![Value::Int64(2), Value::Null]
            ]
        );
        session
            .execute("INSERT INTO b VALUES(2, 1, 9)", &[])
            .unwrap();
        let failed = session
            .execute_prepared(&statement, &[])
            .and_then(|result| match result.outcome {
                Outcome::Rows(cursor) => cursor.into_rows().map(|_| ()),
                _ => panic!("expected rows"),
            });
        assert!(failed.is_err());
        session.execute("ROLLBACK", &[]).unwrap();
        assert_eq!(rows(&mut session, sql, &[]), actual);
    }
}

/// A session under SERIALIZABLE, where every read locks, plans a statement once
/// too, and apart from the plan the same statement has without those locks.
#[test]
fn serializable_reads_reuse_their_own_plans() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    for sql in [
        "CREATE TABLE a(id INT PRIMARY KEY, grp INT)",
        "CREATE TABLE b(id INT PRIMARY KEY, aid INT, INDEX b_aid(aid))",
        "CREATE TABLE sink(id INT)",
        "INSERT INTO a VALUES (1, 1), (2, 1), (3, 2)",
        "INSERT INTO b VALUES (1, 1), (2, 1), (3, 3)",
    ] {
        session.execute(sql, &[]).unwrap();
    }
    let reads = [
        "SELECT grp FROM a WHERE id = ?",
        "SELECT grp FROM a WHERE id = ? FOR UPDATE",
        "SELECT id FROM a WHERE grp = ? ORDER BY id",
        "SELECT a.id, b.id FROM a JOIN b ON b.aid = a.id WHERE a.id >= ? ORDER BY b.id",
        "SELECT id FROM a WHERE id >= ? AND id IN (SELECT aid FROM b) ORDER BY id",
        "SELECT COUNT(*) FROM a WHERE id > ?",
    ];
    let expected: Vec<Vec<_>> = reads
        .iter()
        .map(|sql| {
            (1..4)
                .map(|n| rows(&mut session, sql, &[Value::Int64(n)]))
                .collect()
        })
        .collect();
    session
        .execute("SET SESSION TRANSACTION ISOLATION LEVEL SERIALIZABLE", &[])
        .unwrap();
    for (sql, expected) in reads.iter().zip(&expected) {
        for round in 0..2 {
            session.reset_plan_stats();
            session.execute("START TRANSACTION", &[]).unwrap();
            for (n, expected) in (1..4).zip(expected) {
                assert_eq!(
                    &rows(&mut session, sql, &[Value::Int64(n)]),
                    expected,
                    "{sql}"
                );
            }
            session.execute("COMMIT", &[]).unwrap();
            if round == 1 {
                let stats = session.plan_stats();
                assert_eq!(stats.plan_lowerings, 0, "{sql}: {stats:?}");
            }
        }
    }
    let write = "INSERT INTO sink SELECT id FROM a WHERE id >= ?";
    for _ in 0..2 {
        session.execute("START TRANSACTION", &[]).unwrap();
        session.execute(write, &[Value::Int64(2)]).unwrap();
        session.execute("COMMIT", &[]).unwrap();
    }
    assert_eq!(
        rows(&mut session, "SELECT COUNT(*) FROM sink", &[]),
        vec![vec![Value::Int64(4)]]
    );
}
