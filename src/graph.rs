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

use crate::tour::{arc, Block, Dense, Sparse, Table, Total, Tours, ARC, SPARE, TREE_HERE};

use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// How many counters every vertex has.
pub(crate) const COUNTERS: usize = 4;
pub(crate) type Counts = [i64; COUNTERS];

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
enum Kind {
    #[default]
    Absent,
    Spare,
    Tree,
}

/// Edge numbers in lists are one higher than the edge, so that zero is "none".
#[derive(Clone, Copy, Default)]
struct Edge {
    ends: [u32; 2],
    /// A spare edge is in one list per end: the end's spares of this level.
    next: [u32; 2],
    prev: [u32; 2],
    level: u8,
    kind: Kind,
}

impl Edge {
    fn side(&self, v: u32) -> usize {
        (self.ends[0] != v) as usize
    }
    fn other(&self, v: u32) -> u32 {
        self.ends[0] ^ self.ends[1] ^ v
    }
}

/// `F_i` and the spare edges of level `i`.
struct Level<T, P> {
    tours: Tours<T, P>,
    /// The first spare edge at each vertex.
    spares: P,
}

/// Cutting one edge takes about as long as reading the walk of this many
/// vertices. A tree that loses more edges than that is read whole.
const READ_ALL: usize = if cfg!(tiny_blocks) { 4 } else { 32 };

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
        for side in 0..2 {
            let v = edges[e as usize].ends[side];
            let first = self.spares.get(v);
            edges[e as usize].next[side] = first;
            edges[e as usize].prev[side] = 0;
            if first == 0 {
                self.tours.set_mark(v, true);
            } else {
                let f = &mut edges[first as usize - 1];
                f.prev[f.side(v)] = e + 1;
            }
            self.spares.set(v, e + 1);
        }
    }

    fn remove_spare(&mut self, edges: &mut [Edge], e: u32) {
        let edge = edges[e as usize];
        for side in 0..2 {
            let (v, next, prev) = (edge.ends[side], edge.next[side], edge.prev[side]);
            if next != 0 {
                let n = &mut edges[next as usize - 1];
                n.prev[n.side(v)] = prev;
            }
            if prev != 0 {
                let p = &mut edges[prev as usize - 1];
                p.next[p.side(v)] = next;
            } else {
                self.spares.set(v, next);
                if next == 0 {
                    self.tours.set_mark(v, false);
                }
            }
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

    /// Every edge of this level inside or at the tree `small`: takes the tree
    /// edges, then spares until one leaves the tree. Returns the edges to move
    /// up and the one that leaves, if any.
    fn harvest(&mut self, edges: &mut [Edge], small: Block) -> (Vec<u32>, Vec<u32>, Option<u32>) {
        let (mut trees, mut spares) = (Vec::new(), Vec::new());
        // Changing marks never restructures a tree, so `small` stays its root.
        while let Some(a) = self.tours.find_mark(small, TREE_HERE) {
            self.tours.set_mark(a, false);
            trees.push((a & !ARC) >> 1);
        }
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
                    return (trees, spares, Some(e));
                }
                spares.push(e);
            }
        }
        (trees, spares, None)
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
    base: Level<Counts, Dense>,
    /// `F_1` and up.
    upper: Vec<Level<(), Sparse>>,
    /// One more than the highest vertex so far.
    vertices: u32,
    alive: usize,
    next_name: u64,
    edges: Vec<Edge>,
    islands: usize,
    /// The next tag for a part of a tree. See [`rejoin`](Self::rejoin).
    next_tag: u64,
    /// Spares that any removal may look at, per level, before the full search.
    glance: u64,
    /// Spares that removals may look at beyond that. Every update adds `glance`,
    /// so all such looks together cost no more than a constant number per
    /// update, which keeps the amortized bound. Lean: never_overdrawn.
    savings: u64,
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
    pub fn new(glance: usize) -> Self {
        Graph {
            base: Level::new(),
            upper: Vec::new(),
            vertices: 0,
            alive: 0,
            next_name: 1,
            edges: Vec::new(),
            islands: 0,
            next_tag: 1 << 63,
            glance: glance as u64,
            savings: 0,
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
        self.edges.iter().filter(|e| e.kind == Kind::Tree).map(|e| e.ends)
    }

    /// Whether edge `e` is in the graph and holds an island together.
    pub fn is_tree(&self, e: u32) -> bool {
        self.edges.get(e as usize).is_some_and(|e| e.kind == Kind::Tree)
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
        self.base.tours.total(root)
    }

    pub fn members(&self, v: u32) -> impl Iterator<Item = u32> + '_ {
        self.base.tours.vertices(self.root(v))
    }

    pub fn counts(&self, v: u32) -> Counts {
        self.base.tours.value(v)
    }

    pub fn set_counts(&mut self, v: u32, counts: Counts) {
        self.base.tours.set_value(v, counts);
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

    fn set_edge(&mut self, e: u32, edge: Edge) {
        if self.edges.len() <= e as usize {
            self.edges.resize(e as usize + 1, Edge::default());
        }
        self.edges[e as usize] = edge;
    }

    /// Adds edge `e`, which must be new. `ends` are in increasing order.
    pub fn insert(&mut self, e: u32, ends: [u32; 2]) -> Option<Change> {
        self.set_edge(e, Edge { ends, kind: Kind::Spare, ..Edge::default() });
        self.savings = self.savings.saturating_add(self.glance);
        let [u, v] = ends;
        let (ru, rv) = (self.root(u), self.root(v));
        if ru == rv {
            self.base.add_spare(&mut self.edges, e); // Lean: add_inside
            return None;
        }
        // Ties go to the older identifier.
        let rank = |r| (self.size(r), Reverse(self.name(r)));
        let (kept, absorbed) = if rank(ru) > rank(rv) { (ru, rv) } else { (rv, ru) };
        let (kept, absorbed) = (self.name(kept), self.name(absorbed));
        self.edges[e as usize].kind = Kind::Tree;
        self.tell(true, e);
        let root = self.base.tours.link(u, v, e, true); // Lean: add_across
        self.base.tours.set_tag(root, kept.0);
        self.islands -= 1;
        Some(Change::Merged { kept, absorbed })
    }

    fn tell(&mut self, added: bool, e: u32) {
        if let Some(news) = &mut self.news {
            news.push((added, self.edges[e as usize].ends));
        }
    }

    /// Removes edge `e`, which must be present.
    pub fn remove(&mut self, e: u32) -> Option<Change> {
        let Edge { ends: [u, v], kind, level, .. } = self.edges[e as usize];
        let level = level as usize;
        self.savings = self.savings.saturating_add(self.glance);
        self.edges[e as usize].kind = Kind::Absent;
        if kind == Kind::Spare {
            at!(mut self, level, l => l.remove_spare(&mut self.edges, e)); // Lean: remove_spare
            self.tidy(u, v, level);
            return None;
        }
        debug_assert_eq!(kind, Kind::Tree);
        self.tell(false, e);
        let name = self.name(self.root(u));
        for i in 0..=level {
            at!(mut self, i, l => l.tours.cut(e));
        }
        let mended = (0..=level).rev().any(|i| self.reconnect(u, v, i));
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

    /// Removes any number of edges at once, all of which must be present. The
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
            let Edge { ends: [u, v], kind, level, .. } = self.edges[e as usize];
            self.edges[e as usize].kind = Kind::Absent;
            if kind == Kind::Tree {
                self.tell(false, e);
                trees.push(e);
            } else {
                at!(mut self, level as usize, l => l.remove_spare(&mut self.edges, e));
                self.tidy(u, v, level as usize);
            }
        }
        if trees.is_empty() {
            return;
        }

        // The trees that fall apart, per level: each edge with its tree.
        let level = |g: &Self, e: u32| g.edges[e as usize].level as usize;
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
                self.base.tours.cut_many(root, |e| edges[e as usize].kind == Kind::Absent);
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
        let small = at!(self, i, l => l.tours.root(end));
        // Longer than this, and the full search would be no worse.
        let useful = 4 * at!(self, i, l => l.tours.size(small)) as u64;
        let spend = self.savings.min(useful);
        let mut left = self.glance + spend;
        let seen = at!(self, i, l => l.glance(&self.edges, small, end, &mut left));
        self.savings -= spend - left.min(spend);
        match seen {
            Glance::Found(e) => {
                at!(mut self, i, l => l.remove_spare(&mut self.edges, e));
                Some(e)
            }
            Glance::NothingThere => None, // Lean: no_way_out
            Glance::GaveUp => self.search(small, i),
        }
    }

    /// The full search. Everything it inspects in vain moves up a level, which
    /// pays for it. Lean: smaller_half_fits, few_levels.
    fn search(&mut self, small: Block, i: usize) -> Option<u32> {
        let (trees, spares, found) = at!(mut self, i, l => l.harvest(&mut self.edges, small));
        if self.upper.len() == i {
            self.upper.push(Level::new());
        }
        let up = &mut self.upper[i];
        for &e in &trees {
            let [a, b] = self.edges[e as usize].ends;
            self.edges[e as usize].level = i as u8 + 1;
            up.ensure(a);
            up.ensure(b);
            up.tours.link(a, b, e, true);
        }
        for &e in &spares {
            self.edges[e as usize].level = i as u8 + 1;
            up.add_spare(&mut self.edges, e);
        }
        found
    }

    /// Turns level-`i` edge `e`, no longer in any list, into a tree edge.
    fn join(&mut self, e: u32, i: usize) {
        self.edges[e as usize].kind = Kind::Tree;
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
    /// out islands. `names` are as from [`names`](Self::names).
    pub fn build(
        glance: usize,
        alive: usize,
        counts: &[Counts],
        links: &[(u32, [u32; 2])],
        names: &[(u32, IslandId)],
        next_name: u64,
    ) -> Self {
        let mut g = Graph::new(glance);
        let n = counts.len();
        g.vertices = n as u32;
        g.alive = alive;
        g.next_name = next_name;
        g.islands = names.len();
        if counts.iter().any(|c| *c != Counts::default()) {
            g.base.tours.preset_values(counts.to_vec());
        }
        // The edges at each vertex, in one array.
        let mut end = vec![0u32; n + 1];
        links.iter().flat_map(|l| l.1).for_each(|v| end[v as usize + 1] += 1);
        (1..=n).for_each(|i| end[i] += end[i - 1]);
        let mut next = end.clone();
        let mut around = vec![0u32; 2 * links.len()];
        for (i, (e, ends)) in links.iter().enumerate() {
            g.set_edge(*e, Edge { ends: *ends, kind: Kind::Spare, ..Edge::default() });
            for v in ends {
                let at = &mut end[*v as usize];
                around[*at as usize] = i as u32;
                *at += 1;
            }
        }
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
                let (e, ends) = links[around[*at as usize] as usize];
                *at += 1;
                let w = ends[0] ^ ends[1] ^ v;
                if !seen[w as usize] {
                    seen[w as usize] = true;
                    g.edges[e as usize].kind = Kind::Tree;
                    walk.push(Tours::<Counts, Dense>::marked(arc(e, false)));
                    walk.push(w);
                    stack.push((w, e));
                }
            }
            let root = g.base.tours.build(&walk);
            g.base.tours.set_tag(root, name.0);
        }
        for (e, _) in links {
            if g.edges[*e as usize].kind == Kind::Spare {
                g.base.add_spare(&mut g.edges, *e);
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
        let present = self.edges.iter().filter(|e| e.kind == Kind::Tree).count();
        let held = (0..self.vertices).filter(|&v| self.base.tours.holds(v)).count();
        assert_eq!(held, self.alive);
        assert_eq!(present, self.alive - self.islands, "F_0 is not a spanning forest");
        assert!(trees >= present);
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
                assert_eq!((edge.kind, edge.level as usize), (Kind::Spare, i));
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
                    assert!(edge.kind == Kind::Tree && edge.level as usize >= i);
                    assert!(edge.ends.contains(&here), "the walk jumps");
                    assert_eq!(marked, edge.level as usize == i && entry & 1 == 0);
                    here = edge.other(here);
                    *used.entry(e).or_insert(0) += 1;
                }
            }
            assert!(used.values().all(|&n| n == 2));
            assert_eq!(used.len() + 1, l.tours.size(root) as usize, "not a tree");
            arcs += used.len();
        }
        let expected = self.edges.iter().filter(|e| e.kind == Kind::Tree && e.level as usize >= i);
        assert_eq!(arcs, expected.count(), "F_{i} misses an edge");
        arcs
    }
}
