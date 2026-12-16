//! G13/G14 source regression suite (unrun in the source pass).
//!
//! Covers persisted definition contexts, nested definition language
//! switching, recompilation after dependency and definition changes, session
//! settings of stored defaults and frontend source fidelity.

use trixdb_core::{Dialect, Value};
use trixdb_sql::{Engine, SessionConfig, prepared::Outcome};

fn rows(session: &mut trixdb_sql::Session, sql: &str) -> Vec<Vec<Value>> {
    let Outcome::Rows(mut cursor) = session.execute(sql, &[]).unwrap().outcome else {
        panic!("expected rows for {sql}");
    };
    let mut out = Vec::new();
    while let Some(row) = cursor.next_row().unwrap() {
        out.push(row.values);
    }
    out
}

fn exec(session: &mut trixdb_sql::Session, sql: &str) {
    session
        .execute(sql, &[])
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

#[test]
fn oracle_trigger_context_persists_reopens_and_fires_from_mysql() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("db");
    {
        let engine = Engine::open(&dir).unwrap();
        let mut oracle = engine.session(SessionConfig::oracle());
        exec(
            &mut oracle,
            "CREATE TABLE tgt(id INTEGER PRIMARY KEY, v VARCHAR2(20))",
        );
        exec(
            &mut oracle,
            "CREATE TABLE log_t(id INTEGER PRIMARY KEY, label VARCHAR2(20))",
        );
        exec(
            &mut oracle,
            "CREATE OR REPLACE TRIGGER trg_ctx AFTER INSERT ON tgt FOR EACH ROW \
             BEGIN INSERT INTO log_t VALUES (:NEW.id, NVL(:NEW.v, 'from-trigger')); END;",
        );
        oracle.commit().unwrap();
    }
    {
        let engine = Engine::open(&dir).unwrap();
        let mut mysql = engine.session(SessionConfig::mysql());
        exec(&mut mysql, "INSERT INTO tgt VALUES (1, NULL)");
        mysql.commit().unwrap();
        let result = rows(&mut mysql, "SELECT id, label FROM log_t");
        assert_eq!(
            result,
            vec![vec![Value::Int64(1), Value::Varchar("from-trigger".into())]]
        );
    }
}

#[test]
fn a_replaced_or_recreated_trigger_never_runs_its_old_text() {
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    exec(
        &mut oracle,
        "CREATE TABLE ct(id INTEGER PRIMARY KEY, n INTEGER)",
    );
    exec(
        &mut oracle,
        "CREATE TABLE clog(id INTEGER PRIMARY KEY, n INTEGER)",
    );
    let trigger = |verb: &str, n: i64| {
        format!(
            "{verb} TRIGGER trg_rev AFTER INSERT ON ct FOR EACH ROW \
             BEGIN INSERT INTO clog VALUES (:NEW.id, {n}); END;"
        )
    };
    let mut mysql = engine.session(SessionConfig::mysql());
    for (id, statements) in [
        (1, vec![trigger("CREATE", 1)]),
        (2, vec![trigger("CREATE OR REPLACE", 2)]),
        (
            3,
            vec!["DROP TRIGGER trg_rev".to_string(), trigger("CREATE", 3)],
        ),
    ] {
        for sql in &statements {
            exec(&mut oracle, sql);
        }
        exec(&mut mysql, &format!("INSERT INTO ct VALUES ({id}, 0)"));
        mysql.commit().unwrap();
        assert_eq!(
            rows(&mut mysql, &format!("SELECT n FROM clog WHERE id = {id}")),
            vec![vec![Value::Int64(id)]]
        );
    }
}

#[test]
fn a_view_recompiles_against_a_recreated_table_and_reports_an_incompatible_one() {
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    exec(
        &mut oracle,
        "CREATE TABLE base(id INTEGER PRIMARY KEY, v INTEGER)",
    );
    exec(&mut oracle, "CREATE VIEW v_base AS SELECT id, v FROM base");
    exec(&mut oracle, "DROP TABLE base");
    exec(
        &mut oracle,
        "CREATE TABLE base(id INTEGER PRIMARY KEY, v INTEGER)",
    );
    exec(&mut oracle, "INSERT INTO base VALUES (1, 10)");
    assert_eq!(
        rows(&mut oracle, "SELECT v FROM v_base"),
        vec![vec![Value::Int64(10)]]
    );
    exec(&mut oracle, "DROP TABLE base");
    exec(&mut oracle, "CREATE TABLE base(id INTEGER PRIMARY KEY)");
    let error = oracle
        .execute("SELECT v FROM v_base", &[])
        .unwrap_err()
        .to_string();
    assert!(error.contains("V_BASE"), "{error}");
}

#[test]
fn alter_added_default_keeps_its_own_creation_language() {
    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    exec(
        &mut mysql,
        "CREATE TABLE ad(id INTEGER PRIMARY KEY, v INTEGER)",
    );
    let mut oracle = engine.session(SessionConfig::oracle());
    exec(
        &mut oracle,
        "ALTER TABLE ad ADD (w INTEGER DEFAULT NVL(NULL, 5))",
    );
    let mut mysql = engine.session(SessionConfig::mysql());
    exec(&mut mysql, "INSERT INTO ad(id) VALUES (1)");
    let result = rows(&mut mysql, "SELECT w FROM ad WHERE id = 1");
    assert_eq!(result, vec![vec![Value::Int64(5)]]);
}

#[test]
fn a_default_uses_the_inserting_sessions_date_format() {
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    exec(
        &mut oracle,
        "CREATE TABLE df(id INTEGER PRIMARY KEY, d DATE DEFAULT TO_DATE('04|03|2026'))",
    );
    exec(
        &mut oracle,
        "ALTER SESSION SET NLS_DATE_FORMAT = 'DD|MM|YYYY'",
    );
    exec(&mut oracle, "INSERT INTO df(id) VALUES (1)");
    assert_eq!(
        rows(&mut oracle, "SELECT EXTRACT(MONTH FROM d) FROM df").len(),
        1
    );
}

