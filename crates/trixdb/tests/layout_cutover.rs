//! Persistent layout selection, legacy file-per-partition opening,
//! migration/cutover verification and rollback safety.

#![cfg(feature = "redb")]

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use trixdb::{
    DEFAULT_PERSISTENT_LAYOUT, Database, DbError, Outcome, Session, StorageLayout, Value,
};

fn tree(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let rel = path.strip_prefix(root).unwrap().to_path_buf();
            let metadata = std::fs::symlink_metadata(&path).unwrap();
            if metadata.is_dir() {
                out.insert(rel, None);
                walk(root, &path, out);
            } else {
                out.insert(rel, Some(std::fs::read(&path).unwrap()));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn partial_path(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().unwrap().to_os_string();
    name.push(".layout-migration-partial");
    dest.with_file_name(name)
}

fn recursive_file_count(root: &Path) -> usize {
    fn walk(dir: &Path) -> usize {
        let mut count = 0;
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            if entry.path().is_dir() {
                count += walk(&entry.path());
            } else {
                count += 1;
            }
        }
        count
    }
    walk(root)
}

fn scalar(session: &mut Session, sql: &str) -> Value {
    let Outcome::Rows(rows) = session.execute(sql, &[]).unwrap().outcome else {
        panic!("expected rows for {sql}");
    };
    let mut rows = rows.into_rows().unwrap();
    assert_eq!(rows.len(), 1, "{sql}");
    rows.remove(0).values.remove(0)
}

fn seed_events(path: &Path, layout: Option<StorageLayout>) {
    let db = match layout {
        Some(layout) => Database::builder().layout(layout).open(path).unwrap(),
        None => Database::open(path).unwrap(),
    };
    let mut session = db.session().unwrap();
    session
        .execute(
            "CREATE TABLE events (id NUMBER PRIMARY KEY, ts TIMESTAMP NOT NULL, \
             email VARCHAR2(40) UNIQUE) \
             PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))",
            &[],
        )
        .unwrap();
    session
        .execute(
            "CREATE VIEW event_emails AS SELECT id, email FROM events",
            &[],
        )
        .unwrap();
    session
        .execute("CREATE SEQUENCE event_seq START WITH 5", &[])
        .unwrap();
    session
        .execute(
            "INSERT INTO events VALUES \
             (1, TIMESTAMP '2020-01-15 00:00:00', 'jan@example'), \
             (2, TIMESTAMP '2020-02-15 00:00:00', 'feb@example')",
            &[],
        )
        .unwrap();
    session.commit().unwrap();
    drop(session);
    db.close().unwrap();
}

#[test]
fn new_stores_default_to_single_file_and_explicit_layouts_round_trip() {
    assert_eq!(DEFAULT_PERSISTENT_LAYOUT, StorageLayout::SingleFile);
    let root = tempfile::tempdir().unwrap();

    // New default store: one single-file database, no legacy partition files.
    let default_path = root.path().join("default");
    let db = Database::open(&default_path).unwrap();
    assert_eq!(db.storage_layout(), Some(StorageLayout::SingleFile));
    let mut session = db.session().unwrap();
    session
        .execute("CREATE TABLE t (id NUMBER PRIMARY KEY, v VARCHAR2(8))", &[])
        .unwrap();
    session
        .execute("INSERT INTO t VALUES (1, 'a')", &[])
        .unwrap();
    session.commit().unwrap();
    drop(session);
    db.close().unwrap();
    assert_eq!(recursive_file_count(&default_path), 1);
    assert!(default_path.join("single.redb").is_file());
    assert!(!default_path.join("meta.redb").exists());
    assert!(!default_path.join("chunks").exists());
    let reopened = Database::open(&default_path).unwrap();
    assert_eq!(reopened.storage_layout(), Some(StorageLayout::SingleFile));
    assert_eq!(
        scalar(
            &mut reopened.session().unwrap(),
            "SELECT v FROM t WHERE id = 1"
        ),
        Value::Varchar("a".into())
    );
    reopened.close().unwrap();

    // Explicit legacy layout creation and default auto-detection on reopen.
    let fpp_path = root.path().join("fpp");
    let db = Database::builder()
        .layout(StorageLayout::FilePerPartition)
        .open(&fpp_path)
        .unwrap();
    assert_eq!(db.storage_layout(), Some(StorageLayout::FilePerPartition));
    let mut session = db.session().unwrap();
    session
        .execute("CREATE TABLE t (id NUMBER PRIMARY KEY, v VARCHAR2(8))", &[])
        .unwrap();
    session
        .execute("INSERT INTO t VALUES (1, 'old')", &[])
        .unwrap();
    session.commit().unwrap();
    drop(session);
    db.close().unwrap();
    assert!(fpp_path.join("meta.redb").is_file());
    assert!(fpp_path.join("chunks").is_dir());
    let reopened = Database::open(&fpp_path).unwrap();
    assert_eq!(
        reopened.storage_layout(),
        Some(StorageLayout::FilePerPartition)
    );
    assert_eq!(
        scalar(
            &mut reopened.session().unwrap(),
            "SELECT v FROM t WHERE id = 1"
        ),
        Value::Varchar("old".into())
    );
    reopened.close().unwrap();
    let fpp_after_reopen = tree(&fpp_path);

    // Explicit selection must match an existing store and never converts it.
    let error = Database::builder()
        .layout(StorageLayout::SingleFile)
        .open(&fpp_path)
        .err()
        .expect("single-file selection on FPP store must fail");
    assert!(error.to_string().contains("uses layout"), "{error}");
    assert_eq!(tree(&fpp_path), fpp_after_reopen);
    assert!(!fpp_path.join("single.redb").exists());

    let error = Database::builder()
        .layout(StorageLayout::FilePerPartition)
        .open(&default_path)
        .err()
        .expect("FPP selection on single-file store must fail");
    assert!(error.to_string().contains("uses layout"), "{error}");
    assert!(!default_path.join("meta.redb").exists());
    assert!(!default_path.join("chunks").exists());

    // Explicit grouped layout selection is diagnostic-only and compiled only
    // with the non-default grouped-layouts feature.
    #[cfg(feature = "grouped-layouts")]
    {
        let grouped_path = root.path().join("grouped");
        let db = Database::builder()
            .layout(StorageLayout::Grouped4)
            .open(&grouped_path)
            .unwrap();
        assert_eq!(db.storage_layout(), Some(StorageLayout::Grouped4));
        let mut session = db.session().unwrap();
        session
            .execute("CREATE TABLE g (id NUMBER PRIMARY KEY)", &[])
            .unwrap();
        session.execute("INSERT INTO g VALUES (7)", &[]).unwrap();
        session.commit().unwrap();
        drop(session);
        db.close().unwrap();
        assert!(grouped_path.join("group-0000000000000000.redb").is_file());
        let reopened = Database::open(&grouped_path).unwrap();
        assert_eq!(reopened.storage_layout(), Some(StorageLayout::Grouped4));
        assert_eq!(
            scalar(&mut reopened.session().unwrap(), "SELECT id FROM g"),
            Value::Int64(7)
        );
        reopened.close().unwrap();
    }
}

#[test]
fn legacy_file_per_partition_store_opens_without_implicit_migration() {
    let root = tempfile::tempdir().unwrap();
    let legacy = root.path().join("legacy");
    seed_events(&legacy, Some(StorageLayout::FilePerPartition));
    assert!(legacy.join("meta.redb").is_file());
    assert!(legacy.join("chunks").is_dir());
    assert!(!legacy.join("single.redb").exists());

    let db = Database::open(&legacy).unwrap();
    assert_eq!(db.storage_layout(), Some(StorageLayout::FilePerPartition));
    let mut session = db.session().unwrap();
    assert_eq!(
        scalar(&mut session, "SELECT COUNT(*) FROM events"),
        Value::Int64(2)
    );
    session
        .execute(
            "INSERT INTO events VALUES (3, TIMESTAMP '2020-03-15 00:00:00', 'mar@example')",
            &[],
        )
        .unwrap();
    session.commit().unwrap();
    drop(session);
    db.close().unwrap();
    assert!(legacy.join("meta.redb").is_file());
    assert!(!legacy.join("single.redb").exists());

    let reopened = Database::open(&legacy).unwrap();
    assert_eq!(
        reopened.storage_layout(),
        Some(StorageLayout::FilePerPartition)
    );
    assert_eq!(
        scalar(
            &mut reopened.session().unwrap(),
            "SELECT COUNT(*) FROM events"
        ),
        Value::Int64(3)
    );
    reopened.close().unwrap();
}

#[test]
fn migration_cutover_preserves_source_and_dest_reopens_and_rolls_back() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    let dest = root.path().join("dest");
    seed_events(&source, Some(StorageLayout::FilePerPartition));
    let before = tree(&source);

    let report = Database::migrate_layout(&source, &dest, StorageLayout::SingleFile).unwrap();
    assert_eq!(report.source_layout, StorageLayout::FilePerPartition);
    assert_eq!(report.target_layout, StorageLayout::SingleFile);
    assert!(report.keys_copied > 0);
    assert!(report.batches >= 1);
    assert!(report.live_partitions.contains(&0));
    assert!(report.live_partitions.len() >= 2);
    assert_eq!(
        tree(&source),
        before,
        "migration must preserve source bytes"
    );
    assert_eq!(recursive_file_count(&dest), 1);
    assert!(dest.join("single.redb").is_file());
    assert!(!dest.join("meta.redb").exists());
    assert!(!partial_path(&dest).exists());

    // Cutover: destination auto-opens in the selected layout with all rows,
    // derived unique/guard state and catalog view intact.
    let cutover = Database::open(&dest).unwrap();
    assert_eq!(cutover.storage_layout(), Some(StorageLayout::SingleFile));
    let mut session = cutover.session().unwrap();
    assert_eq!(
        scalar(&mut session, "SELECT COUNT(*) FROM events"),
        Value::Int64(2)
    );
    assert_eq!(
        scalar(&mut session, "SELECT COUNT(*) FROM event_emails"),
        Value::Int64(2)
    );
    assert_eq!(
        scalar(&mut session, "SELECT event_seq.NEXTVAL FROM DUAL"),
        Value::Int64(5)
    );
    assert!(matches!(
        session.execute(
            "INSERT INTO events VALUES (9, TIMESTAMP '2020-04-15 00:00:00', 'jan@example')",
            &[],
        ),
        Err(DbError::UniqueViolation(_))
    ));
    session.rollback().unwrap();
    drop(session);
    cutover.close().unwrap();

    // Rollback before accepting destination writes: source still opens in its
    // old layout and accepts work independently.
    let rollback = Database::open(&source).unwrap();
    assert_eq!(
        rollback.storage_layout(),
        Some(StorageLayout::FilePerPartition)
    );
    let mut session = rollback.session().unwrap();
    assert_eq!(
        scalar(&mut session, "SELECT COUNT(*) FROM events"),
        Value::Int64(2)
    );
    session
        .execute(
            "INSERT INTO events VALUES (4, TIMESTAMP '2020-05-15 00:00:00', 'may@example')",
            &[],
        )
        .unwrap();
    session.commit().unwrap();
    drop(session);
    rollback.close().unwrap();

    let dest_check = Database::open(&dest).unwrap();
    assert_eq!(dest_check.storage_layout(), Some(StorageLayout::SingleFile));
    assert_eq!(
        scalar(
            &mut dest_check.session().unwrap(),
            "SELECT COUNT(*) FROM events"
        ),
        Value::Int64(2),
        "post-cutover destination remains independent of rollback writes"
    );
    dest_check.close().unwrap();
}

