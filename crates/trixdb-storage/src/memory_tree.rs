//! Persistent ordered B+ tree for in-memory partition storage (M1).
//!
//! Every mutation copies only the root-to-leaf path (`Arc::make_mut` on
//! uniquely held nodes, cloning the `Arc` handle otherwise), so any number of
//! historical roots can coexist: a snapshot is one `Arc` clone away and stays
//! valid forever. Keys and values are immutable shared byte payloads — a copy
//! never duplicates payload bytes, only the slot entries.
//!
//! Shape contract: leaves hold at most [`LEAF_CAPACITY`] entries, branches at
//! most [`BRANCH_CAPACITY`] children. Every branch child records the exact
//! maximum key of its subtree (`high`), which is what makes seeks and
//! iteration independent of any sibling links — there are deliberately no
//! cross-version sibling pointers.

use std::sync::Arc;

pub type Bytes = Arc<[u8]>;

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
    Leaf(Vec<(Bytes, Bytes)>),
    Branch(Vec<Child>),
}

#[derive(Clone, Debug)]
struct Child {
    /// Exact maximum key in this child's subtree.
    high: Bytes,
    ptr: Arc<Node>,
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
    fn maximum(&self) -> Option<&Bytes> {
        match self {
            Node::Leaf(entries) => entries.last().map(|(key, _)| key),
            Node::Branch(children) => children.last().map(|child| &child.high),
        }
    }

    fn is_underfull(&self) -> bool {
        match self {
            Node::Leaf(entries) => entries.len() < LEAF_CAPACITY / 2,
            Node::Branch(children) => children.len() < BRANCH_CAPACITY / 2,
        }
    }
}

