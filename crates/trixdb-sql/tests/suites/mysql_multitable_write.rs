//! Multi-table UPDATE/DELETE joins and UPDATE IGNORE on MySQL sessions.

use trixdb_core::{DbError, FaultContext, Rule, Value};
use trixdb_sql::{Engine, EngineExt as _, Outcome, Session, SessionConfig};

fn session() -> Session {
    Engine::in_memory().unwrap().session(SessionConfig::mysql())
}

fn exec(session: &mut Session, sql: &str) -> u64 {
    let execution = session
        .execute(sql, &[])
        .unwrap_or_else(|error| panic!("{sql} failed: {error}"));
    let Outcome::Mutation(mutation) = execution.outcome else {
        panic!(
            "{sql}: expected mutation count, got {:?}",
            execution.outcome
        );
    };
    mutation.affected
}

fn rows(session: &mut Session, sql: &str) -> Vec<Vec<Value>> {
    let execution = session
        .execute(sql, &[])
        .unwrap_or_else(|error| panic!("{sql} failed: {error}"));
    let Outcome::Rows(result) = execution.outcome else {
        panic!("{sql}: expected rows, got {:?}", execution.outcome);
    };
    result
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|row| row.values)
        .collect()
}

fn fixture(session: &mut Session) {
    for sql in [
        "CREATE TABLE teams (id INT PRIMARY KEY, name VARCHAR(40) NOT NULL)",
        "CREATE TABLE people (id INT PRIMARY KEY, name VARCHAR(40) NOT NULL, team_id INT, \
         CONSTRAINT fk_team FOREIGN KEY (team_id) REFERENCES teams(id))",
        "INSERT INTO teams VALUES (1, 'Engineering'), (2, 'Sales'), (3, 'Marketing')",
        "INSERT INTO people VALUES (1, 'Ada', 1), (2, 'Grace', 1), (3, 'Linus', 2), \
         (4, 'Margaret', NULL)",
    ] {
        session.execute(sql, &[]).unwrap();
    }
}

#[test]
fn mysql_update_join_uses_alias_and_joined_columns() {
    let mut session = session();
    fixture(&mut session);
    assert_eq!(
        exec(
            &mut session,
            "UPDATE people p JOIN teams t ON t.id = p.team_id \
             SET p.name = t.name WHERE t.id = 2",
        ),
        1
    );
    let values = rows(&mut session, "SELECT id, name FROM people WHERE id = 3");
    assert_eq!(
        values,
        vec![vec![Value::Int64(3), Value::Varchar("Sales".into())]]
    );
    // Unchanged rows are not counted by MySQL.
    assert_eq!(
        exec(
            &mut session,
            "UPDATE people p JOIN teams t ON t.id = p.team_id \
             SET p.name = p.name WHERE p.id = 3",
        ),
        0
    );
    assert_eq!(
        rows(&mut session, "SELECT COUNT(*) FROM people"),
        vec![vec![Value::Int64(4)]]
    );
    // A joined DELETE still enforces foreign-key restrict actions.
    let error = session
        .execute(
            "DELETE t FROM teams t JOIN people p ON p.team_id = t.id WHERE t.id = 1",
            &[],
        )
        .unwrap_err();
    assert!(
        matches!(error, DbError::ForeignKeyChildExists(_)),
        "{error:?}"
    );
    assert_eq!(
        rows(&mut session, "SELECT COUNT(*) FROM teams WHERE id = 1"),
        vec![vec![Value::Int64(1)]]
    );
}

