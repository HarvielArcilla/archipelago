//! Euler tour trees, stored as B-trees.
//!
//! A tree is kept as the walk around it: one entry per vertex and two per edge
//! (arcs), one for each direction. The walk is a sequence in a B-tree, so a
//! small tree is one block and a huge one is only a few levels deep. Every
//! block knows its vertex count and totals, so the root answers for the whole.
//!
//! Lean: total_is_of_walk, trees_are_shallow.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// An entry of a walk: a vertex id, or an arc id with [`ARC`] set.
pub(crate) type Entry = u32;
pub(crate) const ARC: u32 = 1 << 31;
pub(crate) const MARK: u32 = 1 << 30;
/// Vertex and arc ids are below this.
pub(crate) const MAX_ID: u32 = 1 << 30;

/// A marked vertex has spare edges at this forest's level.
pub(crate) const SPARE: u8 = 1;
/// A marked arc belongs to an edge of exactly this forest's level.
pub(crate) const TREE_HERE: u8 = 2;
/// Index of a block. Zero means "none".
pub(crate) type Block = u32;
const NIL: Block = 0;

/// The most and fewest slots in a block; a root may have fewer. The tests also
/// run with tiny blocks, which exercise every case of balancing.
const LEAF_MAX: usize = if cfg!(tiny_blocks) { 8 } else { 64 };
const LEAF_MIN: usize = LEAF_MAX / 4;
const INNER_MAX: usize = if cfg!(tiny_blocks) { 4 } else { 32 };
const INNER_MIN: usize = if cfg!(tiny_blocks) { 2 } else { 8 };

pub(crate) fn arc(edge: u32, back: bool) -> Entry {
    ARC | edge << 1 | back as u32
}

/// What a tree adds up over its vertices.
pub(crate) trait Total: Copy + Default + PartialEq + std::fmt::Debug {
    /// Where the vertices' own values are.
    type Own: Own<Self>;
    fn plus(self, other: Self) -> Self;
    fn minus(self, other: Self) -> Self;
}

/// The value of every vertex. Zero until it is set.
pub(crate) trait Own<T>: Default {
    fn get(&self, v: u32) -> T;
}

/// Upper levels add up nothing, at no cost.
impl Total for () {
    type Own = ();
    fn plus(self, (): ()) {}
    fn minus(self, (): ()) {}
}
impl Own<()> for () {
    fn get(&self, _: u32) {}
}

/// How many counters every vertex has.
pub(crate) const COUNTERS: usize = 4;
pub(crate) type Counts = [i64; COUNTERS];

/// What the bottom level adds up.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Sums {
    pub counts: Counts,
    /// The words of all spares at the vertices, combined with exclusive or. A spare
    /// with both ends below cancels out, so this is about those that leave.
    /// Lean: inner_links_cancel.
    pub leaving: u64,
}

impl Total for Sums {
    type Own = Values;
    // The engine keeps the sum of all magnitudes within i64.
    fn plus(self, o: Self) -> Self {
        let counts = std::array::from_fn(|i| self.counts[i] + o.counts[i]);
        Sums { counts, leaving: self.leaving ^ o.leaving }
    }
    fn minus(self, o: Self) -> Self {
        let counts = std::array::from_fn(|i| self.counts[i] - o.counts[i]);
        Sums { counts, leaving: self.leaving ^ o.leaving }
    }
}

/// Counts and links each have a list of their own, since many graphs have no counts.
#[derive(Default)]
pub(crate) struct Values {
    pub counts: Vec<Counts>,
    pub leaving: Vec<u64>,
}
impl Own<Sums> for Values {
    fn get(&self, v: u32) -> Sums {
        let v = v as usize;
        Sums {
            counts: self.counts.get(v).copied().unwrap_or_default(),
            leaving: self.leaving.get(v).copied().unwrap_or_default(),
        }
    }
}

/// The item at `v` of a list that grows as needed.
fn at_mut<T: Clone + Default>(list: &mut Vec<T>, v: u32) -> &mut T {
    if list.len() <= v as usize {
        list.resize(v as usize + 1, T::default());
    }
    &mut list[v as usize]
}

