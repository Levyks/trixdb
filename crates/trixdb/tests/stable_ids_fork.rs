//! Stable user identity across memory-template forks: the registry is
//! catalog state, so forks must observe identical ids and post-fork
//! registrations must never renumber the template's identities.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb::{Database, Value};

fn user_id(db: &Database, username: &str) -> i64 {
    let mut session = db.session().unwrap();
    let rows = session
        .query(
            &format!("SELECT user_id FROM all_users WHERE username = '{username}'"),
            &[],
        )
        .unwrap()
        .into_rows()
        .unwrap();
    assert_eq!(rows.len(), 1, "{username} must be registered");
    match rows[0].values[0] {
        Value::Int64(id) => id,
        ref other => panic!("integer id expected, got {other:?}"),
    }
}

#[test]
fn memory_template_fork_preserves_user_ids() {
    let db = Database::in_memory().unwrap();
    let mut session = db.session().unwrap();
    session
        .execute("CREATE TABLE aaa.z (id INTEGER)", &[])
        .unwrap();
    session.execute("COMMIT", &[]).unwrap();
    drop(session);
    let before = user_id(&db, "AAA");
    let template = db.memory_template().unwrap();
    let fork = template.fork().unwrap();
    assert_eq!(user_id(&fork, "AAA"), before, "fork preserves ids");
    // Post-fork registration in the child never renumbers the parent image.
    let mut fs = fork.session().unwrap();
    fs.execute("CREATE TABLE zzz.q (id INTEGER)", &[]).unwrap();
    fs.execute("COMMIT", &[]).unwrap();
    drop(fs);
    assert_eq!(
        user_id(&fork, "AAA"),
        before,
        "post-fork DDL never renumbers"
    );
    assert_eq!(user_id(&db, "AAA"), before, "parent image untouched");
}



