//! P3.1/P3.2 visitor scan tests: peeking merge correctness across edge
//! permutations, early termination, error propagation, snapshot stability.

use trixdb_storage::Visit;
use trixdb_storage::{KvPair, Storage};

fn key(bytes: &[u8]) -> Vec<u8> {
    bytes.to_vec()
}

fn collect_range(
    txn: &trixdb_storage::Transaction,
    start: &[u8],
    end: &[u8],
) -> Result<Vec<KvPair>, trixdb_core::DbError> {
    let mut out = Vec::new();
    txn.scan_visit(0, start, end, &mut |k, v| {
        out.push((k.to_vec(), v.to_vec()));
        Ok(Visit::Continue)
    })?;
    Ok(out)
}

fn collect_limited(
    txn: &trixdb_storage::Transaction,
    start: &[u8],
    end: &[u8],
    limit: usize,
) -> Result<Vec<KvPair>, trixdb_core::DbError> {
    let mut out = Vec::new();
    txn.scan_visit(0, start, end, &mut |k, v| {
        out.push((k.to_vec(), v.to_vec()));
        if out.len() >= limit {
            Ok(Visit::Stop)
        } else {
            Ok(Visit::Continue)
        }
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

fn merged_equal_to_eager(storage: &Storage, writes: &[(u8, Option<u8>)], start: u8, end: u8) {
    // The visitor merge must produce exactly what the eager materializing
    // scan produces, for the same overlay state.
    let mut txn = storage.begin().unwrap();
    for (k, op) in writes {
        match op {
            Some(v) => txn.put(0, key(&[*k]), vec![*v]),
            None => txn.delete(0, key(&[*k])),
        }
    }
    let mut streamed = Vec::new();
    txn.scan_visit(0, &[start], &[end], &mut |k, v| {
        streamed.push((k.to_vec(), v.to_vec()));
        Ok(Visit::Continue)
    })
    .unwrap();
    let eager = txn.scan(0, &[start], &[end]).unwrap();
    assert_eq!(streamed, eager, "writes={writes:?} range=[{start},{end})");
}

#[test]
fn merge_matches_eager_across_permutations() {
    // Base rows at 10, 20, 30, 40.
    let storage = storage_with_rows(&[(10, 1), (20, 2), (30, 3), (40, 4)]);
    // Overlay permutations: before-first, between keys, exact overwrites,
    // tombstones on present and absent keys, after-last.
    let scenarios: Vec<Vec<(u8, Option<u8>)>> = vec![
        vec![],                             // empty overlay
        vec![(5, Some(9))],                 // before first
        vec![(50, Some(9))],                // after last
        vec![(20, Some(99))],               // exact overwrite
        vec![(20, None)],                   // tombstone on present
        vec![(25, None)],                   // tombstone on absent
        vec![(15, Some(7)), (25, Some(8))], // insertions between
        vec![(10, None), (40, None)],       // both ends tombstoned
        vec![
            (10, Some(1)),
            (20, None),
            (25, Some(5)),
            (30, Some(3)),
            (45, Some(6)),
        ],
        vec![(20, Some(2)), (20, None)], // put-then-delete same key: last wins
    ];
    for writes in &scenarios {
        for (start, end) in [
            (0u8, 255u8),
            (10, 41),
            (20, 31),
            (11, 39),
            (21, 21),
            (30, 30),
        ] {
            merged_equal_to_eager(&storage, writes, start, end);
        }
    }
}

#[test]
fn empty_range_produces_nothing() {
    let storage = storage_with_rows(&[(10, 1), (20, 2)]);
    let txn = storage.begin().unwrap();
    assert!(collect_range(&txn, b"\x1e", b"\x1e").unwrap().is_empty());
    assert!(collect_range(&txn, b"\x1f", b"\x1e").unwrap().is_empty());
}

#[test]
fn stop_after_one_terminates() {
    let storage = storage_with_rows(&[(10, 1), (20, 2), (30, 3), (40, 4)]);
    let txn = storage.begin().unwrap();
    let rows = collect_limited(&txn, b"\x00", b"\xff", 1).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, key(&[10]));
    // Two rows then stop.
    let rows = collect_limited(&txn, b"\x00", b"\xff", 2).unwrap();
    assert_eq!(rows.len(), 2);
}

#[test]
fn stop_inside_overlay_drain() {
    // Overlay rows beyond the last base key: stopping there must not walk
    // the remaining overlay either.
    let storage = storage_with_rows(&[(10, 1)]);
    let mut txn = storage.begin().unwrap();
    for k in [20u8, 30, 40, 50] {
        txn.put(0, key(&[k]), vec![k]);
    }
    let rows = collect_limited(&txn, b"\x00", b"\xff", 3).unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[2].0, key(&[30]));
}

#[test]
fn errors_propagate_once() {
    let storage = storage_with_rows(&[(10, 1), (20, 2), (30, 3)]);
    let txn = storage.begin().unwrap();
    let mut calls = 0;
    let result = txn.scan_visit(0, b"\x00", b"\xff", &mut |_k, _v| {
        calls += 1;
        if calls == 2 {
            return Err(trixdb_core::DbError::Internal("injected".into()));
        }
        Ok(Visit::Continue)
    });
    let error = result.unwrap_err();
    assert!(format!("{error}").contains("injected"));
    // No further visitor calls after the error.
    assert_eq!(calls, 2);
}

#[test]
fn snapshot_stability_during_walk() {
    // Rows committed after the walking transaction's snapshot are invisible,
    // and the walk itself stays consistent.
    let storage = storage_with_rows(&[(10, 1), (20, 2)]);
    let walker = storage.begin().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut writer = storage.begin().unwrap();
        writer.put(0, key(&[15]), vec![9]);
        writer.put(0, key(&[25]), vec![9]);
        writer.commit().await.unwrap();
    });
    let rows = collect_range(&walker, b"\x00", b"\xff").unwrap();
    assert_eq!(rows.len(), 2, "old snapshot must not see newer commits");
}

#[test]
fn redb_backend_streams_natively() {
    // The redb visitor walks the range cursor without materializing: prove
    // correctness including early stop on the persistent backend.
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
    let rows = collect_limited(&txn, b"\x00", b"\xff", 3).unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].0, key(&[0]));
    assert_eq!(rows[2].0, key(&[2]));
    // Full walk sees everything in order.
    let all = collect_range(&txn, b"\x00", b"\xff").unwrap();
    assert_eq!(all.len(), 100);
    for (index, pair) in all.iter().enumerate() {
        assert_eq!(pair.0, key(&[index as u8]));
    }
}