#[test]
fn migration_verification_failure_rolls_back_destination_and_preserves_source() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    seed_events(&source, Some(StorageLayout::FilePerPartition));
    // Corrupt the source catalog header with an invalid length. Storage-level
    // export succeeds (bytes are copied exactly), then engine reopen
    // verification must refuse and roll the published destination back.
    {
        let storage = trixdb_storage::Storage::open_persistent(
            &source,
            Some(StorageLayout::FilePerPartition),
            trixdb_storage::RedbDurability::Immediate,
        )
        .unwrap()
        .0;
        let mut txn = storage.begin().unwrap();
        txn.put(
            0,
            vec![trixdb_sql::upgrade::tag_registry::META_CATALOG_HEADER],
            vec![0, 0, 0],
        );
        txn.commit().unwrap();
        storage.close().unwrap();
    }
    let before = tree(&source);

    // Originally empty destination is restored empty on failure.
    let empty_dest = root.path().join("empty-dest");
    std::fs::create_dir(&empty_dest).unwrap();
    let error = Database::migrate_layout(&source, &empty_dest, StorageLayout::SingleFile)
        .expect_err("corrupt catalog must fail engine verification");
    assert!(
        error
            .to_string()
            .contains("verification failed before publication"),
        "{error}"
    );
    assert!(error.to_string().contains("source preserved"), "{error}");
    assert!(empty_dest.is_dir());
    assert_eq!(fs_entry_count(&empty_dest), 0);
    assert!(!partial_path(&empty_dest).exists());
    assert_eq!(tree(&source), before, "failed migration preserves source");

    // Originally absent destination is absent on failure; no unverified store
    // is ever published at the final path.
    let absent_dest = root.path().join("absent-dest");
    let error = Database::migrate_layout(&source, &absent_dest, StorageLayout::SingleFile)
        .expect_err("corrupt catalog must fail engine verification");
    assert!(
        error
            .to_string()
            .contains("verification failed before publication"),
        "{error}"
    );
    assert!(!absent_dest.exists());
    assert!(!partial_path(&absent_dest).exists());
    assert_eq!(tree(&source), before);
}

