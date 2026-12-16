//! Source fidelity of stored and re-executed text (G14.C).
//! Not executed during the source-only campaign.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb::{Database, Session, Value};

fn run(session: &mut Session, sql: &str) {
    session.execute(sql, &[]).unwrap();
}

fn text(session: &mut Session, sql: &str) -> String {
    let rows = session.query(sql, &[]).unwrap().into_rows().unwrap();
    match rows.first().map(|row| &row.values[0]) {
        Some(Value::Varchar(text)) => text.clone(),
        other => panic!("{sql}: {other:?}"),
    }
}

#[test]
fn dictionary_text_is_the_written_definition() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    run(
        &mut s,
        "CREATE TABLE t (a NUMBER DEFAULT 1  +  2, b NUMBER, CONSTRAINT b_pos CHECK (b>0   /* kept */))",
    );
    run(&mut s, "CREATE VIEW v AS select  a,b  from t");
    assert_eq!(
        text(
            &mut s,
            "SELECT data_default FROM user_tab_columns WHERE table_name = 'T' AND column_name = 'A'"
        ),
        "1  +  2"
    );
    assert_eq!(
        text(
            &mut s,
            "SELECT search_condition FROM user_constraints WHERE constraint_name = 'B_POS'"
        ),
        "b>0"
    );
    assert_eq!(
        text(&mut s, "SELECT text FROM user_views WHERE view_name = 'V'"),
        "select  a,b  from t"
    );
    run(&mut s, "INSERT INTO t (b) VALUES (1)");
    assert_eq!(text(&mut s, "SELECT TO_CHAR(a) FROM v"), "3");
}

/// Variable references are replaced in the written statement, so clauses and
/// literals reach execution as written.
#[test]
fn procedural_sql_runs_the_written_statement() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    run(
        &mut s,
        "CREATE TABLE t (id NUMBER PRIMARY KEY, note VARCHAR2(40))",
    );
    run(
        &mut s,
        "DECLARE n NUMBER := 7; BEGIN INSERT INTO t (id, note) VALUES (n, q'[it's n]'); END;",
    );
    run(
        &mut s,
        "DECLARE CURSOR c IS SELECT * FROM t -- all rows\n FOR UPDATE; r t%ROWTYPE; \
         BEGIN OPEN c; FETCH c INTO r; UPDATE t SET note = note || '!' WHERE CURRENT OF c; CLOSE c; END;",
    );
    assert_eq!(text(&mut s, "SELECT note FROM t WHERE id = 7"), "it's n!");
}

#[test]
fn reserved_markers_and_parser_positions_name_the_client_text() {
    let db = Database::in_memory().unwrap();
    let mut s = db.session().unwrap();
    let reserved = s
        .execute("SELECT 1 AS \"TRIXDB$SIBLINGS\" FROM DUAL", &[])
        .map(|_| ());
    assert!(reserved.unwrap_err().to_string().contains("reserved"));
    let error = s
        .execute("SELECT _rowid FROM DUAL\nWHERE )", &[])
        .map(|_| ())
        .unwrap_err()
        .to_string();
    assert!(error.contains("Line: 2, Column: 7"), "{error}");
}