#[test]
fn mysql_update_join_multiple_targets_and_duplicate_identity() {
    let mut session = session();
    for sql in [
        "CREATE TABLE t1 (id INT PRIMARY KEY, v VARCHAR(10), n INT)",
        "CREATE TABLE t2 (id INT PRIMARY KEY, tid INT, w VARCHAR(20))",
        "INSERT INTO t1 VALUES (1, 'a', 10), (2, 'b', 20)",
        "INSERT INTO t2 VALUES (10, 1, 'x'), (11, 1, 'y'), (12, 2, 'z')",
    ] {
        session.execute(sql, &[]).unwrap();
    }
    // Each target identity is updated once even though t1 id=1 joins two t2
    // rows; both target tables are updated in one statement.
    assert_eq!(
        exec(
            &mut session,
            "UPDATE t1 a JOIN t2 b ON b.tid = a.id \
             SET a.v = b.w, b.w = CONCAT('w', a.v) WHERE a.id = 1",
        ),
        3
    );
    assert_eq!(
        rows(&mut session, "SELECT id, v, n FROM t1 ORDER BY id"),
        vec![
            vec![
                Value::Int64(1),
                Value::Varchar("x".into()),
                Value::Int64(10)
            ],
            vec![
                Value::Int64(2),
                Value::Varchar("b".into()),
                Value::Int64(20)
            ],
        ]
    );
    assert_eq!(
        rows(&mut session, "SELECT id, w FROM t2 ORDER BY id"),
        vec![
            vec![Value::Int64(10), Value::Varchar("wx".into())],
            vec![Value::Int64(11), Value::Varchar("wx".into())],
            vec![Value::Int64(12), Value::Varchar("z".into())],
        ]
    );

    // Qualified target column resolution and sequential assignment order.
    assert_eq!(
        exec(
            &mut session,
            "UPDATE t1 a JOIN t2 b ON b.tid = a.id SET a.id = a.id + 100, a.n = a.id WHERE a.id = 2",
        ),
        1
    );
    assert_eq!(
        rows(&mut session, "SELECT id, n FROM t1 WHERE id = 102"),
        vec![vec![Value::Int64(102), Value::Int64(102)]]
    );
}

#[test]
fn mysql_update_self_join_and_using_join() {
    let mut session = session();
    for sql in [
        "CREATE TABLE tree (id INT PRIMARY KEY, parent INT, label VARCHAR(20))",
        "INSERT INTO tree VALUES (1, NULL, 'root'), (2, 1, 'child'), (3, 2, 'leaf')",
        "CREATE TABLE detail (id INT PRIMARY KEY, label VARCHAR(20))",
        "INSERT INTO detail VALUES (2, 'updated')",
    ] {
        session.execute(sql, &[]).unwrap();
    }
    assert_eq!(
        rows(
            &mut session,
            "SELECT child.id, parent.id, d.id FROM tree child \
             JOIN tree parent ON parent.id = child.parent \
             JOIN detail d ON d.id = child.id WHERE child.id = 2",
        ),
        vec![vec![Value::Int64(2), Value::Int64(1), Value::Int64(2)]]
    );
    assert_eq!(
        exec(
            &mut session,
            "UPDATE tree child JOIN tree parent ON parent.id = child.parent \
             JOIN detail d ON d.id = child.id SET child.label = parent.label \
             WHERE child.id = 2",
        ),
        1
    );
    assert_eq!(
        rows(&mut session, "SELECT label FROM tree WHERE id = 2"),
        vec![vec![Value::Varchar("root".into())]]
    );
    assert_eq!(
        exec(
            &mut session,
            "UPDATE tree JOIN detail USING (id) SET tree.label = detail.label WHERE id = 2",
        ),
        1
    );
    assert_eq!(
        rows(&mut session, "SELECT label FROM tree WHERE id = 2"),
        vec![vec![Value::Varchar("updated".into())]]
    );
}

