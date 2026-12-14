//! Stable user identity across memory-template forks: the registry is
//! catalog state, so forks must observe identical ids and post-fork
//! registrations must never renumber the template's identities.

use trixdb::{Database, Value};

async fn user_id(db: &Database, username: &str) -> i64 {
    let mut session = db.session();
    let rows = session
        .query(
            &format!("SELECT user_id FROM all_users WHERE username = '{username}'"),
            &[],
        )
        .await
        .unwrap()
        .into_rows()
        .unwrap();
    assert_eq!(rows.len(), 1, "{username} must be registered");
    match rows[0].values[0] {
        Value::Int64(id) => id,
        ref other => panic!("integer id expected, got {other:?}"),
    }
}

#[tokio::test]
async fn memory_template_fork_preserves_user_ids() {
    let db = Database::in_memory().unwrap();
    let mut session = db.session();
    session
        .execute("CREATE TABLE aaa.z (id INTEGER)", &[])
        .await
        .unwrap();
    session.execute("COMMIT", &[]).await.unwrap();
    drop(session);
    let before = user_id(&db, "AAA").await;
    let template = db.memory_template().unwrap();
    let fork = template.fork().unwrap();
    assert_eq!(user_id(&fork, "AAA").await, before, "fork preserves ids");
    // Post-fork registration in the child never renumbers the parent image.
    let mut fs = fork.session();
    fs.execute("CREATE TABLE zzz.q (id INTEGER)", &[]).await.unwrap();
    fs.execute("COMMIT", &[]).await.unwrap();
    drop(fs);
    assert_eq!(user_id(&fork, "AAA").await, before, "post-fork DDL never renumbers");
    assert_eq!(user_id(&db, "AAA").await, before, "parent image untouched");
}
