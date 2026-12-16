//! The public copy upgrade over persistent directories (G11.C).
#![cfg(feature = "redb")]

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use std::collections::BTreeMap;
use std::path::Path;

use trixdb::{Database, StorageLayout, Value};

fn directory_bytes(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let rel = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(rel, std::fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn seed_database_with_layout(path: &Path, layout: Option<StorageLayout>) {
    let db = match layout {
        Some(layout) => Database::builder().layout(layout).open(path).unwrap(),
        None => Database::open(path).unwrap(),
    };
    let mut session = db.session().unwrap();
    session
        .execute(
            "CREATE TABLE t (id NUMBER PRIMARY KEY, v VARCHAR2(8) UNIQUE)",
            &[],
        )
        .unwrap();
    session
        .execute("INSERT INTO t VALUES (1, 'a')", &[])
        .unwrap();
    session.execute("COMMIT", &[]).unwrap();
}

fn seed_database(path: &Path) {
    seed_database_with_layout(path, None);
}

#[test]
fn upgrade_publishes_a_verified_copy_and_keeps_the_source() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    let dest = root.path().join("dest");
    seed_database(&source);
    let before = directory_bytes(&source);
    let report = Database::upgrade_catalog(&source, &dest).unwrap();
    assert_eq!(report.table_count, 1);
    // An existing destination is never written over.
    assert!(Database::upgrade_catalog(&source, &dest).is_err());
    assert_eq!(Database::inspect_catalog(&source).unwrap().table_count, 1);
    assert_eq!(
        directory_bytes(&source),
        before,
        "upgrade must leave the source byte-identical"
    );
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

#[test]
fn inspection_is_non_mutating_and_aliases_are_rejected() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    seed_database_with_layout(&source, Some(StorageLayout::FilePerPartition));
    let before = directory_bytes(&source);

    let report = Database::inspect_catalog(&source).unwrap();
    assert_eq!(report.table_count, 1);
    assert_eq!(
        directory_bytes(&source),
        before,
        "inspection must not modify the source"
    );

    // Opening the source directly would run orphan cleanup over the partition
    // directory; inspection must pin and copy that directory instead.
    let orphan = source.join("chunks").join("part_99.redb");
    std::fs::write(&orphan, b"orphan partition bytes").unwrap();
    let with_orphan = directory_bytes(&source);
    assert_eq!(Database::inspect_catalog(&source).unwrap().table_count, 1);
    assert_eq!(
        directory_bytes(&source),
        with_orphan,
        "inspection must preserve orphan partition files"
    );
    std::fs::remove_file(&orphan).unwrap();
    assert_eq!(directory_bytes(&source), before);

    // Source aliases and destinations containing the source are refused.
    assert!(Database::upgrade_catalog(&source, &source).is_err());
    assert!(Database::upgrade_catalog(&source, source.join("nested")).is_err());
    assert!(!source.join("nested").exists());
    assert_eq!(directory_bytes(&source), before);

    // A nonempty target is refused before anything is written.
    let occupied = root.path().join("occupied");
    std::fs::create_dir(&occupied).unwrap();
    std::fs::write(occupied.join("keep.txt"), b"x").unwrap();
    assert!(Database::upgrade_catalog(&source, &occupied).is_err());
    assert!(occupied.join("keep.txt").is_file());
    assert_eq!(directory_bytes(&source), before);

    // An empty existing directory is a valid target.
    let empty = root.path().join("empty");
    std::fs::create_dir(&empty).unwrap();
    assert_eq!(
        Database::upgrade_catalog(&source, &empty)
            .unwrap()
            .table_count,
        1
    );
    assert_eq!(directory_bytes(&source), before);

    // A leftover interrupted staging directory is reported and not reused.
    let dest = root.path().join("after_leftover");
    let partial = root.path().join("after_leftover.upgrade-partial");
    std::fs::create_dir(&partial).unwrap();
    std::fs::write(partial.join("marker"), b"owned").unwrap();
    assert!(Database::upgrade_catalog(&source, &dest).is_err());
    assert!(!dest.exists());
    assert_eq!(std::fs::read(partial.join("marker")).unwrap(), b"owned");
    assert_eq!(directory_bytes(&source), before);
}

fn set_tree_readonly(root: &Path, readonly: bool) {
    fn walk(_root: &Path, dir: &Path, readonly: bool) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_dir() {
                walk(_root, &path, readonly);
            }
            let mut permissions = std::fs::metadata(&path).unwrap().permissions();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let is_dir = path.is_dir();
                let mode = match (is_dir, readonly) {
                    (true, true) => 0o500,
                    (true, false) => 0o700,
                    (false, true) => 0o400,
                    (false, false) => 0o600,
                };
                permissions.set_mode(mode);
            }
            #[cfg(not(unix))]
            {
                if path.is_file() {
                    permissions.set_readonly(readonly);
                }
            }
            std::fs::set_permissions(&path, permissions).unwrap();
        }
    }
    walk(root, root, readonly);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut permissions = std::fs::metadata(root).unwrap().permissions();
        permissions.set_mode(if readonly { 0o500 } else { 0o700 });
        std::fs::set_permissions(root, permissions).unwrap();
    }
}

#[test]
fn inspection_and_upgrade_work_on_a_read_only_source_without_writing_it() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("readonly-source");
    let dest = root.path().join("readonly-upgraded");
    seed_database(&source);
    let before = directory_bytes(&source);
    set_tree_readonly(&source, true);
    let inspected = Database::inspect_catalog(&source);
    let upgraded = inspected.and_then(|_| Database::upgrade_catalog(&source, &dest));
    set_tree_readonly(&source, false);
    let report = upgraded.expect("read-only source must be inspectable and copyable");
    assert_eq!(report.table_count, 1);
    assert_eq!(directory_bytes(&source), before);
    let db = Database::open(&dest).unwrap();
    let mut session = db.session().unwrap();
    let rows = session
        .query("SELECT id FROM t", &[])
        .unwrap()
        .into_rows()
        .unwrap();
    assert_eq!(rows[0].values[0], Value::Int64(1));
}

#[test]
fn upgrade_rejects_destination_only_partition_data() {
    use trixdb_storage::Storage;

    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    let dest = root.path().join("dest");
    seed_database(&source);
    let before = directory_bytes(&source);
    {
        let storage = Storage::redb(&dest).unwrap();
        storage.ensure_partition(99).unwrap();
        let mut txn = storage.begin().unwrap();
        txn.put(99, b"stray-partition-key".to_vec(), b"data".to_vec());
        txn.commit().unwrap();
        storage.close().unwrap();
    }
    let dest_before = directory_bytes(&dest);
    assert!(Database::upgrade_catalog(&source, &dest).is_err());
    assert_eq!(directory_bytes(&source), before);
    assert_eq!(
        directory_bytes(&dest),
        dest_before,
        "a rejected destination is untouched"
    );
}



