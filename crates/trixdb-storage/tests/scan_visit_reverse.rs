//! Reverse visitor scan tests (P3.1.3): the descending overlay merge must
//! be the exact reverse of the forward merge in every overlay permutation,
//! with early termination never touching the remainder of either source.

use trixdb_storage::Visit;
use trixdb_storage::{KvPair, Storage};

fn key(bytes: &[u8]) -> Vec<u8> {
    bytes.to_vec()
}

fn collect_reverse(
    txn: &trixdb_storage::Transaction,
    start: &[u8],
    end: &[u8],
) -> Result<Vec<KvPair>, trixdb_core::DbError> {
    let mut out = Vec::new();
    txn.scan_visit_reverse(0, start, end, &mut |k, v| {
        out.push((k.to_vec(), v.to_vec()));
        Ok(Visit::Continue)
    })?;
    Ok(out)
}

fn storage_with_rows(rows: &[(u8, u8)]) -> Storage {
    let storage = Storage::in_memory().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut txn = storage.begin().unwrap();
        for (k, v) in rows {
            txn.put(0, key(&[*k]), vec![*v]);
        }
        txn.commit().await.unwrap();
    });
    storage
}

fn reverse_is_exact_mirror(storage: &Storage, writes: &[(u8, Option<u8>)], start: u8, end: u8) {
    let mut txn = storage.begin().unwrap();
    for (k, op) in writes {
        match op {
            Some(v) => txn.put(0, key(&[*k]), vec![*v]),
            None => txn.delete(0, key(&[*k])),
        }
    }
    let reverse = collect_reverse(&txn, &[start], &[end]).unwrap();
    let eager = txn.scan(0, &[start], &[end]).unwrap();
    let mut mirrored = eager;
    mirrored.reverse();
    assert_eq!(reverse, mirrored, "writes={writes:?} range=[{start},{end})");
    // And it is strictly descending.
    assert!(reverse.windows(2).all(|pair| pair[0].0 > pair[1].0));
}

#[test]
fn reverse_merge_matches_eager_mirror_across_permutations() {
    // Base rows at 10, 20, 30, 40 — same fixture as the forward suite.
    let storage = storage_with_rows(&[(10, 1), (20, 2), (30, 3), (40, 4)]);

    // No overlay at all.
    reverse_is_exact_mirror(&storage, &[], 0, 50);
    // Overlay put between base keys.
    reverse_is_exact_mirror(&storage, &[(15, Some(9))], 0, 50);
    // Overlay put replacing a base row.
    reverse_is_exact_mirror(&storage, &[(20, Some(9))], 0, 50);
    // Overlay tombstone suppressing a base row.
    reverse_is_exact_mirror(&storage, &[(20, None)], 0, 50);
    // Overlay entries beyond every base key on both sides.
    reverse_is_exact_mirror(&storage, &[(5, Some(9)), (45, Some(8))], 0, 50);
    // Mixed storm covering every interaction at once.
    reverse_is_exact_mirror(
        &storage,
        &[
            (5, Some(9)),
            (10, None),
            (15, Some(7)),
            (20, Some(6)),
            (30, None),
            (45, Some(8)),
        ],
        0,
        50,
    );
    // Range cropping: start inclusive, end exclusive, in both directions.
    reverse_is_exact_mirror(&storage, &[(15, Some(9))], 10, 40);
    reverse_is_exact_mirror(&storage, &[(15, Some(9))], 11, 40);
    reverse_is_exact_mirror(&storage, &[(15, Some(9))], 10, 39);
    // Empty ranges.
    reverse_is_exact_mirror(&storage, &[(15, Some(9))], 20, 20);
    reverse_is_exact_mirror(&storage, &[(15, Some(9))], 30, 20);
    // Range excluding every base row but including overlay rows.
    reverse_is_exact_mirror(&storage, &[(12, Some(9)), (18, Some(8))], 11, 19);
}

#[test]
fn reverse_stop_terminates_without_touching_remainder() {
    let storage = storage_with_rows(&[(10, 1), (20, 2), (30, 3), (40, 4)]);
    let txn = storage.begin().unwrap();
    let mut out = Vec::new();
    txn.scan_visit_reverse(0, &[0], &[50], &mut |k, v| {
        out.push((k.to_vec(), v.to_vec()));
        if out.len() >= 2 {
            Ok(Visit::Stop)
        } else {
            Ok(Visit::Continue)
        }
    })
    .unwrap();
    // The two GREATEST keys, in descending order, and nothing else.
    assert_eq!(
        out,
        vec![(key(&[40]), vec![4u8]), (key(&[30]), vec![3u8])],
        "reverse walk must start at the greatest key"
    );
}

#[test]
fn reverse_walk_covers_many_keys_exactly_once() {
    // 300 rows straddle any conceivable internal chunk or leaf boundary.
    let rows: Vec<(u8, u8)> = Vec::new();
    drop(rows);
    let storage = Storage::in_memory().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut txn = storage.begin().unwrap();
        for i in 0u32..300 {
            txn.put(0, i.to_be_bytes().to_vec(), vec![(i % 251) as u8]);
        }
        txn.commit().await.unwrap();
    });
    let txn = storage.begin().unwrap();
    let mut out = Vec::new();
    txn.scan_visit_reverse(0, &[0, 0, 0, 0], &[255, 255, 255, 255], &mut |k, v| {
        out.push((k.to_vec(), v.to_vec()));
        Ok(Visit::Continue)
    })
    .unwrap();
    assert_eq!(out.len(), 300);
    for (index, (key, _)) in out.iter().enumerate() {
        let expected = (299 - index as u32).to_be_bytes().to_vec();
        assert_eq!(*key, expected, "position {index}");
    }
}

#[test]
fn reverse_overlay_only_range_emits_descending() {
    // Overlay rows inside a range that contains no base rows at all still
    // emit in descending order through the drain path.
    let storage = storage_with_rows(&[(10, 1), (40, 4)]);
    let mut txn = storage.begin().unwrap();
    txn.put(0, key(&[22]), vec![9u8]);
    txn.put(0, key(&[25]), vec![8u8]);
    txn.put(0, key(&[21]), vec![7u8]);
    let out = collect_reverse(&txn, &[11], &[39]).unwrap();
    assert_eq!(
        out.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>(),
        vec![key(&[25]), key(&[22]), key(&[21])]
    );
}

#[test]
fn redb_backend_reverse_streams_natively() {
    // The persistent backend's reverse visitor must walk the range cursor
    // backwards without materializing — same mirror contract as memory.
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::redb(dir.path().join("db")).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut txn = storage.begin().unwrap();
        for k in 0..100u8 {
            txn.put(0, key(&[k]), vec![k]);
        }
        txn.commit().await.unwrap();
    });
    let txn = storage.begin().unwrap();
    let mut out = Vec::new();
    txn.scan_visit_reverse(0, b"\x00", b"\xff", &mut |k, v| {
        out.push((k.to_vec(), v.to_vec()));
        if out.len() >= 3 {
            Ok(Visit::Stop)
        } else {
            Ok(Visit::Continue)
        }
    })
    .unwrap();
    assert_eq!(out.len(), 3);
    assert_eq!(out[0].0, key(&[99]));
    assert_eq!(out[2].0, key(&[97]));
}
