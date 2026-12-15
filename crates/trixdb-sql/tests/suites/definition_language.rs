//! G13/G14 source regression suite (unrun in the source pass).
//!
//! Covers persisted definition contexts, creation/invocation separation,
//! nested definition language switching, dependency invalidation, trigger
//! cache revisioning and frontend source/origin fidelity.

use trixdb_core::{Dialect, Value};
use trixdb_sql::{
    Engine, SessionConfig,
    prepared::Outcome,
};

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
    session.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
}

#[test]
fn oracle_trigger_context_persists_reopens_and_fires_from_mysql() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("db");
    {
        let engine = Engine::open(&dir).unwrap();
        let mut oracle = engine.session(SessionConfig::oracle());
        exec(&mut oracle, "CREATE TABLE tgt(id INTEGER PRIMARY KEY, v VARCHAR2(20))");
        exec(&mut oracle, "CREATE TABLE log_t(id INTEGER PRIMARY KEY, label VARCHAR2(20))");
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
fn trigger_cache_invalidates_when_definition_is_replaced() {
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    exec(&mut oracle, "CREATE TABLE ct(id INTEGER PRIMARY KEY, n INTEGER)");
    exec(&mut oracle, "CREATE TABLE clog(id INTEGER PRIMARY KEY, n INTEGER)");
    exec(
        &mut oracle,
        "CREATE OR REPLACE TRIGGER trg_rev AFTER INSERT ON ct FOR EACH ROW \
         BEGIN INSERT INTO clog VALUES (:NEW.id, 1); END;",
    );
    let mut mysql = engine.session(SessionConfig::mysql());
    exec(&mut mysql, "INSERT INTO ct VALUES (1, 0)");
    let result = rows(&mut mysql, "SELECT n FROM clog WHERE id = 1");
    assert_eq!(result, vec![vec![Value::Int64(1)]]);

    exec(
        &mut oracle,
        "CREATE OR REPLACE TRIGGER trg_rev AFTER INSERT ON ct FOR EACH ROW \
         BEGIN INSERT INTO clog VALUES (:NEW.id, 2); END;",
    );
    mysql.commit().unwrap();
    exec(&mut mysql, "INSERT INTO ct VALUES (2, 0)");
    let result = rows(&mut mysql, "SELECT n FROM clog WHERE id = 2");
    assert_eq!(result, vec![vec![Value::Int64(2)]]);
}

#[test]
fn view_dependency_invalidates_when_base_table_is_recreated() {
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    exec(&mut oracle, "CREATE TABLE base(id INTEGER PRIMARY KEY, v INTEGER)");
    exec(&mut oracle, "CREATE VIEW v_base AS SELECT id, v FROM base");
    exec(&mut oracle, "INSERT INTO base VALUES (1, 10)");
    assert_eq!(
        rows(&mut oracle, "SELECT v FROM v_base"),
        vec![vec![Value::Int64(10)]]
    );
    exec(&mut oracle, "DROP TABLE base");
    exec(&mut oracle, "CREATE TABLE base(id INTEGER PRIMARY KEY, v INTEGER)");
    exec(&mut oracle, "INSERT INTO base VALUES (1, 10)");
    let error = oracle
        .execute("SELECT v FROM v_base", &[])
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("v_base"),
        "recreated dependency must invalidate the view: {error}"
    );
}

#[test]
fn alter_added_default_keeps_its_own_creation_context() {
    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    exec(&mut mysql, "CREATE TABLE ad(id INTEGER PRIMARY KEY, v INTEGER)");
    let mut oracle = engine.session(SessionConfig::oracle());
    exec(&mut oracle, "ALTER TABLE ad ADD (w INTEGER DEFAULT NVL(NULL, 5))");
    let mut mysql = engine.session(SessionConfig::mysql());
    exec(&mut mysql, "INSERT INTO ad(id) VALUES (1)");
    let result = rows(&mut mysql, "SELECT w FROM ad WHERE id = 1");
    assert_eq!(result, vec![vec![Value::Int64(5)]]);
}

#[test]
fn parsed_statement_preserves_source_origin_and_lexical_bind_order() {
    let sql = "/* leading */ SELECT :2, :1, :2, 'caf\u{e9}', q'[O''Reilly]' FROM dual";
    let parsed = trixdb_sql::parser::parse_statement(sql, Dialect::Oracle).unwrap();
    let original = trixdb_sql::parser::parse_statement(
        "SELECT 1 FROM dual",
        Dialect::Oracle,
    )
    .unwrap()
    .original_sql;
    assert_eq!(&*original, "SELECT 1 FROM dual");
    // Leading comments are stripped from the immutable source consistently.
    assert!(!parsed.original_sql.starts_with("/*"));
    assert_eq!(parsed.origin.span(0).is_some(), true);
    assert_eq!(parsed.bind_layout.arity, 2);
    assert_eq!(parsed.bind_layout.occurrences.len(), 3);
    let slots: Vec<u32> = parsed
        .bind_layout
        .occurrences
        .iter()
        .map(|occurrence| occurrence.slot)
        .collect();
    assert_eq!(slots, vec![1, 0, 1]);
    for occurrence in &parsed.bind_layout.occurrences {
        assert!(occurrence.byte_end <= parsed.original_sql.len());
    }
}

#[test]
fn mysql_backticks_and_double_quotes_preserve_lexical_source() {
    let sql = "SELECT `Mixed`, \"Exact\", 'it\\'s' FROM t -- trailing";
    let parsed = trixdb_sql::parser::parse_statement(sql, Dialect::MySql).unwrap();
    assert_eq!(&*parsed.original_sql, sql);
    assert!(parsed.origin.span(0).is_some());
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    exec(&mut session, "CREATE TABLE t(MIXED INTEGER, Exact INTEGER)");
    exec(&mut session, "INSERT INTO t VALUES (1, 2)");
    assert_eq!(
        rows(&mut session, "SELECT `mixed`, \"Exact\" FROM t"),
        vec![vec![Value::Int64(1), Value::Int64(2)]]
    );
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