#[test]
fn trigger_output_and_failures_reach_the_firing_session() {
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    exec(&mut oracle, "CREATE TABLE ot(id INTEGER PRIMARY KEY)");
    exec(
        &mut oracle,
        "CREATE OR REPLACE TRIGGER trg_out AFTER INSERT ON ot FOR EACH ROW \
         BEGIN DBMS_OUTPUT.PUT_LINE('row ' || :NEW.id); \
         IF :NEW.id > 1 THEN RAISE_APPLICATION_ERROR(-20001, 'too big'); END IF; END;",
    );
    exec(&mut oracle, "INSERT INTO ot VALUES (1)");
    exec(&mut oracle, "CREATE TABLE seen(line VARCHAR2(40))");
    exec(
        &mut oracle,
        "DECLARE l VARCHAR2(40); st INTEGER; \
         BEGIN DBMS_OUTPUT.GET_LINE(l, st); INSERT INTO seen VALUES (l); END;",
    );
    assert_eq!(
        rows(&mut oracle, "SELECT line FROM seen"),
        vec![vec![Value::Varchar("row 1".into())]]
    );
    let error = oracle
        .execute("INSERT INTO ot VALUES (2)", &[])
        .unwrap_err()
        .to_string();
    assert!(error.contains("too big"), "{error}");
    assert!(error.contains("in definition"), "{error}");
    assert_eq!(
        rows(&mut oracle, "SELECT id FROM ot"),
        vec![vec![Value::Int64(1)]]
    );
}

#[test]
fn recursion_through_sql_is_bounded() {
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    exec(
        &mut oracle,
        "CREATE OR REPLACE FUNCTION again(n NUMBER) RETURN NUMBER IS r NUMBER; \
         BEGIN SELECT again(n + 1) INTO r FROM dual; RETURN r; END;",
    );
    let Outcome::Rows(mut cursor) = oracle
        .execute("SELECT again(1) FROM dual", &[])
        .unwrap()
        .outcome
    else {
        panic!("expected rows");
    };
    assert!(cursor.next_row().is_err(), "recursive SQL must be bounded");
}

#[test]
fn parsed_statement_preserves_source_and_lexical_bind_order() {
    let sql = "/* leading */ SELECT :2, :1, :2, 'caf\u{e9}', q'[O''Reilly]' FROM dual";
    let parsed = trixdb_sql::parser::parse_statement(sql, Dialect::Oracle).unwrap();
    // Leading comments are stripped; the rest is the text as sent.
    assert_eq!(&*parsed.original_sql, &sql["/* leading */ ".len()..]);
    assert_eq!(parsed.bind_layout.arity, 2);
    assert_eq!(parsed.bind_layout.occurrences.len(), 3);
    let slots: Vec<u32> = parsed
        .bind_layout
        .occurrences
        .iter()
        .map(|occurrence| occurrence.slot)
        .collect();
    assert_eq!(slots, vec![1, 0, 1]);
}

#[test]
fn mysql_backticks_and_double_quotes_preserve_lexical_source() {
    let sql = "SELECT `Mixed`, 'it\\'s' FROM t -- trailing";
    let parsed = trixdb_sql::parser::parse_statement(sql, Dialect::MySql).unwrap();
    assert_eq!(&*parsed.original_sql, sql);
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    exec(&mut session, "CREATE TABLE t(MIXED INTEGER)");
    exec(&mut session, "INSERT INTO t VALUES (1)");
    assert_eq!(
        rows(&mut session, "SELECT `mixed` FROM t"),
        vec![vec![Value::Int64(1)]]
    );
    exec(&mut session, "SET @a = (SELECT `Mixed` + 1 FROM t)");
    assert_eq!(rows(&mut session, "SELECT @a"), vec![vec![Value::Int64(2)]]);
}

#[test]
fn wrong_dialect_function_is_rejected_by_frontend_binding() {
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    let error = oracle
        .execute("SELECT IFNULL(NULL, 1) FROM dual", &[])
        .unwrap_err()
        .to_string();
    assert!(error.contains("unsupported scalar function"), "{error}");
    let mut mysql = engine.session(SessionConfig::mysql());
    let error = mysql
        .execute("SELECT NVL(NULL, 1)", &[])
        .unwrap_err()
        .to_string();
    assert!(error.contains("unsupported scalar function"), "{error}");
}

/// A check or generated column may not call a function whose result can change
/// for the same row, in either frontend's spelling.
#[test]
fn stored_expressions_refuse_the_frontends_nondeterministic_builtins() {
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    for sql in [
        "CREATE TABLE c1 (id RAW(16), CHECK (id <> SYS_GUID()))",
        "CREATE TABLE c2 (d DATE, CHECK (d < SYSDATE))",
        "CREATE TABLE c3 (id NUMBER, g RAW(16) GENERATED ALWAYS AS (SYS_GUID()) VIRTUAL)",
    ] {
        assert!(oracle.execute(sql, &[]).is_err(), "{sql}");
    }
    exec(
        &mut oracle,
        "CREATE TABLE c4 (v VARCHAR2(10), CHECK (v = UPPER(v)))",
    );
    let mut mysql = engine.session(SessionConfig::mysql());
    assert!(
        mysql
            .execute(
                "CREATE TABLE c5 (id VARCHAR(36), CHECK (id <> UUID()))",
                &[]
            )
            .is_err()
    );
}


use trixdb_sql::EngineExt as _;
