//! FROM-clause derived tables: the subquery plans through the ordinary
//! planner and acts as a relation source, exactly like Oracle. Includes the
//! pagination idiom real ORM tooling generates.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb_core::Value;
use trixdb_sql::{Engine, SessionConfig, prepared::Outcome};

fn rows(session: &mut trixdb_sql::Session, sql: &str) -> Vec<Vec<Value>> {
    let Outcome::Rows(mut rows) = session
        .execute(sql, &[])
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .outcome
    else {
        panic!("expected rows for {sql}");
    };
    let mut out = Vec::new();
    while let Some(row) = rows.next_row().unwrap() {
        out.push(row.values);
    }
    out
}

fn fixture() -> (Engine, trixdb_sql::Session) {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE t(id INTEGER PRIMARY KEY, name VARCHAR2(30), grp INTEGER)",
            &[],
        )
        .unwrap();
    for (id, name, grp) in [
        (1, "ada", 10),
        (2, "grace", 10),
        (3, "hopper", 20),
        (4, "lovelace", 20),
    ] {
        session
            .execute(
                &format!("INSERT INTO t(id, name, grp) VALUES ({id}, '{name}', {grp})"),
                &[],
            )
            .unwrap();
    }
    session.commit().unwrap();
    (engine, session)
}

#[test]
fn simple_derived_table_scans() {
    let (_e, mut s) = fixture();
    let rows = rows(
        &mut s,
        "SELECT d.id, d.name FROM (SELECT id, name FROM t) d ORDER BY d.id",
    );
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0][0], Value::Int64(1));
    assert_eq!(rows[0][1], Value::Varchar("ada".into()));
}

#[test]
fn derived_table_with_filter_outside() {
    let (_e, mut s) = fixture();
    let rows = rows(
        &mut s,
        "SELECT d.name FROM (SELECT id, name, grp FROM t) d WHERE d.grp = 10 ORDER BY d.id",
    );
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0][0], Value::Varchar("ada".into()));
}

#[test]
fn derived_table_wildcard_expansion() {
    let (_e, mut s) = fixture();
    let rows = rows(&mut s, "SELECT d.* FROM (SELECT id FROM t WHERE id = 2) d");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0][0], Value::Int64(2));
}

#[test]
fn derived_table_in_join() {
    let (_e, mut s) = fixture();
    let rows = rows(
        &mut s,
        "SELECT a.name, b.total FROM t a JOIN (SELECT grp, COUNT(*) AS total FROM t GROUP BY grp) b \
         ON a.grp = b.grp WHERE a.id = 1",
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0][0], Value::Varchar("ada".into()));
    assert_eq!(rows[0][1], Value::Int64(2));
}

#[test]
fn exact_hibernate_pagination_idiom() {
    let (_e, mut s) = fixture();
    // verbatim shape Hibernate generates for Oracle pagination:
    let sql = "select * from ( select row_.*, rownum rownum_ from ( \
        select t.id, t.name from t t order by t.id \
        ) row_ where rownum <= 2 ) where rownum_ > 1";
    let rows = rows(&mut s, sql);
    assert_eq!(rows.len(), 1, "second row of the ordered set: {rows:?}");
    assert_eq!(rows[0][0], Value::Int64(2), "ordered page starts at id 2");
    assert_eq!(rows[0][1], Value::Varchar("grace".into()));
}

#[test]
fn aliasless_derived_table_is_oracle_legal() {
    // Oracle permits `SELECT * FROM (SELECT ...)` with no alias Ã¢â‚¬â€ columns
    // resolve unqualified. (SQL Server is the dialect that requires one.)
    let (_e, mut s) = fixture();
    let rows = rows(
        &mut s,
        "SELECT * FROM (SELECT id, name FROM t WHERE id = 3)",
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0][0], Value::Int64(3));
}


use trixdb_sql::EngineExt as _;