#[test]
fn mysql_delete_multi_table_join_forms_and_dedup() {
    let mut session = session();
    fixture(&mut session);
    assert_eq!(
        exec(
            &mut session,
            "DELETE p FROM people p JOIN teams t ON t.id = p.team_id WHERE t.name = 'Sales'",
        ),
        1
    );
    assert_eq!(
        rows(&mut session, "SELECT id FROM people ORDER BY id"),
        vec![
            vec![Value::Int64(1)],
            vec![Value::Int64(2)],
            vec![Value::Int64(4)],
        ]
    );

    let mut session = self::session();
    for sql in [
        "CREATE TABLE t1 (id INT PRIMARY KEY, v INT)",
        "CREATE TABLE t2 (id INT PRIMARY KEY, tid INT, w INT)",
        "INSERT INTO t1 VALUES (1, 10), (2, 20)",
        "INSERT INTO t2 VALUES (10, 1, 1), (11, 1, 2), (12, 2, 3)",
    ] {
        session.execute(sql, &[]).unwrap();
    }
    assert_eq!(
        exec(
            &mut session,
            "DELETE t1, t2 FROM t1 JOIN t2 ON t2.tid = t1.id WHERE t1.id = 1",
        ),
        3
    );
    assert_eq!(
        rows(&mut session, "SELECT COUNT(*) FROM t1"),
        vec![vec![Value::Int64(1)]]
    );
    assert_eq!(
        rows(&mut session, "SELECT COUNT(*) FROM t2"),
        vec![vec![Value::Int64(1)]]
    );

    session
        .execute("INSERT INTO t2 VALUES (13, 2, 4)", &[])
        .unwrap();
    assert_eq!(
        exec(
            &mut session,
            "DELETE FROM t1 USING t1 JOIN t2 ON t2.tid = t1.id WHERE t1.id = 2",
        ),
        1
    );
    assert_eq!(
        rows(&mut session, "SELECT COUNT(*) FROM t1"),
        vec![vec![Value::Int64(0)]]
    );
}

#[test]
fn mysql_multitable_outer_join_skips_null_extended_target_rows() {
    let mut session = session();
    fixture(&mut session);
    // Right-hand no-match rows have no people identity and are skipped, while
    // matched right rows are still deleted.
    assert_eq!(
        exec(
            &mut session,
            "DELETE p FROM teams t LEFT JOIN people p ON p.team_id = t.id \
             WHERE t.id = 3",
        ),
        0
    );
    assert_eq!(
        exec(
            &mut session,
            "DELETE p FROM teams t LEFT JOIN people p ON p.team_id = t.id \
             WHERE p.id IS NULL OR t.id = 2",
        ),
        1
    );
    assert_eq!(
        rows(&mut session, "SELECT id FROM people ORDER BY id"),
        vec![
            vec![Value::Int64(1)],
            vec![Value::Int64(2)],
            vec![Value::Int64(4)],
        ]
    );
}

#[test]
fn mysql_update_join_validates_unique_check_and_triggers() {
    let mut session = session();
    for sql in [
        "CREATE TABLE src (id INT PRIMARY KEY, email VARCHAR(20), age INT)",
        "INSERT INTO src VALUES (1, 'b', 5), (2, 'a', 10)",
        "CREATE TABLE dst (id INT PRIMARY KEY, email VARCHAR(20) UNIQUE, age INT CHECK (age >= 0))",
        "INSERT INTO dst VALUES (1, 'a', 1), (2, 'b', 2)",
        "CREATE TABLE audit (msg VARCHAR(40))",
        "CREATE TRIGGER dst_au AFTER UPDATE ON dst FOR EACH ROW \
         INSERT INTO audit VALUES (CONCAT(OLD.id, ':', NEW.id))",
    ] {
        session.execute(sql, &[]).unwrap();
    }
    // Unique failure aborts the whole statement, including an earlier row.
    let error = session
        .execute(
            "UPDATE dst JOIN src ON src.id = dst.id SET dst.email = src.email",
            &[],
        )
        .unwrap_err();
    assert!(matches!(error, DbError::UniqueViolation(_)), "{error:?}");
    assert_eq!(
        rows(&mut session, "SELECT id, email FROM dst ORDER BY id"),
        vec![
            vec![Value::Int64(1), Value::Varchar("a".into())],
            vec![Value::Int64(2), Value::Varchar("b".into())],
        ]
    );
    session
        .execute("DELETE FROM src WHERE id = 1", &[])
        .unwrap();
    assert_eq!(
        exec(
            &mut session,
            "UPDATE dst JOIN src ON src.id = dst.id \
             SET dst.age = src.age, dst.email = CONCAT(src.email, dst.id)",
        ),
        1
    );
    assert_eq!(
        rows(&mut session, "SELECT id, email, age FROM dst WHERE id = 2"),
        vec![vec![
            Value::Int64(2),
            Value::Varchar("a2".into()),
            Value::Int64(10)
        ]]
    );
    assert_eq!(
        rows(&mut session, "SELECT msg FROM audit"),
        vec![vec![Value::Varchar("2:2".into())]]
    );
    let error = session
        .execute(
            "UPDATE dst JOIN src ON src.id = dst.id SET dst.age = -1",
            &[],
        )
        .unwrap_err();
    assert!(matches!(error, DbError::CheckViolation { .. }), "{error:?}");
    assert_eq!(
        rows(&mut session, "SELECT age FROM dst WHERE id = 2"),
        vec![vec![Value::Int64(10)]]
    );
}

