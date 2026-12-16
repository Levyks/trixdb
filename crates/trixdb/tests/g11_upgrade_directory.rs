//! The public copy upgrade over persistent directories (G11.C).
#![cfg(feature = "redb")]

use trixdb::{Database, Value};

#[test]
fn upgrade_publishes_a_verified_copy_and_keeps_the_source() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    let dest = root.path().join("dest");
    {
        let db = Database::open(&source).unwrap();
        let mut session = db.session().unwrap();
        session
            .execute("CREATE TABLE t (id NUMBER PRIMARY KEY, v VARCHAR2(8) UNIQUE)", &[])
            .unwrap();
        session.execute("INSERT INTO t VALUES (1, 'a')", &[]).unwrap();
        session.execute("COMMIT", &[]).unwrap();
    }
    let report = Database::upgrade_catalog(&source, &dest).unwrap();
    assert_eq!(report.table_count, 1);
    // An existing destination is never written over.
    assert!(Database::upgrade_catalog(&source, &dest).is_err());
    assert_eq!(Database::inspect_catalog(&source).unwrap().table_count, 1);
    for path in [&dest, &source] {
        let db = Database::open(path).unwrap();
        let mut session = db.session().unwrap();
        let rows = session
            .query("SELECT id FROM t WHERE v = 'a'", &[])
            .unwrap()
            .into_rows()
            .unwrap();
        assert_eq!(rows[0].values[0], Value::Int64(1));
    }
    assert!(Database::upgrade_catalog(root.path().join("absent"), root.path().join("x")).is_err());
}
