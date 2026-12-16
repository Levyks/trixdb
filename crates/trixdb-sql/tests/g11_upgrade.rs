//! Copy upgrade from a hand-written legacy store: the interrupted column
//! format, v1 rows, no catalog header and no uniqueness guard (G11.C).

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb_catalog::{CATALOG_MAJOR, inspect_catalog};
use trixdb_core::Value;
use trixdb_rowstore::unique_index_guard_key;
use trixdb_sql::{Engine, SessionConfig, upgrade_database_catalog};
use trixdb_storage::{Storage, key_codec};

fn field(out: &mut Vec<u8>, tag: u8, payload: &[u8]) {
    out.push(tag);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
}

fn list(items: &[Vec<u8>]) -> Vec<u8> {
    let mut out = (items.len() as u32).to_be_bytes().to_vec();
    for item in items {
        out.extend_from_slice(&(item.len() as u32).to_be_bytes());
        out.extend_from_slice(item);
    }
    out
}

fn column(name: &str, data_type: &[u8], nullable: bool, declared: Option<&str>) -> Vec<u8> {
    let mut out = Vec::new();
    field(&mut out, 1, name.as_bytes());
    field(&mut out, 2, data_type);
    field(&mut out, 3, &[u8::from(nullable)]);
    field(&mut out, 4, &[0]);
    if let Some(declared) = declared {
        field(&mut out, 7, declared.as_bytes());
    }
    out
}

/// `S.T (ID integer primary key, NAME varchar(10) unique)`, table id 1.
fn table_record() -> Vec<u8> {
    let mut index_column = Vec::new();
    field(&mut index_column, 1, &1u32.to_be_bytes());
    field(&mut index_column, 2, &[0]);
    let mut index = Vec::new();
    field(&mut index, 1, &1u32.to_be_bytes());
    field(&mut index, 2, b"T_NAME");
    field(&mut index, 3, &list(&[index_column]));
    field(&mut index, 4, &[1]);
    let mut creation = Vec::new();
    field(&mut creation, 1, &[1]);
    field(&mut creation, 2, b"S");
    field(&mut creation, 3, &[1]);
    let mut out = vec![1, 1];
    field(&mut out, 1, &1u32.to_be_bytes());
    field(&mut out, 2, b"S");
    field(&mut out, 3, b"T");
    field(
        &mut out,
        4,
        &list(&[
            column("ID", &[2], false, None),
            column("NAME", &[4, 1, 0, 0, 0, 10], true, Some("varchar(10)")),
        ]),
    );
    field(&mut out, 5, &0u32.to_be_bytes());
    field(&mut out, 6, &list(&[index]));
    field(&mut out, 8, &creation);
    out
}

fn legacy_store(with_index_entry: bool) -> Storage {
    let storage = Storage::in_memory().unwrap();
    let mut txn = storage.begin().unwrap();
    txn.put(0, key_codec::meta_table_catalog_key(1), table_record());
    txn.put(
        0,
        key_codec::meta_name_index_key("S", "T"),
        1u32.to_be_bytes().to_vec(),
    );
    let id = [Value::Int64(7)];
    // Row format v1: (7, 'a').
    txn.put(
        0,
        key_codec::row_key(1, &id),
        b"\x01\x02\x02\x0e\x05\x01a".to_vec(),
    );
    if with_index_entry {
        let name = [Value::Varchar("a".into())];
        txn.put(
            0,
            key_codec::index_key(1, 1, &name, &[false], &id),
            Vec::new(),
        );
    }
    txn.commit().unwrap();
    storage
}

#[test]
fn legacy_store_is_copied_rebuilt_and_left_untouched() {
    let source = legacy_store(true);
    let guard = unique_index_guard_key(1, 1, &[Value::Varchar("a".into())]);
    let dest = Storage::in_memory().unwrap();
    let report = upgrade_database_catalog(&source, &dest).unwrap();
    assert_eq!(report.header.major, CATALOG_MAJOR);
    assert_eq!(report.table_count, 1);
    assert!(!report.incomplete_copy);

    let before = inspect_catalog(&source).unwrap();
    assert!(before.legacy_v1_format);
    assert!(source.begin().unwrap().get(0, &guard).unwrap().is_none());
    assert!(dest.begin().unwrap().get(0, &guard).unwrap().is_some());

    let engine = Engine::new(dest).unwrap();
    let mut config = SessionConfig::oracle();
    config.schema = "S".into();
    let mut session = engine.session(config);
    let rows = session
        .query("SELECT id FROM t WHERE name = 'a'", &[])
        .unwrap()
        .into_rows()
        .unwrap();
    assert_eq!(rows[0].values[0], Value::Int64(7));
    assert!(
        session
            .execute("INSERT INTO t VALUES (8, 'a')", &[])
            .is_err()
    );
}

#[test]
fn upgrade_refuses_inconsistent_sources_and_occupied_destinations() {
    let missing_entry = legacy_store(false);
    let dest = Storage::in_memory().unwrap();
    assert!(upgrade_database_catalog(&missing_entry, &dest).is_err());
    // What was staged is marked incomplete and cannot be opened or reused.
    assert!(inspect_catalog(&dest).unwrap().incomplete_copy);
    assert!(Engine::new(dest.clone()).is_err());

    let source = legacy_store(true);
    let occupied = legacy_store(true);
    assert!(upgrade_database_catalog(&source, &occupied).is_err());
}

#[test]
fn same_count_index_corruption_is_detected() {
    let source = legacy_store(true);
    // Replace the one correct index entry with an unrelated key of the same
    // count, so cardinality alone cannot detect the corruption.
    let mut cleanup = source.begin().unwrap();
    let id = [Value::Int64(7)];
    let correct = key_codec::index_key(1, 1, &[Value::Varchar("a".into())], &[false], &id);
    let wrong = key_codec::index_key(1, 1, &[Value::Varchar("b".into())], &[false], &id);
    cleanup.delete(0, correct);
    cleanup.put(0, wrong, Vec::new());
    cleanup.commit().unwrap();

    let dest = Storage::in_memory().unwrap();
    let error = upgrade_database_catalog(&source, &dest).expect_err("corrupt index must fail");
    assert!(error.to_string().contains("index"), "{error}");
    assert!(inspect_catalog(&dest).unwrap().incomplete_copy);
}


use trixdb_sql::EngineExt as _;