#[test]
fn mysql_update_and_delete_join_without_primary_key() {
    let mut session = session();
    for sql in [
        "CREATE TABLE left_nopk (a INT, b INT)",
        "CREATE TABLE right_nopk (id INT PRIMARY KEY, target INT)",
        "INSERT INTO left_nopk VALUES (1, 10), (2, 20), (1, 30)",
        "INSERT INTO right_nopk VALUES (1, 1)",
    ] {
        session.execute(sql, &[]).unwrap();
    }
    assert_eq!(
        exec(
            &mut session,
            "UPDATE left_nopk JOIN right_nopk ON right_nopk.target = left_nopk.a \
             SET left_nopk.b = 99 WHERE right_nopk.id = 1",
        ),
        2
    );
    assert_eq!(
        rows(&mut session, "SELECT a, b FROM left_nopk ORDER BY a, b"),
        vec![
            vec![Value::Int64(1), Value::Int64(99)],
            vec![Value::Int64(1), Value::Int64(99)],
            vec![Value::Int64(2), Value::Int64(20)],
        ]
    );
    assert_eq!(
        exec(
            &mut session,
            "DELETE left_nopk FROM left_nopk JOIN right_nopk \
             ON right_nopk.target = left_nopk.a",
        ),
        2
    );
    assert_eq!(
        rows(&mut session, "SELECT COUNT(*) FROM left_nopk"),
        vec![vec![Value::Int64(1)]]
    );
}

#[test]
fn mysql_update_ignore_skips_duplicates_and_coerces_with_warnings() {
    let mut session = session();
    for sql in [
        "CREATE TABLE ui (id INT PRIMARY KEY, email VARCHAR(20) UNIQUE, n INT NOT NULL)",
        "INSERT INTO ui VALUES (1, 'a', 1), (2, 'b', 2)",
    ] {
        session.execute(sql, &[]).unwrap();
    }
    assert_eq!(
        exec(
            &mut session,
            "UPDATE IGNORE ui SET email = 'a' WHERE id = 2"
        ),
        0
    );
    assert_eq!(
        rows(&mut session, "SELECT id, email, n FROM ui ORDER BY id"),
        vec![
            vec![Value::Int64(1), Value::Varchar("a".into()), Value::Int64(1)],
            vec![Value::Int64(2), Value::Varchar("b".into()), Value::Int64(2)],
        ]
    );
    assert_eq!(
        exec(
            &mut session,
            "UPDATE IGNORE ui SET n = 'notnum', email = 'too_long_value_123456789' WHERE id = 1",
        ),
        1
    );
    assert_eq!(
        rows(&mut session, "SELECT id, email, n FROM ui WHERE id = 1"),
        vec![vec![
            Value::Int64(1),
            Value::Varchar("too_long_value_12345".into()),
            Value::Int64(0),
        ]]
    );
}

