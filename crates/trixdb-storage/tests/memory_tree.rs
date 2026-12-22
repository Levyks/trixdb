//! M1 oracle tests: the persistent B+ tree is verified against a `BTreeMap`
//! oracle at every capacity boundary, with structural invariants checked
//! after operations and historical roots pinned across later mutation.

use std::collections::BTreeMap;
use std::sync::Arc;

use trixdb_storage::memory_tree::{BRANCH_CAPACITY, LEAF_CAPACITY, Tree};

type Oracle = BTreeMap<Arc<[u8]>, Arc<[u8]>>;
type Entries = Vec<(Arc<[u8]>, Arc<[u8]>)>;

fn bytes(values: &[u8]) -> Arc<[u8]> {
    values.iter().copied().collect()
}

fn key(index: u64) -> Arc<[u8]> {
    index.to_be_bytes().into()
}

fn oracle_scan(oracle: &Oracle, start: &[u8], end: &[u8]) -> Entries {
    oracle
        .iter()
        .filter(|(key, _)| key.as_ref() >= start && key.as_ref() < end)
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

fn assert_scan(tree: &Tree, oracle: &Oracle, start: &[u8], end: &[u8]) {
    let got: Vec<_> = tree.scan(start, end).collect();
    let want = oracle_scan(oracle, start, end);
    assert_eq!(got.len(), want.len(), "scan length {start:?}..{end:?}");
    for (g, w) in got.iter().zip(want.iter()) {
        assert_eq!(g.key(), w.0.as_ref());
        assert_eq!(g.value(), w.1.as_ref());
    }
}

fn assert_matches_oracle(tree: &Tree, oracle: &Oracle) {
    assert_eq!(tree.len(), oracle.len());
    tree.check_invariants().expect("invariants hold");
    for (key, value) in oracle {
        assert_eq!(tree.get(key), Some(value.as_ref()), "get {key:?}");
    }
    let full: Vec<_> = tree.scan(&[], &[0xff; 512]).collect();
    assert_eq!(full.len(), oracle.len(), "full scan covers everything");
}

/// Boundary-focused fill: exactly at, below and above leaf capacity, and
/// deep enough to force branch splits.
/// What a tree should hold.
type Model = BTreeMap<Vec<u8>, Vec<u8>>;

#[test]
fn boundary_fills_match_oracle() {
    for target in [
        1usize,
        LEAF_CAPACITY - 1,
        LEAF_CAPACITY,
        LEAF_CAPACITY + 1,
        LEAF_CAPACITY * BRANCH_CAPACITY / 2,
        LEAF_CAPACITY * 3,
    ] {
        let mut tree = Tree::new();
        let mut oracle = BTreeMap::new();
        for index in 0..target as u64 {
            tree.insert(key(index), key(index * 7));
            oracle.insert(key(index), key(index * 7));
            tree.check_invariants().expect("invariants after insert");
        }
        assert_matches_oracle(&tree, &oracle);
    }
}

#[test]
fn reverse_and_random_writes_match_oracle() {
    let mut tree = Tree::new();
    let mut oracle = BTreeMap::new();
    for index in (0..500u64).rev() {
        tree.insert(key(index), key(index));
        oracle.insert(key(index), key(index));
    }
    assert_matches_oracle(&tree, &oracle);

    // Random overwrites: same key repeatedly replaced, no growth.
    let mut xorshift = 0x1234_5678_9abc_def0u64;
    for _ in 0..2000 {
        xorshift ^= xorshift << 13;
        xorshift ^= xorshift >> 7;
        xorshift ^= xorshift << 17;
        let index = xorshift % 500;
        tree.insert(key(index), key(xorshift));
        oracle.insert(key(index), key(xorshift));
    }
    assert_matches_oracle(&tree, &oracle);
}

#[test]
fn deletion_to_empty_matches_oracle() {
    let mut tree = Tree::new();
    let mut oracle = BTreeMap::new();
    for index in 0..800u64 {
        tree.insert(key(index), key(index));
        oracle.insert(key(index), key(index));
    }
    // Delete in a stride pattern that hits every leaf repeatedly, forcing
    // borrows and merges at every level.
    let mut remaining: Vec<u64> = (0..800).collect();
    let mut stride = 1usize;
    while !remaining.is_empty() {
        let mut next = Vec::new();
        for (position, index) in remaining.iter().enumerate() {
            if position % stride == 0 {
                tree.remove(&key(*index));
                oracle.remove(&key(*index));
                tree.check_invariants().expect("invariants after delete");
            } else {
                next.push(*index);
            }
        }
        remaining = next;
        stride += 1;
    }
    assert!(tree.is_empty());
    assert_matches_oracle(&tree, &oracle);
    // Missing deletes are no-ops.
    tree.remove(&key(9999));
    tree.check_invariants().unwrap();
}

#[test]
fn embedded_zero_bytes_and_long_values() {
    let mut tree = Tree::new();
    let mut oracle = BTreeMap::new();
    let awkward: Vec<Vec<u8>> = vec![
        vec![0],
        vec![0, 0],
        vec![0, 0, 0],
        vec![0, 1],
        vec![0, 0, 1],
        vec![1, 0],
        vec![0xff; 64],
        vec![0xff; 64]
            .into_iter()
            .chain(std::iter::once(0u8))
            .collect(),
    ];
    for key_bytes in &awkward {
        let long_value: Arc<[u8]> = (0..2048u32).map(|piece| (piece % 251) as u8).collect();
        tree.insert(bytes(key_bytes), long_value.clone());
        oracle.insert(bytes(key_bytes), long_value);
    }
    assert_matches_oracle(&tree, &oracle);
    // Prefix end without overflow: scanning [0x00, 0x01) must include all
    // the zero-prefixed keys but not [1, 0].
    let scan: Vec<_> = tree.scan(&[0x00], &[0x01]).collect();
    assert_eq!(scan.len(), 5, "zero-prefixed family: {scan:?}");
}

#[test]
fn scans_match_oracle_for_partial_ranges() {
    let mut tree = Tree::new();
    let mut oracle = BTreeMap::new();
    for index in 0..1000u64 {
        tree.insert(key(index), key(index));
        oracle.insert(key(index), key(index));
    }
    for (start, end) in [
        (0u64, 1000u64),
        (0, 1),
        (999, 1000),
        (250, 750),
        (128, 129),
        (500, 500),   // empty
        (700, 300),   // inverted
        (1000, 2000), // past the end
    ] {
        assert_scan(&tree, &oracle, &key(start), &key(end));
    }
}

#[test]
fn historical_roots_survive_later_mutation() {
    let mut tree = Tree::new();
    let mut versions = Vec::new();
    let mut oracle = BTreeMap::new();
    let mut snapshots = Vec::new();
    for round in 0..20u64 {
        for step in 0..50u64 {
            let index = round * 50 + step;
            tree.insert(key(index), key(index));
            oracle.insert(key(index), key(index));
        }
        versions.push((tree.clone(), oracle.clone()));
        snapshots.push(tree.clone());
    }
    // Mutate destructively: delete half of everything.
    for index in (0..1000u64).step_by(2) {
        tree.remove(&key(index));
        oracle.remove(&key(index));
    }
    // Every retained version still matches its oracle exactly.
    for (version, version_oracle) in &versions {
        assert_matches_oracle(version, version_oracle);
    }
    // And the current tree matches the mutated oracle.
    assert_matches_oracle(&tree, &oracle);
    drop(snapshots);
}

/// Spec-required soak: at least 20 reproducible seeds of 10,000 mixed
/// operations, invariants checked after operations, oracle-verified.
#[test]
fn randomized_soak_matches_oracle() {
    for seed in 0..20u64 {
        let mut tree = Tree::new();
        let mut oracle = BTreeMap::new();
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15).wrapping_add(1);
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for operation in 0..10_000u32 {
            let roll = next();
            // Small key space keeps tree occupancy high so splits/merges
            // fire constantly.
            let index = roll % 400;
            match roll % 5 {
                0..=2 => {
                    tree.insert(key(index), key(roll));
                    oracle.insert(key(index), key(roll));
                }
                3 => {
                    tree.remove(&key(index));
                    oracle.remove(&key(index));
                }
                _ => {
                    assert_eq!(
                        tree.get(&key(index)),
                        oracle.get(&key(index)).map(|value| value.as_ref())
                    );
                }
            }
            if operation.is_multiple_of(25) {
                tree.check_invariants()
                    .unwrap_or_else(|error| panic!("seed {seed} op {operation}: {error}"));
            }
        }
        tree.check_invariants()
            .unwrap_or_else(|error| panic!("seed {seed} final: {error}"));
        assert_matches_oracle(&tree, &oracle);
    }
}

