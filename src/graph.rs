//! Fully dynamic connectivity after Holm, de Lichtenberg and Thorup
//! (J. ACM 48(4), 2001), with a bounded look before the full search.
//!
//! Every edge has a level, starting at 0. `F_i` is a spanning forest of the
//! edges with level at least `i`, so `F_0` spans the graph. Two invariants
//! give the O(log^2 n) amortized update bound:
//!
//! 1. A tree of `F_i` has at most `n / 2^i` vertices, where `n` is the most
//!    there have been at a time.
//! 2. The ends of a spare edge of level `i` are connected in `F_i`.
//!
//! Comments of the form "Lean: name" point at the theorem in `proofs/` that
//! justifies a step.

use crate::tour::{
    arc, Block, Counts, Dense, Sparse, Sums, Table, Total, Tours, ARC, MARK, SPARE, TREE_HERE,
};

use std::cmp::Reverse;
use std::collections::{hash_map::RandomState, BinaryHeap};
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Identifies an island. An identifier is never reused.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct IslandId(pub u64);

/// Something that happened to the islands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Change {
    /// Two islands became one. The larger one keeps its identifier.
    Merged {
        /// The identifier that remains.
        kept: IslandId,
        /// The identifier that is gone for good.
        absorbed: IslandId,
    },
    /// One island became two. The larger part keeps the identifier.
    Split {
        /// The identifier of the larger part.
        kept: IslandId,
        /// The new identifier of the smaller part.
        created: IslandId,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub(crate) enum Kind {
    #[default]
    Absent,
    /// Remembered, but connects nothing, since it has a hub at an end.
    Idle,
    Spare,
    Tree,
}

/// Everything there is to know about a link, once. The links at a vertex are its
/// spares, in one list per level, and the rest, in one list. So a link needs
/// room for only one list per end. Lean: lists_cover_links.
///
/// Edge numbers in lists are one higher than the edge, so that zero is "none".
#[derive(Default)]
pub(crate) struct Edge {
    pub ends: [u32; 2],
    next: [u32; 2],
    prev: [u32; 2],
    /// From the top: 44 bits for the deadline, 13 for the generation, 5 for the
    /// level and 2 for the kind. The deadline is atomic so that clients can renew
    /// links at the same time. The rest changes only while nobody else is here, so
    /// the larger of two words is the one with the later deadline.
    /// Lean: renew_comm, packed_order.
    word: AtomicU64,
}

/// A deadline that never comes.
pub(crate) const FOREVER: u64 = u64::MAX;
/// The last time that fits, about 557 years after the start. Whatever is due later
/// lasts forever.
pub(crate) const LAST: u64 = (1 << 44) - 2;
const TIME: u32 = 20;
const GENERATION: u32 = 7;
const LEVEL: u32 = 2;
/// How many generations there are before they repeat. A timer may then take a link
/// for its own, but it still rings only when that link is due.
const GENERATIONS: u64 = 1 << (TIME - GENERATION);

impl Edge {
    fn side(&self, v: u32) -> usize {
        (self.ends[0] != v) as usize
    }
    pub fn other(&self, v: u32) -> u32 {
        self.ends[0] ^ self.ends[1] ^ v
    }

    fn word(&self) -> u64 {
        self.word.load(Relaxed)
    }

    /// The link is alive while the clock is below this.
    pub fn deadline(&self) -> u64 {
        match self.word() >> TIME {
            time if time > LAST => FOREVER,
            time => time,
        }
    }

    /// Moves the deadline to `deadline` unless it is later already. Returns what it
    /// was before.
    pub fn renew(&self, deadline: u64) -> u64 {
        let rest = self.word() & ((1 << TIME) - 1);
        let old = self.word.fetch_max(deadline.min(LAST + 1) << TIME | rest, Relaxed) >> TIME;
        if old > LAST {
            FOREVER
        } else {
            old
        }
    }

    /// Moves the deadline, also to an earlier time.
    pub fn set_deadline(&mut self, deadline: u64) {
        self.set(TIME, 44, deadline.min(LAST + 1));
    }

    /// Distinguishes links that reuse a number.
    pub fn generation(&self) -> u16 {
        (self.word() >> GENERATION & (GENERATIONS - 1)) as u16
    }

    pub fn kind(&self) -> Kind {
        [Kind::Absent, Kind::Idle, Kind::Spare, Kind::Tree][(self.word() & 3) as usize]
    }

    fn level(&self) -> usize {
        (self.word() >> LEVEL & 31) as usize
    }

    fn set(&mut self, from: u32, bits: u32, value: u64) {
        debug_assert!(value >> bits == 0);
        let word = self.word.get_mut();
        *word = *word & !(((1 << bits) - 1) << from) | value << from;
    }

    fn set_kind(&mut self, kind: Kind) {
        self.set(0, 2, kind as u64);
    }

    fn set_level(&mut self, level: usize) {
        self.set(LEVEL, 5, level as u64);
    }
}

/// Gives every edge a word of 64 bits, no two the same and none zero, that nobody can
/// predict who does not know the key. It is a permutation, so a word also tells its edge.
struct Words(u64);

impl Words {
    fn new() -> Self {
        // The standard library's source of random keys.
        let key = RandomState::new().build_hasher().finish();
        Words(key | 1 << 63) // So no edge is mapped to zero.
    }

    fn word(&self, e: u32) -> u64 {
        let x = self.0 ^ e as u64;
        let x = (x ^ x >> 30).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let x = (x ^ x >> 27).wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^ x >> 31
    }

    /// The edge that has this word, if any.
    fn edge(&self, word: u64) -> Option<u32> {
        let x = word ^ word >> 31 ^ word >> 62;
        let x = x.wrapping_mul(0x3196_42B2_D24D_8EC3);
        let x = x ^ x >> 27 ^ x >> 54;
        let x = x.wrapping_mul(0x96DE_1B17_3F11_9089);
        let x = x ^ x >> 30 ^ x >> 60;
        u32::try_from(x ^ self.0).ok()
    }
}

/// Puts `e` first in the lists of its ends, and tells which were empty.
fn enlist(first: &mut impl Table, edges: &mut [Edge], e: u32) -> [bool; 2] {
    let ends = edges[e as usize].ends;
    [0, 1].map(|side| {
        let v = ends[side];
        let next = first.get(v);
        edges[e as usize].next[side] = next;
        edges[e as usize].prev[side] = 0;
        if let Some(n) = next.checked_sub(1) {
            let n = &mut edges[n as usize];
            n.prev[n.side(v)] = e + 1;
        }
        first.set(v, e + 1);
        next == 0
    })
}

/// Takes `e` out of the lists of its ends, and tells which are empty now.
fn delist(first: &mut impl Table, edges: &mut [Edge], e: u32) -> [bool; 2] {
    let Edge { ends, next, prev, .. } = edges[e as usize];
    [0, 1].map(|side| {
        let (v, next, prev) = (ends[side], next[side], prev[side]);
        if let Some(n) = next.checked_sub(1) {
            let n = &mut edges[n as usize];
            n.prev[n.side(v)] = prev;
        }
        if let Some(p) = prev.checked_sub(1) {
            let p = &mut edges[p as usize];
            p.next[p.side(v)] = next;
        } else {
            first.set(v, next);
        }
        next == 0 && prev == 0
    })
}

/// `F_i` and the spare edges of level `i`.
struct Level<T: Total, P> {
    tours: Tours<T, P>,
    /// The first spare edge at each vertex.
    spares: P,
}

/// Cutting one edge takes about as long as reading the walk of this many
/// vertices. A tree that loses more edges than that is read whole.
const READ_ALL: usize = if cfg!(tiny_blocks) { 4 } else { 32 };

/// How many spares any removal may look at before the full search.
const GLANCE: u64 = if cfg!(tiny_blocks) { 2 } else { 512 };

/// Looks at more spares than this count as long.
const LONG_LOOK: u64 = if cfg!(tiny_blocks) { 4 } else { 4096 };

/// What it takes to move everything that a look saw up a level, for each spare and
/// vertex, in units of looking at one spare. Measured, not guessed: no rule is better
/// in the worst case than to pay when looks have cost as much as this, and any other
/// price is worse. Lean: break_even_is_optimal.
///
/// If the look proved that there is no way out, lists of spares move whole.
const MOVE_ALL: u64 = 1;
/// Otherwise they move one by one.
const MOVE_SEEN: u64 = 5;

/// A tree of up to this many vertices for each spare that was looked at is copied in
/// one piece.
const COPY_REACH: u64 = 8;

/// Which spares have one end in a part.
enum Leaving {
    Nothing,
    Only(u32),
    Several,
}

enum Glance {
    Found(u32),
    NothingThere,
    GaveUp,
}

impl<T: Total, P: Table> Level<T, P> {
    fn new() -> Self {
        Level { tours: Tours::new(), spares: P::default() }
    }

    fn ensure(&mut self, v: u32) {
        if !self.tours.holds(v) {
            self.tours.add_vertex(v);
        }
    }

    fn add_spare(&mut self, edges: &mut [Edge], e: u32) {
        let new = enlist(&mut self.spares, edges, e);
        for (v, _) in edges[e as usize].ends.into_iter().zip(new).filter(|x| x.1) {
            self.tours.set_mark(v, true);
        }
    }

    fn remove_spare(&mut self, edges: &mut [Edge], e: u32) {
        let gone = delist(&mut self.spares, edges, e);
        for (v, _) in edges[e as usize].ends.into_iter().zip(gone).filter(|x| x.1) {
            self.tours.set_mark(v, false);
        }
    }

    /// Whichever of `u` and `v` is in the smaller tree.
    fn smaller(&self, u: u32, v: u32) -> u32 {
        let size = |x| self.tours.size(self.tours.root(x));
        if size(u) <= size(v) {
            u
        } else {
            v
        }
    }

    /// Looks at up to `left` spares without moving any, and counts it down. It
    /// starts at the end of the removed edge, since detours tend to be close by.
    fn glance(&self, edges: &[Edge], small: Block, end: u32, left: &mut u64) -> Glance {
        let mut found = None;
        let all = self.tours.visit_from(end, SPARE, &mut |x| {
            let mut e = self.spares.get(x);
            while e != 0 {
                if *left == 0 {
                    return false;
                }
                *left -= 1;
                let edge = &edges[e as usize - 1];
                if self.tours.root(edge.other(x)) != small {
                    found = Some(e - 1);
                    return false;
                }
                e = edge.next[edge.side(x)];
            }
            true
        });
        match found {
            Some(e) => Glance::Found(e),
            None if all => Glance::NothingThere,
            None => Glance::GaveUp,
        }
    }

    /// The spares that a look from `end` sees before it gets to `last`.
    fn seen_before(&self, edges: &[Edge], end: u32, last: u32) -> Vec<u32> {
        let mut seen = Vec::new();
        self.tours.visit_from(end, SPARE, &mut |x| {
            let mut e = self.spares.get(x);
            while e != 0 && e - 1 != last {
                seen.push(e - 1);
                let edge = &edges[e as usize - 1];
                e = edge.next[edge.side(x)];
            }
            e == 0
        });
        seen
    }

    /// Takes the tree edges of this level in the tree `small`.
    fn harvest_trees(&mut self, small: Block) -> Vec<u32> {
        let mut trees = Vec::new();
        // Changing marks never restructures a tree, so `small` stays its root.
        while let Some(a) = self.tours.find_mark(small, TREE_HERE) {
            self.tours.set_mark(a, false);
            trees.push((a & !ARC) >> 1);
        }
        trees
    }

    /// Takes the spares at the tree `small` until one leaves it. Returns those to
    /// move up and the one that leaves, if any.
    fn harvest_spares(&mut self, edges: &mut [Edge], small: Block) -> (Vec<u32>, Option<u32>) {
        let mut spares = Vec::new();
        while let Some(x) = self.tours.find_mark(small, SPARE) {
            loop {
                let e = self.spares.get(x);
                if e == 0 {
                    break;
                }
                let e = e - 1;
                let other = edges[e as usize].other(x);
                self.remove_spare(edges, e);
                if self.tours.root(other) != small {
                    return (spares, Some(e));
                }
                spares.push(e);
            }
        }
        (spares, None)
    }
}

impl<P: Table> Level<(), P> {
    /// Forgets `v` if nothing at this level concerns it any more.
    fn tidy(&mut self, v: u32) {
        if self.tours.holds(v)
            && self.spares.get(v) == 0
            && self.tours.size(self.tours.root(v)) == 1
        {
            self.tours.drop_vertex(v);
        }
    }
}

pub(crate) struct Graph {
    /// `F_0`. Its trees are the islands. Each root is tagged with the island's
    /// identifier.
    base: Level<Sums, Dense>,
    /// `F_1` and up.
    upper: Vec<Level<(), Sparse>>,
    /// One more than the highest vertex so far.
    vertices: u32,
    alive: usize,
    next_name: u64,
    edges: Vec<Edge>,
    words: Words,
    /// The first edge at each vertex that is no spare.
    rest: Dense,
    islands: usize,
    /// The next tag for a part of a tree. See [`rejoin`](Self::rejoin).
    next_tag: u64,
    /// [`GLANCE`], except in tests.
    glance: u64,
    /// Spares that removals may look at beyond that. Every update adds `glance`,
    /// so all such looks together cost no more than a constant number per
    /// update, which keeps the amortized bound. Lean: never_overdrawn.
    savings: u64,
    /// How many spares long looks have seen that no full search has made up for.
    owed: u64,
    /// Tree edges that came and went, if somebody wants to know.
    pub news: Option<Vec<(bool, [u32; 2])>>,
}

/// Runs `$body` with `$l` bound to level `$i`.
macro_rules! at {
    ($s:ident, $i:expr, $l:ident => $body:expr) => {
        if $i == 0 {
            let $l = &$s.base;
            $body
        } else {
            let $l = &$s.upper[$i - 1];
            $body
        }
    };
    (mut $s:ident, $i:expr, $l:ident => $body:expr) => {
        if $i == 0 {
            let $l = &mut $s.base;
            $body
        } else {
            let $l = &mut $s.upper[$i - 1];
            $body
        }
    };
}

impl Graph {
    pub fn new() -> Self {
        Graph {
            base: Level::new(),
            upper: Vec::new(),
            vertices: 0,
            alive: 0,
            next_name: 1,
            edges: Vec::new(),
            words: Words::new(),
            rest: Dense::default(),
            islands: 0,
            next_tag: 1 << 63,
            glance: GLANCE,
            savings: 0,
            owed: 0,
            news: None,
        }
    }

    fn fresh_name(&mut self) -> u64 {
        self.next_name += 1;
        self.next_name - 1
    }

    /// Adds `v`, which must be absent.
    pub fn add_vertex(&mut self, v: u32) {
        self.vertices = self.vertices.max(v + 1);
        self.alive += 1;
        self.base.tours.add_vertex(v);
        let name = self.fresh_name();
        self.base.tours.set_tag(self.root(v), name);
        self.islands += 1;
    }

    /// The ends of every tree edge.
    pub fn forest(&self) -> impl Iterator<Item = [u32; 2]> + '_ {
        self.edges.iter().filter(|e| e.kind() == Kind::Tree).map(|e| e.ends)
    }

    pub fn holds(&self, v: u32) -> bool {
        self.base.tours.holds(v)
    }

    /// Removes `v`, which must have no edges and no counts.
    /// Lean: alone_connects_nothing.
    pub fn remove_vertex(&mut self, v: u32) {
        self.base.tours.drop_vertex(v);
        self.alive -= 1;
        self.islands -= 1;
    }

    pub fn island_count(&self) -> usize {
        self.islands
    }

    /// The root of the island of `v`. Good until the next change.
    pub fn root(&self, v: u32) -> Block {
        self.base.tours.root(v)
    }

    pub fn name(&self, root: Block) -> IslandId {
        IslandId(self.base.tours.tag(root))
    }

    pub fn size(&self, root: Block) -> usize {
        self.base.tours.size(root) as usize
    }

    pub fn totals(&self, root: Block) -> Counts {
        self.base.tours.total(root).counts
    }

    pub fn members(&self, v: u32) -> impl Iterator<Item = u32> + '_ {
        self.base.tours.vertices(self.root(v))
    }

    pub fn counts(&self, v: u32) -> Counts {
        self.base.tours.counts(v)
    }

    pub fn set_counts(&mut self, v: u32, counts: Counts) {
        self.base.tours.set_counts(v, counts);
    }

    /// The lowest vertex and the identifier of every island.
    pub fn names(&self) -> impl Iterator<Item = (u32, IslandId)> + '_ {
        let mut seen = vec![false; self.base.tours.block_count()];
        let held = (0..self.vertices).filter(|&v| self.holds(v));
        held.filter_map(move |v| {
            let root = self.root(v);
            let new = !std::mem::replace(&mut seen[root as usize], true);
            new.then(|| (v, self.name(root)))
        })
    }

    pub fn next_name(&self) -> u64 {
        self.next_name
    }

    /// Gives the island of `v` a name it had before.
    pub fn rename(&mut self, v: u32, name: IslandId) {
        let root = self.root(v);
        self.base.tours.set_tag(root, name.0);
    }

    pub fn set_next_name(&mut self, next: u64) {
        self.next_name = next;
    }

    pub fn edge_mut(&mut self, e: u32) -> &mut Edge {
        &mut self.edges[e as usize]
    }

    /// Every edge there has been, by number.
    pub fn edges(&self) -> &[Edge] {
        &self.edges
    }

    /// Records edge `e`, which must be a number no longer in use or the next new
    /// one. It has to become [`idle`](Self::idle) or be [inserted](Self::insert).
    pub fn record(&mut self, e: u32, ends: [u32; 2], deadline: u64) {
        let mut edge = Edge { ends, ..Edge::default() };
        edge.set_deadline(deadline);
        if let Some(old) = self.edges.get_mut(e as usize) {
            debug_assert_eq!(old.kind(), Kind::Absent);
            let generation = (old.generation() as u64 + 1) % GENERATIONS;
            edge.set(GENERATION, TIME - GENERATION, generation);
            *old = edge;
        } else {
            debug_assert_eq!(self.edges.len(), e as usize);
            self.edges.push(edge);
        }
    }

    /// Lists an absent edge without connecting anything.
    pub fn idle(&mut self, e: u32) {
        self.edges[e as usize].set_kind(Kind::Idle);
        enlist(&mut self.rest, &mut self.edges, e);
    }

    /// Makes an idle edge absent.
    pub fn drop_idle(&mut self, e: u32) {
        debug_assert_eq!(self.edges[e as usize].kind(), Kind::Idle);
        self.edges[e as usize].set_kind(Kind::Absent);
        delist(&mut self.rest, &mut self.edges, e);
    }

    /// The edges at `v`, in no particular order. Lean: lists_cover_links.
    pub fn edges_at(&self, v: u32) -> impl Iterator<Item = u32> + '_ {
        let spares = self.upper.iter().map(move |l| l.spares.get(v));
        let firsts = [self.rest.get(v), self.base.spares.get(v)].into_iter().chain(spares);
        firsts.flat_map(move |mut next| {
            std::iter::from_fn(move || {
                let e = next.checked_sub(1)?;
                let edge = &self.edges[e as usize];
                next = edge.next[edge.side(v)];
                Some(e)
            })
        })
    }

    /// Connects the ends of a recorded edge that is in no list. The ends are in
    /// increasing order.
    pub fn insert(&mut self, e: u32) -> Option<Change> {
        // It may have been here before, and got to a higher level.
        self.edges[e as usize].set_level(0);
        let ends = self.edges[e as usize].ends;
        self.savings = self.savings.saturating_add(self.glance);
        let [u, v] = ends;
        let (ru, rv) = (self.root(u), self.root(v));
        if ru == rv {
            self.edges[e as usize].set_kind(Kind::Spare);
            self.base.add_spare(&mut self.edges, e); // Lean: add_inside
            self.toggle(e);
            return None;
        }
        // Ties go to the older identifier.
        let rank = |r| (self.size(r), Reverse(self.name(r)));
        let (kept, absorbed) = if rank(ru) > rank(rv) { (ru, rv) } else { (rv, ru) };
        let (kept, absorbed) = (self.name(kept), self.name(absorbed));
        self.edges[e as usize].set_kind(Kind::Tree);
        enlist(&mut self.rest, &mut self.edges, e);
        self.tell(true, e);
        let root = self.base.tours.link(u, v, e, true); // Lean: add_across
        self.base.tours.set_tag(root, kept.0);
        self.islands -= 1;
        Some(Change::Merged { kept, absorbed })
    }

    /// Notes that spare `e` comes or goes. Its level does not matter.
    fn toggle(&mut self, e: u32) {
        self.base.tours.toggle(self.edges[e as usize].ends, self.words.word(e));
    }

    /// What leaves the island of `v`, right after edges were cut.
    ///
    /// Something leaves for certain unless this says `Nothing`. If the words of what
    /// leaves cancel out by chance, `Nothing` or `Only` is wrong, which has a chance of
    /// about one in 2^64 per cut. Lean: nothing_leaves, only_one_leaves,
    /// chance_is_one_word.
    fn leaving(&self, v: u32) -> Leaving {
        let root = self.root(v);
        let word = self.base.tours.total(root).leaving;
        if word == 0 {
            return Leaving::Nothing;
        }
        let only = self.words.edge(word).filter(|&e| {
            self.edges.get(e as usize).is_some_and(|edge| {
                edge.kind() == Kind::Spare
                    && edge.ends.iter().filter(|&&x| self.root(x) == root).count() == 1
            })
        });
        only.map_or(Leaving::Several, Leaving::Only)
    }

    fn tell(&mut self, added: bool, e: u32) {
        if let Some(news) = &mut self.news {
            news.push((added, self.edges[e as usize].ends));
        }
    }

    /// Removes edge `e`, which must be a spare or a tree edge.
    pub fn remove(&mut self, e: u32) -> Option<Change> {
        let edge = &self.edges[e as usize];
        let ([u, v], kind, level) = (edge.ends, edge.kind(), edge.level());
        self.savings = self.savings.saturating_add(self.glance);
        self.edges[e as usize].set_kind(Kind::Absent);
        if kind == Kind::Spare {
            self.toggle(e);
            at!(mut self, level, l => l.remove_spare(&mut self.edges, e)); // Lean: remove_spare
            self.tidy(u, v, level);
            return None;
        }
        debug_assert_eq!(kind, Kind::Tree);
        delist(&mut self.rest, &mut self.edges, e);
        self.tell(false, e);
        let name = self.name(self.root(u));
        for i in 0..=level {
            at!(mut self, i, l => l.tours.cut(e));
        }
        let mended = match self.leaving(self.base.smaller(u, v)) {
            Leaving::Nothing => false,
            Leaving::Only(e) => {
                // Whatever its level, it is the only one, so also the highest.
                let i = self.edges[e as usize].level();
                at!(mut self, i, l => l.remove_spare(&mut self.edges, e));
                self.join(e, i);
                true
            }
            Leaving::Several => (0..=level).rev().any(|i| self.reconnect(u, v, i)),
        };
        for i in 1..=level {
            self.tidy(u, v, i);
        }
        let (ru, rv) = (self.root(u), self.root(v));
        if mended {
            self.base.tours.set_tag(ru, name.0); // Lean: remove_spare
            return None;
        }
        self.islands += 1; // Lean: split_in_two
        let created = self.fresh_name();
        // The larger part keeps the name. On a tie, the lower end's part does.
        let (big, small) = if self.size(ru) >= self.size(rv) { (ru, rv) } else { (rv, ru) };
        self.base.tours.set_tag(big, name.0);
        self.base.tours.set_tag(small, created);
        Some(Change::Split { kept: name, created: IslandId(created) })
    }

    fn tidy(&mut self, u: u32, v: u32, level: usize) {
        if level > 0 {
            self.upper[level - 1].tidy(u);
            self.upper[level - 1].tidy(v);
        }
    }

    /// Removes any number of edges at once, none idle or absent. The
    /// result depends only on the graph and the edges, not on their order: of
    /// each island's parts, the largest keeps the name, and of equal ones that
    /// with the lowest end of a removed edge.
    pub fn remove_all(&mut self, dead: &[u32], out: &mut Vec<Change>) {
        if let [e] = dead {
            out.extend(self.remove(*e));
            return;
        }
        self.savings = self.savings.saturating_add(self.glance * dead.len() as u64);
        // Spares first, so that no search finds an edge that is about to go.
        // Lean: spares_go_first.
        let mut trees = Vec::new();
        for &e in dead {
            let edge = &self.edges[e as usize];
            let ([u, v], kind, level) = (edge.ends, edge.kind(), edge.level());
            self.edges[e as usize].set_kind(Kind::Absent);
            if kind == Kind::Tree {
                delist(&mut self.rest, &mut self.edges, e);
                self.tell(false, e);
                trees.push(e);
            } else {
                self.toggle(e);
                at!(mut self, level, l => l.remove_spare(&mut self.edges, e));
                self.tidy(u, v, level);
            }
        }
        if trees.is_empty() {
            return;
        }

        // The trees that fall apart, per level: each edge with its tree.
        let level = |g: &Self, e: u32| g.edges[e as usize].level();
        let top = trees.iter().map(|&e| level(self, e)).max().unwrap_or(0);
        let mut cuts: Vec<Vec<(u64, u32)>> = Vec::new();
        for i in 0..=top {
            let cut = trees.iter().filter(|&&e| level(self, e) >= i);
            let tree = |e: u32| {
                let u = self.edges[e as usize].ends[0];
                // The name at the bottom, where it has to be put back.
                if i == 0 {
                    self.name(self.root(u)).0
                } else {
                    self.upper[i - 1].tours.root(u) as u64
                }
            };
            let mut cut: Vec<(u64, u32)> = cut.map(|&e| (tree(e), e)).collect();
            cut.sort_unstable();
            cuts.push(cut);
        }
        for (i, cut) in cuts.iter().enumerate().skip(1) {
            cut.iter().for_each(|&(_, e)| self.upper[i - 1].tours.cut(e));
        }
        for group in cuts[0].chunk_by(|a, b| a.0 == b.0) {
            let root = self.root(self.edges[group[0].1 as usize].ends[0]);
            if group.len() * READ_ALL >= self.size(root) {
                let edges = &self.edges;
                self.base.tours.cut_many(root, |e| edges[e as usize].kind() == Kind::Absent);
            } else {
                group.iter().for_each(|&(_, e)| self.base.tours.cut(e));
            }
        }

        // From the top down, as after a single cut.
        for i in (1..=top).rev() {
            for group in cuts[i].chunk_by(|a, b| a.0 == b.0) {
                self.rejoin(i, group);
            }
        }
        let mut broken = Vec::new();
        for group in cuts[0].chunk_by(|a, b| a.0 == b.0) {
            let parts = self.rejoin(0, group);
            if parts.len() == 1 {
                self.base.tours.set_tag(self.root(parts[0]), group[0].0);
            } else {
                broken.push((group[0].0, parts));
            }
        }
        for &e in &trees {
            let [u, v] = self.edges[e as usize].ends;
            (1..=level(self, e)).for_each(|i| self.tidy(u, v, i));
        }
        if !broken.is_empty() {
            self.name_parts(dead, broken, out);
        }
    }

    /// Joins the parts of one tree of `F_i` again as far as level-`i` spares
    /// allow. `cuts` are the edges it lost. Returns a vertex of each part left.
    ///
    /// Always takes the smallest part, which may therefore move up a level, and
    /// never has to search the last one.
    /// Lean: smallest_piece_fits, last_piece_is_closed, closed_pieces_are_islands.
    fn rejoin(&mut self, i: usize, cuts: &[(u64, u32)]) -> Vec<u32> {
        // Roots are tagged with the part they belong to. These tags are never
        // used twice, and differ from every name.
        let first = self.next_tag;
        // A vertex and the size of each part.
        let mut parts: Vec<(u32, u32)> = Vec::with_capacity(cuts.len() + 1);
        let mut done = Vec::new();
        let mut queue = Vec::new();
        for &(_, e) in cuts {
            for v in self.edges[e as usize].ends {
                at!(mut self, i, l => {
                    let root = l.tours.root(v);
                    if l.tours.tag(root) < first {
                        let k = parts.len() as u32;
                        l.tours.set_tag(root, first + k as u64);
                        let size = l.tours.size(root);
                        parts.push((v, size));
                        if l.tours.has_mark(root, SPARE) {
                            queue.push(Reverse((size, k)));
                        } else {
                            done.push(v); // Lean: no_way_out
                        }
                    }
                });
            }
        }
        self.next_tag += parts.len() as u64;
        let mut left = queue.len();
        let mut queue = BinaryHeap::from(queue);
        while let Some(Reverse((size, k))) = queue.pop() {
            let (v, now) = parts[k as usize];
            if size != now {
                continue; // It has grown since, or is part of another.
            }
            if left == 1 {
                done.push(v);
                break;
            }
            left -= 1;
            let Some(e) = self.way_out(v, i) else {
                done.push(v);
                continue;
            };
            let tag = |g: &Self, x: u32| at!(g, i, l => l.tours.tag(l.tours.root(x)));
            let [a, b] = self.edges[e as usize].ends;
            let own = first + k as u64;
            let other = if tag(self, a) == own { tag(self, b) } else { tag(self, a) };
            self.join(e, i);
            at!(mut self, i, l => l.tours.set_tag(l.tours.root(v), other));
            let other = (other - first) as u32;
            parts[k as usize].1 = 0;
            parts[other as usize].1 += size;
            queue.push(Reverse((parts[other as usize].1, other)));
        }
        done
    }

    /// Names the parts of islands that broke, given as each old name with a
    /// vertex of each part.
    fn name_parts(&mut self, dead: &[u32], broken: Vec<(u64, Vec<u32>)>, out: &mut Vec<Change>) {
        // The lowest end of a removed edge in each part. Every tag set here is
        // replaced by a name below.
        let first = self.next_tag;
        let mut lowest = Vec::new();
        for (_, parts) in &broken {
            for &v in parts {
                self.base.tours.set_tag(self.root(v), first + lowest.len() as u64);
                lowest.push(u32::MAX);
            }
        }
        for &e in dead {
            for v in self.edges[e as usize].ends {
                let tag = self.base.tours.tag(self.root(v));
                if tag >= first {
                    let low = &mut lowest[(tag - first) as usize];
                    *low = v.min(*low);
                }
            }
        }
        // Islands come in order of their names, so that new names do not depend on
        // how the trees happen to look.
        let mut lowest = lowest.into_iter();
        for (name, parts) in broken {
            let size = |v| Reverse(self.size(self.root(v)));
            let mut parts: Vec<_> =
                parts.into_iter().zip(&mut lowest).map(|(v, low)| (size(v), low)).collect();
            parts.sort_unstable();
            self.base.tours.set_tag(self.root(parts[0].1), name);
            for &(_, v) in &parts[1..] {
                let created = self.fresh_name();
                self.base.tours.set_tag(self.root(v), created);
                out.push(Change::Split { kept: IslandId(name), created: IslandId(created) });
            }
            self.islands += parts.len() - 1;
        }
    }

    /// Looks for a level-`i` spare that rejoins the trees of `u` and `v`.
    fn reconnect(&mut self, u: u32, v: u32, i: usize) -> bool {
        let end = at!(self, i, l => l.smaller(u, v));
        let found = self.way_out(end, i);
        found.is_some_and(|e| {
            self.join(e, i);
            true
        })
    }

    /// Finds a level-`i` spare that leaves the tree of `end` and takes it out of
    /// its lists. The tree must be at most half of what it was cut from. A look
    /// that moves nothing comes first, since the full search has to move the
    /// whole tree up a level even if a way out is close by.
    fn way_out(&mut self, end: u32, i: usize) -> Option<u32> {
        if i == 0 {
            match self.leaving(end) {
                Leaving::Nothing => return None,
                Leaving::Only(e) => {
                    self.base.remove_spare(&mut self.edges, e);
                    return Some(e);
                }
                Leaving::Several => {}
            }
        }
        let small = at!(self, i, l => l.tours.root(end));
        // A look that gets to the end costs far less than moving everything, so it
        // may use all there is. Lean: never_overdrawn.
        let spend = self.savings;
        let mut left = self.glance + spend;
        let seen = at!(self, i, l => l.glance(&self.edges, small, end, &mut left));
        self.savings = left.min(spend);
        // The same long look may be needed over and over, say if one link between
        // two dense halves comes and goes. A full search costs several times as
        // much, but then the next look has nothing to see. So search in full once
        // looks have cost as much. Lean: searches_are_paid_for.
        let looked = self.glance + spend - left;
        if looked > LONG_LOOK {
            self.owed += looked;
            let size = at!(self, i, l => l.tours.size(small)) as u64;
            let each = if matches!(seen, Glance::NothingThere) { MOVE_ALL } else { MOVE_SEEN };
            let price = each * (looked + size);
            if self.owed >= price {
                self.owed -= price;
                return self.search(small, i, looked, end, seen);
            }
        }
        match seen {
            Glance::Found(e) => {
                at!(mut self, i, l => l.remove_spare(&mut self.edges, e));
                Some(e)
            }
            Glance::NothingThere => None, // Lean: no_way_out
            Glance::GaveUp => self.search(small, i, looked, end, seen),
        }
    }

    /// The full search. Everything it inspects in vain moves up a level, which
    /// pays for it. Lean: smaller_half_fits, few_levels.
    ///
    /// Comes after a look at `looked` spares from `end`, and takes over what it saw.
    fn search(
        &mut self,
        small: Block,
        i: usize,
        looked: u64,
        end: u32,
        seen: Glance,
    ) -> Option<u32> {
        // What the look saw in vain has to move, not what some other order would
        // find first. Otherwise the next look sees it all again.
        let known = match seen {
            Glance::Found(e) => Some((at!(self, i, l => l.seen_before(&self.edges, end, e)), e)),
            _ => None,
        };
        // Copying takes time for each vertex, also where no edge has to move.
        let size = at!(self, i, l => l.tours.size(small)) as u64;
        if size > 1 && size <= COPY_REACH * looked {
            if self.raise_whole(small, i, matches!(seen, Glance::NothingThere)) {
                return None;
            }
        } else {
            let trees = at!(mut self, i, l => l.harvest_trees(small));
            self.make_level(i + 1);
            let up = &mut self.upper[i];
            for &e in &trees {
                let [a, b] = self.edges[e as usize].ends;
                self.edges[e as usize].set_level(i + 1);
                up.ensure(a);
                up.ensure(b);
                up.tours.link(a, b, e, true);
            }
        }
        if let Some((seen, last)) = known {
            for e in seen {
                // Seen from both ends, it comes up twice.
                if self.edges[e as usize].level() == i {
                    at!(mut self, i, l => l.remove_spare(&mut self.edges, e));
                    self.raise_spare(e, i);
                }
            }
            at!(mut self, i, l => l.remove_spare(&mut self.edges, last));
            return Some(last);
        }
        let (spares, found) = at!(mut self, i, l => l.harvest_spares(&mut self.edges, small));
        spares.into_iter().for_each(|e| self.raise_spare(e, i));
        found
    }

    fn make_level(&mut self, i: usize) {
        if self.upper.len() < i {
            self.upper.push(Level::new());
        }
    }

    fn raise_spare(&mut self, e: u32, i: usize) {
        self.edges[e as usize].set_level(i + 1);
        self.upper[i].add_spare(&mut self.edges, e);
    }

    /// Moves the edges of the tree `small` up a level in one piece. Once they have
    /// moved, the tree above is the same tree, whatever parts of it there were
    /// before. Lean: raised_tree_is_whole.
    ///
    /// Its spares go along if the tree is `closed`, that is, if none leaves it.
    /// Returns whether they did.
    fn raise_whole(&mut self, small: Block, i: usize, closed: bool) -> bool {
        self.make_level(i + 1);
        let mut walk = at!(self, i, l => l.tours.walk(small));
        at!(mut self, i, l => l.tours.clear_marks(small, TREE_HERE));
        let marked = |s: u32| s & MARK != 0;
        for &s in walk.iter().filter(|&&s| s & ARC != 0 && marked(s)) {
            self.edges[((s & !ARC & !MARK) >> 1) as usize].set_level(i + 1);
        }
        if closed {
            // So do all spares, a list at a time.
            at!(mut self, i, l => l.tours.clear_marks(small, SPARE));
            for v in walk.iter().filter(|&&s| s & ARC == 0 && marked(s)).map(|s| s & !MARK) {
                let first = at!(mut self, i, l => {
                    let first = l.spares.get(v);
                    l.spares.set(v, 0);
                    first
                });
                self.append_spares(v, first, i);
            }
        }
        let up = &mut self.upper[i];
        for s in &mut walk {
            let e = *s & !MARK;
            let mark = if e & ARC == 0 {
                up.spares.get(e) != 0
            } else {
                // One arc carries the mark.
                e & 1 == 0 && self.edges[((e & !ARC) >> 1) as usize].level() == i + 1
            };
            *s = if mark { e | MARK } else { e };
        }
        up.tours.replace(&walk);
        closed
    }

    /// Moves the list of level-`i` spares at `v` that starts at `first` up a level,
    /// in front of the list there.
    fn append_spares(&mut self, v: u32, first: u32, i: usize) {
        let up = &mut self.upper[i];
        let rest = up.spares.get(v);
        up.spares.set(v, first);
        let mut at = first;
        loop {
            let edge = &mut self.edges[at as usize - 1];
            let side = edge.side(v);
            edge.set_level(i + 1);
            if edge.next[side] == 0 {
                edge.next[side] = rest;
                break;
            }
            at = edge.next[side];
        }
        if let Some(rest) = rest.checked_sub(1) {
            let edge = &mut self.edges[rest as usize];
            let side = edge.side(v);
            edge.prev[side] = at;
        }
    }

    /// Turns level-`i` edge `e`, no longer in any list, into a tree edge.
    fn join(&mut self, e: u32, i: usize) {
        self.toggle(e);
        self.edges[e as usize].set_kind(Kind::Tree);
        enlist(&mut self.rest, &mut self.edges, e);
        self.tell(true, e);
        let [a, b] = self.edges[e as usize].ends;
        for j in 0..=i {
            at!(mut self, j, l => {
                l.ensure(a);
                l.ensure(b);
                l.tours.link(a, b, e, j == i);
            });
        }
    }

    /// Builds a graph at once, in time linear in its size apart from sorting
    /// out islands. `names` are as from [`names`](Self::names), and `links` come
    /// with their deadlines and whether they connect anything.
    pub fn build(
        alive: usize,
        counts: &[Counts],
        links: Vec<([u32; 2], u64, bool)>,
        names: &[(u32, IslandId)],
        next_name: u64,
    ) -> Self {
        let mut g = Graph::new();
        let n = counts.len();
        g.vertices = n as u32;
        g.alive = alive;
        g.next_name = next_name;
        g.islands = names.len();
        if counts.iter().any(|c| *c != Counts::default()) {
            g.base.tours.values().counts = counts.to_vec();
        }
        // The edges at each vertex, in one array.
        let mut end = vec![0u32; n + 1];
        let active = |l: &&([u32; 2], u64, bool)| l.2;
        links.iter().filter(active).flat_map(|l| l.0).for_each(|v| end[v as usize + 1] += 1);
        (1..=n).for_each(|i| end[i] += end[i - 1]);
        let mut next = end.clone();
        let mut around = vec![0u32; end[n] as usize];
        g.edges.reserve(links.len());
        for (e, (ends, deadline, active)) in (0..).zip(links) {
            g.record(e, ends, deadline);
            if !active {
                g.idle(e);
                continue;
            }
            g.edges[e as usize].set_kind(Kind::Spare);
            for v in ends {
                let at = &mut end[v as usize];
                around[*at as usize] = e;
                *at += 1;
            }
        }
        g.base.tours.values().leaving = vec![0; n];
        // One depth-first walk per island gives its tour. Lean: build_is_tour.
        let mut seen = vec![false; n];
        let mut walk: Vec<u32> = Vec::new();
        let mut stack: Vec<(u32, u32)> = Vec::new();
        for &(first, name) in names {
            walk.clear();
            walk.push(first);
            seen[first as usize] = true;
            stack.push((first, u32::MAX));
            while let Some(&(v, by)) = stack.last() {
                let at = &mut next[v as usize];
                if *at == end[v as usize] {
                    stack.pop();
                    if by != u32::MAX {
                        walk.push(arc(by, true));
                    }
                    continue;
                }
                let e = around[*at as usize];
                *at += 1;
                let w = g.edges[e as usize].other(v);
                if !seen[w as usize] {
                    seen[w as usize] = true;
                    g.edges[e as usize].set_kind(Kind::Tree);
                    walk.push(Tours::<Sums, Dense>::marked(arc(e, false)));
                    walk.push(w);
                    stack.push((w, e));
                }
            }
            for &v in walk.iter().filter(|&s| s & ARC == 0) {
                let (from, to) = (v.checked_sub(1).map_or(0, |u| end[u as usize]), end[v as usize]);
                let around = &around[from as usize..to as usize];
                let spares = around.iter().filter(|&&e| g.edges[e as usize].kind() == Kind::Spare);
                let word = spares.fold(0, |word, &e| word ^ g.words.word(e));
                g.base.tours.values().leaving[v as usize] = word;
            }
            let root = g.base.tours.build(&walk);
            g.base.tours.set_tag(root, name.0);
        }
        for e in 0..g.edges.len() as u32 {
            match g.edges[e as usize].kind() {
                Kind::Spare => g.base.add_spare(&mut g.edges, e),
                Kind::Tree => _ = enlist(&mut g.rest, &mut g.edges, e),
                _ => {}
            }
        }
        g
    }

    /// Panics if any structural invariant is broken. Reads everything.
    pub fn check(&self) {
        let mut trees = 0;
        for i in 0..=self.upper.len() {
            at!(self, i, l => trees += self.check_level(l, i));
        }
        let present = self.edges.iter().filter(|e| e.kind() == Kind::Tree).count();
        let held = (0..self.vertices).filter(|&v| self.base.tours.holds(v)).count();
        assert_eq!(held, self.alive);
        assert_eq!(present, self.alive - self.islands, "F_0 is not a spanning forest");
        assert!(trees >= present);
        let mut leaving = vec![0; self.vertices as usize];
        for (e, edge) in (0..).zip(&self.edges).filter(|e| e.1.kind() == Kind::Spare) {
            edge.ends.iter().for_each(|&v| leaving[v as usize] ^= self.words.word(e));
        }
        for v in 0..self.vertices {
            assert_eq!(self.base.tours.leaving(v), leaving[v as usize], "a wrong word");
        }
        let mut listed = 0;
        for v in 0..self.vertices {
            let (mut e, mut prev) = (self.rest.get(v), 0);
            while e != 0 {
                let edge = &self.edges[e as usize - 1];
                assert!(matches!(edge.kind(), Kind::Tree | Kind::Idle) && edge.ends.contains(&v));
                assert_eq!(edge.prev[edge.side(v)], prev);
                (prev, listed) = (e, listed + 1);
                e = edge.next[edge.side(v)];
            }
        }
        let rest = self.edges.iter().filter(|e| matches!(e.kind(), Kind::Tree | Kind::Idle));
        assert_eq!(listed, 2 * rest.count(), "an edge is not listed at both ends");
    }

    fn check_level<T: Total, P: Table>(&self, l: &Level<T, P>, i: usize) -> usize {
        let mut seen = std::collections::HashSet::new();
        let mut arcs = 0;
        for v in 0..self.vertices {
            // Upper levels hold only what has edges there.
            if i > 0 && l.tours.holds(v) {
                assert!(self.base.tours.holds(v));
                assert!(l.spares.get(v) != 0 || l.tours.size(l.tours.root(v)) > 1);
            }
            let mut e = l.spares.get(v);
            let mut prev = 0;
            while e != 0 {
                let edge = &self.edges[e as usize - 1];
                assert_eq!((edge.kind(), edge.level()), (Kind::Spare, i));
                assert_eq!(edge.prev[edge.side(v)], prev);
                let w = edge.other(v);
                assert_eq!(l.tours.root(v), l.tours.root(w), "ends apart in F_{i}");
                prev = e;
                e = edge.next[edge.side(v)];
            }
            if !l.tours.holds(v) || !seen.insert(l.tours.root(v)) {
                continue;
            }
            let root = l.tours.root(v);
            assert!(
                (l.tours.size(root) as usize) << i <= self.vertices as usize,
                "too big for level {i}"
            );
            // Follow the walk: each arc must leave from where the last entry
            // arrived, and the end must come back to the start.
            let walk = l.tours.check(root);
            let ids: Vec<u32> = walk.iter().map(|s| s & !(1 << 30)).collect();
            let start = ids.iter().position(|x| x & ARC == 0).unwrap();
            let mut here = ids[start];
            let mut used = std::collections::HashMap::new();
            for k in 1..=ids.len() {
                let (entry, marked) = {
                    let k = (start + k) % ids.len();
                    (ids[k], walk[k] & 1 << 30 != 0)
                };
                if entry & ARC == 0 {
                    assert_eq!(entry, here, "the walk jumps");
                    assert_eq!(marked, l.spares.get(entry) != 0);
                } else {
                    let e = (entry & !ARC) >> 1;
                    let edge = &self.edges[e as usize];
                    assert!(edge.kind() == Kind::Tree && edge.level() >= i);
                    assert!(edge.ends.contains(&here), "the walk jumps");
                    assert_eq!(marked, edge.level() == i && entry & 1 == 0);
                    here = edge.other(here);
                    *used.entry(e).or_insert(0) += 1;
                }
            }
            assert!(used.values().all(|&n| n == 2));
            assert_eq!(used.len() + 1, l.tours.size(root) as usize, "not a tree");
            arcs += used.len();
        }
        let expected = self.edges.iter().filter(|e| e.kind() == Kind::Tree && e.level() >= i);
        assert_eq!(arcs, expected.count(), "F_{i} misses an edge");
        arcs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_of_a_link_do_not_touch_each_other() {
        assert_eq!(std::mem::size_of::<Edge>(), 32);
        let mut edge = Edge::default();
        edge.set_kind(Kind::Tree);
        edge.set_level(31);
        edge.set(GENERATION, 13, GENERATIONS - 1);
        let rest = |e: &Edge| (e.kind(), e.level(), e.generation());
        let full = (Kind::Tree, 31, GENERATIONS as u16 - 1);
        assert_eq!((edge.deadline(), rest(&edge) == full), (0, true));
        for (deadline, holds) in [(7, 7), (3, 7), (LAST, LAST), (LAST + 1, FOREVER), (9, FOREVER)] {
            edge.renew(deadline);
            assert_eq!((edge.deadline(), rest(&edge) == full), (holds, true));
        }
        assert_eq!(edge.renew(FOREVER), FOREVER);
        edge.set_deadline(12);
        assert_eq!((edge.deadline(), rest(&edge) == full), (12, true));
        edge.set_level(0);
        assert_eq!((edge.deadline(), edge.level(), edge.kind() == Kind::Tree), (12, 0, true));
    }

    /// Words are different, tell their edges, and stand for nothing else.
    #[test]
    fn a_word_tells_its_edge() {
        for _ in 0..100 {
            let words = Words::new();
            let mut seen = std::collections::HashSet::from([0]);
            for e in (0..200).chain(u32::MAX - 200..=u32::MAX) {
                assert!(seen.insert(words.word(e)));
                assert_eq!(words.edge(words.word(e)), Some(e));
                assert_eq!(words.edge(words.word(e) ^ words.word(e / 2 + 1000)), None);
            }
        }
    }

    /// Two dense halves with some links in between.
    fn halves(half: u32, ways: u32) -> (Graph, Vec<[u32; 2]>) {
        let mut g = Graph::new();
        (0..2 * half).for_each(|v| g.add_vertex(v));
        let mut links = Vec::new();
        for h in [0, half] {
            links.extend((0..half).flat_map(|a| (0..a).map(move |b| [h + b, h + a])));
        }
        links.extend((0..ways).map(|w| [half - 1 - w, 2 * half - 1 - w]));
        for (e, &ends) in (0..).zip(&links) {
            g.record(e, ends, FOREVER);
            g.insert(e);
        }
        (g, links)
    }

    fn cut(g: &mut Graph, links: &[[u32; 2]], e: u32) -> Option<Change> {
        let change = g.remove(e);
        g.record(e, links[e as usize], FOREVER);
        change
    }

    /// With at most one way left, no spare has to be looked at, however many there
    /// are. Lean: nothing_leaves, only_one_leaves.
    #[test]
    fn the_last_two_ways_need_no_look() {
        for ways in [1, 2] {
            let (mut g, links) = halves(60, ways);
            // Any look would use some of this up.
            (g.glance, g.savings) = (0, 1 << 40);
            for round in 0..50 {
                let e = links.len() as u32 - 1 - round % ways;
                assert_eq!(cut(&mut g, &links, e).is_some(), ways == 1);
                g.insert(e);
            }
            assert_eq!(g.savings, 1 << 40);
            g.check();
        }
    }

    /// A full search puts everything out of the way that the look before it saw,
    /// not something else. So long looks stop.
    #[test]
    fn a_search_ends_the_looks_it_replaces() {
        for ways in [3, 4] {
            let (mut g, links) = halves(130, ways);
            g.glance = 1 << 20;
            let mut owed = Vec::new();
            for round in 0..200 {
                let e = links.len() as u32 - 1 - round % ways;
                assert_eq!(cut(&mut g, &links, e), None);
                g.insert(e);
                owed.push(g.owed);
            }
            assert!(owed.iter().any(|&o| o > 0), "no look was long");
            assert!(owed[100..].iter().all(|&o| o == owed[100]), "it goes on: {owed:?}");
        }
    }

    /// Whatever a removal may look at before it searches in full, the islands are
    /// those that a search from scratch finds.
    #[test]
    fn any_glance_gives_the_same_islands() {
        for seed in 0..60u64 {
            let mut x = seed;
            let mut random = |n: u32| {
                x = x
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                (x >> 33) as u32 % n
            };
            let n = 2 + random(40);
            let mut g = Graph::new();
            g.glance = [0, 1, 5, 512][seed as usize % 4];
            (0..n).for_each(|v| g.add_vertex(v));
            let mut there: Vec<Option<[u32; 2]>> = vec![None; 3 * n as usize];
            for (e, slot) in there.iter_mut().enumerate() {
                let a = random(n - 1);
                *slot = Some([a, a + 1 + random(n - 1 - a)]);
                g.record(e as u32, slot.unwrap(), FOREVER);
                g.insert(e as u32);
            }
            for step in 0..300 {
                let mut some: Vec<u32> = (0..1 + random(8)).map(|_| random(3 * n)).collect();
                some.sort_unstable();
                some.dedup();
                let (gone, new): (Vec<u32>, Vec<u32>) =
                    some.iter().partition(|&&e| there[e as usize].is_some());
                g.remove_all(&gone, &mut Vec::new());
                gone.iter().for_each(|&e| there[e as usize] = None);
                for e in new {
                    let a = random(n - 1);
                    let ends = [a, a + 1 + random(n - 1 - a)];
                    there[e as usize] = Some(ends);
                    g.record(e, ends, FOREVER);
                    g.insert(e);
                }
                let mut lowest: Vec<u32> = (0..n).collect();
                while there.iter().flatten().any(|&[a, b]| {
                    let low = lowest[a as usize].min(lowest[b as usize]);
                    [a, b].map(|v| std::mem::replace(&mut lowest[v as usize], low)) != [low; 2]
                }) {}
                for v in 0..n {
                    let same = g.root(v) == g.root(lowest[v as usize]);
                    assert!(same, "seed {seed} step {step}");
                }
                lowest.sort_unstable();
                lowest.dedup();
                assert_eq!(g.island_count(), lowest.len(), "seed {seed} step {step}");
                if step % 20 == 0 {
                    g.check();
                }
            }
        }
    }
}
