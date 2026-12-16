//! Oracle functions and hierarchical features.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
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
                    other => trixdb_ir::value::value_to_display_string(other),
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

#[test]
fn recursive_with_walks_a_hierarchy_and_reports_cycles() {
    let (_engine, mut s) = session();
    assert_eq!(
        rows(
            &mut s,
            "WITH walk (id, depth) AS (SELECT id, 1 FROM emp WHERE mgr IS NULL UNION ALL \
             SELECT c.id, w.depth + 1 FROM emp c JOIN walk w ON c.mgr = w.id) \
             SELECT id, depth FROM walk ORDER BY id"
        ),
        ["1|1", "2|2", "3|3", "4|2"]
    );
    assert_eq!(
        rows(
            &mut s,
            "WITH nums (n) AS (SELECT 1 FROM dual UNION ALL SELECT n + 1 FROM nums WHERE n < 3) \
             SELECT n FROM nums ORDER BY n"
        ),
        ["1", "2", "3"]
    );
    let error = s
        .execute(
            "WITH f (n) AS (SELECT 1 FROM dual UNION ALL SELECT n FROM f) SELECT n FROM f",
            &[],
        )
        .and_then(|result| match result.outcome {
            Outcome::Rows(cursor) => cursor.into_rows().map(drop),
            _ => Ok(()),
        })
        .unwrap_err();
    assert!(
        matches!(
            error,
            trixdb_core::DbError::Rule(trixdb_core::Rule::RecursiveCycle)
        ),
        "{error}"
    );
}

#[test]
fn fetch_first_with_ties_and_percent() {
    let (_engine, mut s) = session();
    let depth = "SELECT NVL(mgr, 0) m FROM emp ORDER BY m DESC";
    assert_eq!(
        rows(
            &mut s,
            &format!("{depth} OFFSET 1 ROWS FETCH NEXT 1 ROWS WITH TIES")
        ),
        ["1", "1"]
    );
    assert_eq!(
        rows(&mut s, &format!("{depth} FETCH FIRST 25 PERCENT ROWS ONLY")),
        ["2"]
    );
}

#[test]
fn pivot_and_unpivot() {
    let (_engine, mut s) = session();
    assert_eq!(
        rows(
            &mut s,
            "SELECT * FROM (SELECT mgr, id FROM emp WHERE mgr IS NOT NULL) \
             PIVOT (SUM(id) AS s, COUNT(*) AS n FOR mgr IN (1 AS a, 2))"
        ),
        ["6|2|3|1"]
    );
    s.execute(
        "CREATE TABLE wide (who VARCHAR2(5), m NUMBER, s NUMBER)",
        &[],
    )
    .unwrap();
    s.execute("INSERT INTO wide VALUES ('Zoe', NULL, 42)", &[])
        .unwrap();
    let unpivot = "FROM wide UNPIVOT %N (score FOR subject IN (m AS 'MATH', s))";
    assert_eq!(
        rows(&mut s, &format!("SELECT * {}", unpivot.replace("%N", ""))),
        ["Zoe|S|42"]
    );
    assert_eq!(
        rows(
            &mut s,
            &format!(
                "SELECT subject, score {} ORDER BY subject",
                unpivot.replace("%N", "INCLUDE NULLS")
            )
        ),
        ["MATH|-", "S|42"]
    );
}

#[test]
fn mysql_date_uuid_and_group_concat_functions() {
    let (engine, mut oracle) = session();
    let mut s = engine.session(SessionConfig::mysql());
    assert_eq!(
        rows(
            &mut s,
            "SELECT DATE_FORMAT(DATE_ADD('2024-01-31', INTERVAL 1 MONTH), '%Y-%m-%d'), \
             DATE_FORMAT(DATE_SUB('2024-03-01 01:00:00', INTERVAL 2 HOUR), '%d/%m %H:%i'), \
             DATEDIFF('2024-02-01 00:00:00', '2024-01-01 23:59:59'), \
             TIMESTAMPDIFF(MONTH, '2024-01-31', '2024-02-29'), \
             TIMESTAMPDIFF(DAY, '2024-02-01', '2024-01-01'), \
             UNIX_TIMESTAMP('1970-01-02'), \
             DATE_FORMAT(STR_TO_DATE('02/01/2024', '%d/%m/%Y'), '%Y%m%d'), \
             STR_TO_DATE('nope', '%Y'), \
             BIN_TO_UUID(UUID_TO_BIN('6ccd780c-baba-1026-9564-5b8c656024db', 1), 1)"
        ),
        ["2024-02-29|29/02 23:00|31|0|-31|86400|20240102|-|6ccd780c-baba-1026-9564-5b8c656024db"]
    );
    assert_eq!(rows(&mut s, "SELECT LENGTH(UUID())"), ["36"]);
    oracle
        .execute("CREATE TABLE words (w VARCHAR2(5))", &[])
        .unwrap();
    s.execute("CREATE TABLE w (v VARCHAR(5))", &[]).unwrap();
    s.execute("INSERT INTO w VALUES ('a'), ('c'), ('b')", &[])
        .unwrap();
    assert_eq!(
        rows(
            &mut s,
            "SELECT GROUP_CONCAT(v ORDER BY v DESC SEPARATOR ';'), GROUP_CONCAT(v) FROM w"
        ),
        ["c;b;a|a,c,b"]
    );
    let guids = rows(&mut oracle, "SELECT RAWTOHEX(SYS_GUID()) FROM emp");
    assert!(
        guids.iter().all(|g| g.len() == 32) && guids[0] != guids[1],
        "{guids:?}"
    );
}


use trixdb_sql::EngineExt as _;