/// Deep-tree structural coverage: leaf capacity is 128 and branch capacity
/// 32, so crossing 128*32 = 4096 live entries is required before branches
/// themselves split. Insert well past that boundary, then delete most keys
/// in a branch-hostile order, verifying the oracle throughout.
#[test]
fn branch_splits_and_merges_match_oracle() {
    let mut tree = Tree::new();
    let mut oracle = BTreeMap::new();
    let depth_target = (LEAF_CAPACITY * BRANCH_CAPACITY + 1500) as u64;
    for index in 0..depth_target {
        tree.insert(key(index), key(index));
        oracle.insert(key(index), key(index));
        if index.is_multiple_of(256) {
            tree.check_invariants()
                .expect("invariants during deep fill");
        }
    }
    assert_matches_oracle(&tree, &oracle);

    // Delete in reverse within interleaved strides so interior branches lose
    // children non-uniformly, forcing borrow/merge at branch level.
    let mut removed = 0u64;
    for pass in 0..3u64 {
        for index in (0..depth_target).filter(|index| index % 3 == pass) {
            tree.remove(&key(index));
            oracle.remove(&key(index));
            removed += 1;
            if removed.is_multiple_of(256) {
                tree.check_invariants()
                    .expect("invariants during deep delete");
            }
        }
    }
    assert!(tree.is_empty(), "all keys deleted");
    assert_matches_oracle(&tree, &oracle);
}

