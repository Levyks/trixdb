use trixdb::{Database, SessionConfig, Value};

#[test]
fn show_objects_resolve_qualified_names() {
    let db = Database::in_memory().unwrap();
    let mut session = db.session_with(SessionConfig::mysql()).unwrap();
    for sql in [
        "CREATE DATABASE mdc",
        "CREATE TABLE mdc.only_remote (remote_col INT)",
        "CREATE TABLE mdc.shared (remote_col INT)",
        "CREATE TABLE shared (local_col INT)",
        "CREATE TABLE mdc.`Mixed` (quoted_col INT)",
    ] {
        session.execute(sql, &[]).unwrap();
    }
    for (sql, expected) in [
        ("SHOW CREATE TABLE mdc.only_remote", "remote_col"),
        ("SHOW CREATE TABLE mdc.shared", "remote_col"),
        ("SHOW CREATE TABLE shared", "local_col"),
        ("SHOW CREATE TABLE `mdc`.`Mixed`", "quoted_col"),
        ("SHOW COLUMNS FROM mdc.shared", "remote_col"),
        ("SHOW COLUMNS FROM shared", "local_col"),
    ] {
        let rows = session.query(sql, &[]).unwrap().into_rows().unwrap();
        assert!(
            rows.iter()
                .flat_map(|r| &r.values)
                .any(|v| { matches!(v, Value::Varchar(text) if text.contains(expected)) }),
            "{sql}: {rows:?}"
        );
    }
    assert!(
        session
            .query("SHOW CREATE TABLE missing.shared", &[])
            .is_err()
    );
    assert!(
        session
            .query("SHOW COLUMNS FROM missing.shared", &[])
            .is_err()
    );
    session.execute("USE mdc", &[]).unwrap();
    let rows = session
        .query("SHOW CREATE TABLE shared", &[])
        .unwrap()
        .into_rows()
        .unwrap();
    assert!(format!("{rows:?}").contains("remote_col"));
}

#[test]
fn show_tables_in_explicit_schema() {
    let db = Database::in_memory().unwrap();
    let mut session = db.session_with(SessionConfig::mysql()).unwrap();
    session.execute("CREATE DATABASE mdc", &[]).unwrap();
    session
        .execute("CREATE TABLE mdc.remote_only (id INT)", &[])
        .unwrap();
    let rows = session
        .query("SHOW TABLES IN mdc", &[])
        .unwrap()
        .into_rows()
        .unwrap();
    assert!(format!("{rows:?}").contains("remote_only"));
}
