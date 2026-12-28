//! Links with lifetimes, hub limits and counters, over integer vertices. A
//! vertex without links and counts is forgotten.
//!
//! The engine is a deterministic state machine: the same operations in the
//! same order give the same islands, identifiers included. Recovery relies on
//! that. Nothing here reads a real clock.

use crate::graph::{Change, Counts, Edge, Graph, IslandId, Kind, COUNTERS};
use crate::index::Index;
use crate::timers::{Timer, Timers};
use crate::tour::IdMap;
use std::collections::HashMap;
use std::sync::atomic::Ordering::Relaxed;

/// A deadline that never comes.
pub(crate) const FOREVER: u64 = u64::MAX;

/// The answer to a search for a path.
pub(crate) enum Path {
    Found(Vec<u32>),
    Unconnected,
    GaveUp,
}

pub(crate) struct Engine {
    /// Holds all there is to know about each link.
    graph: Graph,
    /// Link numbers to use again.
    free: Vec<u32>,
    /// Finds links by their ends.
    index: Index,
    /// One entry per link with a lifetime, due no later than its deadline.
    /// Renewals leave it alone. Lean: sweep_is_exact.
    timers: Timers,
    /// Links whose timers have rung before the clock got there, spares apart from
    /// tree edges. See [`overdue`](Self::overdue).
    rung: [Vec<Timer>; 2],
    clock: u64,
    hub_limit: Option<u32>,
    /// How many links each vertex has.
    degree: Vec<u32>,
    /// Kept only when there is a hub limit.
    hubs: Vec<bool>,
    /// Vertices that may have neither links nor counts now.
    lone: Vec<u32>,
    /// Vertices forgotten since the last [`take_forgotten`](Self::take_forgotten).
    forgotten: Vec<u32>,
    /// How to take back what has been done since the first [`begin`](Self::begin).
    journal: Option<Journal>,
    /// Sum of all magnitudes per counter, so that no island total overflows.
    magnitude: [u64; COUNTERS],
}

#[derive(Default)]
struct Journal {
    steps: Vec<Undo>,
    /// Numbers of dropped links. Until the end, nothing else may use them.
    held: Vec<u32>,
}

/// One step, with what it takes to reverse it. Lean: undo_restores.
enum Undo {
    Vertex(u32),
    Counts(u32, Counts, [u64; COUNTERS]),
    Deadline(u32, u64),
    Hub(u32, bool),
    /// The link got into the index.
    Indexed(u32),
    Unindexed(u32),
    Idle(u32),
    DropIdle(u32),
    /// The links began to connect, and the names of the islands of their ends
    /// before. No other island can have changed. Lean: untouched_islands_stay.
    Connect(u32, [(u32, IslandId); 2]),
    Disconnect(Vec<u32>, Vec<(u32, IslandId)>),
}

/// A point to go back to. See [`Engine::begin`].
pub(crate) struct Mark {
    steps: usize,
    held: usize,
    next_name: u64,
    outermost: bool,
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
            free: Vec::new(),
            index: Index::new(),
            timers: Timers::new(0),
            rung: Default::default(),
            clock: 0,
            hub_limit,
            degree: Vec::new(),
            hubs: Vec::new(),
            lone: Vec::new(),
            forgotten: Vec::new(),
            journal: None,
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

    fn edge(&self, l: u32) -> &Edge {
        &self.graph.edges()[l as usize]
    }

    fn find(&self, ends: [u32; 2]) -> Option<u32> {
        self.index.get(ends, |l| self.edge(l).ends)
    }

    /// Takes a link out of the index, and returns its number.
    fn unindex(&mut self, ends: [u32; 2]) -> Option<u32> {
        let edges = self.graph.edges();
        let link = self.index.remove(ends, |l| edges[l as usize].ends)?;
        self.note(|_| Undo::Unindexed(link));
        Some(link)
    }

    /// Notes how to reverse the step that comes next, if that may be needed.
    fn note(&mut self, undo: impl FnOnce(&Self) -> Undo) {
        if let Some(mut journal) = self.journal.take() {
            journal.steps.push(undo(self));
            self.journal = Some(journal);
        }
    }

    /// From here on, everything but the passing of time can be taken back, until
    /// the outermost mark is given up. Marks end in reverse order.
    pub fn begin(&mut self) -> Mark {
        let outermost = self.journal.is_none();
        let journal = self.journal.get_or_insert_default();
        Mark {
            steps: journal.steps.len(),
            held: journal.held.len(),
            next_name: self.graph.next_name(),
            outermost,
        }
    }