/// Hashes the engine's own ids, which callers do not choose.
#[derive(Default)]
pub(crate) struct IdHasher(u64);
impl Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, _: &[u8]) {
        unreachable!("only used for integer keys")
    }
    fn write_u32(&mut self, x: u32) {
        self.write_u64(x as u64);
    }
    fn write_u64(&mut self, x: u64) {
        let x = (x ^ (x >> 32)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let x = (x ^ (x >> 29)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        self.0 = x ^ (x >> 32);
    }
}
pub(crate) type IdMap<K, V> = HashMap<K, V, BuildHasherDefault<IdHasher>>;

/// A map from entries to numbers, where zero means absent.
pub(crate) trait Table: Default {
    fn get(&self, key: Entry) -> u32;
    fn set(&mut self, key: Entry, value: u32);
}

/// For the bottom level, where every vertex and most edges appear.
#[derive(Default)]
pub(crate) struct Dense {
    vertices: Vec<u32>,
    arcs: Vec<u32>,
}
impl Table for Dense {
    fn get(&self, key: Entry) -> u32 {
        let list = if key & ARC == 0 { &self.vertices } else { &self.arcs };
        list.get((key & !ARC) as usize).copied().unwrap_or(0)
    }
    fn set(&mut self, key: Entry, value: u32) {
        let list = if key & ARC == 0 { &mut self.vertices } else { &mut self.arcs };
        let i = (key & !ARC) as usize;
        if i >= list.len() {
            list.resize(i + 1, 0);
        }
        list[i] = value;
    }
}

/// For upper levels, which hold a small part of the graph.
#[derive(Default)]
pub(crate) struct Sparse(IdMap<u32, u32>);
impl Table for Sparse {
    fn get(&self, key: Entry) -> u32 {
        self.0.get(&key).copied().unwrap_or(0)
    }
    fn set(&mut self, key: Entry, value: u32) {
        if value == 0 {
            self.0.remove(&key);
        } else {
            self.0.insert(key, value);
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Node<T> {
    parent: Block,
    /// Where the slots are, within the pool for `class`.
    at: u32,
    /// Vertices below.
    size: u32,
    len: u8,
    class: u8,
    /// Zero for a leaf, whose slots are entries. Otherwise slots are blocks,
    /// with the block's `any` in the top two bits.
    height: u8,
    /// Which marks occur below.
    any: u8,
    /// Kept by the owner for roots. See [`Tours::tag`].
    tag: u64,
    /// Sum of the vertices' values below.
    total: T,
}

/// Slot arrays come in five sizes, so that a lone vertex takes little memory.
const CLASSES: usize = 5;
fn capacity(class: u8) -> usize {
    4 << class
}
fn class_for(len: usize) -> u8 {
    (0..CLASSES as u8).find(|&c| capacity(c) >= len).expect("a block holds at most 64 slots")
}

#[derive(Default)]
struct Pool {
    slots: Vec<u32>,
    free: Vec<u32>,
}

pub(crate) struct Tours<T: Total, P> {
    nodes: Vec<Node<T>>,
    free: Vec<Block>,
    pools: [Pool; CLASSES],
    /// The leaf that holds each entry.
    place: P,
    values: T::Own,
}

type Buffer = ([u32; 2 * LEAF_MAX], usize);

impl<T: Total, P: Table> Tours<T, P> {
    pub fn new() -> Self {
        Tours {
            nodes: vec![Node::default()],
            free: Vec::new(),
            pools: Default::default(),
            place: P::default(),
            values: T::Own::default(),
        }
    }

    // ------------------------------------------------------------ blocks

    fn slots(&self, b: Block) -> &[u32] {
        let n = &self.nodes[b as usize];
        let at = n.at as usize;
        &self.pools[n.class as usize].slots[at..at + n.len as usize]
    }

    fn slots_mut(&mut self, b: Block) -> &mut [u32] {
        let n = &self.nodes[b as usize];
        let at = n.at as usize;
        &mut self.pools[n.class as usize].slots[at..at + n.len as usize]
    }

    fn take_array(&mut self, class: u8) -> u32 {
        let pool = &mut self.pools[class as usize];
        pool.free.pop().unwrap_or_else(|| {
            let at = pool.slots.len();
            pool.slots.resize(at + capacity(class), 0);
            u32::try_from(at).expect("out of block space")
        })
    }

    fn new_block(&mut self, height: u8, slots: &[u32]) -> Block {
        let class = class_for(slots.len());
        let at = self.take_array(class);
        self.pools[class as usize].slots[at as usize..at as usize + slots.len()]
            .copy_from_slice(slots);
        let node = Node { at, class, height, len: slots.len() as u8, ..Node::default() };
        if let Some(b) = self.free.pop() {
            self.nodes[b as usize] = node;
            b
        } else {
            let b = u32::try_from(self.nodes.len()).ok().filter(|&b| b < MAX_ID);
            self.nodes.push(node);
            b.expect("out of blocks")
        }
    }

    fn free_block(&mut self, b: Block) {
        let n = self.nodes[b as usize];
        self.pools[n.class as usize].free.push(n.at);
        self.free.push(b);
    }

    /// Replaces the slots of `b`. The caller updates everything derived.
    fn store(&mut self, b: Block, slots: &[u32]) {
        let n = self.nodes[b as usize];
        let need = class_for(slots.len());
        // Shrink only when far too large, to avoid moving back and forth.
        if need > n.class || need + 1 < n.class {
            let at = self.take_array(need);
            self.pools[n.class as usize].free.push(n.at);
            let n = &mut self.nodes[b as usize];
            (n.at, n.class) = (at, need);
        }
        self.nodes[b as usize].len = slots.len() as u8;
        self.slots_mut(b).copy_from_slice(slots);
    }

    fn load(&self, b: Block) -> Buffer {
        let mut buffer = ([0; 2 * LEAF_MAX], self.nodes[b as usize].len as usize);
        buffer.0[..buffer.1].copy_from_slice(self.slots(b));
        buffer
    }

    /// Tells what `slots` hold that they are now in `b`.
    fn adopt(&mut self, b: Block, slots: &[u32]) {
        if self.nodes[b as usize].height == 0 {
            slots.iter().for_each(|s| self.place.set(s & !MARK, b));
        } else {
            slots.iter().for_each(|s| self.nodes[(s & (MAX_ID - 1)) as usize].parent = b);
        }
    }

    /// Vertices and totals of some slots of a block at this height.
    fn measure(&self, height: u8, slots: &[u32]) -> (u32, T) {
        let mut size = 0;
        let mut total = T::default();
        if height > 0 {
            for s in slots {
                let n = &self.nodes[(s & (MAX_ID - 1)) as usize];
                size += n.size;
                total = total.plus(n.total);
            }
        } else {
            for &s in slots.iter().filter(|&s| s & ARC == 0) {
                size += 1;
                total = total.plus(self.values.get(s & !MARK));
            }
        }
        (size, total)
    }

    /// Recomputes which marks occur.
    fn remark(&mut self, b: Block) {
        let n = &self.nodes[b as usize];
        let any = if n.height == 0 {
            self.slots(b)
                .iter()
                .fold(0, |any, s| any | ((s & MARK != 0) as u8) << (s & ARC != 0) as u8)
        } else {
            (self.slots(b).iter().fold(0, |any, s| any | s) >> 30) as u8
        };
        self.nodes[b as usize].any = any;
    }

    fn slot_for(&self, b: Block) -> u32 {
        b | (self.nodes[b as usize].any as u32) << 30
    }

    fn index_in(&self, parent: Block, b: Block) -> usize {
        let found = self.slots(parent).iter().position(|s| s & (MAX_ID - 1) == b);
        found.expect("a block is in its parent")
    }

    fn index_of(&self, leaf: Block, e: Entry) -> usize {
        let found = self.slots(leaf).iter().position(|s| s & !MARK == e);
        found.expect("an entry is in its leaf")
    }

    /// Passes a change at `b`, already applied there, up to the root.
    fn propagate(&mut self, mut b: Block, more: (u32, T), less: (u32, T)) -> Block {
        loop {
            let p = self.nodes[b as usize].parent;
            if p == NIL {
                return b;
            }
            let i = self.index_in(p, b);
            let slot = self.slot_for(b);
            if self.slots(p)[i] != slot {
                self.slots_mut(p)[i] = slot;
                self.remark(p);
            }
            let n = &mut self.nodes[p as usize];
            n.size = n.size + more.0 - less.0;
            n.total = n.total.plus(more.1).minus(less.1);
            b = p;
        }
    }

    // ----------------------------------------------------------- queries

    /// Every block is below this.
    pub fn block_count(&self) -> usize {
        self.nodes.len()
    }

    pub fn holds(&self, e: Entry) -> bool {
        self.place.get(e) != NIL
    }

    pub fn root(&self, e: Entry) -> Block {
        let mut b = self.place.get(e);
        debug_assert_ne!(b, NIL);
        loop {
            let p = self.nodes[b as usize].parent;
            if p == NIL {
                return b;
            }
            b = p;
        }
    }

    pub fn size(&self, root: Block) -> u32 {
        self.nodes[root as usize].size
    }

    pub fn total(&self, root: Block) -> T {
        self.nodes[root as usize].total
    }

    /// A number the owner attaches to a tree. Any change to the tree may lose
    /// it, so the owner sets it again.
    pub fn tag(&self, root: Block) -> u64 {
        self.nodes[root as usize].tag
    }

    pub fn set_tag(&mut self, root: Block, tag: u64) {
        self.nodes[root as usize].tag = tag;
    }

    fn is_marked(slot: u32, mark: u8) -> bool {
        slot & MARK != 0 && (slot & ARC != 0) == (mark == TREE_HERE)
    }

    pub fn set_mark(&mut self, e: Entry, on: bool) {
        let leaf = self.place.get(e);
        let i = self.index_of(leaf, e);
        let slot = if on { e | MARK } else { e };
        if self.slots(leaf)[i] == slot {
            return;
        }
        self.slots_mut(leaf)[i] = slot;
        let mut b = leaf;
        loop {
            let before = self.nodes[b as usize].any;
            self.remark(b);
            let p = self.nodes[b as usize].parent;
            if self.nodes[b as usize].any == before || p == NIL {
                return;
            }
            let i = self.index_in(p, b);
            self.slots_mut(p)[i] = self.slot_for(b);
            b = p;
        }
    }

    /// Whether anything under `root` has `mark`.
    pub fn has_mark(&self, root: Block, mark: u8) -> bool {
        self.nodes[root as usize].any & mark != 0
    }

    /// Some entry under `root` that has `mark`.
    pub fn find_mark(&self, root: Block, mark: u8) -> Option<Entry> {
        let mut b = root;
        if self.nodes[b as usize].any & mark == 0 {
            return None;
        }
        while self.nodes[b as usize].height > 0 {
            let next = self.slots(b).iter().find(|&s| (s >> 30) as u8 & mark != 0);
            b = next.expect("a mark is below") & (MAX_ID - 1);
        }
        self.slots(b).iter().find(|&&s| Self::is_marked(s, mark)).map(|s| s & !MARK)
    }

    /// Visits the marked entries under `b` in walk order until `f` is false.
    fn visit(&self, b: Block, mark: u8, f: &mut impl FnMut(Entry) -> bool) -> bool {
        let n = &self.nodes[b as usize];
        n.any & mark == 0 || self.visit_slots(n.height, self.slots(b), mark, f)
    }

    fn visit_slots(
        &self,
        height: u8,
        slots: &[u32],
        mark: u8,
        f: &mut impl FnMut(Entry) -> bool,
    ) -> bool {
        slots.iter().all(|&s| {
            if height > 0 {
                (s >> 30) as u8 & mark == 0 || self.visit(s & (MAX_ID - 1), mark, f)
            } else {
                !Self::is_marked(s, mark) || f(s & !MARK)
            }
        })
    }

    /// Visits every marked entry in the tree of `e` until `f` is false, starting
    /// at `e` and going on along the walk. The end wraps around, and may visit
    /// an entry again. Returns whether it visited them all.
    pub fn visit_from(&self, e: Entry, mark: u8, f: &mut impl FnMut(Entry) -> bool) -> bool {
        let mut b = self.place.get(e);
        let mut i = self.index_of(b, e);
        loop {
            let n = &self.nodes[b as usize];
            if !self.visit_slots(n.height, &self.slots(b)[i..], mark, f) {
                return false;
            }
            if n.parent == NIL {
                return self.visit(b, mark, f);
            }
            i = self.index_in(n.parent, b) + 1;
            b = n.parent;
        }
    }

    /// Every vertex under `root`, in walk order.
    pub fn vertices(&self, root: Block) -> impl Iterator<Item = u32> + '_ {
        let mut stack = vec![(root, 0)];
        std::iter::from_fn(move || loop {
            let (b, i) = stack.last_mut()?;
            let Some(&s) = self.slots(*b).get(*i) else {
                stack.pop();
                continue;
            };
            *i += 1;
            if self.nodes[*b as usize].height > 0 {
                stack.push((s & (MAX_ID - 1), 0));
            } else if s & ARC == 0 {
                return Some(s & !MARK);
            }
        })
    }

    // ----------------------------------------------------------- balance

    /// Moves the upper half of `b` to a new block after it and returns that.
    /// `b` may be a root, which then gets a parent. Sizes above do not change.
    fn halve(&mut self, b: Block) {
        // First, while every size is right.
        self.make_room_above(b);
        let (buffer, len) = self.load(b);
        let cut = len / 2;
        let height = self.nodes[b as usize].height;
        let new = self.new_block(height, &buffer[cut..len]);
        self.adopt(new, &buffer[cut..len]);
        let (size, total) = self.measure(height, &buffer[cut..len]);
        let n = &mut self.nodes[new as usize];
        (n.size, n.total) = (size, total);
        self.remark(new);
        self.store(b, &buffer[..cut]);
        let n = &mut self.nodes[b as usize];
        (n.size, n.total) = (n.size - size, n.total.minus(total));
        self.remark(b);

        if self.nodes[b as usize].parent == NIL {
            self.new_root(b, new);
        } else {
            self.add_child(b, new, false);
        }
    }

    /// Makes sure the parent of `b`, if any, can take one more block.
    fn make_room_above(&mut self, b: Block) {
        let p = self.nodes[b as usize].parent;
        if p != NIL && self.nodes[p as usize].len as usize == INNER_MAX {
            self.halve(p);
        }
    }

    fn new_root(&mut self, a: Block, b: Block) -> Block {
        let slots = [self.slot_for(a), self.slot_for(b)];
        let (na, nb) = (self.nodes[a as usize], self.nodes[b as usize]);
        let root = self.new_block(na.height + 1, &slots);
        self.adopt(root, &slots);
        let n = &mut self.nodes[root as usize];
        (n.size, n.total) = (na.size + nb.size, na.total.plus(nb.total));
        n.any = na.any | nb.any;
        root
    }

    /// Puts `new` next to its sibling `b`, before or after, in a parent that has
    /// room. Refreshes the marks for both. Does not touch sizes above.
    fn add_child(&mut self, b: Block, new: Block, before: bool) {
        let p = self.nodes[b as usize].parent;
        let i = self.index_in(p, b);
        let (mut buffer, len) = self.load(p);
        buffer[i] = self.slot_for(b);
        let at = if before { i } else { i + 1 };
        buffer.copy_within(at..len, at + 1);
        buffer[at] = self.slot_for(new);
        self.store(p, &buffer[..len + 1]);
        self.nodes[new as usize].parent = p;
        self.remark(p);
    }

    /// Merges two neighbors of the same height into one block if they fit, and
    /// evens them out otherwise. Returns the block that is gone, if any.
    /// Touches nothing above them.
    fn pour(&mut self, a: Block, b: Block) -> Option<Block> {
        let height = self.nodes[a as usize].height;
        let max = if height == 0 { LEAF_MAX } else { INNER_MAX };
        let (mut both, la) = self.load(a);
        let lb = self.nodes[b as usize].len as usize;
        both[la..la + lb].copy_from_slice(self.slots(b));
        let (na, nb) = (self.nodes[a as usize], self.nodes[b as usize]);
        if la + lb <= max {
            // Keep the fuller block, so that fewer entries move.
            let (keep, gone, moved) =
                if la >= lb { (a, b, &both[la..la + lb]) } else { (b, a, &both[..la]) };
            self.adopt(keep, moved);
            self.store(keep, &both[..la + lb]);
            let n = &mut self.nodes[keep as usize];
            (n.size, n.total) = (na.size + nb.size, na.total.plus(nb.total));
            n.any = na.any | nb.any;
            self.free_block(gone);
            return Some(gone);
        }
        let cut = (la + lb) / 2;
        let (to, moved) = if cut < la { (b, &both[cut..la]) } else { (a, &both[la..cut]) };
        self.adopt(to, moved);
        let (size, total) = self.measure(height, moved);
        let (from, to) = if to == a { (b, a) } else { (a, b) };
        self.store(a, &both[..cut]);
        self.store(b, &both[cut..la + lb]);
        let n = &mut self.nodes[from as usize];
        (n.size, n.total) = (n.size - size, n.total.minus(total));
        let n = &mut self.nodes[to as usize];
        (n.size, n.total) = (n.size + size, n.total.plus(total));
        self.remark(a);
        self.remark(b);
        None
    }

    /// Restores the minimum length of `b` and the blocks above it. Sizes above
    /// must already be right.
    fn refill(&mut self, mut b: Block) {
        loop {
            let Node { parent, len, height, .. } = self.nodes[b as usize];
            if parent == NIL {
                if height > 0 && len == 1 {
                    let child = self.slots(b)[0] & (MAX_ID - 1);
                    self.nodes[child as usize].parent = NIL;
                    self.free_block(b);
                }
                return;
            }
            let min = if height == 0 { LEAF_MIN } else { INNER_MIN };
            if len as usize >= min {
                return;
            }
            let i = self.index_in(parent, b);
            let near = if i > 0 { i - 1 } else { i + 1 };
            let near = self.slots(parent)[near] & (MAX_ID - 1);
            let (x, y) = if i > 0 { (near, b) } else { (b, near) };
            let gone = self.pour(x, y);
            let (mut buffer, mut n) = self.load(parent);
            for z in [x, y] {
                let i = self.index_in(parent, z) - (z == y && gone == Some(x)) as usize;
                if gone == Some(z) {
                    buffer.copy_within(i + 1..n, i);
                    n -= 1;
                } else {
                    buffer[i] = self.slot_for(z);
                }
            }
            self.store(parent, &buffer[..n]);
            self.remark(parent);
            b = parent;
        }
    }

    /// Joins two sequences, given as roots. Lean: halve_flatten.
    fn join(&mut self, a: Block, b: Block) -> Block {
        if a == NIL || b == NIL {
            return a | b;
        }
        let (ha, hb) = (self.nodes[a as usize].height, self.nodes[b as usize].height);
        if ha == hb {
            return match self.pour(a, b) {
                Some(gone) => a ^ b ^ gone,
                None => self.new_root(a, b),
            };
        }
        // Hang the lower tree at the near edge of the higher one.
        let low_is_last = ha > hb;
        let (high, low) = if low_is_last { (a, b) } else { (b, a) };
        let mut near = high;
        while self.nodes[near as usize].height > ha.min(hb) {
            let slots = self.slots(near);
            near = if low_is_last { slots[slots.len() - 1] } else { slots[0] } & (MAX_ID - 1);
        }
        let Node { size, total, len, height, .. } = self.nodes[low as usize];
        let max = if height == 0 { LEAF_MAX } else { INNER_MAX };
        if self.nodes[near as usize].len as usize + len as usize <= max {
            // Pour `low` into `near`, whichever is fuller stays; the parent of
            // `near` must keep pointing at the right block.
            let parent = self.nodes[near as usize].parent;
            let i = self.index_in(parent, near);
            let (x, y) = if low_is_last { (near, low) } else { (low, near) };
            let gone = self.pour(x, y).expect("they fit");
            let kept = x ^ y ^ gone;
            self.nodes[kept as usize].parent = parent;
            self.slots_mut(parent)[i] = self.slot_for(kept);
            self.remark(parent);
            return self.propagate(kept, (size, total), (0, T::default()));
        }
        self.make_room_above(near);
        if (len as usize) < if height == 0 { LEAF_MIN } else { INNER_MIN } {
            let (x, y) = if low_is_last { (near, low) } else { (low, near) };
            self.pour(x, y);
        }
        self.add_child(near, low, !low_is_last);
        // Whatever moved between the two, together they grew by `low`.
        let parent = self.nodes[low as usize].parent;
        let n = &mut self.nodes[parent as usize];
        (n.size, n.total) = (n.size + size, n.total.plus(total));
        self.propagate(parent, (size, total), (0, T::default()))
    }

    /// Splits the sequence before position `i` of `leaf`. Lean: halve_flatten.
    fn split(&mut self, leaf: Block, i: usize) -> (Block, Block) {
        let (mut left, mut right) = (NIL, NIL);
        let (mut b, mut lo, mut hi) = (leaf, i, i);
        loop {
            // `b` keeps the slots before `lo`; those from `hi` on move out.
            let (buffer, len) = self.load(b);
            let Node { parent, height, size, total, .. } = self.nodes[b as usize];
            let index = if parent == NIL { 0 } else { self.index_in(parent, b) };
            let (mut l, mut r) = (NIL, NIL);
            let mut moved = (0, T::default());
            if hi == 0 {
                // The whole leaf goes right.
                self.nodes[b as usize].parent = NIL;
                r = b;
            } else if hi < len {
                r = self.new_block(height, &buffer[hi..len]);
                self.adopt(r, &buffer[hi..len]);
                moved = self.measure(height, &buffer[hi..len]);
                let n = &mut self.nodes[r as usize];
                (n.size, n.total) = moved;
                self.remark(r);
                r = self.unwrap_single(r);
            }
            if lo > 0 {
                let (size, total) = if lo == hi {
                    (size - moved.0, total.minus(moved.1))
                } else {
                    self.measure(height, &buffer[..lo])
                };
                self.store(b, &buffer[..lo]);
                let n = &mut self.nodes[b as usize];
                (n.size, n.total, n.parent) = (size, total, NIL);
                self.remark(b);
                l = self.unwrap_single(b);
            } else if hi > 0 {
                self.free_block(b);
            }
            left = self.join(l, left);
            right = self.join(right, r);
            if parent == NIL {
                return (left, right);
            }
            (b, lo, hi) = (parent, index, index + 1);
        }
    }

    /// A root with one child is replaced by the child.
    fn unwrap_single(&mut self, b: Block) -> Block {
        let n = &self.nodes[b as usize];
        if n.height == 0 || n.len > 1 {
            return b;
        }
        let child = self.slots(b)[0] & (MAX_ID - 1);
        self.nodes[child as usize].parent = NIL;
        self.free_block(b);
        child
    }

    /// Inserts entries before position `i` of `leaf`, which must have room.
    fn insert(&mut self, leaf: Block, i: usize, new: &[u32], more: (u32, T)) -> Block {
        let (mut buffer, len) = self.load(leaf);
        buffer.copy_within(i..len, i + new.len());
        buffer[i..i + new.len()].copy_from_slice(new);
        self.store(leaf, &buffer[..len + new.len()]);
        self.adopt(leaf, new);
        let n = &mut self.nodes[leaf as usize];
        (n.size, n.total) = (n.size + more.0, n.total.plus(more.1));
        self.remark(leaf);
        self.propagate(leaf, more, (0, T::default()))
    }

    // ------------------------------------------------------------- trees

    /// Adds `v` as a tree of its own.
    pub fn add_vertex(&mut self, v: u32) {
        let b = self.new_block(0, &[v]);
        self.adopt(b, &[v]);
        let total = self.values.get(v);
        let n = &mut self.nodes[b as usize];
        (n.size, n.total) = (1, total);
    }

    /// Forgets `v`, which must be a tree of its own.
    pub fn drop_vertex(&mut self, v: u32) {
        let b = self.place.get(v);
        debug_assert!(self.nodes[b as usize].parent == NIL && self.nodes[b as usize].len == 1);
        self.free_block(b);
        self.place.set(v, NIL);
    }

    /// Joins two different trees with an edge. The walk of the smaller, turned
    /// to start at its end of the edge, goes in right after the other end.
    /// Returns the root. Lean: turn_is_tour, link_is_tour.
    pub fn link(&mut self, u: u32, v: u32, edge: u32, here: bool) -> Block {
        let (ru, rv) = (self.root(u), self.root(v));
        debug_assert_ne!(ru, rv);
        let (u, v, small) = if self.size(ru) >= self.size(rv) { (u, v, rv) } else { (v, u, ru) };
        // One arc carries the mark, so each edge is found once.
        let out = arc(edge, false) | if here { MARK } else { 0 };
        let back = arc(edge, true);

        let Node { height, len, size, total, .. } = self.nodes[small as usize];
        if height == 0 && len as usize + 2 <= LEAF_MAX / 2 {
            let mut new = [0; LEAF_MAX / 2];
            let n = len as usize + 2;
            let turn = self.index_of(small, v);
            let slots = self.slots(small);
            new[0] = out;
            new[1..n - 1 - turn].copy_from_slice(&slots[turn..]);
            new[n - 1 - turn..n - 1].copy_from_slice(&slots[..turn]);
            new[n - 1] = back;
            self.free_block(small);
            let mut leaf = self.place.get(u);
            if self.nodes[leaf as usize].len as usize + n > LEAF_MAX {
                self.halve(leaf);
                leaf = self.place.get(u);
            }
            let i = self.index_of(leaf, u) + 1;
            return self.insert(leaf, i, &new[..n], (size, total));
        }

        let leaf = self.place.get(v);
        let (a, b) = self.split(leaf, self.index_of(leaf, v));
        let mut middle = self.join(b, a);
        for (e, first) in [(out, true), (back, false)] {
            let one = self.new_block(0, &[e]);
            self.adopt(one, &[e]);
            self.remark(one);
            middle = if first { self.join(one, middle) } else { self.join(middle, one) };
        }
        let leaf = self.place.get(u);
        let (left, right) = self.split(leaf, self.index_of(leaf, u) + 1);
        let left = self.join(left, middle);
        self.join(left, right)
    }

    /// Removes an edge, which leaves two trees: the walk between its arcs, and
    /// the rest. Lean: cut_is_tour.
    pub fn cut(&mut self, edge: u32) {
        let (a, b) = (arc(edge, false), arc(edge, true));
        let (la, lb) = (self.place.get(a), self.place.get(b));
        if la == lb {
            // Both arcs in one block: take the middle out and close the gap.
            let (i, j) = (self.index_of(la, a), self.index_of(la, b));
            let (i, j) = (i.min(j), i.max(j));
            let (mut buffer, len) = self.load(la);
            let new = self.new_block(0, &buffer[i + 1..j]);
            self.adopt(new, &buffer[i + 1..j]);
            let (size, total) = self.measure(0, &buffer[i + 1..j]);
            let n = &mut self.nodes[new as usize];
            (n.size, n.total) = (size, total);
            self.remark(new);
            buffer.copy_within(j + 1..len, i);
            self.store(la, &buffer[..len - (j + 1 - i)]);
            let n = &mut self.nodes[la as usize];
            (n.size, n.total) = (n.size - size, n.total.minus(total));
            self.remark(la);
            self.propagate(la, (0, T::default()), (size, total));
            self.refill(la);
        } else {
            let (l, r) = self.split(la, self.index_of(la, a));
            let r = self.drop_first(r, a);
            let b_is_left = l != NIL && self.root(b) == l;
            let lb = self.place.get(b);
            let (before, after) = self.split(lb, self.index_of(lb, b));
            let after = self.drop_first(after, b);
            if b_is_left {
                self.join(before, r);
            } else {
                self.join(l, after);
            }
        }
        self.place.set(a, NIL);
        self.place.set(b, NIL);
    }

    /// Removes all edges under `root` for which `dead` is true, by reading the
    /// whole walk once. Lean: shed_are_tours.
    pub fn cut_many(&mut self, root: Block, dead: impl Fn(u32) -> bool) {
        let mut walk = Vec::with_capacity(3 * self.size(root) as usize);
        self.take_apart(root, &mut walk);
        // The parts of the walk whose first arc has been read but not the second:
        // where each starts in `open`, and its edge.
        let mut open: Vec<u32> = Vec::new();
        let mut starts: Vec<(usize, u32)> = Vec::new();
        for slot in walk {
            let edge = (slot & !ARC & !MARK) >> 1;
            if slot & ARC == 0 || !dead(edge) {
                open.push(slot);
                continue;
            }
            self.place.set(slot & !MARK, NIL);
            match starts.last() {
                Some(&(start, first)) if first == edge => {
                    starts.pop();
                    self.build(&open[start..]);
                    open.truncate(start);
                }
                _ => starts.push((open.len(), edge)),
            }
        }
        self.build(&open);
    }

    /// Frees every block under `b` and adds its slots to `walk`.
    fn take_apart(&mut self, b: Block, walk: &mut Vec<u32>) {
        if self.nodes[b as usize].height == 0 {
            walk.extend(self.slots(b));
        } else {
            let (kids, n) = self.load(b);
            kids[..n].iter().for_each(|k| self.take_apart(k & (MAX_ID - 1), walk));
        }
        self.free_block(b);
    }

    /// The walk of the tree at `root`, marks included.
    pub fn walk(&self, root: Block) -> Vec<u32> {
        let mut walk = Vec::with_capacity(3 * self.size(root) as usize);
        self.read(root, &mut walk);
        walk
    }

    fn read(&self, b: Block, walk: &mut Vec<u32>) {
        if self.nodes[b as usize].height == 0 {
            walk.extend(self.slots(b));
        } else {
            self.slots(b).iter().for_each(|s| self.read(s & (MAX_ID - 1), walk));
        }
    }

    /// Takes `mark` off everything under `b`.
    pub fn clear_marks(&mut self, b: Block, mark: u8) {
        let Node { any, height, .. } = self.nodes[b as usize];
        if any & mark == 0 {
            return;
        }
        self.nodes[b as usize].any = any & !mark;
        if height == 0 {
            let marked = |s: &&mut u32| Self::is_marked(**s, mark);
            self.slots_mut(b).iter_mut().filter(marked).for_each(|s| *s &= !MARK);
        } else {
            self.slots_mut(b).iter_mut().for_each(|s| *s &= !((mark as u32) << 30));
            for i in 0..self.nodes[b as usize].len as usize {
                self.clear_marks(self.slots(b)[i] & (MAX_ID - 1), mark);
            }
        }
    }

    /// Makes one tree out of a walk, in place of all trees that hold parts of it.
    pub fn replace(&mut self, walk: &[u32]) {
        let vertices = walk.iter().filter(|&s| s & ARC == 0).map(|s| s & !MARK);
        let mut old: Vec<Block> =
            vertices.filter(|&v| self.holds(v)).map(|v| self.root(v)).collect();
        old.sort_unstable();
        old.dedup();
        let mut parts = Vec::new();
        for root in old {
            self.take_apart(root, &mut parts);
        }
        debug_assert!(parts.len() <= walk.len());
        self.build(walk);
    }

    /// Removes arc `e`, the first entry under `root`. Returns the new root.
    fn drop_first(&mut self, root: Block, e: Entry) -> Block {
        let leaf = self.place.get(e);
        debug_assert_eq!(self.index_of(leaf, e), 0);
        let (buffer, len) = self.load(leaf);
        if len == 1 {
            debug_assert_eq!(leaf, root);
            self.free_block(leaf);
            return NIL;
        }
        self.store(leaf, &buffer[1..len]);
        self.remark(leaf);
        self.propagate(leaf, Default::default(), Default::default());
        let witness = buffer[1] & !MARK;
        self.refill(leaf);
        self.root(witness)
    }

    /// Builds a tree from its whole walk, in time linear in its length. Entries
    /// may carry marks. They must not be in any tree.
    pub fn build(&mut self, walk: &[u32]) -> Block {
        let mut height = 0;
        let mut row = self.build_row(height, walk, LEAF_MAX);
        while row.len() > 1 {
            height += 1;
            let slots: Vec<u32> = row.iter().map(|&b| self.slot_for(b)).collect();
            row = self.build_row(height, &slots, INNER_MAX);
        }
        row[0]
    }

    fn build_row(&mut self, height: u8, slots: &[u32], max: usize) -> Vec<Block> {
        // Three quarters full, evenly, which keeps every block above the
        // minimum and leaves room to grow.
        let blocks = slots.len().div_ceil(max * 3 / 4);
        let cut = |i: usize| i * slots.len() / blocks;
        (0..blocks)
            .map(|i| {
                let slots = &slots[cut(i)..cut(i + 1)];
                let b = self.new_block(height, slots);
                self.adopt(b, slots);
                let (size, total) = self.measure(height, slots);
                let n = &mut self.nodes[b as usize];
                (n.size, n.total) = (size, total);
                self.remark(b);
                b
            })
            .collect()
    }

    /// A marked entry, for [`build`](Self::build).
    pub fn marked(e: Entry) -> u32 {
        e | MARK
    }

    /// Checks structure and summaries under `root`, and returns the walk.
    pub fn check(&self, root: Block) -> Vec<u32> {
        let mut walk = Vec::new();
        self.check_block(root, true, &mut walk);
        walk
    }

    fn check_block(&self, b: Block, is_root: bool, walk: &mut Vec<u32>) {
        let n = &self.nodes[b as usize];
        let (min, max) = match (n.height, is_root) {
            (0, false) => (LEAF_MIN, LEAF_MAX),
            (0, true) => (1, LEAF_MAX),
            (_, false) => (INNER_MIN, INNER_MAX),
            (_, true) => (2, INNER_MAX),
        };
        assert!((min..=max).contains(&(n.len as usize)), "block of length {}", n.len);
        assert_eq!(n.parent == NIL, is_root);
        let mut sum = (0, T::default());
        let mut any = 0;
        for &s in self.slots(b) {
            if n.height > 0 {
                let c = s & (MAX_ID - 1);
                let child = &self.nodes[c as usize];
                assert_eq!((child.parent, child.height + 1), (b, n.height));
                assert_eq!(s, self.slot_for(c), "stale marks");
                self.check_block(c, false, walk);
                sum = (sum.0 + child.size, sum.1.plus(child.total));
                any |= child.any;
            } else {
                assert_eq!(self.place.get(s & !MARK), b, "entry thinks it is elsewhere");
                walk.push(s);
                if s & ARC == 0 {
                    sum = (sum.0 + 1, sum.1.plus(self.values.get(s & !MARK)));
                }
                any |= ((s & MARK != 0) as u8) << (s & ARC != 0) as u8;
            }
        }
        assert_eq!((n.size, n.total), sum, "stale summary");
        assert_eq!(n.any, any, "stale marks");
    }
}

impl<P: Table> Tours<Sums, P> {
    /// The vertices' own values. Set them directly only before there are any trees.
    pub fn values(&mut self) -> &mut Values {
        &mut self.values
    }

    pub fn counts(&self, v: u32) -> Counts {
        self.values.get(v).counts
    }

    /// The words of the spares at `v`, combined.
    pub fn leaving(&self, v: u32) -> u64 {
        self.values.get(v).leaving
    }

    pub fn set_counts(&mut self, v: u32, counts: Counts) {
        let old = std::mem::replace(at_mut(&mut self.values.counts, v), counts);
        let mut b = self.place.get(v);
        while b != NIL {
            let n = &mut self.nodes[b as usize];
            (0..counts.len()).for_each(|i| n.total.counts[i] += counts[i] - old[i]);
            b = n.parent;
        }
    }

    /// Notes that a spare with this word came or went between `ends`. In blocks that
    /// hold both ends, it cancels out. Lean: inner_links_cancel.
    pub fn toggle(&mut self, ends: [u32; 2], word: u64) {
        ends.into_iter().for_each(|v| *at_mut(&mut self.values.leaving, v) ^= word);
        // Within a tree, both walks reach their first common block at the same time.
        let [mut a, mut b] = ends.map(|v| self.place.get(v));
        while a != b {
            for b in [&mut a, &mut b].into_iter().filter(|b| **b != NIL) {
                let n = &mut self.nodes[*b as usize];
                n.total.leaving ^= word;
                *b = n.parent;
            }
        }
    }
}
