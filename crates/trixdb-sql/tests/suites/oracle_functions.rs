//! Oracle functions and hierarchical features.

use trixdb_core::Value;
use trixdb_sql::prepared::Outcome;
use trixdb_sql::{Engine, Session, SessionConfig};

fn rows(session: &mut Session, sql: &str) -> Vec<String> {
    let Outcome::Rows(cursor) = session
        .execute(sql, &[])
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .outcome
    else {
        panic!("expected rows for `{sql}`");
    };
    cursor
        .into_rows()
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .into_iter()
        .map(|row| {
            row.values
                .iter()
                .map(|value| match value {
                    Value::Null => "-".to_string(),
                    other => trixdb_sql::values::value_to_display_string(other),
                })
                .collect::<Vec<_>>()
                .join("|")
        })
        .collect()
}

fn session() -> (Engine, Session) {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    for sql in [
        "CREATE TABLE emp (id NUMBER PRIMARY KEY, name VARCHAR2(20), mgr NUMBER)",
        "INSERT INTO emp VALUES (1, 'King', NULL)",
        "INSERT INTO emp VALUES (2, 'Jones', 1)",
        "INSERT INTO emp VALUES (3, 'Scott', 2)",
        "INSERT INTO emp VALUES (4, 'Blake', 1)",
    ] {
        session.execute(sql, &[]).unwrap();
    }
    (engine, session)
}

#[test]
fn hierarchy_paths_roots_leaves_and_sibling_order() {
    let (_engine, mut s) = session();
    let tree = "FROM emp START WITH mgr IS NULL CONNECT BY PRIOR id = mgr";
    assert_eq!(
        rows(
            &mut s,
            &format!(
                "SELECT name, SYS_CONNECT_BY_PATH(name, '/'), CONNECT_BY_ROOT id, \
                 CONNECT_BY_ISLEAF, LEVEL {tree} ORDER SIBLINGS BY name"
            )
        ),
        [
            "King|/King|1|0|1",
            "Blake|/King/Blake|1|1|2",
            "Jones|/King/Jones|1|0|2",
            "Scott|/King/Jones/Scott|1|1|3"
        ]
    );
    // The pseudocolumns are not part of `*`.
    assert_eq!(
        rows(&mut s, &format!("SELECT * {tree} ORDER BY id"))[0],
        "1|King|-"
    );
}

#[test]
fn ordered_set_aggregates() {
    let (_engine, mut s) = session();
    assert_eq!(
        rows(
            &mut s,
            "SELECT LISTAGG(name, ', ') WITHIN GROUP (ORDER BY name DESC), MEDIAN(id), \
             PERCENTILE_CONT(0.5) WITHIN GROUP (ORDER BY id), \
             PERCENTILE_DISC(0.5) WITHIN GROUP (ORDER BY id) FROM emp"
        ),
        ["Scott, King, Jones, Blake|2.5|2.5|2"]
    );
    assert_eq!(
        rows(
            &mut s,
            "SELECT mgr, LISTAGG(name) WITHIN GROUP (ORDER BY id) OVER (PARTITION BY mgr) \
             FROM emp WHERE mgr = 1 ORDER BY id"
        ),
        ["1|JonesBlake", "1|JonesBlake"]
    );
}

#[test]
fn intervals_lobs_quotes_and_zones() {
    let (_engine, mut s) = session();
    assert_eq!(
        rows(
            &mut s,
            "SELECT TO_CHAR(TIMESTAMP '2024-01-01 00:00:00' + NUMTODSINTERVAL(36, 'HOUR'), \
             'YYYY-MM-DD HH24:MI'), DBMS_LOB.GETLENGTH(TO_CLOB('hello')), \
             DBMS_LOB.SUBSTR(TO_CLOB('abcdefgh'), 3, 2), DBMS_LOB.INSTR('abcabc', 'c', 4), \
             q'[O'Reilly]', TO_CHAR(TIMESTAMP '2024-06-01 12:00:00 +05:30', 'TZH:TZM') FROM dual"
        ),
        ["2024-01-02 12:00|5|bcd|6|O'Reilly|+05:30"]
    );
}
