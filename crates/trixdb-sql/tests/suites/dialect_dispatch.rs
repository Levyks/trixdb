//! D3.2 dialect dispatch: Oracle preprocessing never shapes MySQL statements,
//! ROWNUM is Oracle-only, WHERE applies exactly once in both modes, and the
//! Oracle dictionary does not resolve in MySQL sessions.

#[allow(unused_imports)]
use trixdb_core::Value;
use trixdb_sql::{Engine, Outcome, SessionConfig};

fn rows(session: &mut trixdb_sql::Session, sql: &str) -> Vec<Vec<Value>> {
    let Outcome::Rows(mut rows) = session.execute(sql, &[]).unwrap().outcome else {
        panic!("expected rows for {sql}");
    };
    let mut out = Vec::new();
    while let Some(row) = rows.next_row().unwrap() {
        out.push(row.values);
    }
    out
}

fn fixture(engine: &Engine, config: SessionConfig) -> trixdb_sql::Session {
    let mut session = engine.session(config);
    session
        .execute("CREATE TABLE items(id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .unwrap();
    session
        .execute("INSERT INTO items VALUES (1, 10)", &[])
        .unwrap();
    session
        .execute("INSERT INTO items VALUES (2, 20)", &[])
        .unwrap();
    session.commit().unwrap();
    session
}

#[test]
fn no_from_where_false_returns_no_rows_in_both_modes() {
    let engine = Engine::in_memory().unwrap();
    for config in [SessionConfig::oracle(), SessionConfig::mysql()] {
        let mut session = engine.session(config);
        let result = rows(&mut session, "SELECT 7 WHERE 1=0");
        assert!(
            result.is_empty(),
            "WHERE 1=0 must filter the single constant row"
        );
        let positive = rows(&mut session, "SELECT 7 WHERE 1=1");
        assert_eq!(positive, vec![vec![Value::Int64(7)]]);
    }
}

#[test]
fn where_filters_exactly_once_in_both_modes() {
    let engine = Engine::in_memory().unwrap();
    fixture(&engine, SessionConfig::oracle());
    // Both dialects query the same shared objects under the one policy.
    let mut oracle = engine.session(SessionConfig::oracle());
    let result = rows(&mut oracle, "SELECT id FROM items WHERE id=2");
    assert_eq!(result, vec![vec![Value::Int64(2)]]);
    let mut mysql = engine.session(SessionConfig::mysql());
    let result = rows(&mut mysql, "SELECT id FROM items WHERE id=2");
    assert_eq!(result, vec![vec![Value::Int64(2)]]);
}

#[test]
fn rownum_is_oracle_only() {
    let engine = Engine::in_memory().unwrap();
    {
        fixture(&engine, SessionConfig::oracle());
        let mut oracle = engine.session(SessionConfig::oracle());
        let result = rows(&mut oracle, "SELECT ROWNUM, id FROM items ORDER BY id");
        assert_eq!(
            result,
            vec![
                vec![Value::Int64(1), Value::Int64(1)],
                vec![Value::Int64(2), Value::Int64(2)]
            ],
            "Oracle numbers rows"
        );
    }
    let mut mysql = engine.session(SessionConfig::mysql());
    let result = mysql.execute("SELECT ROWNUM FROM items", &[]);
    assert!(result.is_err(), "ROWNUM must not resolve in MySQL mode");
}

#[test]
fn oracle_dictionary_hidden_from_mysql() {
    let engine = Engine::in_memory().unwrap();
    {
        fixture(&engine, SessionConfig::oracle());
        let mut oracle = engine.session(SessionConfig::oracle());
        // Oracle dictionary resolves in Oracle sessions.
        let result = oracle.execute("SELECT COUNT(*) FROM USER_TABLES", &[]);
        assert!(result.is_ok(), "USER_TABLES resolves in Oracle mode");
    }
    let mut mysql = engine.session(SessionConfig::mysql());
    let result = mysql.execute("SELECT COUNT(*) FROM USER_TABLES", &[]);
    assert!(
        result.is_err(),
        "Oracle dictionary must not resolve in MySQL mode"
    );
}

#[test]
fn oracle_sequence_syntax_rejected_in_mysql() {
    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    let create = mysql.execute("CREATE SEQUENCE s START WITH 1", &[]);
    assert!(create.is_err(), "CREATE SEQUENCE is Oracle-only");
}

#[test]
fn oracle_partition_syntax_not_preprocessed_in_mysql() {
    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    // Oracle interval partition syntax must not silently parse through the
    // Oracle extraction path in a MySQL session.
    let result = mysql
        .execute(
            "CREATE TABLE ip(id INTEGER, ts TIMESTAMP) PARTITION BY RANGE (ts) INTERVAL (numtodsinterval(1,'DAY')) (PARTITION p0 VALUES LESS THAN (TIMESTAMP '2024-01-01 00:00:00'))",
            &[],
        );
    assert!(
        result.is_err(),
        "Oracle partition DDL must fail in MySQL mode"
    );
}

#[test]
fn unsupported_fixed_partition_syntax_fails_instead_of_being_ignored() {
    let engine = Engine::in_memory().unwrap();
    let mut mysql = engine.session(SessionConfig::mysql());
    for sql in [
        "CREATE TABLE fp_range (id INT) PARTITION BY RANGE (id) (PARTITION p0 VALUES LESS THAN (10))",
        "CREATE TABLE fp_list (id INT) PARTITION BY LIST COLUMNS (id) (PARTITION p0 VALUES IN (1))",
        "CREATE TABLE fp_hash (id INT) PARTITION BY HASH(id) PARTITIONS 2",
        "CREATE TABLE fp_key (id INT PRIMARY KEY) PARTITION BY KEY() PARTITIONS 2",
    ] {
        let result = mysql.execute(sql, &[]);
        assert!(
            result.is_err(),
            "unsupported fixed partition DDL must not be silently ignored: {sql}"
        );
    }

    let mut oracle = engine.session(SessionConfig::oracle());
    let result = oracle.execute(
        "CREATE TABLE fp_oracle_range (id NUMBER) PARTITION BY RANGE (id) (PARTITION p0 VALUES LESS THAN (10))",
        &[],
    );
    assert!(
        result.is_err(),
        "static Oracle RANGE input must fail honestly while extraction is unsupported"
    );
}

use trixdb_sql::EngineExt as _;