    /// Keeps what has been done.
    pub fn keep(&mut self, mark: Mark) {
        if mark.outermost {
            let journal = self.journal.take().expect("a mark needs a journal");
            self.free.extend(journal.held);
        }
    }

    /// Takes back everything since `mark`. All answers are then as they were,
    /// identifiers included, though the trees may look different.
    /// Lean: undo_restores.
    pub fn undo(&mut self, mark: Mark) {
        let mut journal = self.journal.take().expect("a mark needs a journal");
        for step in journal.steps.drain(mark.steps..).rev() {
            match step {
                Undo::Vertex(v) => {
                    self.graph.remove_vertex(v);
                    self.forgotten.push(v);
                }
                Undo::Counts(v, counts, magnitude) => {
                    self.graph.set_counts(v, counts);
                    self.magnitude = magnitude;
                }
                Undo::Deadline(l, deadline) => self.edge(l).deadline.store(deadline, Relaxed),
                Undo::Hub(v, hub) => self.hubs[v as usize] = hub,
                Undo::Indexed(l) => {
                    let edges = self.graph.edges();
                    let ends = edges[l as usize].ends;
                    self.index.remove(ends, |l| edges[l as usize].ends);
                    ends.iter().for_each(|&x| self.degree[x as usize] -= 1);
                    self.free.push(l);
                }
                Undo::Unindexed(l) => {
                    let ends = self.edge(l).ends;
                    self.index.insert(ends, l);
                    ends.iter().for_each(|&x| self.degree[x as usize] += 1);
                }
                Undo::Idle(l) => self.graph.drop_idle(l),
                Undo::DropIdle(l) => self.graph.idle(l),
                Undo::Connect(l, names) => {
                    self.graph.remove(l);
                    names.iter().for_each(|&(v, name)| self.graph.rename(v, name));
                }
                Undo::Disconnect(links, names) => {
                    links.iter().for_each(|&l| _ = self.graph.insert(l));
                    names.iter().for_each(|&(v, name)| self.graph.rename(v, name));
                }
            }
        }
        journal.held.truncate(mark.held);
        self.graph.set_next_name(mark.next_name);
        if !mark.outermost {
            self.journal = Some(journal);
        }
    }

    fn name_at(&self, v: u32) -> (u32, IslandId) {
        (v, self.graph.name(self.graph.root(v)))
    }

    fn connect(&mut self, l: u32, out: &mut Vec<Change>) {
        self.note(|e| Undo::Connect(l, e.edge(l).ends.map(|v| e.name_at(v))));
        out.extend(self.graph.insert(l));
    }

    fn disconnect(&mut self, links: &[u32], out: &mut Vec<Change>) {
        self.note(|e| {
            let ends = links.iter().flat_map(|&l| e.edge(l).ends);
            Undo::Disconnect(links.to_vec(), ends.map(|v| e.name_at(v)).collect())
        });
        self.graph.remove_all(links, out);
    }

    fn idle(&mut self, l: u32) {
        self.note(|_| Undo::Idle(l));
        self.graph.idle(l);
    }

    fn drop_idle(&mut self, l: u32) {
        self.note(|_| Undo::DropIdle(l));
        self.graph.drop_idle(l);
    }

    fn set_hub(&mut self, v: u32, hub: bool) {
        self.note(|e| Undo::Hub(v, e.hubs[v as usize]));
        self.hubs[v as usize] = hub;
    }

    /// Whether adding a link between `u` and `v` could do more than join two
    /// islands, because a hub is or would be involved.
    pub fn meets_hub(&self, ends: [Option<u32>; 2]) -> bool {
        self.hub_limit.is_some_and(|limit| {
            let known = |v: u32| self.is_hub(v) || self.degree[v as usize] >= limit;
            ends.into_iter().flatten().any(known)
        })
    }

    /// The deadline of the link between `u` and `v`, if there is one.
    pub fn deadline(&self, u: u32, v: u32) -> Option<u64> {
        self.find(sorted(u, v)).map(|l| self.edge(l).deadline.load(Relaxed))
    }

    /// Extends the link between `u` and `v`. A deadline never moves closer, so
    /// renewals may arrive in any order and at the same time. `None` if there is
    /// no such link; otherwise whether the deadline moved.
    /// Lean: renew_keeps_islands, renew_comm, renew_idem.
    pub fn renew(&self, u: u32, v: u32, deadline: u64) -> Option<bool> {
        let edge = self.edge(self.find(sorted(u, v))?);
        Some(edge.deadline.fetch_max(deadline, Relaxed) < deadline)
    }

