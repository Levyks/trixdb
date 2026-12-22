//! Persistent ordered B+ tree for in-memory partition storage (M1).
//!
//! Every mutation copies only the root-to-leaf path (`Arc::make_mut` on
//! uniquely held nodes, cloning the `Arc` handle otherwise), so any number of
//! historical roots can coexist: a snapshot is one `Arc` clone away and stays
//! valid forever. Each key and its value are one immutable shared payload (an
//! [`Entry`]) — a copy never duplicates payload bytes, only the slot entries.
//!
//! Shape contract: leaves hold at most [`LEAF_CAPACITY`] entries, branches at
//! most [`BRANCH_CAPACITY`] children. Every branch child records the exact
//! maximum key of its subtree (`high`), which is what makes seeks and
//! iteration independent of any sibling links — there are deliberately no
//! cross-version sibling pointers — and the number of entries below it, which
//! is what counts a range without visiting it.
//!
//! A leaf filled in key order splits where the last key went in, not in the
//! middle: rows and index entries mostly arrive in order, and halving would
//! leave every leaf behind them half empty. Such a split may leave a short
//! right node, so only removal restores minimum occupancy.

type VisitFn<'a, E> = dyn FnMut(&[u8], &[u8]) -> Result<(), E> + 'a;

use std::sync::Arc;
use trixdb_core::DbError;

use crate::kv::WriteOp;

pub type Bytes = Arc<[u8]>;

/// How keys compare without the memory they are stored in: their first bytes,
/// padded with zeros, as big-endian integers. Keys of equal heads still have
/// to be compared whole.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Head(u64, u32);

impl Head {
    const BYTES: usize = 12;

    fn of(key: &[u8]) -> Self {
        let mut head = [0; Self::BYTES];
        let len = key.len().min(Self::BYTES);
        head[..len].copy_from_slice(&key[..len]);
        let [a, b, c, d, e, f, g, h, rest @ ..] = head;
        Self(
            u64::from_be_bytes([a, b, c, d, e, f, g, h]),
            u32::from_be_bytes(rest),
        )
    }
}

/// A key looked for in the tree. Heads order as their keys do, so comparing
/// them first gives the order of the keys.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Sought<'a> {
    head: Head,
    key: &'a [u8],
}

impl<'a> Sought<'a> {
    fn new(key: &'a [u8]) -> Self {
        Self {
            head: Head::of(key),
            key,
        }
    }
}

/// One stored pair: the key's bytes followed by the value's, in one shared
/// allocation, so storing a pair allocates once. The head of the key is kept
/// beside the pointer: a search then reads the nodes it descends through and
/// hardly any of the pairs, each of which would be a cache miss.
#[derive(Clone)]
pub struct Entry {
    bytes: Arc<[u8]>,
    head: Head,
    key_len: u32,
}

impl Entry {
    fn new(key: &[u8], value: &[u8]) -> Self {
        // An exact-size iterator: the shared slice is allocated once.
        let bytes: Arc<[u8]> = key.iter().chain(value).copied().collect();
        Self {
            bytes,
            head: Head::of(key),
            key_len: u32::try_from(key.len()).expect("a key is shorter than 4 GiB"),
        }
    }

    fn sought(&self) -> Sought<'_> {
        Sought {
            head: self.head,
            key: self.key(),
        }
    }

    fn cmp_key(&self, sought: Sought<'_>) -> std::cmp::Ordering {
        self.head
            .cmp(&sought.head)
            .then_with(|| self.key().cmp(sought.key))
    }

    fn is_before(&self, sought: Sought<'_>) -> bool {
        self.cmp_key(sought).is_lt()
    }

    pub fn key(&self) -> &[u8] {
        &self.bytes[..self.key_len as usize]
    }

    pub fn value(&self) -> &[u8] {
        &self.bytes[self.key_len as usize..]
    }
}

impl std::fmt::Debug for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Entry")
            .field(&self.key())
            .field(&self.value())
            .finish()
    }
}

/// Copy instrumentation (M1.5). These counters prove the persistence cost
/// model: a mutation copies node shells along the root-to-leaf path and
/// never copies payload bytes, because keys and values are shared `Arc`s
/// that clone by pointer. They are plain atomics — cheap next to the copies
/// they measure — and exist in production builds so benchmarks can use them.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CopyMetrics {
    pub nodes_copied: u64,
    pub slots_copied: u64,
    pub payload_bytes_copied: u64,
}