fn fs_entry_count(path: &Path) -> usize {
    std::fs::read_dir(path).unwrap().count()
}

fn seed_release_fixture(path: &Path) {
    let db = Database::builder()
        .layout(StorageLayout::FilePerPartition)
        .open(path)
        .unwrap();
    let mut session = db.session().unwrap();
    for sql in [
        "CREATE TABLE customers ( \
            customer_id NUMBER PRIMARY KEY, \
            name VARCHAR2(50) NOT NULL UNIQUE, \
            region VARCHAR2(20), \
            created_at TIMESTAMP NOT NULL)",
        "CREATE INDEX customers_region_ix ON customers(region)",
        "CREATE TABLE orders ( \
            order_id NUMBER PRIMARY KEY, \
            customer_id NUMBER NOT NULL, \
            order_code VARCHAR2(30) NOT NULL UNIQUE, \
            amount NUMBER(12,2) NOT NULL, \
            order_status VARCHAR2(10) DEFAULT 'NEW', \
            placed_at TIMESTAMP NOT NULL, \
            CONSTRAINT fk_orders_customer FOREIGN KEY (customer_id) \
                REFERENCES customers(customer_id) ON DELETE CASCADE)",
        "CREATE INDEX orders_status_ix ON orders(order_status)",
        "CREATE TABLE audit_log ( \
            log_id NUMBER PRIMARY KEY, \
            order_id NUMBER NOT NULL, \
            action_name VARCHAR2(20) NOT NULL)",
        "CREATE SEQUENCE audit_seq START WITH 1",
        "CREATE TRIGGER orders_audit AFTER INSERT ON orders FOR EACH ROW \
            BEGIN INSERT INTO audit_log VALUES (audit_seq.NEXTVAL, :NEW.order_id, 'INSERT'); END;",
        "CREATE SEQUENCE order_seq START WITH 100",
        "CREATE VIEW order_summary AS \
            SELECT c.name AS customer_name, o.order_code, o.amount, o.order_status \
            FROM customers c JOIN orders o ON c.customer_id = o.customer_id",
        "CREATE OR REPLACE FUNCTION order_double(p NUMBER) RETURN NUMBER IS \
            BEGIN RETURN p * 2; END;",
        "CREATE TABLE shipment_events ( \
            event_id NUMBER PRIMARY KEY, \
            ts TIMESTAMP NOT NULL, \
            order_id NUMBER NOT NULL, \
            event_note VARCHAR2(40)) \
            PARTITION BY RANGE (ts) INTERVAL (NUMTOYMINTERVAL(1, 'MONTH'))",
    ] {
        session
            .execute(sql, &[])
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    for sql in [
        "INSERT INTO customers VALUES \
            (1, 'Acme', 'EAST', TIMESTAMP '2024-01-05 09:00:00')",
        "INSERT INTO customers VALUES \
            (2, 'Globex', 'WEST', TIMESTAMP '2024-02-05 09:00:00')",
        "INSERT INTO orders VALUES \
            (101, 1, 'O-1001', 120.50, 'NEW', TIMESTAMP '2024-01-10 10:00:00')",
        "INSERT INTO orders VALUES \
            (102, 1, 'O-1002', 80.00, 'PAID', TIMESTAMP '2024-02-10 10:00:00')",
        "INSERT INTO orders VALUES \
            (103, 2, 'O-1003', 42.25, 'NEW', TIMESTAMP '2024-03-10 10:00:00')",
        "INSERT INTO shipment_events VALUES \
            (1, TIMESTAMP '2024-01-15 00:00:00', 101, 'jan')",
        "INSERT INTO shipment_events VALUES \
            (2, TIMESTAMP '2024-02-15 00:00:00', 102, 'feb')",
        "INSERT INTO shipment_events VALUES \
            (3, TIMESTAMP '2024-03-15 00:00:00', 102, 'mar')",
        "INSERT INTO shipment_events VALUES \
            (4, TIMESTAMP '2024-04-15 00:00:00', 103, 'apr')",
    ] {
        session.execute(sql, &[]).unwrap();
    }
    assert_eq!(
        scalar(&mut session, "SELECT order_seq.NEXTVAL FROM DUAL"),
        Value::Int64(100)
    );
    session.commit().unwrap();
    drop(session);
    db.close().unwrap();
}

fn assert_release_fixture_queries(session: &mut Session, orders: i64, audit_rows: i64) {
    assert_eq!(
        scalar(session, "SELECT COUNT(*) FROM customers"),
        Value::Int64(2)
    );
    assert_eq!(
        scalar(session, "SELECT COUNT(*) FROM orders"),
        Value::Int64(orders)
    );
    assert_eq!(
        scalar(session, "SELECT COUNT(*) FROM orders WHERE amount = 120.50"),
        Value::Int64(1)
    );
    assert_eq!(
        scalar(
            session,
            "SELECT COUNT(*) FROM customers WHERE region = 'EAST'"
        ),
        Value::Int64(1)
    );
    assert_eq!(
        scalar(
            session,
            "SELECT COUNT(*) FROM orders WHERE order_status = 'PAID'"
        ),
        Value::Int64(1)
    );
    assert_eq!(
        scalar(session, "SELECT COUNT(*) FROM order_summary"),
        Value::Int64(orders)
    );
    assert_eq!(
        scalar(session, "SELECT COUNT(*) FROM audit_log"),
        Value::Int64(audit_rows)
    );
    assert_eq!(
        scalar(session, "SELECT COUNT(*) FROM shipment_events"),
        Value::Int64(4)
    );
    assert_eq!(
        scalar(
            session,
            "SELECT COUNT(*) FROM shipment_events \
             WHERE ts >= TIMESTAMP '2024-03-01 00:00:00' \
               AND ts < TIMESTAMP '2024-04-01 00:00:00'"
        ),
        Value::Int64(1)
    );
    assert_eq!(
        scalar(
            session,
            "SELECT COUNT(*) FROM DUAL WHERE order_double(21) = 42"
        ),
        Value::Int64(1)
    );
    assert_eq!(
        scalar(
            session,
            "SELECT COUNT(*) FROM USER_TAB_COLUMNS WHERE TABLE_NAME = 'ORDERS'"
        ),
        Value::Int64(6)
    );
    assert_eq!(
        scalar(
            session,
            "SELECT COUNT(*) FROM USER_INDEXES \
             WHERE TABLE_NAME = 'ORDERS' AND INDEX_NAME = 'ORDERS_STATUS_IX'"
        ),
        Value::Int64(1)
    );
    assert_eq!(
        scalar(
            session,
            "SELECT COUNT(*) FROM USER_CONSTRAINTS \
             WHERE TABLE_NAME = 'ORDERS' AND CONSTRAINT_NAME = 'FK_ORDERS_CUSTOMER'"
        ),
        Value::Int64(1)
    );
    assert_eq!(
        scalar(
            session,
            "SELECT COUNT(*) FROM USER_VIEWS WHERE VIEW_NAME = 'ORDER_SUMMARY'"
        ),
        Value::Int64(1)
    );
    assert_eq!(
        scalar(
            session,
            "SELECT COUNT(*) FROM USER_TRIGGERS WHERE TRIGGER_NAME = 'ORDERS_AUDIT'"
        ),
        Value::Int64(1)
    );
    assert_eq!(
        scalar(
            session,
            "SELECT COUNT(*) FROM USER_TAB_PARTITIONS WHERE TABLE_NAME = 'SHIPMENT_EVENTS'"
        ),
        Value::Int64(4)
    );
}

#[test]
fn release_fixture_migration_cutover_rehearsal() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("release-source");
    let dest = root.path().join("release-single");
    seed_release_fixture(&source);
    assert!(source.join("meta.redb").is_file());
    assert!(source.join("chunks").is_dir());
    let source_before = tree(&source);

    let report = Database::migrate_layout(&source, &dest, StorageLayout::SingleFile).unwrap();
    assert_eq!(report.source_layout, StorageLayout::FilePerPartition);
    assert_eq!(report.target_layout, StorageLayout::SingleFile);
    assert!(report.keys_copied >= 20, "{report:?}");
    assert!(report.live_partitions.len() >= 5, "{report:?}");
    assert_eq!(
        tree(&source),
        source_before,
        "rehearsal migration must preserve the legacy source bytes"
    );
    assert_eq!(recursive_file_count(&dest), 1);
    assert!(dest.join("single.redb").is_file());
    assert!(!dest.join("meta.redb").exists());
    assert!(!dest.join("chunks").exists());
    assert!(!partial_path(&dest).exists());

    // Cutover: reopen in single-file layout and exercise queries, dictionary,
    // routine, sequence, unique/FK enforcement and trigger behavior.
    let cutover = Database::open(&dest).unwrap();
    assert_eq!(cutover.storage_layout(), Some(StorageLayout::SingleFile));
    let mut session = cutover.session().unwrap();
    assert_release_fixture_queries(&mut session, 3, 3);
    assert_eq!(
        scalar(&mut session, "SELECT order_seq.NEXTVAL FROM DUAL"),
        Value::Int64(101)
    );
    session
        .execute(
            "INSERT INTO orders VALUES \
             (104, 2, 'O-1004', 75.00, 'NEW', TIMESTAMP '2024-05-10 10:00:00')",
            &[],
        )
        .unwrap();
    session.commit().unwrap();
    assert_release_fixture_queries(&mut session, 4, 4);
    assert_eq!(
        scalar(
            &mut session,
            "SELECT COUNT(*) FROM audit_log WHERE order_id = 104 AND log_id = 4"
        ),
        Value::Int64(1)
    );
    assert!(matches!(
        session.execute(
            "INSERT INTO orders VALUES \
             (105, 1, 'O-1001', 1.00, 'NEW', TIMESTAMP '2024-05-11 10:00:00')",
            &[],
        ),
        Err(DbError::UniqueViolation(_))
    ));
    session.rollback().unwrap();
    assert!(
        session
            .execute(
                "INSERT INTO orders VALUES \
             (106, 999, 'O-1006', 1.00, 'NEW', TIMESTAMP '2024-05-12 10:00:00')",
                &[],
            )
            .is_err()
    );
    session.rollback().unwrap();
    assert_release_fixture_queries(&mut session, 4, 4);
    drop(session);
    cutover.close().unwrap();

    // Rollback path: source remains an intact legacy layout database and can
    // accept work independently of the cut-over destination.
    let rollback = Database::open(&source).unwrap();
    assert_eq!(
        rollback.storage_layout(),
        Some(StorageLayout::FilePerPartition)
    );
    let mut session = rollback.session().unwrap();
    assert_release_fixture_queries(&mut session, 3, 3);
    assert_eq!(
        scalar(&mut session, "SELECT order_seq.NEXTVAL FROM DUAL"),
        Value::Int64(101)
    );
    session
        .execute(
            "INSERT INTO orders VALUES \
             (199, 1, 'O-1199', 5.00, 'NEW', TIMESTAMP '2024-06-10 10:00:00')",
            &[],
        )
        .unwrap();
    session.commit().unwrap();
    assert_release_fixture_queries(&mut session, 4, 4);
    drop(session);
    rollback.close().unwrap();

    let dest_check = Database::open(&dest).unwrap();
    assert_eq!(dest_check.storage_layout(), Some(StorageLayout::SingleFile));
    let mut session = dest_check.session().unwrap();
    assert_eq!(
        scalar(
            &mut session,
            "SELECT COUNT(*) FROM orders WHERE order_id = 199"
        ),
        Value::Int64(0)
    );
    assert_eq!(
        scalar(
            &mut session,
            "SELECT COUNT(*) FROM orders WHERE order_id = 104"
        ),
        Value::Int64(1)
    );
    drop(session);
    dest_check.close().unwrap();
}