    /// Adds `v`, which must be absent. The same operation has to give it a link
    /// or a count, or else it stays without being of use.
    pub fn add_vertex(&mut self, v: u32) {
        let n = self.degree.len().max(v as usize + 1);
        self.degree.resize(n, 0);
        if self.hub_limit.is_some() {
            self.hubs.resize(n, false);
        }
        self.graph.add_vertex(v);
        self.note(|_| Undo::Vertex(v));
    }

    /// Ends a call: forgets every vertex that it left without links and counts.
    pub fn settle(&mut self) {
        debug_assert!(self.journal.is_none());
        while let Some(v) = self.lone.pop() {
            if self.degree[v as usize] == 0
                && self.graph.holds(v)
                && self.graph.counts(v) == Counts::default()
            {
                self.graph.remove_vertex(v);
                self.forgotten.push(v);
            }
        }
    }

    pub fn take_forgotten(&mut self) -> Option<u32> {
        self.forgotten.pop()
    }

    /// Whatever `v` is linked to directly, and until when.
    pub fn neighbors(&self, v: u32) -> impl Iterator<Item = (u32, u64)> + '_ {
        self.graph.edges_at(v).map(move |l| {
            let edge = self.edge(l);
            (edge.other(v), edge.deadline.load(Relaxed))
        })
    }

    /// Everything within `steps` links of `v` that connect something, with the
    /// number of steps, nearest first. `None` if that takes looking at more than
    /// `limit` links. Lean: near_is_exact, near_can_stop.
    pub fn near(&self, v: u32, steps: u32, limit: usize) -> Option<Vec<(u32, u32)>> {
        let mut seen: IdMap<u32, ()> = IdMap::default();
        seen.insert(v, ());
        let mut found = Vec::new();
        let mut edge = vec![v];
        let mut left = limit;
        for step in 1..=steps {
            let first = found.len();
            for x in std::mem::take(&mut edge) {
                for l in self.graph.edges_at(x) {
                    left = left.checked_sub(1)?;
                    let link = self.edge(l);
                    let y = link.other(x);
                    if link.kind != Kind::Idle && seen.insert(y, ()).is_none() {
                        found.push((y, step));
                    }
                }
            }
            if found.len() == first {
                break;
            }
            edge.extend(found[first..].iter().map(|f| f.0));
        }
        Some(found)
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
                for l in self.graph.edges_at(x) {
                    if left == 0 {
                        return Path::GaveUp;
                    }
                    left -= 1;
                    let y = self.edge(l).other(x);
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

    /// Adds the link, or extends it.
    pub fn link(&mut self, u: u32, v: u32, deadline: u64, out: &mut Vec<Change>) {
        debug_assert!(deadline > self.clock);
        let ends = sorted(u, v);
        if let Some(l) = self.find(ends) {
            let old = self.edge(l).deadline.fetch_max(deadline, Relaxed);
            self.note(|_| Undo::Deadline(l, old));
            return;
        }
        let l = self.free.pop().unwrap_or(self.graph.edges().len() as u32);
        self.graph.record(l, ends, deadline);
        self.index.insert(ends, l);
        if deadline != FOREVER {
            self.arm(Timer { link: l, generation: self.edge(l).generation }, deadline);
        }
        ends.iter().for_each(|&x| self.degree[x as usize] += 1);
        self.note(|_| Undo::Indexed(l));
        let Some(limit) = self.hub_limit else {
            self.connect(l, out);
            return;
        };
        let crossing = |e: &Self, x: u32| !e.hubs[x as usize] && e.degree[x as usize] > limit;
        if !ends.iter().any(|&x| self.hubs[x as usize] || crossing(self, x)) {
            self.connect(l, out);
            return;
        }
        self.idle(l);
        for x in ends {
            if crossing(self, x) {
                self.retire(x, out);
            }
        }
    }

    pub fn unlink(&mut self, u: u32, v: u32, out: &mut Vec<Change>) -> bool {
        let link = self.unindex(sorted(u, v));
        link.is_some_and(|l| {
            self.drop_links(&[l], out);
            true
        })
    }

    /// Drops links that are no longer in the index. The order does not matter.
    fn drop_links(&mut self, dead: &[u32], out: &mut Vec<Change>) {
        if self.hub_limit.is_none() {
            self.disconnect(dead, out);
        } else {
            let idle = |l: &u32| self.edge(*l).kind == Kind::Idle;
            let (idle, active): (Vec<u32>, Vec<u32>) = dead.iter().partition(|l| idle(l));
            idle.into_iter().for_each(|l| self.drop_idle(l));
            self.disconnect(&active, out);
        }
        for &l in dead {
            for x in self.edge(l).ends {
                self.degree[x as usize] -= 1;
            }
        }
        self.journal.as_mut().map_or(&mut self.free, |j| &mut j.held).extend(dead);
        if let Some(limit) = self.hub_limit {
            // Coming back at half the limit means a vertex on the edge cannot
            // make every update pay for all its links.
            // Lean: hub_flips_are_paid_for.
            let ends = dead.iter().flat_map(|&l| self.edge(l).ends);
            let mut back: Vec<u32> =
                ends.filter(|&x| self.is_hub(x) && self.degree[x as usize] <= limit / 2).collect();
            back.sort_unstable();
            back.dedup();
            for x in back {
                self.set_hub(x, false);
                for m in self.active_around(x) {
                    self.drop_idle(m);
                    self.connect(m, out);
                }
            }
        }
        for &l in dead {
            let lone = |x: &u32| self.degree[*x as usize] == 0;
            self.lone.extend(self.edge(l).ends.into_iter().filter(lone));
        }
    }

    /// Makes `x` a hub: its links are remembered but connect nothing.
    fn retire(&mut self, x: u32, out: &mut Vec<Change>) {
        let mut active = self.active_around(x);
        active.retain(|&m| self.edge(m).kind != Kind::Idle);
        self.disconnect(&active, out);
        active.into_iter().for_each(|m| self.idle(m));
        self.set_hub(x, true);
    }

    /// The links at `x` that have no hub at either end, in a fixed order.
    fn active_around(&self, x: u32) -> Vec<u32> {
        let mut found: Vec<u32> = self
            .graph
            .edges_at(x)
            .filter(|&m| !self.edge(m).ends.iter().any(|&y| self.hubs[y as usize]))
            .collect();
        found.sort_unstable_by_key(|&m| self.edge(m).ends);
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
                dead.extend(self.unindex(self.edge(timer.link).ends));
            }
        }
        self.drop_links(&dead, out);
    }

    /// Sets a timer, or if the wheel is ahead of its time, keeps it at hand.
    fn arm(&mut self, timer: Timer, due: u64) {
        if due > self.timers.now() {
            self.timers.set(timer, due);
        } else {
            self.rung[1].push(timer);
        }
    }

    /// Turns the wheel to `now`, setting aside up to `limit` timers that ring.
    /// Returns whether it got there.
    fn ring(&mut self, now: u64, limit: usize) -> bool {
        let (edges, rung) = (self.graph.edges(), &mut self.rung);
        self.timers.advance(now, limit, |timer| {
            let edge = &edges[timer.link as usize];
            if edge.kind == Kind::Absent || edge.generation != timer.generation {
                return None;
            }
            let deadline = edge.deadline.load(Relaxed);
            if deadline <= now {
                rung[(edge.kind == Kind::Tree) as usize].push(timer);
            }
            Some(deadline).filter(|&d| d > now && d != FOREVER)
        })
    }

    /// Whether the link of a timer that has rung is still there and due. If it
    /// was renewed, sets its timer again.
    fn is_due(&mut self, timer: Timer, now: u64) -> bool {
        let edge = self.edge(timer.link);
        if edge.kind == Kind::Absent || edge.generation != timer.generation {
            return false;
        }
        let due = edge.deadline.load(Relaxed);
        if due > now && due != FOREVER {
            self.arm(timer, due);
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
                    found.push(self.edge(timer.link).ends);
                }
            }
        }
        (!all_rung || !found.is_empty()).then_some(found)
    }

    /// Drops these links, whatever their deadlines.
    pub fn drop_all(&mut self, gone: impl Iterator<Item = [u32; 2]>, out: &mut Vec<Change>) {
        let dead: Vec<u32> = gone.filter_map(|ends| self.unindex(ends)).collect();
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
        self.note(|e| Undo::Counts(v, e.graph.counts(v), e.magnitude));
        self.magnitude[counter] = sum;
        if delta != 0 {
            let mut counts = self.graph.counts(v);
            counts[counter] += delta;
            self.graph.set_counts(v, counts);
        }
        self.lone.push(v);
    }

    /// Every link and its deadline, in no particular order.
    pub fn all_links(&self) -> impl Iterator<Item = ([u32; 2], u64)> + '_ {
        let live = self.graph.edges().iter().filter(|e| e.kind != Kind::Absent);
        live.map(|e| (e.ends, e.deadline.load(Relaxed)))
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
        e.degree.resize(image.counts.len(), 0);
        if hub_limit.is_some() {
            e.hubs.resize(image.counts.len(), false);
            image.hubs.iter().for_each(|&v| e.hubs[v as usize] = true);
        }
        e.index.reserve(image.links.len());
        e.timers = Timers::new(image.clock);
        for (l, &(ends, deadline)) in (0..).zip(&image.links) {
            if deadline != FOREVER {
                e.timers.set(Timer { link: l, generation: 0 }, deadline);
            }
            ends.iter().for_each(|&x| e.degree[x as usize] += 1);
            e.index.insert(ends, l);
        }
        let connects = |ends: [u32; 2]| !ends.iter().any(|&v| e.is_hub(v));
        let links = image.links.iter().map(|&(ends, due)| (ends, due, connects(ends)));
        let (links, next_name) = (links.collect(), image.next_name);
        e.graph = Graph::build(glance, alive, &image.counts, links, &image.names, next_name);
        e
    }

    /// Panics if any invariant is broken. Reads everything.
    pub fn check(&self) {
        self.graph.check();
        let live = || (0..).zip(self.graph.edges()).filter(|e| e.1.kind != Kind::Absent);
        for (l, edge) in live() {
            assert!(edge.deadline.load(Relaxed) > self.clock, "a dead link is still here");
            assert_eq!(self.find(edge.ends), Some(l));
            let idle = edge.ends.iter().any(|&v| self.is_hub(v));
            assert_eq!(edge.kind == Kind::Idle, idle);
        }
        assert_eq!(live().count(), self.index.len());
        for (v, &degree) in (0..).zip(&self.degree) {
            let mut at: Vec<u32> = self.graph.edges_at(v).collect();
            assert!(at.iter().all(|&l| self.edge(l).ends.contains(&v)));
            at.sort_unstable();
            at.dedup();
            assert_eq!(at.len(), degree as usize, "a list is wrong");
            if let Some(limit) = self.hub_limit {
                let ok = if self.is_hub(v) { degree > limit / 2 } else { degree <= limit };
                assert!(ok, "hub flag is wrong");
            }
        }
        assert_eq!(self.degree.iter().map(|&d| d as usize).sum::<usize>(), 2 * live().count());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A link that keeps coming back under the same number has one timer in the
    /// end, not one for every time.
    #[test]
    fn old_timers_go_away() {
        let mut e = Engine::new(None, 512);
        let mut out = Vec::new();
        for _ in 0..100 {
            e.add_vertex(0);
            e.add_vertex(1);
            e.link(0, 1, 50, &mut out);
            assert!(e.unlink(0, 1, &mut out));
            e.settle();
        }
        e.add_vertex(0);
        e.add_vertex(1);
        e.link(0, 1, 50, &mut out);
        e.renew(0, 1, 5000);
        e.advance(60, &mut out);
        assert_eq!((e.link_count(), e.timers.waiting()), (1, 1));
        e.advance(5000, &mut out);
        assert_eq!((e.link_count(), e.timers.waiting()), (0, 0));
    }

    /// Dropped links leave their numbers to others, but only once it is certain
    /// that they stay dropped.
    #[test]
    fn numbers_are_used_again_after_a_transaction() {
        let mut e = Engine::new(None, 512);
        let mut out = Vec::new();
        (0..3).for_each(|v| e.add_vertex(v));
        e.link(0, 1, 50, &mut out);
        for round in 0..100 {
            let all = e.begin();
            assert!(e.unlink(0, 1, &mut out));
            // A part that is taken back must not give anything away.
            let part = e.begin();
            e.link(1, 2, 50, &mut out);
            assert!(e.unlink(1, 2, &mut out));
            e.undo(part);
            e.link(0, 1, 50, &mut out);
            if round % 2 == 0 {
                e.keep(all)
            } else {
                e.undo(all)
            }
            // No two links that are there at once may share a number.
            let more = [[0, 2], [1, 2], [2, 3], [0, 3]];
            e.add_vertex(3);
            more.iter().for_each(|&[u, v]| e.link(u, v, 50, &mut out));
            e.check();
            more.iter().for_each(|&[u, v]| assert!(e.unlink(u, v, &mut out)));
            e.graph.remove_vertex(3);
            assert!(e.graph.edges().len() <= 7, "{}", e.graph.edges().len());
            e.check();
        }
    }
}
