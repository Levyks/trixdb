//! Every way to read a table's rows returns the same rows: the raw key range,
//! the pulled and the pushed scan at each projection, and SQL over them.

use std::sync::Arc;

use trixdb_core::{PartitionMeta, Value};
use trixdb_executor::LazyScan;
use trixdb_ir::access::AccessPath;
use trixdb_sql::{Engine, EngineExt as _, Outcome, Session, SessionConfig};
use trixdb_storage::{FrozenReadView, Visit, key_codec};

const ROWS: i64 = 2_500;

fn one(session: &mut Session, sql: &str) -> Value {
    let Outcome::Rows(cursor) = session.execute(sql, &[]).unwrap().outcome else {
        panic!("expected rows for `{sql}`");
    };
    cursor.into_rows().unwrap().remove(0).values.remove(0)
}

#[test]
fn every_scan_form_reads_the_same_rows() {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE big (id NUMBER PRIMARY KEY, amount NUMBER, label VARCHAR2(40))",
            &[],
        )
        .unwrap();
    let insert = session
        .prepare("INSERT INTO big VALUES (:1, :2, :3)")
        .unwrap();
    let rows: Vec<Vec<Value>> = (1..=ROWS)
        .map(|id| {
            vec![
                Value::Int64(id),
                Value::Int64(id % 500 * 733),
                Value::Varchar(format!("label-{}", id % 97)),
            ]
        })
        .collect();
    session.execute_many(&insert, &rows).unwrap();
    session.commit().unwrap();
    let total: i64 = (1..=ROWS).map(|id| id % 500 * 733).sum();

    let table = engine.catalog().table("DEFAULT", "BIG").unwrap();
    let txn = engine.storage().begin().unwrap();
    let mut decoded = Vec::new();
    txn.scan_visit(
        0,
        &key_codec::row_prefix(table.id),
        &key_codec::row_prefix_end(table.id),
        &mut |_, value| {
            let mut row = Vec::new();
            key_codec::decode_row_into(value, &mut row).unwrap();
            decoded.push(row);
            Ok(Visit::Continue)
        },
    )
    .unwrap();
    assert_eq!(decoded.len(), rows.len(), "raw key range");
    let amount = |row: &[Value]| row[1].as_i64_lossless().expect("an integral amount");
    assert_eq!(decoded.iter().map(|row| amount(row)).sum::<i64>(), total);

    let partitions = vec![PartitionMeta {
        id: 0,
        name: "P0".into(),
        low_bound: i64::MIN,
        high_bound: i64::MAX,
    }];
    let scan = |needed: Option<Vec<bool>>| {
        LazyScan::new(
            Arc::new(FrozenReadView::capture(&txn)),
            Arc::clone(&table),
            partitions.clone(),
            &AccessPath::Full,
            false,
            needed,
            None,
            None,
        )
        .unwrap()
    };
    for needed in [
        None,
        Some(vec![false, true, false]),
        Some(vec![false, false, false]),
    ] {
        let reads_amount = needed.as_ref().is_none_or(|needed| needed[1]);
        let mut pulled = Vec::new();
        let mut source = scan(needed.clone());
        while let Some(row) = source.next_row().unwrap() {
            pulled.push(row.values);
        }
        let mut pushed = Vec::new();
        scan(needed.clone())
            .scan_each(&mut |row| {
                pushed.push(row.values.clone());
                Ok(())
            })
            .unwrap();
        assert_eq!(pulled.len(), rows.len(), "{needed:?}");
        if reads_amount {
            assert_eq!(pulled.iter().map(|row| amount(row)).sum::<i64>(), total);
            assert_eq!(pushed.iter().map(|row| amount(row)).sum::<i64>(), total);
        }
        assert_eq!(pushed.len(), pulled.len(), "{needed:?}");
        if needed.is_none() {
            assert_eq!(pulled, decoded);
            assert_eq!(pushed, decoded);
        }
    }

    assert_eq!(
        one(&mut session, "SELECT COUNT(*) FROM big"),
        Value::Int64(ROWS)
    );
    assert_eq!(
        one(&mut session, "SELECT SUM(amount) FROM big").as_i64_lossless(),
        Some(total)
    );
    let positive = decoded.iter().filter(|row| amount(row) > 0).count();
    assert_eq!(
        one(&mut session, "SELECT COUNT(*) FROM big WHERE amount > 0"),
        Value::Int64(i64::try_from(positive).unwrap())
    );
    assert_eq!(
        one(&mut session, "SELECT SUM(amount) FROM big WHERE amount > 0").as_i64_lossless(),
        Some(total)
    );
}
