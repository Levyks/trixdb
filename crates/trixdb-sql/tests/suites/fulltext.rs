//! MySQL FULLTEXT indexes and MATCH ... AGAINST modes against InnoDB
//! behaviour: DDL, dictionary metadata, natural language, boolean operators,
//! query expansion, phrases, prefix wildcards, stopwords and relevance.

use trixdb_core::{DbError, Value};
use trixdb_sql::{Engine, EngineExt as _, Outcome, Session, SessionConfig};

fn mysql() -> Session {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::mysql());
    for sql in ["CREATE DATABASE corpus", "USE corpus"] {
        session
            .execute(sql, &[])
            .unwrap_or_else(|error| panic!("{sql}: {error:?}"));
    }
    session
}

fn run(session: &mut Session, sql: &str) {
    session
        .execute(sql, &[])
        .unwrap_or_else(|error| panic!("{sql}: {error:?}"));
}

fn rows(session: &mut Session, sql: &str) -> Vec<Vec<Value>> {
    let Outcome::Rows(cursor) = session
        .execute(sql, &[])
        .unwrap_or_else(|error| panic!("{sql}: {error:?}"))
        .outcome
    else {
        panic!("expected rows for {sql}");
    };
    cursor
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|row| row.values)
        .collect()
}

fn ids(session: &mut Session, sql: &str) -> Vec<i64> {
    rows(session, sql)
        .into_iter()
        .map(|row| match &row[0] {
            Value::Int64(id) => *id,
            other => panic!("expected id, got {other:?}"),
        })
        .collect()
}

fn fail_code(session: &mut Session, sql: &str) -> u16 {
    match session.execute(sql, &[]) {
        Ok(_) => panic!("{sql} succeeded"),
        Err(error) => trixdb_sql::mysql::code(&error),
    }
}

#[test]
fn fulltext_natural_language_boolean_and_phrase() {
    let mut s = mysql();
    run(
        &mut s,
        "CREATE TABLE ft_a (id INT PRIMARY KEY, body TEXT, FULLTEXT KEY ft_body (body))",
    );
    run(
        &mut s,
        "INSERT INTO ft_a VALUES (1, 'mysql database engine'), (2, 'oracle database'), (3, 'unrelated text')",
    );
    assert_eq!(
        ids(
            &mut s,
            "SELECT id FROM ft_a WHERE MATCH(body) AGAINST ('database' IN NATURAL LANGUAGE MODE) ORDER BY id"
        ),
        vec![1, 2]
    );
    run(
        &mut s,
        "CREATE TABLE ft_b (id INT PRIMARY KEY, body TEXT, FULLTEXT KEY ft_body (body))",
    );
    run(
        &mut s,
        "INSERT INTO ft_b VALUES (1, 'mysql database'), (2, 'oracle database'), (3, 'mysql only')",
    );
    assert_eq!(
        ids(
            &mut s,
            "SELECT id FROM ft_b WHERE MATCH(body) AGAINST ('+mysql -oracle' IN BOOLEAN MODE) ORDER BY id"
        ),
        vec![1, 3]
    );
    run(
        &mut s,
        "CREATE TABLE ft_e (id INT PRIMARY KEY, body TEXT, FULLTEXT KEY ft_body (body))",
    );
    run(
        &mut s,
        "INSERT INTO ft_e VALUES (1, 'mysql database engine'), (2, 'database mysql engine')",
    );
    assert_eq!(
        ids(
            &mut s,
            "SELECT id FROM ft_e WHERE MATCH(body) AGAINST ('\"mysql database\"' IN BOOLEAN MODE) ORDER BY id"
        ),
        vec![1]
    );
}