/// Scan correctness across branch boundaries: ranges that start and end in
/// the middle of different leaves, exercised on a multi-level tree.
#[test]
fn deep_tree_partial_scans_match_oracle() {
    let mut tree = Tree::new();
    let mut oracle = BTreeMap::new();
    for index in 0..6000u64 {
        tree.insert(key(index), key(index));
        oracle.insert(key(index), key(index));
    }
    for (start, end) in [
        (0u64, 6000u64),
        (127, 129),
        (128, 4097),
        (4095, 4097),
        (1, 5999),
        (3000, 3001),
    ] {
        assert_scan(&tree, &oracle, &key(start), &key(end));
    }
}

/// M1.5 copy-bound proof: a single overwrite with a live snapshot copies at
/// most one node per level (plus split/rebalance siblings), and payload
/// bytes are never copied because keys and values are shared Arcs.
#[test]
fn overwrite_with_live_snapshot_copies_at_most_one_node_per_level() {
    use trixdb_storage::memory_tree::{copy_metrics, reset_copy_metrics};

    let mut tree = Tree::new();
    for index in 0..5000u64 {
        tree.insert(key(index), key(index));
    }
    let height = tree.height();
    assert!(height >= 2, "multi-level tree: height {height}");

    // Hold a snapshot, then measure one overwrite at a time.
    let snapshot = tree.clone();
    for round in 0..50u64 {
        reset_copy_metrics();
        tree.insert(key(round), key(999_999));
        let metrics = copy_metrics();
        assert_eq!(
            metrics.payload_bytes_copied, 0,
            "payload bytes are never copied"
        );
        assert!(
            metrics.nodes_copied <= height as u64 + 1,
            "overwrite copies at most one node per level plus a split              sibling: {} nodes at height {height}",
            metrics.nodes_copied
        );
    }
    // The snapshot still reads the original values.
    for round in 0..50u64 {
        assert_eq!(snapshot.get(&key(round)), Some(&key(round)[..]));
    }
}

/// Refreshing a reader before every write: the replace path on an existing
/// key must not split at all, so copies stay strictly within one per level.
#[test]
fn refreshing_reader_replace_stays_within_height() {
    use trixdb_storage::memory_tree::{copy_metrics, reset_copy_metrics};

    let mut tree = Tree::new();
    for index in 0..5000u64 {
        tree.insert(key(index), key(index));
    }
    let height = tree.height();
    for round in 0..100u64 {
        let reader = tree.clone();
        reset_copy_metrics();
        tree.insert(key(round % 5000), key(round));
        let metrics = copy_metrics();
        assert_eq!(metrics.payload_bytes_copied, 0);
        assert!(
            metrics.nodes_copied <= height as u64,
            "plain replace copies at most height nodes: {} at height {height}",
            metrics.nodes_copied
        );
        drop(reader);
    }
}