// Thread-local so parallel test threads and concurrent writers never
// pollute each other's measurement sections. A measurement is valid for
// work performed on the calling thread.
thread_local! {
    static NODES_COPIED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static SLOTS_COPIED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static PAYLOAD_BYTES_COPIED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Reset all copy counters to zero on the calling thread.
pub fn reset_copy_metrics() {
    NODES_COPIED.with(|counter| counter.set(0));
    SLOTS_COPIED.with(|counter| counter.set(0));
    PAYLOAD_BYTES_COPIED.with(|counter| counter.set(0));
}

/// Read the accumulated copy counters since the last reset on this thread.
pub fn copy_metrics() -> CopyMetrics {
    CopyMetrics {
        nodes_copied: NODES_COPIED.with(|counter| counter.get()),
        slots_copied: SLOTS_COPIED.with(|counter| counter.get()),
        payload_bytes_copied: PAYLOAD_BYTES_COPIED.with(|counter| counter.get()),
    }
}

fn record_node_copy(slots: u64) {
    NODES_COPIED.with(|counter| counter.set(counter.get() + 1));
    SLOTS_COPIED.with(|counter| counter.set(counter.get() + slots));
}

/// Maximum entries per leaf node.
pub const LEAF_CAPACITY: usize = 128;
/// Maximum children per branch node.
pub const BRANCH_CAPACITY: usize = 32;

#[derive(Clone, Debug)]
enum Node {
    Leaf(Leaf),
    Branch(Vec<Child>),
}

#[derive(Clone, Debug, Default)]
struct Leaf {
    entries: Vec<Entry>,
    /// Where the latest new key went in.
    latest: u32,
    /// How many new keys in a row each went in right after the one before.
    ordered: u32,
}

/// Keys in a row that make an insertion an ordered load.
const ORDERED_RUN: u32 = 8;

impl Leaf {
    /// Note that a new key goes in at `position`.
    fn note_new(&mut self, position: usize) {
        let follows = position > 0 && position as u32 == self.latest + 1;
        self.ordered = if follows { self.ordered + 1 } else { 0 };
        self.latest = position as u32;
    }
}

impl std::ops::Deref for Leaf {
    type Target = Vec<Entry>;

    fn deref(&self) -> &Vec<Entry> {
        &self.entries
    }
}

impl std::ops::DerefMut for Leaf {
    fn deref_mut(&mut self) -> &mut Vec<Entry> {
        &mut self.entries
    }
}

#[derive(Clone, Debug)]
struct Child {
    /// The entry with the exact maximum key in this child's subtree.
    high: Entry,
    /// Entries in this child's subtree.
    count: usize,
    ptr: Arc<Node>,
}

impl Child {
    /// `None` for an empty node.
    fn new(ptr: Arc<Node>) -> Option<Self> {
        Some(Self {
            high: ptr.maximum()?.clone(),
            count: ptr.count(),
            ptr,
        })
    }
}

/// One immutable version of the tree. Cloning is a cheap `Arc` copy that
/// shares the entire structure; mutation copy-on-writes the descent path.
#[derive(Clone, Debug)]
pub struct Tree {
    root: Arc<Node>,
    len: usize,
}

impl Default for Tree {
    fn default() -> Self {
        Self::new()
    }
}

impl Node {
    fn maximum(&self) -> Option<&Entry> {
        match self {
            Node::Leaf(entries) => entries.last(),
            Node::Branch(children) => children.last().map(|child| &child.high),
        }
    }

    fn count(&self) -> usize {
        match self {
            Node::Leaf(entries) => entries.len(),
            Node::Branch(children) => children.iter().map(|child| child.count).sum(),
        }
    }

    fn is_underfull(&self) -> bool {
        match self {
            Node::Leaf(entries) => entries.len() < LEAF_CAPACITY / 2,
            Node::Branch(children) => children.len() < BRANCH_CAPACITY / 2,
        }
    }
}

/// Called with each key and value of a range; `Ok(false)` stops the visit.
pub type RangeVisitor<'a, E> = dyn FnMut(&[u8], &[u8]) -> Result<bool, E> + 'a;

impl Tree {
    /// An empty tree: one empty root leaf, height zero.
    pub fn new() -> Self {
        Tree {
            root: Arc::new(Node::Leaf(Leaf::default())),
            len: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Count a key range by leaf boundaries, without visiting individual values.
    pub fn count_range(
        &self,
        start: &[u8],
        end: &[u8],
        cancel: &trixdb_core::cancel::Cancel,
    ) -> Result<u64, DbError> {
        fn count_node(
            node: &Node,
            start: Sought<'_>,
            end: Sought<'_>,
            cancel: &trixdb_core::cancel::Cancel,
        ) -> Result<u64, DbError> {
            match node {
                Node::Leaf(entries) => {
                    cancel.check()?;
                    let from = entries.partition_point(|entry| entry.is_before(start));
                    let to = entries.partition_point(|entry| entry.is_before(end));
                    Ok((to - from) as u64)
                }
                Node::Branch(children) => {
                    // Only the children at the two ends can lie partly
                    // outside the range.
                    let first = child_index(children, start);
                    let mut count = 0;
                    for (at, child) in children[first..].iter().enumerate() {
                        let ends = !child.high.is_before(end);
                        count += if at == 0 || ends {
                            count_node(&child.ptr, start, end, cancel)?
                        } else {
                            child.count as u64
                        };
                        if ends {
                            break;
                        }
                    }
                    Ok(count)
                }
            }
        }
        if start >= end {
            cancel.check()?;
            return Ok(0);
        }
        count_node(&self.root, Sought::new(start), Sought::new(end), cancel)
    }

    /// Point lookup. Descends to the first child with `high >= key` at every
    /// level and binary-searches the leaf.
    pub fn get(&self, key: &[u8]) -> Option<&[u8]> {
        let key = Sought::new(key);
        let mut node = &self.root;
        loop {
            match &**node {
                Node::Leaf(entries) => {
                    return entries
                        .binary_search_by(|probe| probe.cmp_key(key))
                        .ok()
                        .map(|index| entries[index].value());
                }
                Node::Branch(children) => {
                    let index = child_index(children, key);
                    node = &children[index].ptr;
                }
            }
        }
    }

    /// Insert or replace. Nodes along the descent path that this tree holds
    /// uniquely are mutated in place — no copy, no fresh `Arc` — while any
    /// node shared with a snapshot or sibling tree is cloned exactly once
    /// before mutation, preserving persistent-tree semantics (M1).
    pub fn insert(&mut self, key: impl AsRef<[u8]>, value: impl AsRef<[u8]>) {
        let entry = Entry::new(key.as_ref(), value.as_ref());
        let (split, inserted) = insert_recursive(&mut self.root, entry);
        if inserted {
            self.len += 1;
        }
        if let Some(right) = split {
            let left = Child::new(self.root.clone()).expect("split implies non-empty left");
            // Root growth always allocates a fresh branch above the existing
            // root so a shared old root stays intact for its holders.
            self.root = Arc::new(Node::Branch(vec![left, right]));
        }
    }

    /// Delete a key. Missing keys are a no-op.
    pub fn remove(&mut self, key: &[u8]) {
        // A missing key must not copy the path to it.
        if self.get(key).is_none() {
            return;
        }
        remove_recursive(&mut self.root, Sought::new(key));
        self.len -= 1;
        // Collapse single-child branch roots until the root is a leaf or a
        // branch with at least two children.
        loop {
            let next = match &*self.root {
                Node::Branch(children) if children.len() == 1 => Arc::clone(&children[0].ptr),
                _ => break,
            };
            self.root = next;
        }
    }

    /// Apply writes in turn. Those in key order that fall into one leaf share
    /// one descent to it, so a commit's sorted writes cost little more than
    /// the leaves they change.
    pub fn apply(&mut self, mut writes: &[(Vec<u8>, WriteOp)]) {
        while let [(key, op), rest @ ..] = writes {
            // A missing key must not copy the path to it.
            if matches!(op, WriteOp::Delete) && self.get(key).is_none() {
                writes = rest;
                continue;
            }
            let (written, grown) = write_leaf_run(&mut self.root, writes, None);
            self.len = self.len.wrapping_add_signed(grown);
            if written > 0 {
                writes = &writes[written..];
                continue;
            }
            // The leaf has to split, or to borrow from or merge with another.
            match op {
                WriteOp::Put(value) => self.insert(key, value),
                WriteOp::Delete => self.remove(key),
            }
            writes = rest;
        }
    }

    /// Visit the half-open range `[start, end)` in key order until `visit`
    /// returns `false`. Unlike [`Self::scan`] it walks the tree recursively
    /// on the stack, so a visit allocates nothing; the tree is a few levels
    /// deep.
    pub fn visit_range<E>(
        &self,
        start: &[u8],
        end: &[u8],
        visit: &mut RangeVisitor<'_, E>,
    ) -> Result<(), E> {
        /// `Ok(false)` once the range ended or `visit` stopped.
        fn walk<E>(
            node: &Node,
            start: Option<Sought<'_>>,
            end: Sought<'_>,
            visit: &mut RangeVisitor<'_, E>,
        ) -> Result<bool, E> {
            match node {
                Node::Leaf(entries) => {
                    let from = start.map_or(0, |start| {
                        entries.partition_point(|probe| probe.is_before(start))
                    });
                    let inside = entries.last().is_some_and(|last| last.is_before(end));
                    let to = if inside {
                        entries.len()
                    } else {
                        entries.partition_point(|probe| probe.is_before(end))
                    };
                    for entry in entries.get(from..to).unwrap_or_default() {
                        if !visit(entry.key(), entry.value())? {
                            return Ok(false);
                        }
                    }
                    Ok(inside)
                }
                Node::Branch(children) => {
                    let first = start.map_or(0, |start| child_index(children, start));
                    for (at, child) in children[first..].iter().enumerate() {
                        let start = if at == 0 { start } else { None };
                        if !walk(&child.ptr, start, end, visit)? {
                            return Ok(false);
                        }
                    }
                    Ok(true)
                }
            }
        }
        if start >= end {
            return Ok(());
        }
        walk(
            &self.root,
            Some(Sought::new(start)),
            Sought::new(end),
            visit,
        )
        .map(|_| ())
    }

    /// Iterate the half-open range `[start, end)` in key order. An empty or
    /// inverted range yields nothing. `end` may be a shared prefix of longer
    /// keys without overflow — comparison is byte-wise, not arithmetic.
    pub fn scan(&self, start: &[u8], end: &[u8]) -> Scan {
        if start >= end {
            return Scan {
                frames: Vec::new(),
                leaf: self.root.clone(),
                leaf_index: 0,
                end: end.into(),
                done: true,
            };
        }
        let start = Sought::new(start);
        let mut frames = Vec::new();
        let mut node = self.root.clone();
        let leaf_index;
        loop {
            match &*node {
                Node::Leaf(entries) => {
                    leaf_index = entries.partition_point(|probe| probe.is_before(start));
                    break;
                }
                Node::Branch(children) => {
                    let index = child_index(children, start);
                    let child = children[index].ptr.clone();
                    // The frame holds the branch node itself — nodes are
                    // immutable once published, so one Arc clone per level
                    // keeps the descent path alive without copying a single
                    // child slot (E7b).
                    frames.push((node.clone(), index));
                    node = child;
                }
            }
        }
        Scan {
            frames,
            leaf: node,
            leaf_index,
            end: end.into(),
            done: false,
        }
    }

    /// Reverse ordered scan over `[start, end)`: yields key/value pairs in
    /// descending key order. Shares the forward cursor's persistent-tree
    /// design — cloned `Arc` handles keep every visited node alive without
    /// copying — and terminates as soon as keys drop below `start`.
    pub fn scan_reverse(&self, start: &[u8], end: &[u8]) -> ReverseScan {
        if start >= end {
            return ReverseScan {
                frames: Vec::new(),
                leaf: self.root.clone(),
                leaf_index: 0,
                start: start.into(),
                done: true,
            };
        }
        let end = Sought::new(end);
        let mut frames = Vec::new();
        let mut node = self.root.clone();
        let leaf_index;
        loop {
            match &*node {
                Node::Leaf(entries) => {
                    // Entries strictly below `end` are candidates; iteration
                    // begins at the greatest of them.
                    leaf_index = entries.partition_point(|probe| probe.is_before(end));
                    break;
                }
                Node::Branch(children) => {
                    let index = child_index(children, end);
                    let child = children[index].ptr.clone();
                    frames.push((node.clone(), index));
                    node = child;
                }
            }
        }
        ReverseScan {
            frames,
            leaf: node,
            leaf_index,
            start: start.into(),
            done: false,
        }
    }

    /// Visit every key in ascending order. Used by catalog copy, which must
    /// see keys that have no representable exclusive end.
    pub fn for_each<E>(&self, f: &mut VisitFn<'_, E>) -> Result<(), E> {
        fn walk<E>(node: &Node, f: &mut VisitFn<'_, E>) -> Result<(), E> {
            match node {
                Node::Leaf(entries) => {
                    for entry in entries.iter() {
                        f(entry.key(), entry.value())?;
                    }
                    Ok(())
                }
                Node::Branch(children) => {
                    for child in children {
                        walk(&child.ptr, f)?;
                    }
                    Ok(())
                }
            }
        }
        walk(&self.root, f)
    }

    /// Height in nodes: a leaf-only tree has height 1.
    pub fn height(&self) -> usize {
        let mut height = 1;
        let mut node = &self.root;
        while let Node::Branch(children) = &**node {
            height += 1;
            node = &children[0].ptr;
        }
        height
    }

    /// Structural invariants, checked exhaustively in tests: strict ordering,
    /// correct maxima, equal leaf depths, occupancy bounds except at the
    /// root, no duplicate keys.
    pub fn check_invariants(&self) -> Result<(), String> {
        let mut leaf_depths = Vec::new();
        check_node(&self.root, true, 0, &mut leaf_depths)?;
        if leaf_depths.len() > 1 {
            let first = leaf_depths[0];
            if leaf_depths.iter().any(|depth| *depth != first) {
                return Err(format!("unequal leaf depths: {leaf_depths:?}"));
            }
        }
        let mut count = 0usize;
        count_entries(&self.root, &mut count);
        if count != self.len {
            return Err(format!("len {} but counted {count}", self.len));
        }
        Ok(())
    }
}

fn check_node(
    node: &Node,
    is_root: bool,
    depth: usize,
    leaf_depths: &mut Vec<usize>,
) -> Result<(), String> {
    match node {
        Node::Leaf(entries) => {
            leaf_depths.push(depth);
            for pair in entries.windows(2) {
                if pair[0].key() >= pair[1].key() {
                    return Err("leaf keys not strictly increasing".into());
                }
            }
            if !is_root && entries.is_empty() {
                return Err("empty leaf".into());
            }
            if entries.len() > LEAF_CAPACITY {
                return Err(format!("overfull leaf: {}", entries.len()));
            }
        }
        Node::Branch(children) => {
            if children.len() > BRANCH_CAPACITY {
                return Err(format!("overfull branch: {}", children.len()));
            }
            if children.is_empty() {
                return Err("empty branch".into());
            }
            for pair in children.windows(2) {
                if pair[0].high.key() >= pair[1].high.key() {
                    return Err("branch highs not strictly increasing".into());
                }
            }
            for child in children {
                let maximum = child
                    .ptr
                    .maximum()
                    .cloned()
                    .ok_or_else(|| "empty child subtree".to_string())?;
                if maximum.key() != child.high.key() {
                    return Err("child high does not match subtree maximum".into());
                }
                let mut count = 0;
                count_entries(&child.ptr, &mut count);
                if count != child.count {
                    return Err(format!("child count {} but holds {count}", child.count));
                }
                check_node(&child.ptr, false, depth + 1, leaf_depths)?;
            }
        }
    }
    Ok(())
}

fn count_entries(node: &Node, count: &mut usize) {
    match node {
        Node::Leaf(entries) => *count += entries.len(),
        Node::Branch(children) => {
            for child in children {
                count_entries(&child.ptr, count);
            }
        }
    }
}

/// First child whose `high >= key`; insertion past the maximum uses the last
/// child so the leaf split logic decides placement.
fn child_index(children: &[Child], key: Sought<'_>) -> usize {
    let index = children.partition_point(|child| child.high.is_before(key));
    index.min(children.len() - 1)
}

/// Returns the right half when the node split, and whether the key is new.
fn insert_recursive(node: &mut Arc<Node>, entry: Entry) -> (Option<Child>, bool) {
    // Copy-on-write boundary: `node` is unique afterwards, so the mutation
    // below can never perturb a historical version.
    match unique(node) {
        Node::Leaf(entries) => {
            let position = entries.partition_point(|probe| probe.is_before(entry.sought()));
            if position < entries.len() && entries[position].key() == entry.key() {
                entries[position] = entry;
                return (None, false);
            }
            entries.note_new(position);
            if entries.len() < LEAF_CAPACITY {
                entries.insert(position, entry);
                return (None, true);
            }
            // A run near the start keeps its leaf until it fills half of it.
            let ordered = entries.ordered >= ORDERED_RUN && position >= LEAF_CAPACITY / 2;
            let mut right = Leaf::default();
            if ordered {
                // What was there after the run moves out of its way, and the
                // run goes on at the start of the new leaf.
                right.entries.reserve_exact(LEAF_CAPACITY);
                right.entries.push(entry);
                right.entries.extend(entries.drain(position..));
                right.ordered = ORDERED_RUN;
            } else {
                // Into its half after the cut, so neither vector outgrows a
                // full leaf.
                let half = LEAF_CAPACITY / 2;
                right.entries = entries.split_off(half);
                if position <= half {
                    entries.insert(position, entry);
                } else {
                    right.entries.insert(position - half, entry);
                }
            }
            (Child::new(Arc::new(Node::Leaf(right))), true)
        }
        Node::Branch(children) => {
            let index = child_index(children, entry.sought());
            let child = &mut children[index];
            // Only the descended child's maximum can change, and only for a
            // key at or past it.
            let edge = child.high.cmp_key(entry.sought()).is_le();
            let (split, inserted) = insert_recursive(&mut child.ptr, entry);
            child.count += usize::from(inserted);
            if edge || split.is_some() {
                refresh_high(child);
            }
            let Some(right) = split else {
                return (None, inserted);
            };
            child.count -= right.count;
            children.insert(index + 1, right);
            if children.len() <= BRANCH_CAPACITY {
                return (None, inserted);
            }
            // The same reasoning one level up: a split of the last child
            // means the keys arrive in order.
            let at = if index + 2 == children.len() {
                children.len() - 1
            } else {
                children.len() / 2
            };
            let right = children.split_off(at);
            (Child::new(Arc::new(Node::Branch(right))), inserted)
        }
    }
}

/// Write the first of `writes`, and those after it that ascend, into the leaf
/// it belongs to, up to one for another leaf or one that would change more than
/// the leaf. Returns how many were written and how many entries that added.
///
/// `bound` is the greatest key that may go below `node`; any may at the right
/// edge of the tree.
fn write_leaf_run(
    node: &mut Arc<Node>,
    writes: &[(Vec<u8>, WriteOp)],
    bound: Option<Sought<'_>>,
) -> (usize, isize) {
    match unique(node) {
        Node::Leaf(entries) => {
            let before = entries.len();
            let mut written = 0;
            // Everything up to here sorts before the next write.
            let mut from = 0;
            let mut previous: Option<Sought<'_>> = None;
            for (key, op) in writes {
                let sought = Sought::new(key);
                // Merged commits need not ascend: a lesser key may belong to
                // an earlier leaf.
                if bound.is_some_and(|bound| bound < sought)
                    || previous.is_some_and(|previous| previous >= sought)
                {
                    break;
                }
                previous = Some(sought);
                let position = match entries.get(from) {
                    Some(next) if next.is_before(sought) => {
                        from + entries[from..].partition_point(|probe| probe.is_before(sought))
                    }
                    _ => from,
                };
                let present = entries.get(position).is_some_and(|at| at.key() == key);
                match op {
                    WriteOp::Put(value) if present => {
                        entries[position] = Entry::new(key, value);
                        from = position + 1;
                    }
                    WriteOp::Put(value) => {
                        if entries.len() >= LEAF_CAPACITY {
                            break;
                        }
                        entries.note_new(position);
                        entries.insert(position, Entry::new(key, value));
                        from = position + 1;
                    }
                    WriteOp::Delete => {
                        if present {
                            if entries.len() <= LEAF_CAPACITY / 2 {
                                break;
                            }
                            entries.remove(position);
                        }
                        from = position;
                    }
                }
                written += 1;
            }
            (written, entries.len() as isize - before as isize)
        }
        Node::Branch(children) => {
            let index = child_index(children, Sought::new(&writes[0].0));
            let last = index + 1 == children.len();
            let child = &mut children[index];
            let bound = if last {
                bound
            } else {
                Some(child.high.sought())
            };
            let (written, grown) = write_leaf_run(&mut child.ptr, writes, bound);
            if written > 0 {
                child.count = child.count.wrapping_add_signed(grown);
                refresh_high(child);
            }
            (written, grown)
        }
    }
}

/// Remove a key known to be present below `node`, rebalancing on the way up.
/// Like insertion, only nodes shared with another tree version are copied.
fn remove_recursive(node: &mut Arc<Node>, key: Sought<'_>) {
    match unique(node) {
        Node::Leaf(entries) => {
            let position = entries.partition_point(|probe| probe.is_before(key));
            entries.remove(position);
        }
        Node::Branch(children) => {
            let index = child_index(children, key);
            remove_recursive(&mut children[index].ptr, key);
            children[index].count -= 1;
            if !children[index].ptr.is_underfull() {
                refresh_high(&mut children[index]);
                return;
            }
            // Borrow from or merge with an adjacent sibling. An empty child
            // (possible only for leaves) can never lend, so it always merges.
            // The root branch is exempt; the caller collapses it.
            if index > 0 && !sibling_would_underflow(&children[index - 1].ptr) {
                let (left, right) = children.split_at_mut(index);
                borrow_from_left(unique(&mut left[index - 1].ptr), unique(&mut right[0].ptr));
                refresh(&mut left[index - 1]);
                refresh(&mut right[0]);
            } else if index + 1 < children.len()
                && !sibling_would_underflow(&children[index + 1].ptr)
            {
                let (left, right) = children.split_at_mut(index + 1);
                borrow_from_right(unique(&mut left[index].ptr), unique(&mut right[0].ptr));
                refresh(&mut left[index]);
                refresh(&mut right[0]);
            } else if children.len() > 1 {
                // Merge the right node of the pair into the left one.
                let left = index.saturating_sub(1);
                let other = children.remove(left + 1);
                let other = Arc::unwrap_or_clone(other.ptr);
                merge_nodes(unique(&mut children[left].ptr), other);
                refresh(&mut children[left]);
            } else {
                refresh_high(&mut children[index]);
            }
        }
    }
}

fn refresh(child: &mut Child) {
    refresh_high(child);
    child.count = child.ptr.count();
}

fn refresh_high(child: &mut Child) {
    if let Some(maximum) = child.ptr.maximum() {
        child.high = maximum.clone();
    }
}

/// The node itself, first copied if another tree version shares it.
fn unique(node: &mut Arc<Node>) -> &mut Node {
    if Arc::strong_count(node) != 1 {
        let slots = match &**node {
            Node::Leaf(entries) => entries.len() as u64,
            Node::Branch(children) => children.len() as u64,
        };
        record_node_copy(slots);
        *node = Arc::new((**node).clone());
    }
    Arc::get_mut(node).expect("node is unique after the copy-on-write check")
}

/// Would lending one entry/child push this sibling under half full?
fn sibling_would_underflow(node: &Arc<Node>) -> bool {
    match &**node {
        Node::Leaf(entries) => entries.len() <= LEAF_CAPACITY / 2,
        Node::Branch(children) => children.len() <= BRANCH_CAPACITY / 2,
    }
}

fn borrow_from_left(left: &mut Node, current: &mut Node) {
    match (left, current) {
        (Node::Leaf(left_entries), Node::Leaf(entries)) => {
            let moved = left_entries.pop().expect("left above half");
            entries.insert(0, moved);
        }
        (Node::Branch(left_children), Node::Branch(children)) => {
            let moved = left_children.pop().expect("left above half");
            children.insert(0, moved);
        }
        _ => unreachable!("siblings share a parent and therefore a level"),
    }
}

fn borrow_from_right(current: &mut Node, right: &mut Node) {
    match (current, right) {
        (Node::Leaf(entries), Node::Leaf(right_entries)) => {
            let moved = right_entries.remove(0);
            entries.push(moved);
        }
        (Node::Branch(children), Node::Branch(right_children)) => {
            let moved = right_children.remove(0);
            children.push(moved);
        }
        _ => unreachable!("siblings share a parent and therefore a level"),
    }
}

fn merge_nodes(into: &mut Node, other: Node) {
    match (into, other) {
        (Node::Leaf(entries), Node::Leaf(mut other_entries)) => {
            entries.append(&mut other_entries);
        }
        (Node::Branch(children), Node::Branch(mut other_children)) => {
            children.append(&mut other_children);
        }
        _ => unreachable!("siblings share a parent and therefore a level"),
    }
}

/// Forward iterator over a half-open key range. The descent path frames are
/// captured at construction; since nodes are immutable the iterator is a
/// stable view even across later mutations of the source tree.
pub struct Scan {
    /// (branch node, current child index) per level above the leaf. Nodes
    /// are immutable once published, so holding the node `Arc` — not a copy
    /// of its children — keeps the path alive at zero per-scan copy cost
    /// (E7b): construction clones one `Arc` per tree level, never a vector
    /// of slots.
    frames: Vec<(Arc<Node>, usize)>,
    /// The current leaf node, held alive by its `Arc`; entries are read
    /// through it by index instead of copied out per leaf visit.
    leaf: Arc<Node>,
    leaf_index: usize,
    end: Box<[u8]>,
    done: bool,
}

impl Scan {
    /// Entries of the current leaf node. The leaf frame invariant makes
    /// this unconditional: scans never hold a branch in `leaf`.
    fn leaf_entries(&self) -> &[Entry] {
        match &*self.leaf {
            Node::Leaf(entries) => entries,
            Node::Branch(_) => unreachable!("scan leaf frame holds a branch"),
        }
    }
}

impl Iterator for Scan {
    type Item = Entry;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.done {
                return None;
            }
            let entries = self.leaf_entries();
            if self.leaf_index < entries.len() {
                let entry = entries[self.leaf_index].clone();
                if entry.key() >= self.end.as_ref() {
                    self.done = true;
                    return None;
                }
                self.leaf_index += 1;
                return Some(entry);
            }
            // Advance to the next leaf through the saved branch indices.
            if !self.descend_next_leaf() {
                self.done = true;
                return None;
            }
        }
    }
}

/// Reverse cursor over the persistent tree; see [`Tree::scan_reverse`].
pub struct ReverseScan {
    /// (branch node, current child index) per level — see [`Scan`].
    frames: Vec<(Arc<Node>, usize)>,
    /// Current leaf node held by `Arc`; entries read through it by index.
    leaf: Arc<Node>,
    /// Invariant: entries at indices `< leaf_index` are still candidates;
    /// iteration yields `leaf_index - 1` next.
    leaf_index: usize,
    start: Box<[u8]>,
    done: bool,
}

impl ReverseScan {
    fn leaf_entries(&self) -> &[Entry] {
        match &*self.leaf {
            Node::Leaf(entries) => entries,
            Node::Branch(_) => unreachable!("scan leaf frame holds a branch"),
        }
    }
}

impl Iterator for ReverseScan {
    type Item = Entry;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.done {
                return None;
            }
            if self.leaf_index > 0 {
                let entry = self.leaf_entries()[self.leaf_index - 1].clone();
                if entry.key() < self.start.as_ref() {
                    self.done = true;
                    return None;
                }
                self.leaf_index -= 1;
                return Some(entry);
            }
            if !self.descend_prev_leaf() {
                self.done = true;
                return None;
            }
        }
    }
}