#[test]
fn fulltext_prefix_stopwords_expansion_and_relevance() {
    let mut s = mysql();
    run(
        &mut s,
        "CREATE TABLE ft_f (id INT PRIMARY KEY, body TEXT, FULLTEXT KEY ft_body (body))",
    );
    run(
        &mut s,
        "INSERT INTO ft_f VALUES (1, 'database'), (2, 'datastore')",
    );
    assert_eq!(
        ids(
            &mut s,
            "SELECT id FROM ft_f WHERE MATCH(body) AGAINST ('data*' IN BOOLEAN MODE) ORDER BY id"
        ),
        vec![1, 2]
    );
    run(
        &mut s,
        "CREATE TABLE ft_g (id INT PRIMARY KEY, body TEXT, FULLTEXT KEY ft_body (body))",
    );
    run(&mut s, "INSERT INTO ft_g VALUES (1, 'a the database')");
    assert_eq!(
        rows(
            &mut s,
            "SELECT COUNT(*) FROM ft_g WHERE MATCH(body) AGAINST ('the' IN NATURAL LANGUAGE MODE)"
        )[0][0],
        Value::Int64(0)
    );
    run(
        &mut s,
        "CREATE TABLE ft_c (id INT PRIMARY KEY, body TEXT, FULLTEXT KEY ft_body (body))",
    );
    run(
        &mut s,
        "INSERT INTO ft_c VALUES (1, 'mysql database'), (2, 'database server')",
    );
    assert_eq!(
        ids(
            &mut s,
            "SELECT id FROM ft_c WHERE MATCH(body) AGAINST ('mysql' WITH QUERY EXPANSION) ORDER BY id"
        ),
        vec![1, 2]
    );
    run(
        &mut s,
        "CREATE TABLE ft_d (id INT PRIMARY KEY, body TEXT, FULLTEXT KEY ft_body (body))",
    );
    run(
        &mut s,
        "INSERT INTO ft_d VALUES (1, 'mysql mysql mysql'), (2, 'mysql database')",
    );
    let scored = rows(
        &mut s,
        "SELECT id, MATCH(body) AGAINST ('mysql') AS score FROM ft_d WHERE MATCH(body) AGAINST ('mysql') ORDER BY score DESC, id",
    );
    assert_eq!(scored.len(), 2);
    assert_eq!(scored[0][0], Value::Int64(1));
    assert_eq!(scored[0][1], Value::Float64(0.000000005657784907242558));
    assert_eq!(scored[1][0], Value::Int64(2));
    assert_eq!(scored[1][1], Value::Float64(0.000000001885928302414186));
}

#[test]
fn fulltext_error_metadata_alter_drop_and_varchar() {
    let mut s = mysql();
    run(
        &mut s,
        "CREATE TABLE people (id INT PRIMARY KEY, name VARCHAR(100))",
    );
    assert_eq!(
        fail_code(&mut s, "SELECT MATCH(name) AGAINST ('Ada') FROM people"),
        1191
    );
    run(&mut s, "CREATE TABLE ft_h (id INT PRIMARY KEY, body TEXT)");
    run(&mut s, "INSERT INTO ft_h VALUES (1, 'mysql database')");
    run(&mut s, "ALTER TABLE ft_h ADD FULLTEXT KEY ft_body (body)");
    assert_eq!(
        ids(
            &mut s,
            "SELECT id FROM ft_h WHERE MATCH(body) AGAINST ('mysql') ORDER BY id"
        ),
        vec![1]
    );
    run(
        &mut s,
        "CREATE TABLE ft_i (id INT PRIMARY KEY, body TEXT, FULLTEXT KEY ft_body (body))",
    );
    let mut metadata: Vec<(String, String)> = rows(
        &mut s,
        "SELECT INDEX_NAME, INDEX_TYPE FROM information_schema.statistics WHERE table_schema = DATABASE() AND table_name = 'ft_i'",
    )
    .into_iter()
    .map(|row| match (&row[0], &row[1]) {
        (Value::Varchar(name), Value::Varchar(kind)) => (name.clone(), kind.clone()),
        other => panic!("unexpected metadata {other:?}"),
    })
    .collect();
    metadata.sort();
    assert_eq!(
        metadata,
        vec![
            ("PRIMARY".to_string(), "BTREE".to_string()),
            ("ft_body".to_string(), "FULLTEXT".to_string()),
        ]
    );
    run(
        &mut s,
        "CREATE TABLE ft_j (id INT PRIMARY KEY, body TEXT, FULLTEXT KEY ft_body (body))",
    );
    run(&mut s, "ALTER TABLE ft_j DROP INDEX ft_body");
    assert_eq!(
        fail_code(
            &mut s,
            "SELECT COUNT(*) FROM ft_j WHERE MATCH(body) AGAINST ('mysql')"
        ),
        1191
    );
    run(
        &mut s,
        "CREATE TABLE ft_k (id INT PRIMARY KEY, body VARCHAR(100), FULLTEXT KEY ft_body (body))",
    );
    run(&mut s, "INSERT INTO ft_k VALUES (1, 'mysql database')");
    assert_eq!(
        ids(
            &mut s,
            "SELECT id FROM ft_k WHERE MATCH(body) AGAINST ('database') ORDER BY id"
        ),
        vec![1]
    );
    // A non-character FULLTEXT key is rejected instead of becoming inert.
    assert!(matches!(
        s.execute("CREATE TABLE ft_bad (id INT, FULLTEXT KEY ft_id (id))", &[]),
        Err(DbError::Unsupported(_))
    ));
}