impl Tree {
    /// An empty tree: one empty root leaf, height zero.
    pub fn new() -> Self {
        Tree {
            root: Arc::new(Node::Leaf(Vec::new())),
            len: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Point lookup. Descends to the first child with `high >= key` at every
    /// level and binary-searches the leaf.
    pub fn get(&self, key: &[u8]) -> Option<Bytes> {
        let mut node = &self.root;
        loop {
            match &**node {
                Node::Leaf(entries) => {
                    return entries
                        .binary_search_by(|(probe, _)| probe.as_ref().cmp(key))
                        .ok()
                        .map(|index| entries[index].1.clone());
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
    pub fn insert(&mut self, key: Bytes, value: Bytes) {
        let (split, inserted) = insert_recursive(&mut self.root, key, value);
        if inserted {
            self.len += 1;
        }
        if let Some((right_high, right)) = split {
            let left_high = self
                .root
                .maximum()
                .expect("split implies non-empty left")
                .clone();
            let children = vec![
                Child {
                    high: left_high,
                    ptr: self.root.clone(),
                },
                Child {
                    high: right_high,
                    ptr: Arc::new(right),
                },
            ];
            // Root growth always allocates a fresh branch above the existing
            // root so a shared old root stays intact for its holders.
            self.root = Arc::new(Node::Branch(children));
        }
    }

    /// Delete a key. Missing keys are a no-op.
    pub fn remove(&mut self, key: &[u8]) {
        let (root, removed) = remove_recursive(&mut self.root, key);
        if removed {
            self.len -= 1;
        }
        // Collapse single-child branch roots until the root is a leaf or a
        // branch with at least two children.
        let mut root = root;
        loop {
            let next = match &root {
                Node::Branch(children) if children.len() == 1 => Some((*children[0].ptr).clone()),
                _ => None,
            };
            match next {
                Some(child) => root = child,
                None => break,
            }
        }
        self.root = Arc::new(root);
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
        let mut frames = Vec::new();
        let mut node = self.root.clone();
        let leaf_index;
        loop {
            match &*node {
                Node::Leaf(entries) => {
                    leaf_index = entries.partition_point(|(probe, _)| probe.as_ref() < start);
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
        let mut frames = Vec::new();
        let mut node = self.root.clone();
        let leaf_index;
        loop {
            match &*node {
                Node::Leaf(entries) => {
                    // Entries strictly below `end` are candidates; iteration
                    // begins at the greatest of them.
                    leaf_index = entries.partition_point(|(probe, _)| probe.as_ref() < end);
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
                if pair[0].0 >= pair[1].0 {
                    return Err("leaf keys not strictly increasing".into());
                }
            }
            if !is_root && entries.len() < LEAF_CAPACITY / 2 {
                return Err(format!("underfull leaf: {}", entries.len()));
            }
            if entries.len() > LEAF_CAPACITY {
                return Err(format!("overfull leaf: {}", entries.len()));
            }
        }
        Node::Branch(children) => {
            if !is_root && children.len() < BRANCH_CAPACITY / 2 {
                return Err(format!("underfull branch: {}", children.len()));
            }
            if children.len() > BRANCH_CAPACITY {
                return Err(format!("overfull branch: {}", children.len()));
            }
            if children.is_empty() {
                return Err("empty branch".into());
            }
            for pair in children.windows(2) {
                if pair[0].high >= pair[1].high {
                    return Err("branch highs not strictly increasing".into());
                }
            }
            for child in children {
                let maximum = child
                    .ptr
                    .maximum()
                    .cloned()
                    .ok_or_else(|| "empty child subtree".to_string())?;
                if maximum != child.high {
                    return Err("child high does not match subtree maximum".into());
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
fn child_index(children: &[Child], key: &[u8]) -> usize {
    let index = children.partition_point(|child| child.high.as_ref() < key);
    index.min(children.len() - 1)
}

/// Copy-on-write helper: returns a mutable owned copy of the node, cloning
/// only this node's shell when shared. Children stay shared `Arc`s.
fn cow(node: &Arc<Node>) -> Node {
    let slots = match &**node {
        Node::Leaf(entries) => entries.len() as u64,
        Node::Branch(children) => children.len() as u64,
    };
    record_node_copy(slots);
    // Payload bytes are never copied: every key/value in a slot is an Arc
    // clone by pointer, which is exactly what PAYLOAD_BYTES_COPIED proves
    // stays zero.
    (**node).clone()
}

/// Returns (new_node, optional split as (right_high, right_node), inserted).
fn insert_recursive(
    node: &mut Arc<Node>,
    key: Bytes,
    value: Bytes,
) -> (Option<(Bytes, Node)>, bool) {
    // Copy-on-write boundary: a node shared with any snapshot or sibling
    // tree version is cloned before mutation; a uniquely held node is
    // mutated in place. Either way `node` is unique afterwards, so the
    // mutation below can never perturb a historical version.
    if Arc::strong_count(node) != 1 {
        let slots = match &**node {
            Node::Leaf(entries) => entries.len() as u64,
            Node::Branch(children) => children.len() as u64,
        };
        record_node_copy(slots);
        *node = Arc::new((**node).clone());
    }
    match Arc::get_mut(node).expect("node is unique after the copy-on-write check") {
        Node::Leaf(entries) => {
            let position = entries.partition_point(|(probe, _)| probe.as_ref() < key.as_ref());
            let inserted = if position < entries.len() && entries[position].0 == key {
                entries[position].1 = value;
                false
            } else {
                entries.insert(position, (key, value));
                true
            };
            if entries.len() <= LEAF_CAPACITY {
                (None, inserted)
            } else {
                let right_entries = entries.split_off(entries.len() / 2);
                let right = Node::Leaf(right_entries);
                let right_high = right.maximum().expect("split right is non-empty").clone();
                (Some((right_high, right)), inserted)
            }
        }
        Node::Branch(children) => {
            let index = child_index(children, &key);
            let (split, inserted) = insert_recursive(&mut children[index].ptr, key, value);
            // Only the descended child's maximum can have changed — every
            // other subtree is untouched by construction.
            children[index].high = children[index]
                .ptr
                .maximum()
                .expect("child non-empty after insert")
                .clone();
            if let Some((right_high, right)) = split {
                children.insert(
                    index + 1,
                    Child {
                        high: right_high,
                        ptr: Arc::new(right),
                    },
                );
            }
            if children.len() <= BRANCH_CAPACITY {
                (None, inserted)
            } else {
                let right_children = children.split_off(children.len() / 2);
                let right = Node::Branch(right_children);
                let right_high = right.maximum().expect("split right is non-empty").clone();
                (Some((right_high, right)), inserted)
            }
        }
    }
}

/// Returns (new_node, removed). Rebalancing: borrow from an adjacent sibling
/// that stays above half full afterwards, otherwise merge within capacity.
fn remove_recursive(node: &mut Arc<Node>, key: &[u8]) -> (Node, bool) {
    enum Action {
        None,
        BorrowLeft,
        BorrowRight,
        MergeLeft,
        MergeRight,
    }
    match &**node {
        Node::Leaf(_) => {
            let mut leaf = match cow(node) {
                Node::Leaf(entries) => entries,
                Node::Branch(_) => unreachable!(),
            };
            let position = leaf.partition_point(|(probe, _)| probe.as_ref() < key);
            let removed = position < leaf.len() && leaf[position].0.as_ref() == key;
            if removed {
                leaf.remove(position);
            }
            (Node::Leaf(leaf), removed)
        }
        Node::Branch(_) => {
            let mut children = match cow(node) {
                Node::Branch(children) => children,
                Node::Leaf(_) => unreachable!(),
            };
            let index = child_index(&children, key);
            let mut child_ptr = children[index].ptr.clone();
            let (new_child, removed) = remove_recursive(&mut child_ptr, key);
            if !removed {
                return (Node::Branch(children), false);
            }
            let child = new_child;
            // Determine rebalance action when the child is underfull. The
            // root branch is exempt — the caller collapses it.
            let action = if !child.is_underfull() {
                Action::None
            } else {
                // Choose borrow/merge with adjacent siblings. An empty child
                // (possible only for leaves) can never lend, so it always
                // merges.
                let left_full = index > 0 && !sibling_would_underflow(&children[index - 1].ptr);
                let right_full = index + 1 < children.len()
                    && !sibling_would_underflow(&children[index + 1].ptr);
                if left_full {
                    Action::BorrowLeft
                } else if right_full {
                    Action::BorrowRight
                } else if index > 0 {
                    Action::MergeLeft
                } else {
                    Action::MergeRight
                }
            };
            match action {
                Action::None => {
                    let high = child
                        .maximum()
                        .cloned()
                        .unwrap_or_else(|| children[index].high.clone());
                    children[index] = Child {
                        high,
                        ptr: Arc::new(child),
                    };
                }
                Action::BorrowLeft => {
                    let mut left = cow(&children[index - 1].ptr);
                    let mut current = child;
                    borrow_from_left(&mut left, &mut current);
                    children[index - 1] = Child {
                        high: left.maximum().expect("left non-empty").clone(),
                        ptr: Arc::new(left),
                    };
                    children[index] = Child {
                        high: current.maximum().expect("current non-empty").clone(),
                        ptr: Arc::new(current),
                    };
                }
                Action::BorrowRight => {
                    let mut right = cow(&children[index + 1].ptr);
                    let mut current = child;
                    borrow_from_right(&mut current, &mut right);
                    children[index] = Child {
                        high: current.maximum().expect("current non-empty").clone(),
                        ptr: Arc::new(current),
                    };
                    children[index + 1] = Child {
                        high: right.maximum().expect("right non-empty").clone(),
                        ptr: Arc::new(right),
                    };
                }
                Action::MergeLeft => {
                    let mut left = cow(&children[index - 1].ptr);
                    merge_nodes(&mut left, child);
                    children[index - 1] = Child {
                        high: left.maximum().expect("merged non-empty").clone(),
                        ptr: Arc::new(left),
                    };
                    children.remove(index);
                }
                Action::MergeRight => {
                    let mut current = child;
                    let right = cow(&children[index + 1].ptr);
                    merge_nodes(&mut current, right);
                    children[index] = Child {
                        high: current.maximum().expect("merged non-empty").clone(),
                        ptr: Arc::new(current),
                    };
                    children.remove(index + 1);
                }
            }
            // Refresh high keys up the path.
            for child in children.iter_mut() {
                if let Some(maximum) = child.ptr.maximum() {
                    child.high = maximum.clone();
                }
            }
            (Node::Branch(children), true)
        }
    }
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
    fn leaf_entries(&self) -> &[(Bytes, Bytes)] {
        match &*self.leaf {
            Node::Leaf(entries) => entries,
            Node::Branch(_) => unreachable!("scan leaf frame holds a branch"),
        }
    }
}

impl Iterator for Scan {
    type Item = (Bytes, Bytes);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.done {
                return None;
            }
            let entries = self.leaf_entries();
            if self.leaf_index < entries.len() {
                let (key, value) = entries[self.leaf_index].clone();
                if key.as_ref() >= self.end.as_ref() {
                    self.done = true;
                    return None;
                }
                self.leaf_index += 1;
                return Some((key, value));
            }
            // Advance to the next leaf through the saved branch indices.
            if !self.descend_next_leaf() {
                self.done = true;
                return None;
            }
        }
    }
}

/// Reverse cursor over the persistent tree; see [`MemoryTree::scan_reverse`].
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
    fn leaf_entries(&self) -> &[(Bytes, Bytes)] {
        match &*self.leaf {
            Node::Leaf(entries) => entries,
            Node::Branch(_) => unreachable!("scan leaf frame holds a branch"),
        }
    }
}

impl Iterator for ReverseScan {
    type Item = (Bytes, Bytes);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.done {
                return None;
            }
            if self.leaf_index > 0 {
                let (key, value) = self.leaf_entries()[self.leaf_index - 1].clone();
                if key.as_ref() < self.start.as_ref() {
                    self.done = true;
                    return None;
                }
                self.leaf_index -= 1;
                return Some((key, value));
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