impl ReverseScan {
    fn descend_prev_leaf(&mut self) -> bool {
        // Pop up until a frame can step to a lower sibling, then descend
        // rightmost to the previous leaf.
        while let Some((node, index)) = self.frames.pop() {
            let children = match &*node {
                Node::Branch(children) => children,
                Node::Leaf(_) => unreachable!("scan frames hold branches"),
            };
            if index > 0 {
                let prev_index = index - 1;
                let mut child_ptr = children[prev_index].ptr.clone();
                self.frames.push((node.clone(), prev_index));
                loop {
                    match &*child_ptr {
                        Node::Leaf(entries) => {
                            self.leaf_index = entries.len();
                            self.leaf = child_ptr;
                            return true;
                        }
                        Node::Branch(grandchildren) => {
                            let last = grandchildren.len() - 1;
                            let next = grandchildren[last].ptr.clone();
                            self.frames.push((child_ptr.clone(), last));
                            child_ptr = next;
                        }
                    }
                }
            }
        }
        false
    }
}

impl Scan {
    fn descend_next_leaf(&mut self) -> bool {
        // Pop up until a frame can advance to a sibling, then descend
        // leftmost to the next leaf.
        while let Some((node, index)) = self.frames.pop() {
            let children = match &*node {
                Node::Branch(children) => children,
                Node::Leaf(_) => unreachable!("scan frames hold branches"),
            };
            if index + 1 < children.len() {
                let next_index = index + 1;
                let mut child_ptr = children[next_index].ptr.clone();
                self.frames.push((node.clone(), next_index));
                loop {
                    match &*child_ptr {
                        Node::Leaf(_) => {
                            self.leaf_index = 0;
                            self.leaf = child_ptr;
                            return true;
                        }
                        Node::Branch(grandchildren) => {
                            let next = grandchildren[0].ptr.clone();
                            self.frames.push((child_ptr.clone(), 0));
                            child_ptr = next;
                        }
                    }
                }
            }
        }
        false
    }
}
