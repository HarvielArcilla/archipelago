//! Links with lifetimes, hub limits and counters, over integer vertices. A
//! vertex without links and counts is forgotten.
//!
//! The engine is a deterministic state machine: the same operations in the
//! same order give the same islands, identifiers included. Recovery relies on
//! that. Nothing here reads a real clock.

use crate::graph::{Change, Counts, Graph, IslandId, COUNTERS};
use crate::index::Index;
use crate::timers::{Timer, Timers};
use std::collections::HashMap;

/// A deadline that never comes.
pub(crate) const FOREVER: u64 = u64::MAX;

/// A link is in one list per end, of all links there. Numbers in lists are one
/// higher than the link, so that zero is "none".
struct Link {
    ends: [u32; 2],
    next: [u32; 2],
    prev: [u32; 2],
    /// Distinguishes links that reuse a slot in `links`.
    generation: u32,
    alive: bool,
}

impl Link {
    fn side(&self, v: u32) -> usize {
        (self.ends[0] != v) as usize
    }
}

/// The links at a vertex.
#[derive(Clone, Copy, Default)]
struct Around {
    first: u32,
    count: u32,
}

/// The answer to a search for a path.
pub(crate) enum Path {
    Found(Vec<u32>),
    Unconnected,
    GaveUp,
}

pub(crate) struct Engine {
    graph: Graph,
    links: Vec<Link>,
    free: Vec<u32>,
    /// Finds links by their ends, and holds their deadlines.
    index: Index,
    /// One entry per link with a lifetime, due no later than its deadline.
    /// Renewals leave it alone. Lean: sweep_is_exact.
    timers: Timers,
    /// Links whose timers have rung before the clock got there, spares apart from
    /// tree edges. See [`overdue`](Self::overdue).
    rung: [Vec<Timer>; 2],
    clock: u64,
    hub_limit: Option<u32>,
    around: Vec<Around>,
    /// Kept only when there is a hub limit.
    hubs: Vec<bool>,
    /// Vertices forgotten since the last [`take_forgotten`](Self::take_forgotten).
    forgotten: Vec<u32>,
    /// Sum of all magnitudes per counter, so that no island total overflows.
    magnitude: [u64; COUNTERS],
}

fn sorted(u: u32, v: u32) -> [u32; 2] {
    [u.min(v), u.max(v)]
}

/// Everything needed to rebuild an engine.
pub(crate) struct Image {
    pub clock: u64,
    /// For every number up to the highest ever, whether in use or not.
    pub counts: Vec<Counts>,
    pub hubs: Vec<u32>,
    pub links: Vec<([u32; 2], u64)>,
    /// The lowest vertex and the identifier of every island, in order.
    pub names: Vec<(u32, IslandId)>,
    pub next_name: u64,
}

impl Engine {
    pub fn new(hub_limit: Option<u32>, glance: usize) -> Self {
        Engine {
            graph: Graph::new(glance),
            links: Vec::new(),
            free: Vec::new(),
            index: Index::new(),
            timers: Timers::new(0),
            rung: Default::default(),
            clock: 0,
            hub_limit,
            around: Vec::new(),
            hubs: Vec::new(),
            forgotten: Vec::new(),
            magnitude: Default::default(),
        }
    }

    pub fn graph(&self) -> &Graph {
        &self.graph
    }

    pub fn graph_mut(&mut self) -> &mut Graph {
        &mut self.graph
    }

    pub fn clock(&self) -> u64 {
        self.clock
    }

    pub fn link_count(&self) -> usize {
        self.index.len()
    }

    pub fn is_hub(&self, v: u32) -> bool {
        self.hubs.get(v as usize).copied().unwrap_or(false)
    }

    /// The deadline of the link between `u` and `v`, if there is one.
    pub fn deadline(&self, u: u32, v: u32) -> Option<u64> {
        self.index.deadline(sorted(u, v))
    }