/// Insertion order independence for copies: ascending inserts (always the
/// rightmost path) still respect the copy bound.
#[test]
fn ascending_insert_copy_bound() {
    use trixdb_storage::memory_tree::{copy_metrics, reset_copy_metrics};

    let mut tree = Tree::new();
    for index in 0..2000u64 {
        tree.insert(key(index), key(index));
    }
    let snapshot = tree.clone();
    let height = tree.height();
    reset_copy_metrics();
    for next in (2000u64..).take(100) {
        tree.insert(key(next), key(next));
    }
    let metrics = copy_metrics();
    assert_eq!(metrics.payload_bytes_copied, 0);
    // 100 ascending inserts with splits: nodes copied must stay proportional
    // to height, not tree size. Generous bound: 2x height per insert covers
    // split propagation; a linear-in-size implementation would copy
    // thousands.
    assert!(
        metrics.nodes_copied <= 100 * 2 * height as u64,
        "copies stay path-proportional: {} over 100 inserts at height {height}",
        metrics.nodes_copied
    );
    drop(snapshot);
}

/// The stack walk visits exactly what the cursor yields, for ranges that
/// start and end inside, between and beyond leaves, and stops when asked.
#[test]
fn visit_range_matches_scan() {
    let mut tree = Tree::new();
    for n in (0u32..5000).step_by(3) {
        let key = n.to_be_bytes().to_vec();
        tree.insert(&key, &key);
    }
    let bounds = [
        0u32, 1, 2, 3, 300, 301, 1499, 1500, 2999, 4998, 4999, 5000, 9000,
    ];
    for &start in &bounds {
        for &end in &bounds {
            let (start, end) = (start.to_be_bytes(), end.to_be_bytes());
            let scanned: Vec<Vec<u8>> = tree
                .scan(&start, &end)
                .map(|entry| entry.key().to_vec())
                .collect();
            let mut visited = Vec::new();
            tree.visit_range::<()>(&start, &end, &mut |key, value| {
                assert_eq!(key, value);
                visited.push(key.to_vec());
                Ok(true)
            })
            .unwrap();
            assert_eq!(visited, scanned);
            let mut first_three = Vec::new();
            tree.visit_range::<()>(&start, &end, &mut |key, _| {
                first_three.push(key.to_vec());
                Ok(first_three.len() < 3)
            })
            .unwrap();
            assert_eq!(
                first_three,
                scanned.iter().take(3).cloned().collect::<Vec<_>>()
            );
        }
    }
    let failed = tree.visit_range(&0u32.to_be_bytes(), &9000u32.to_be_bytes(), &mut |_, _| {
        Err("stop")
    });
    assert_eq!(failed, Err("stop"));
}

/// Rows of several tables and indexes arrive interleaved, each in its own
/// order. The leaves they leave behind are full, whatever sits after them.
#[test]
fn ordered_loads_fill_their_leaves() {
    const RUNS: u64 = 5;
    const ROWS: u64 = 4_000;
    let mut tree = Tree::new();
    let mut oracle = Oracle::new();
    for row in 0..ROWS {
        for run in 0..RUNS {
            let key: Arc<[u8]> = [run.to_be_bytes(), row.to_be_bytes()].concat().into();
            tree.insert(&key, &key);
            oracle.insert(key.clone(), key);
        }
    }
    assert_matches_oracle(&tree, &oracle);
    // Half-full leaves would need a branch level more than this many.
    let leaves = (RUNS * ROWS) as usize / LEAF_CAPACITY;
    let mut capacity = BRANCH_CAPACITY;
    let mut height = 2;
    while capacity < leaves + leaves / 4 {
        capacity *= BRANCH_CAPACITY;
        height += 1;
    }
    assert!(tree.height() <= height, "height {}", tree.height());
}

/// Counting skips whole subtrees, so it is checked against counting entries
/// after every mix of insertion, replacement, removal and sharing.
#[test]
fn counted_ranges_match_the_entries() {
    let cancel = trixdb_core::cancel::Cancel::default();
    let mut tree = Tree::new();
    let mut oracle = Oracle::new();
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = move |below: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % below
    };
    let mut shared = Vec::new();
    for step in 0..30_000u64 {
        let at = if step < 10_000 { step } else { next(12_000) };
        if step >= 10_000 && next(3) != 0 {
            tree.remove(&key(at));
            oracle.remove(&key(at));
        } else {
            tree.insert(key(at), key(step));
            oracle.insert(key(at), key(step));
        }
        if step.is_multiple_of(1_500) {
            tree.check_invariants().unwrap();
            shared.push((tree.clone(), oracle.clone()));
        }
    }
    for (tree, oracle) in &shared {
        tree.check_invariants().unwrap();
        for _ in 0..50 {
            let (a, b) = (key(next(12_500)), key(next(12_500)));
            let expected = if a < b {
                oracle.range(a.clone()..b.clone()).count() as u64
            } else {
                0
            };
            assert_eq!(tree.count_range(&a, &b, &cancel).unwrap(), expected);
        }
    }
}