#[test]
fn mysql_multitable_join_prepared_binds_reuse() {
    let mut session = session();
    fixture(&mut session);
    for (name, id, expected) in [("Bound", 2, 1), ("Again", 1, 2)] {
        let execution = session
            .execute(
                "UPDATE people p JOIN teams t ON t.id = p.team_id \
                 SET p.name = ? WHERE t.id = ?",
                &[Value::Varchar(name.into()), Value::Int64(id)],
            )
            .unwrap();
        let Outcome::Mutation(mutation) = execution.outcome else {
            panic!("expected mutation");
        };
        assert_eq!(mutation.affected, expected);
    }
    assert_eq!(
        rows(
            &mut session,
            "SELECT id, name FROM people WHERE id IN (1,3) ORDER BY id"
        ),
        vec![
            vec![Value::Int64(1), Value::Varchar("Again".into())],
            vec![Value::Int64(3), Value::Varchar("Bound".into())],
        ]
    );
    let execution = session
        .execute(
            "DELETE p FROM people p JOIN teams t ON t.id = p.team_id WHERE t.name = ?",
            &[Value::Varchar("Sales".into())],
        )
        .unwrap();
    match execution.outcome {
        Outcome::Mutation(mutation) => assert_eq!(mutation.affected, 1),
        other => panic!("expected mutation, got {other:?}"),
    }
}

#[test]
fn mysql_multitable_order_by_and_limit_rejections() {
    let mut session = session();
    fixture(&mut session);
    let error = session
        .execute(
            "UPDATE people p JOIN teams t ON t.id = p.team_id \
             SET p.name = 'x' ORDER BY p.id LIMIT 1",
            &[],
        )
        .unwrap_err();
    assert!(
        matches!(
            &error,
            DbError::Rule(Rule::MultiTableUpdateClause("ORDER BY"))
        ),
        "{error:?}"
    );
    let diagnostic =
        trixdb_sql::mysql::diagnose(&error, &FaultContext::default(), &Default::default());
    assert_eq!(diagnostic.code, 1221);
    assert_eq!(diagnostic.text, "Incorrect usage of UPDATE and ORDER BY");
    let error = session
        .execute(
            "UPDATE people p JOIN teams t ON t.id = p.team_id SET p.name = 'x' LIMIT 1",
            &[],
        )
        .unwrap_err();
    assert!(
        matches!(&error, DbError::Rule(Rule::MultiTableUpdateClause("LIMIT"))),
        "{error:?}"
    );
    let diagnostic =
        trixdb_sql::mysql::diagnose(&error, &FaultContext::default(), &Default::default());
    assert_eq!(diagnostic.code, 1221);
    assert_eq!(diagnostic.text, "Incorrect usage of UPDATE and LIMIT");
    let error = session
        .execute(
            "DELETE p FROM people p JOIN teams t ON t.id = p.team_id ORDER BY p.id LIMIT 1",
            &[],
        )
        .unwrap_err();
    assert!(matches!(&error, DbError::Syntax(_)), "{error:?}");
    let diagnostic =
        trixdb_sql::mysql::diagnose(&error, &FaultContext::default(), &Default::default());
    assert_eq!(diagnostic.code, 1064);
    // Single-table ORDER BY/LIMIT remains supported.
    assert_eq!(
        exec(
            &mut session,
            "UPDATE people SET name = 'Limited' WHERE team_id = 1 ORDER BY id LIMIT 1",
        ),
        1
    );
    assert_eq!(
        rows(&mut session, "SELECT name FROM people WHERE id = 1"),
        vec![vec![Value::Varchar("Limited".into())]]
    );
}