    /// Extends the link between `u` and `v`. A deadline never moves closer, so
    /// renewals may arrive in any order and at the same time. `None` if there is
    /// no such link; otherwise whether the deadline moved.
    /// Lean: renew_keeps_islands, renew_comm, renew_idem.
    pub fn renew(&self, u: u32, v: u32, deadline: u64) -> Option<bool> {
        self.index.renew(sorted(u, v), deadline)
    }

    /// Adds `v`, which must be absent. The same operation has to give it a link
    /// or a count, or else it stays without being of use.
    pub fn add_vertex(&mut self, v: u32) {
        let n = self.around.len().max(v as usize + 1);
        self.around.resize(n, Around::default());
        if self.hub_limit.is_some() {
            self.hubs.resize(n, false);
        }
        self.graph.add_vertex(v);
    }

    /// Forgets `v` if it has neither links nor counts.
    fn tidy(&mut self, v: u32) {
        if self.around[v as usize].count == 0
            && self.graph.holds(v)
            && self.graph.counts(v) == Counts::default()
        {
            self.graph.remove_vertex(v);
            self.forgotten.push(v);
        }
    }

    pub fn take_forgotten(&mut self) -> Option<u32> {
        self.forgotten.pop()
    }

    /// The links at `v`, in no particular order.
    fn links_at(&self, v: u32) -> impl Iterator<Item = u32> + '_ {
        let mut next = self.around[v as usize].first;
        std::iter::from_fn(move || {
            let l = next.checked_sub(1)?;
            let link = &self.links[l as usize];
            next = link.next[link.side(v)];
            Some(l)
        })
    }

    /// Whatever `v` is linked to directly, and until when.
    pub fn neighbors(&self, v: u32) -> impl Iterator<Item = (u32, u64)> + '_ {
        self.links_at(v).map(move |l| {
            let ends = self.links[l as usize].ends;
            let until = self.index.deadline(ends).expect("a live link is in the index");
            (ends[0] ^ ends[1] ^ v, until)
        })
    }

    /// A shortest path from `u` to `v` that avoids hubs. Searches from both ends
    /// and gives up after looking at `limit` links.
    pub fn path(&self, u: u32, v: u32, limit: usize) -> Path {
        if self.graph.root(u) != self.graph.root(v) {
            return Path::Unconnected;
        }
        if u == v {
            return Path::Found(vec![u]);
        }
        // Where each vertex was reached from, and the latest ones, per end.
        let mut from = [HashMap::from([(u, u)]), HashMap::from([(v, v)])];
        let mut edge = [vec![u], vec![v]];
        let mut left = limit;
        loop {
            // The two searches meet in the middle whichever goes next. The one
            // with less to do keeps the work down.
            let side = (edge[1].len() < edge[0].len()) as usize;
            let mut next = Vec::new();
            for x in std::mem::take(&mut edge[side]) {
                for l in self.links_at(x) {
                    if left == 0 {
                        return Path::GaveUp;
                    }
                    left -= 1;
                    let ends = self.links[l as usize].ends;
                    let y = ends[0] ^ ends[1] ^ x;
                    if self.is_hub(y) || from[side].contains_key(&y) {
                        continue;
                    }
                    from[side].insert(y, x);
                    if !from[1 - side].contains_key(&y) {
                        next.push(y);
                        continue;
                    }
                    let walk = |side: usize| {
                        let mut path = vec![y];
                        loop {
                            let at = path[path.len() - 1];
                            match from[side][&at] {
                                before if before == at => return path,
                                before => path.push(before),
                            }
                        }
                    };
                    let mut path = walk(0);
                    path.reverse();
                    path.extend(&walk(1)[1..]);
                    return Path::Found(path);
                }
            }
            edge[side] = next;
        }
    }

    /// Puts link `l` in the lists of its ends.
    fn attach(&mut self, l: u32) {
        for side in 0..2 {
            let v = self.links[l as usize].ends[side];
            let around = &mut self.around[v as usize];
            around.count += 1;
            let first = std::mem::replace(&mut around.first, l + 1);
            if let Some(f) = first.checked_sub(1) {
                let f = &mut self.links[f as usize];
                f.prev[f.side(v)] = l + 1;
            }
            self.links[l as usize].next[side] = first;
        }
    }

    fn detach(&mut self, l: u32) {
        let Link { ends, next, prev, .. } = self.links[l as usize];
        for side in 0..2 {
            let v = ends[side];
            self.around[v as usize].count -= 1;
            if let Some(n) = next[side].checked_sub(1) {
                let n = &mut self.links[n as usize];
                n.prev[n.side(v)] = prev[side];
            }
            if let Some(p) = prev[side].checked_sub(1) {
                let p = &mut self.links[p as usize];
                p.next[p.side(v)] = next[side];
            } else {
                self.around[v as usize].first = next[side];
            }
        }
    }

    /// Adds the link, or extends it.
    pub fn link(&mut self, u: u32, v: u32, deadline: u64, out: &mut Vec<Change>) {
        debug_assert!(deadline > self.clock);
        if self.renew(u, v, deadline).is_some() {
            return;
        }
        let ends = sorted(u, v);
        let mut link = Link { ends, next: [0; 2], prev: [0; 2], generation: 0, alive: true };
        let l = if let Some(l) = self.free.pop() {
            link.generation = self.links[l as usize].generation;
            l
        } else {
            self.links.len() as u32
        };
        self.index.insert(ends, l, deadline);
        if deadline != FOREVER {
            self.arm(Timer { due: deadline, link: l, generation: link.generation });
        }
        if l as usize == self.links.len() {
            self.links.push(link);
        } else {
            self.links[l as usize] = link;
        }
        self.attach(l);
        let Some(limit) = self.hub_limit else {
            out.extend(self.graph.insert(l, ends));
            return;
        };
        let crossing = |e: &Self, x: u32| !e.hubs[x as usize] && e.around[x as usize].count > limit;
        if !ends.iter().any(|&x| self.hubs[x as usize] || crossing(self, x)) {
            out.extend(self.graph.insert(l, ends));
            return;
        }
        for x in ends {
            if crossing(self, x) {
                self.retire(x, l, out);
            }
        }
    }

    pub fn unlink(&mut self, u: u32, v: u32, out: &mut Vec<Change>) -> bool {
        let link = self.index.remove(sorted(u, v));
        link.is_some_and(|l| {
            self.drop_links(&[l], out);
            true
        })
    }

    /// Drops links that are no longer in the index. The order does not matter.
    fn drop_links(&mut self, dead: &[u32], out: &mut Vec<Change>) {
        if self.hub_limit.is_none() {
            self.graph.remove_all(dead, out);
        } else {
            let active = |l: &u32| !self.links[*l as usize].ends.iter().any(|&x| self.is_hub(x));
            let active: Vec<u32> = dead.iter().copied().filter(active).collect();
            self.graph.remove_all(&active, out);
        }
        for &l in dead {
            self.detach(l);
            let link = &mut self.links[l as usize];
            link.alive = false;
            link.generation = link.generation.wrapping_add(1);
            self.free.push(l);
        }
        if let Some(limit) = self.hub_limit {
            // Coming back at half the limit means a vertex on the edge cannot
            // make every update pay for all its links.
            // Lean: hub_flips_are_paid_for.
            let ends = dead.iter().flat_map(|&l| self.links[l as usize].ends);
            let mut back: Vec<u32> = ends
                .filter(|&x| self.is_hub(x) && self.around[x as usize].count <= limit / 2)
                .collect();
            back.sort_unstable();
            back.dedup();
            for x in back {
                self.hubs[x as usize] = false;
                for m in self.active_around(x) {
                    out.extend(self.graph.insert(m, self.links[m as usize].ends));
                }
            }
        }
        for &l in dead {
            let ends = self.links[l as usize].ends;
            ends.iter().for_each(|&x| self.tidy(x));
        }
    }

    /// Makes `x` a hub: its links are remembered but connect nothing. `new` is
    /// the link that caused it and is not in the graph yet.
    fn retire(&mut self, x: u32, new: u32, out: &mut Vec<Change>) {
        let mut active = self.active_around(x);
        active.retain(|&m| m != new);
        self.graph.remove_all(&active, out);
        self.hubs[x as usize] = true;
    }

    /// The links at `x` that have no hub at either end, in a fixed order.
    fn active_around(&self, x: u32) -> Vec<u32> {
        let mut found: Vec<u32> = self
            .links_at(x)
            .filter(|&m| !self.links[m as usize].ends.iter().any(|&y| self.hubs[y as usize]))
            .collect();
        found.sort_unstable_by_key(|&m| self.links[m as usize].ends);
        found
    }

    /// Moves the clock and drops every link whose deadline has come.
    pub fn advance(&mut self, now: u64, out: &mut Vec<Change>) {
        if now <= self.clock {
            return;
        }
        self.clock = now;
        while !self.ring(now, usize::MAX) {}
        let rung = std::mem::take(&mut self.rung);
        let mut dead = Vec::new();
        for timer in rung.into_iter().flatten() {
            if self.is_due(timer, now) {
                dead.push(timer.link);
            }
        }
        for &l in &dead {
            self.index.remove(self.links[l as usize].ends);
        }
        self.drop_links(&dead, out);
    }

    /// Sets a timer, or if the wheel is ahead of its time, keeps it at hand.
    fn arm(&mut self, timer: Timer) {
        if timer.due > self.timers.now() {
            self.timers.set(timer);
        } else {
            self.rung[1].push(timer);
        }
    }

    /// Turns the wheel to `now`, setting aside up to `limit` timers that ring.
    /// Returns whether it got there.
    fn ring(&mut self, now: u64, limit: usize) -> bool {
        let (links, index, graph) = (&self.links, &self.index, &self.graph);
        let rung = &mut self.rung;
        self.timers.advance(now, limit, |timer| {
            let link = &links[timer.link as usize];
            if !link.alive || link.generation != timer.generation {
                return None;
            }
            let deadline = index.deadline(link.ends).expect("a live link is in the index");
            if deadline <= now {
                rung[graph.is_tree(timer.link) as usize].push(timer);
            }
            Some(deadline).filter(|&d| d > now && d != FOREVER)
        })
    }

    /// Whether the link of a timer that has rung is still there and due. If it
    /// was renewed, sets its timer again.
    fn is_due(&mut self, timer: Timer, now: u64) -> bool {
        let link = &self.links[timer.link as usize];
        if !link.alive || link.generation != timer.generation {
            return false;
        }
        let due = self.index.deadline(link.ends).expect("a live link is in the index");
        if due > now && due != FOREVER {
            self.arm(Timer { due, ..timer });
        }
        due <= now
    }

    /// Up to `limit` links that are due by `now`, while the clock stays behind.
    /// Links that hold no island together come first, so that none is used for
    /// mending. `None` once there are no more. Lean: spares_go_first,
    /// slices_agree, slices_stay_between.
    pub fn overdue(&mut self, now: u64, limit: usize) -> Option<Vec<[u32; 2]>> {
        if now < self.timers.now() {
            return None; // Only after changing leaders. The clock will do it all.
        }
        let all_rung = self.ring(now, 8 * limit);
        let mut found = Vec::new();
        for kind in 0..2 {
            while found.len() < limit && (kind == 0 || all_rung) {
                let Some(timer) = self.rung[kind].pop() else { break };
                if self.is_due(timer, now) {
                    found.push(self.links[timer.link as usize].ends);
                }
            }
        }
        (!all_rung || !found.is_empty()).then_some(found)
    }

    /// Drops these links, whatever their deadlines.
    pub fn drop_all(&mut self, gone: impl Iterator<Item = [u32; 2]>, out: &mut Vec<Change>) {
        let dead: Vec<u32> = gone.filter_map(|ends| self.index.remove(ends)).collect();
        self.drop_links(&dead, out);
    }

    /// Whether `add` would keep every possible island total within range.
    /// A vertex that does not exist yet counts as zero.
    pub fn can_add(&self, v: u32, counter: usize, delta: i64) -> bool {
        self.magnitude_after(v, counter, delta).is_some()
    }

    fn magnitude_after(&self, v: u32, counter: usize, delta: i64) -> Option<u64> {
        let old = self.graph.counts(v)[counter];
        let new = old.checked_add(delta)?;
        let sum = (self.magnitude[counter] - old.unsigned_abs()).checked_add(new.unsigned_abs())?;
        (sum <= i64::MAX as u64).then_some(sum)
    }

    pub fn add(&mut self, v: u32, counter: usize, delta: i64) {
        let sum = self.magnitude_after(v, counter, delta).expect("checked by the caller");
        self.magnitude[counter] = sum;
        if delta != 0 {
            let mut counts = self.graph.counts(v);
            counts[counter] += delta;
            self.graph.set_counts(v, counts);
        }
        self.tidy(v);
    }

    /// Every link and its deadline, in no particular order.
    pub fn all_links(&self) -> impl Iterator<Item = ([u32; 2], u64)> + '_ {
        let live = self.links.iter().filter(|l| l.alive);
        live.map(|l| (l.ends, self.index.deadline(l.ends).expect("a live link is in the index")))
    }

    pub fn hubs(&self) -> impl Iterator<Item = u32> + '_ {
        (0..).zip(&self.hubs).filter(|h| *h.1).map(|h| h.0)
    }

    /// Rebuilds an engine at once, much faster than link by link.
    /// `alive` is how many vertices are in use.
    pub fn from_image(image: &Image, alive: usize, hub_limit: Option<u32>, glance: usize) -> Self {
        let mut e = Engine::new(hub_limit, glance);
        e.clock = image.clock;
        for counts in &image.counts {
            (0..COUNTERS).for_each(|i| e.magnitude[i] += counts[i].unsigned_abs());
        }
        e.around.resize(image.counts.len(), Around::default());
        if hub_limit.is_some() {
            e.hubs.resize(image.counts.len(), false);
            image.hubs.iter().for_each(|&v| e.hubs[v as usize] = true);
        }
        e.index.reserve(image.links.len());
        e.links.reserve(image.links.len());
        e.timers = Timers::new(image.clock);
        let mut active = Vec::with_capacity(image.links.len());
        for (l, &(ends, deadline)) in (0..).zip(&image.links) {
            if deadline != FOREVER {
                e.timers.set(Timer { due: deadline, link: l, generation: 0 });
            }
            e.links.push(Link { ends, next: [0; 2], prev: [0; 2], generation: 0, alive: true });
            e.attach(l);
            e.index.insert(ends, l, deadline);
            if !ends.iter().any(|&v| e.is_hub(v)) {
                active.push((l, ends));
            }
        }
        e.graph =
            Graph::build(glance, alive, &image.counts, &active, &image.names, image.next_name);
        e
    }

    /// Panics if any invariant is broken. Reads everything.
    pub fn check(&self) {
        self.graph.check();
        let live = self.links.iter().filter(|l| l.alive);
        for link in live.clone() {
            assert!(self.index.deadline(link.ends) > Some(self.clock), "a dead link is still here");
        }
        assert_eq!(live.clone().count(), self.index.len());
        assert_eq!(self.around.iter().map(|a| a.count as usize).sum::<usize>(), 2 * live.count());
        for (v, around) in (0..).zip(&self.around) {
            let mut before = 0;
            let mut count = 0;
            for l in self.links_at(v) {
                let link = &self.links[l as usize];
                assert!(link.alive && link.ends.contains(&v));
                assert_eq!(link.prev[link.side(v)], before);
                (before, count) = (l + 1, count + 1);
            }
            assert_eq!(count, around.count);
            if let Some(limit) = self.hub_limit {
                let ok = if self.is_hub(v) { count > limit / 2 } else { count <= limit };
                assert!(ok, "hub flag is wrong");
            }
        }
    }
}
