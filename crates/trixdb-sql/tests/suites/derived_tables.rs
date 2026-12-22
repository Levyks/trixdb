//! FROM-clause derived tables: the subquery plans through the ordinary
//! planner and acts as a relation source, exactly like Oracle. Includes the
//! pagination idiom real ORM tooling generates.

#[allow(unused_imports)]
use trixdb_core::Value;
use trixdb_sql::{Engine, Outcome, SessionConfig};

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

#[test]
fn quoted_derived_names_survive_pagination_and_joins() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    for sql in [
        r#"CREATE TABLE "orders" ("Id" NUMBER PRIMARY KEY)"#,
        r#"CREATE TABLE "lines" ("OrderId" NUMBER, "Value" NUMBER)"#,
        r#"INSERT INTO "orders" VALUES (1)"#,
        r#"INSERT INTO "orders" VALUES (2)"#,
        r#"INSERT INTO "orders" VALUES (3)"#,
        r#"INSERT INTO "lines" VALUES (2, 42)"#,
    ] {
        session.execute(sql, &[]).unwrap();
    }
    session.commit().unwrap();
    let sql = r#"SELECT "o0"."Id", "l"."Value"
        FROM (SELECT "o"."Id" FROM "orders" "o" ORDER BY "o"."Id"
              OFFSET 0 ROWS FETCH NEXT 2 ROWS ONLY) "o0"
        LEFT JOIN "lines" "l" ON "o0"."Id" = "l"."OrderId"
        ORDER BY "o0"."Id""#;
    assert_eq!(
        rows(&mut session, sql),
        vec![
            vec![Value::Int64(1), Value::Null],
            vec![Value::Int64(2), Value::Int64(42)],
        ]
    );
    assert!(
        session
            .execute(
                r#"SELECT "o0"."ID" FROM (SELECT "Id" FROM "orders") "o0""#,
                &[]
            )
            .is_err()
    );
    assert!(
        session
            .execute(
                r#"SELECT "o0".id FROM (SELECT "Id" FROM "orders") "o0""#,
                &[]
            )
            .is_err()
    );
}

#[test]
fn derived_and_cte_aliases_keep_their_lookup_names() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    assert_eq!(
        rows(
            &mut session,
            r#"SELECT "d"."Mixed" FROM (SELECT 7 AS "Mixed" FROM DUAL) "d""#
        ),
        vec![vec![Value::Int64(7)]]
    );
    assert_eq!(
        rows(
            &mut session,
            r#"SELECT d.mixed FROM (SELECT 8 AS mixed FROM DUAL) d"#
        ),
        vec![vec![Value::Int64(8)]]
    );
    assert_eq!(
        rows(
            &mut session,
            r#"WITH "c" ("Mixed") AS (SELECT 9 FROM DUAL)
            SELECT "c"."Mixed" FROM "c""#
        ),
        vec![vec![Value::Int64(9)]]
    );
    assert_eq!(
        rows(
            &mut session,
            r#"SELECT "d"."Mixed" FROM (SELECT 10 FROM DUAL) "d" ("Mixed")"#
        ),
        vec![vec![Value::Int64(10)]]
    );
    let mut mysql = engine.session(SessionConfig::mysql());
    mysql
        .execute("CREATE TABLE mixedCase (someColumn INTEGER)", &[])
        .unwrap();
    mysql
        .execute("INSERT INTO mixedCase VALUES (11)", &[])
        .unwrap();
    assert_eq!(
        rows(
            &mut mysql,
            "SELECT d.someColumn FROM (SELECT * FROM mixedCase) d"
        ),
        vec![vec![Value::Int64(11)]]
    );
}
