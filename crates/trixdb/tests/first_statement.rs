//! The first statement of a user who has just logged in to a new database.

use trixdb::{Database, Session, SessionConfig, Value};

fn login(db: &Database, config: SessionConfig) -> Session {
    let lease = db.authenticate("APP", "test").unwrap();
    db.session_authenticated(lease, config).unwrap()
}

#[test]
fn a_new_user_can_start_with_a_definition() {
    for config in [SessionConfig::mysql(), SessionConfig::oracle()] {
        for definition in [
            "CREATE TABLE t (id INT)",
            "CREATE VIEW v AS SELECT 1 AS one FROM dual",
        ] {
            let db = Database::in_memory().unwrap();
            db.ensure_bootstrap_admin("APP", "test").unwrap();
            let mut session = login(&db, config.clone());
            session.execute(definition, &[]).unwrap();
            session.execute("CREATE TABLE u (id INT)", &[]).unwrap();
            session.execute("INSERT INTO u VALUES (1)", &[]).unwrap();
            session.commit().unwrap();
            let rows = login(&db, config.clone())
                .query("SELECT COUNT(*) FROM u", &[])
                .unwrap();
            assert_eq!(rows.into_rows().unwrap()[0].values[0], Value::Int64(1));
        }
    }
}