#[test]
fn migration_refuses_occupied_alias_and_ambiguous_targets() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    seed_events(&source, Some(StorageLayout::FilePerPartition));
    let source_before = tree(&source);

    let occupied = root.path().join("occupied");
    std::fs::create_dir(&occupied).unwrap();
    std::fs::write(occupied.join("keep.txt"), b"keep").unwrap();
    let error = Database::migrate_layout(&source, &occupied, StorageLayout::SingleFile)
        .expect_err("nonempty destination must be refused");
    assert!(error.to_string().contains("not empty"), "{error}");
    assert_eq!(std::fs::read(occupied.join("keep.txt")).unwrap(), b"keep");
    assert!(!partial_path(&occupied).exists());
    assert_eq!(tree(&source), source_before);

    let nested = source.join("nested");
    let error = Database::migrate_layout(&source, &nested, StorageLayout::SingleFile)
        .expect_err("destination inside source must be refused");
    assert!(error.to_string().contains("aliases or contains"), "{error}");
    assert!(!nested.exists());
    assert_eq!(tree(&source), source_before);

    let missing = root.path().join("missing-source");
    let error =
        Database::migrate_layout(&missing, root.path().join("out"), StorageLayout::SingleFile)
            .expect_err("missing source must be refused");
    assert!(error.to_string().contains("no database"), "{error}");
    assert!(!root.path().join("out").exists());

    // Ambiguous persistent root is refused by default open without guessing
    // or creating files.
    let ambiguous = root.path().join("ambiguous");
    std::fs::create_dir(&ambiguous).unwrap();
    std::fs::write(ambiguous.join("meta.redb"), b"not a store").unwrap();
    std::fs::write(ambiguous.join("single.redb"), b"also not a store").unwrap();
    let ambiguous_before = tree(&ambiguous);
    let error = Database::open(&ambiguous)
        .err()
        .expect("ambiguous root must fail closed");
    assert!(
        error.to_string().contains("unexpected entry") || error.to_string().contains("ambiguous"),
        "{error}"
    );
    assert_eq!(tree(&ambiguous), ambiguous_before);
}



