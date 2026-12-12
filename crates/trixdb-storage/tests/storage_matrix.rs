use std::cmp::Ordering;
use std::sync::Arc;

use rust_decimal::Decimal;
use trixdb_core::Value;
use trixdb_storage::key_codec::{encode_composite_key, encode_key_component};
use trixdb_storage::{OrderedKv, RedbKv, Storage};

struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn assert_order<T: Ord>(a: T, b: T, va: Value, vb: Value) {
    assert_eq!(
        a.cmp(&b),
        encode_key_component(&va, false).cmp(&encode_key_component(&vb, false)),
        "value ordering disagreed with key bytes"
    );
}

#[test]
fn key_order_property_matrix() {
    let mut rng = XorShift(0x243f_6a88_85a3_08d3);

    for _ in 0..1_000 {
        let a = rng.next() as i64;
        let b = rng.next() as i64;
        assert_order(a, b, Value::Int64(a), Value::Int64(b));
        assert_order(a, b, Value::Timestamp(a), Value::Timestamp(b));
    }

    for _ in 0..1_000 {
        let mut a = f64::from_bits(rng.next());
        let mut b = f64::from_bits(rng.next());
        while a.is_nan() {
            a = f64::from_bits(rng.next());
        }
        while b.is_nan() {
            b = f64::from_bits(rng.next());
        }
        // SQL treats negative zero as equal to positive zero even though f64::cmp
        // is not total; total_cmp is the intended deterministic key order here.
        assert_eq!(
            a.total_cmp(&b),
            encode_key_component(&Value::Float64(a), false)
                .cmp(&encode_key_component(&Value::Float64(b), false))
        );
    }

    for _ in 0..1_000 {
        let a = Decimal::new(rng.next() as i64, rng.below(11) as u32);
        let b = Decimal::new(rng.next() as i64, rng.below(11) as u32);
        assert_order(a, b, Value::Decimal(a), Value::Decimal(b));
    }

    for _ in 0..1_000 {
        let make = |rng: &mut XorShift| {
            let len = rng.below(12) as usize;
            (0..len)
                .map(|_| char::from_u32(rng.below(8) as u32).unwrap())
                .collect::<String>()
        };
        let a = make(&mut rng);
        let b = make(&mut rng);
        assert_order(a.clone(), b.clone(), Value::Varchar(a), Value::Varchar(b));
    }
}

#[test]
fn composite_keys_nulls_and_descending_columns_preserve_order() {
    let cases = [
        (
            vec![Value::Null, Value::Int64(1)],
            vec![Value::Int64(i64::MIN), Value::Int64(1)],
            Ordering::Less,
        ),
        (
            vec![Value::Int64(1), Value::Null],
            vec![Value::Int64(1), Value::Int64(0)],
            Ordering::Less,
        ),
        (
            vec![Value::Int64(1), Value::Int64(2)],
            vec![Value::Int64(2), Value::Int64(0)],
            Ordering::Less,
        ),
    ];
    for (a, b, expected) in cases {
        assert_eq!(
            encode_composite_key(&a, &[false, false])
                .cmp(&encode_composite_key(&b, &[false, false])),
            expected
        );
    }

    // Invert only the second column. Equal first keys then sort 2 before 1.
    let a = vec![Value::Int64(1), Value::Int64(2)];
    let b = vec![Value::Int64(1), Value::Int64(1)];
    assert_eq!(
        encode_composite_key(&a, &[false, true]).cmp(&encode_composite_key(&b, &[false, true])),
        Ordering::Less
    );
    assert_eq!(
        encode_composite_key(&a, &[false, false]).cmp(&encode_composite_key(&b, &[false, false])),
        Ordering::Greater
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn redb_group_commits_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    {
        let storage = Storage::redb(&path).unwrap();
        let mut tasks = Vec::new();
        for i in 0..32u8 {
            let storage = storage.clone();
            tasks.push(tokio::spawn(async move {
                let mut txn = storage.begin().unwrap();
                txn.put(0, vec![1, i], vec![i]);
                txn.commit().await
            }));
        }
        for task in tasks {
            task.await.unwrap().unwrap();
        }
        storage.close().unwrap();
        drop(storage);
    }

    let storage = Storage::redb(&path).unwrap();
    let snapshot = storage.kv().snapshot().unwrap();
    for i in 0..32u8 {
        assert_eq!(snapshot.get(0, &[1, i]).unwrap(), Some(vec![i]));
    }
}

#[tokio::test]
async fn redb_storage_reopens_after_drop_without_explicit_close() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    {
        let storage = Storage::redb(&path).unwrap();
        let mut txn = storage.begin().unwrap();
        txn.put(0, b"reopen".to_vec(), b"yes".to_vec());
        txn.commit().await.unwrap();
        // No close(): dropping the final Storage clone must signal and join
        // the coordinator and synchronously close redb handles.
        drop(storage);
    }

    let storage = Storage::redb(&path).unwrap();
    let snapshot = storage.kv().snapshot().unwrap();
    assert_eq!(snapshot.get(0, b"reopen").unwrap(), Some(b"yes".to_vec()));
    storage.close().unwrap();
}

#[test]
fn dropped_redb_partition_file_unlinks_after_last_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let kv = Arc::new(RedbKv::open(&path).unwrap());
    kv.ensure_partition(1).unwrap();
    kv.apply_batch(&[(
        1,
        vec![(b"k".to_vec(), trixdb_storage::WriteOp::Put(b"v".to_vec()))],
    )])
    .unwrap();
    let part_path = path.join("chunks").join("part_1.redb");
    assert!(part_path.exists());

    let snapshot = kv.snapshot().unwrap();
    kv.mark_partition_dropped(1).unwrap();
    // The active read snapshot pins the file handle/path through PartitionHandle.
    assert_eq!(snapshot.get(1, b"k").unwrap(), Some(b"v".to_vec()));
    drop(snapshot);

    assert!(
        !part_path.exists(),
        "partition file should unlink after the last snapshot drops"
    );
}
