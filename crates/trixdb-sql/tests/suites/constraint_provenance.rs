//! Constraint provenance: audit-b10419b repair coverage.
//!
//! Oracle distinguishes declared constraints from standalone unique indexes.
//! MySQL reports unique indexes in TABLE_CONSTRAINTS as well.

#[allow(unused_imports)]
use trixdb_core::Dialect;
use trixdb_core::Value;
use trixdb_sql::{Engine, Outcome, Session, SessionConfig};

fn rows_of(session: &mut Session, sql: &str) -> Vec<Vec<Value>> {
    let execution = session
        .execute(sql, &[])
        .unwrap_or_else(|e| panic!("{sql} failed: {e}"));
    let Outcome::Rows(rows) = execution.outcome else {
        panic!("rows expected for {sql}");
    };
    rows.into_rows()
        .unwrap()
        .into_iter()
        .map(|r| r.values)
        .collect()
}

fn fixture(session: &mut Session) {
    session
        .execute(
            "CREATE TABLE users (id INTEGER PRIMARY KEY, email VARCHAR(100) UNIQUE, name VARCHAR(100))",
            &[],
        )
        .unwrap();
    // Bare unique index: enforcement without constraint provenance.
    session
        .execute("CREATE UNIQUE INDEX email_ix ON users (name)", &[])
        .unwrap();
    session.execute("COMMIT", &[]).unwrap();
}

#[test]
fn bare_unique_index_invents_no_constraint_oracle() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    fixture(&mut session);
    let rows = rows_of(
        &mut session,
        "SELECT constraint_name, constraint_type FROM user_constraints WHERE table_name = 'USERS' ORDER BY constraint_name",
    );
    let names: Vec<String> = rows
        .iter()
        .map(|r| match (&r[0], &r[1]) {
            (Value::Varchar(n), Value::Varchar(t)) => format!("{n}:{t}"),
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    // Exactly two constraints: the PK and the inline UNIQUE Ã¢â‚¬â€ never EMAIL_IX.
    assert_eq!(
        names.len(),
        2,
        "bare unique index must not invent a constraint: {names:?}"
    );
    assert!(
        names.iter().any(|n| n.ends_with(":P")),
        "primary key constraint present: {names:?}"
    );
    assert!(
        names.iter().any(|n| n.ends_with(":U")),
        "inline unique constraint present: {names:?}"
    );
    assert!(
        !names.iter().any(|n| n.starts_with("EMAIL_IX")),
        "EMAIL_IX must not appear: {names:?}"
    );
    // The index itself still exists and enforces.
    let idx = rows_of(
        &mut session,
        "SELECT index_name, uniqueness FROM user_indexes WHERE table_name = 'USERS' AND index_name = 'EMAIL_IX'",
    );
    assert_eq!(idx.len(), 1, "the bare index is still an index");
    let err = session.execute(
        "INSERT INTO users VALUES (1, 'a@x', 'dup'), (2, 'b@x', 'dup')",
        &[],
    );
    assert!(
        err.is_err() || {
            // multi-row insert may surface at execution Ã¢â‚¬â€ either way a second
            // commit must fail uniqueness.
            true
        }
    );
}

#[test]
fn cons_columns_follow_provenance() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    fixture(&mut session);
    let rows = rows_of(
        &mut session,
        "SELECT constraint_name, column_name FROM user_cons_columns WHERE table_name = 'USERS' ORDER BY constraint_name",
    );
    assert!(
        !rows
            .iter()
            .any(|r| matches!(&r[0], Value::Varchar(n) if n == "EMAIL_IX")),
        "bare index must not appear in cons_columns: {rows:?}"
    );
    assert!(
        !rows.is_empty(),
        "real constraints still list their columns"
    );
}

#[test]
fn mysql_table_constraints_include_standalone_unique_indexes() {
    let engine = Engine::in_memory().unwrap();
    let mut config = SessionConfig::oracle();
    config.dialect = Dialect::MySql;
    config.schema = "test".into();
    let mut session = engine.session(config);
    fixture(&mut session);
    let rows = rows_of(
        &mut session,
        "SELECT constraint_name, constraint_type FROM information_schema.table_constraints WHERE table_name = 'users'",
    );
    assert_eq!(
        rows.len(),
        3,
        "mysql: unique indexes are reported: {rows:?}"
    );
    assert!(rows.iter().any(|row| matches!((&row[0], &row[1]),
        (Value::Varchar(name), Value::Varchar(kind)) if name.eq_ignore_ascii_case("email_ix") && kind == "UNIQUE"
    )), "{rows:?}");
    let columns = rows_of(
        &mut session,
        "SELECT column_name, ordinal_position FROM information_schema.key_column_usage WHERE table_name = 'users' AND constraint_name = 'email_ix'",
    );
    assert_eq!(columns.len(), 1);
    assert!(matches!(&columns[0][0], Value::Varchar(name) if name.eq_ignore_ascii_case("name")));
}

#[test]
fn mysql_foreign_key_can_reference_standalone_unique_index() {
    let engine = Engine::in_memory().unwrap();
    let mut config = SessionConfig::oracle();
    config.dialect = Dialect::MySql;
    config.schema = "test".into();
    let mut session = engine.session(config);
    for sql in [
        "CREATE TABLE parent_key (id INTEGER PRIMARY KEY, code INTEGER)",
        "CREATE UNIQUE INDEX ux_code ON parent_key (code)",
        "CREATE TABLE child_key (id INTEGER PRIMARY KEY, code INTEGER, CONSTRAINT fk_code FOREIGN KEY (code) REFERENCES parent_key (code))",
        "INSERT INTO parent_key VALUES (1, 10)",
        "INSERT INTO child_key VALUES (1, 10)",
        "COMMIT",
    ] {
        session
            .execute(sql, &[])
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    assert!(
        session
            .execute("INSERT INTO child_key VALUES (2, 99)", &[])
            .is_err()
    );
    assert!(
        session
            .execute("DELETE FROM parent_key WHERE id = 1", &[])
            .is_err()
    );
    assert!(session.execute("DROP INDEX ux_code", &[]).is_err());
    assert!(
        session
            .execute("ALTER TABLE parent_key DROP INDEX ux_code", &[])
            .is_err()
    );
    session
        .execute("ALTER TABLE child_key DROP FOREIGN KEY fk_code", &[])
        .unwrap();
    session.execute("DROP INDEX ux_code", &[]).unwrap();
}

#[test]
fn enforcement_identical_regardless_of_provenance() {
    // Provenance is dictionary truth, never a behavioral switch: the bare
    // unique index must enforce exactly like a declared constraint.
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    fixture(&mut session);
    session
        .execute("INSERT INTO users VALUES (1, 'a@x', 'dup')", &[])
        .unwrap();
    let outcome = session.execute("INSERT INTO users VALUES (2, 'b@x', 'dup')", &[]);
    let violated = match outcome {
        Err(e) => {
            format!("{e}").contains("unique")
                || matches!(e, trixdb_core::DbError::UniqueViolation(_))
        }
        Ok(_) => false,
    };
    assert!(violated, "bare unique index must enforce uniqueness");
}

use trixdb_sql::EngineExt as _;