/// Keys that agree on the bytes a node keeps beside its pointers, or differ
/// from them only in length and zeros.
#[test]
fn keys_alike_in_their_first_bytes_stay_in_order() {
    let mut keys: Vec<Vec<u8>> = Vec::new();
    for len in 0..20 {
        for fill in [0u8, 1, 255] {
            keys.push(vec![fill; len]);
            for last in [0u8, 1, 255] {
                let mut key = vec![fill; len];
                key.push(last);
                keys.push(key);
            }
        }
    }
    // Insert far from in order.
    let mut state = 7usize;
    for at in (1..keys.len()).rev() {
        state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        keys.swap(at, (state >> 8) % (at + 1));
    }
    let mut tree = Tree::new();
    let mut oracle = std::collections::BTreeMap::new();
    for (value, key) in keys.iter().enumerate() {
        tree.insert(key, value.to_le_bytes());
        oracle.insert(key.clone(), value.to_le_bytes().to_vec());
    }
    tree.check_invariants().unwrap();
    assert_eq!(tree.len(), oracle.len());
    for (key, value) in &oracle {
        assert_eq!(tree.get(key), Some(value.as_slice()), "{key:?}");
        let end = vec![255; 12];
        if *key < end {
            let expected: Vec<_> = oracle
                .range(key.clone()..end.clone())
                .map(|(key, _)| key.clone())
                .collect();
            let got: Vec<_> = tree
                .scan(key, &end)
                .map(|entry| entry.key().to_vec())
                .collect();
            assert_eq!(got, expected, "{key:?}");
        }
    }
    for key in keys.iter().step_by(2) {
        tree.remove(key);
        oracle.remove(key);
        tree.check_invariants().unwrap();
        assert_eq!(tree.len(), oracle.len());
    }
}

/// Batches of every shape, sorted or not, against an ordered map. Versions
/// taken before a batch keep what they held.
#[test]
fn applied_batches_match_the_oracle_and_leave_older_versions_alone() {
    use trixdb_storage::WriteOp;
    for seed in 1..40u64 {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut next = move |below: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % below
        };
        let mut tree = Tree::new();
        let mut oracle: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
        let mut older: Vec<(Tree, Model)> = Vec::new();
        for batch in 0..40u64 {
            let keys = [200, 5_000, 1_000_000][next(3) as usize];
            let deletes = [0, 10, 50, 95][next(4) as usize];
            let (start, step) = (next(keys), [0, 1, 1, 3][next(4) as usize]);
            let mut ops: Vec<(Vec<u8>, WriteOp)> = (0..next(900))
                .map(|at| {
                    let number = if step == 0 {
                        next(keys)
                    } else {
                        start + at * step
                    };
                    // Long shared starts, so that heads alone do not decide.
                    let key = format!("{:03}/a shared part/{number:07}", number % 3);
                    let op = if next(100) < deletes {
                        WriteOp::Delete
                    } else {
                        WriteOp::Put(vec![batch as u8; next(20) as usize])
                    };
                    (key.into_bytes(), op)
                })
                .collect();
            if next(4) > 0 {
                ops.sort_by(|a, b| a.0.cmp(&b.0));
            }
            if next(3) == 0 {
                older.push((tree.clone(), oracle.clone()));
            }
            tree.apply(&ops);
            for (key, op) in ops {
                match op {
                    WriteOp::Put(value) => oracle.insert(key, value),
                    WriteOp::Delete => oracle.remove(&key),
                };
            }
            tree.check_invariants().unwrap();
            assert_eq!(tree.len(), oracle.len(), "seed {seed} batch {batch}");
        }
        older.push((tree, oracle));
        for (tree, oracle) in older {
            let mut expected = oracle.iter();
            tree.visit_range(b"", b"\xff", &mut |key, value| {
                let (k, v) = expected.next().expect("no more than the oracle");
                assert_eq!((key, value), (&k[..], &v[..]), "seed {seed}");
                Ok::<_, std::convert::Infallible>(true)
            })
            .unwrap();
            assert!(expected.next().is_none(), "seed {seed}");
        }
    }
}
