//! P3.1.3 FrozenReadView: a captured view must scan byte-identically to the
//! live transaction at capture time, and must not observe any mutation —
//! own-transaction or committed-by-others — made after the capture.

use trixdb_storage::{FrozenReadView, Storage, Visit};

fn forward_rows(view: &FrozenReadView, start: &[u8], end: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut rows = Vec::new();
    view.scan_visit(0, start, end, &mut |k, v| {
        rows.push((k.to_vec(), v.to_vec()));
        Ok(Visit::Continue)
    })
    .unwrap();
    rows
}

fn reverse_rows(view: &FrozenReadView, start: &[u8], end: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut rows = Vec::new();
    view.scan_visit_reverse(0, start, end, &mut |k, v| {
        rows.push((k.to_vec(), v.to_vec()));
        Ok(Visit::Continue)
    })
    .unwrap();
    rows
}

async fn seed_committed(storage: &Storage, base: u8, count: u8) {
    let mut txn = storage.begin().unwrap();
    for i in 0..count {
        txn.put(0, vec![base + i], vec![1, base + i]);
    }
    txn.commit().await.unwrap();
}

#[tokio::test]
async fn frozen_view_matches_live_scan_at_capture() {
    let storage = Storage::in_memory().unwrap();
    seed_committed(&storage, 10, 20).await;
    let mut txn = storage.begin().unwrap();
    // In-flight overlay: replace one committed row, add one new key,
    // delete one committed row.
    txn.put(0, vec![15], vec![9, 9]);
    txn.put(0, vec![40], vec![8, 8]);
    txn.delete(0, vec![12]);

    let frozen = FrozenReadView::capture(&txn);
    let live: Vec<_> = txn.scan(0, &[0], &[255]).unwrap();
    let frozen_scan: Vec<_> = frozen.scan(0, &[0], &[255]).unwrap();
    assert_eq!(live, frozen_scan, "collecting scans must agree");

    let mut live_visit = Vec::new();
    txn.scan_visit(0, &[0], &[255], &mut |k, v| {
        live_visit.push((k.to_vec(), v.to_vec()));
        Ok(Visit::Continue)
    })
    .unwrap();
    assert_eq!(live_visit, forward_rows(&frozen, &[0], &[255]));

    let mut live_rev = Vec::new();
    txn.scan_visit_reverse(0, &[0], &[255], &mut |k, v| {
        live_rev.push((k.to_vec(), v.to_vec()));
        Ok(Visit::Continue)
    })
    .unwrap();
    assert_eq!(live_rev, reverse_rows(&frozen, &[0], &[255]));

    assert_eq!(txn.get(0, &[15]).unwrap(), frozen.get(0, &[15]).unwrap());
    assert_eq!(txn.get(0, &[12]).unwrap(), frozen.get(0, &[12]).unwrap());
    assert_eq!(txn.get(0, &[40]).unwrap(), frozen.get(0, &[40]).unwrap());
}

#[tokio::test]
async fn frozen_view_ignores_own_later_mutations() {
    let storage = Storage::in_memory().unwrap();
    seed_committed(&storage, 10, 10).await;
    let mut txn = storage.begin().unwrap();
    txn.put(0, vec![30], vec![1, 30]);
    let frozen = FrozenReadView::capture(&txn);
    let at_capture = forward_rows(&frozen, &[0], &[255]);

    // Mutate after capture: new key, replacement, delete of a key that
    // existed at capture time.
    txn.put(0, vec![50], vec![2, 50]);
    txn.put(0, vec![30], vec![7, 7]);
    txn.delete(0, vec![11]);

    assert_eq!(
        forward_rows(&frozen, &[0], &[255]),
        at_capture,
        "frozen rows must not change"
    );
    assert_eq!(frozen.get(0, &[30]).unwrap(), Some(vec![1, 30]));
    assert_eq!(frozen.get(0, &[50]).unwrap(), None);
    assert_eq!(frozen.get(0, &[11]).unwrap(), Some(vec![1, 11]));
}

#[tokio::test]
async fn frozen_view_ignores_commits_after_capture() {
    let storage = Storage::in_memory().unwrap();
    seed_committed(&storage, 10, 10).await;
    let txn = storage.begin().unwrap();
    let frozen = FrozenReadView::capture(&txn);
    let at_capture = forward_rows(&frozen, &[0], &[255]);
    drop(txn);

    // Another transaction commits rows into the scanned range.
    let mut other = storage.begin().unwrap();
    other.put(0, vec![20], vec![3, 20]);
    other.put(0, vec![60], vec![3, 60]);
    other.commit().await.unwrap();

    assert_eq!(
        forward_rows(&frozen, &[0], &[255]),
        at_capture,
        "snapshot isolation must hide later commits"
    );
    assert_eq!(frozen.get(0, &[20]).unwrap(), None);
}

#[tokio::test]
async fn frozen_view_survives_origin_transaction_commit() {
    let storage = Storage::in_memory().unwrap();
    seed_committed(&storage, 10, 10).await;
    let mut txn = storage.begin().unwrap();
    txn.put(0, vec![30], vec![1, 30]);
    let frozen = FrozenReadView::capture(&txn);
    let at_capture = forward_rows(&frozen, &[0], &[255]);
    // The originating transaction commits and drops; the frozen overlay
    // copy must still read exactly as captured.
    txn.commit().await.unwrap();
    assert_eq!(forward_rows(&frozen, &[0], &[255]), at_capture);
    assert_eq!(frozen.get(0, &[30]).unwrap(), Some(vec![1, 30]));
}

#[tokio::test]
async fn frozen_view_empty_ranges_and_bounds() {
    let storage = Storage::in_memory().unwrap();
    seed_committed(&storage, 10, 10).await;
    let txn = storage.begin().unwrap();
    let frozen = FrozenReadView::capture(&txn);
    assert!(forward_rows(&frozen, &[200], &[210]).is_empty());
    assert!(frozen.scan(0, &[200], &[210]).unwrap().is_empty());
    // start >= end is empty, never an error.
    assert!(frozen.scan(0, &[100], &[50]).unwrap().is_empty());
    assert!(forward_rows(&frozen, &[100], &[50]).is_empty());
    // Boundary exclusivity matches: [start, end).
    let rows = forward_rows(&frozen, &[10], &[12]);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].0, vec![10u8]);
    assert_eq!(rows[1].0, vec![11u8]);
}
