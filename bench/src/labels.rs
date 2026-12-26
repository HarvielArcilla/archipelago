//! The strongest simple rival, in memory: every thing carries its group's
//! label, the smaller group is relabeled on a merge, and a removal searches
//! from both ends and relabels the smaller part. Lookups are one array read.
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};

#[derive(Default)]
struct Group {
    members: usize,
    marked: i64,
}

pub struct Labels {
    near: Vec<Vec<u32>>,
    label: Vec<u32>,
    marked: Vec<bool>,
    groups: HashMap<u32, Group>,
    next: u32,
    deadlines: HashMap<(u32, u32), u64>,
    timers: BinaryHeap<Reverse<(u64, u32, u32)>>,
}

impl Labels {
    pub fn new(things: usize, marks: &[u32]) -> Self {
        let mut marked = vec![false; things];
        marks.iter().for_each(|&m| marked[m as usize] = true);
        let group = |v: usize| Group { members: 1, marked: marked[v] as i64 };
        Labels {
            near: vec![Vec::new(); things],
            label: (0..things as u32).collect(),
            groups: (0..things).map(|v| (v as u32, group(v))).collect(),
            marked,
            next: things as u32,
            deadlines: HashMap::new(),
            timers: BinaryHeap::new(),
        }
    }

    pub fn check(&self, v: u32) -> (i64, i64) {
        let g = &self.groups[&self.label[v as usize]];
        (g.members as i64, g.marked)
    }

    pub fn link(&mut self, a: u32, b: u32, until: u64) {
        let k = (a.min(b), a.max(b));
        if let Some(d) = self.deadlines.get_mut(&k) {
            *d = until.max(*d);
            return;
        }
        self.deadlines.insert(k, until);
        if until != u64::MAX {
            self.timers.push(Reverse((until, k.0, k.1)));
        }
        let (la, lb) = (self.label[a as usize], self.label[b as usize]);
        if la != lb {
            let a_is_big = self.groups[&la].members >= self.groups[&lb].members;
            let (big, small, from) = if a_is_big { (la, lb, b) } else { (lb, la, a) };
            let moved = self.paint(from, big);
            debug_assert_eq!(moved.members, self.groups[&small].members);
            self.groups.remove(&small);
            let g = self.groups.get_mut(&big).unwrap();
            g.members += moved.members;
            g.marked += moved.marked;
        }
        self.near[a as usize].push(b);
        self.near[b as usize].push(a);
    }

    /// Gives everything reachable from `v` a new label.
    fn paint(&mut self, v: u32, label: u32) -> Group {
        let mut found = Group::default();
        let mut stack = vec![v];
        self.label[v as usize] = label;
        while let Some(x) = stack.pop() {
            found.members += 1;
            found.marked += self.marked[x as usize] as i64;
            for i in 0..self.near[x as usize].len() {
                let y = self.near[x as usize][i];
                if self.label[y as usize] != label {
                    self.label[y as usize] = label;
                    stack.push(y);
                }
            }
        }
        found
    }

    pub fn unlink(&mut self, a: u32, b: u32) {
        if self.deadlines.remove(&(a.min(b), a.max(b))).is_none() {
            return;
        }
        for (x, y) in [(a, b), (b, a)] {
            let near = &mut self.near[x as usize];
            let i = near.iter().position(|&z| z == y).unwrap();
            near.swap_remove(i);
        }
        let mut seen = [HashSet::from([a]), HashSet::from([b])];
        let mut queue = [vec![a], vec![b]];
        let mut head = [0, 0];
        let small = 'search: loop {
            for s in 0..2 {
                let Some(&x) = queue[s].get(head[s]) else {
                    break 'search s;
                };
                head[s] += 1;
                for &y in &self.near[x as usize] {
                    if seen[1 - s].contains(&y) {
                        return;
                    }
                    if seen[s].insert(y) {
                        queue[s].push(y);
                    }
                }
            }
        };
        let old = self.label[a as usize];
        let label = self.next;
        self.next += 1;
        let mut part = Group::default();
        for &x in &queue[small] {
            self.label[x as usize] = label;
            part.members += 1;
            part.marked += self.marked[x as usize] as i64;
        }
        let g = self.groups.get_mut(&old).unwrap();
        g.members -= part.members;
        g.marked -= part.marked;
        self.groups.insert(label, part);
    }

    pub fn clock(&mut self, now: u64) {
        while let Some(&Reverse((due, a, b))) = self.timers.peek() {
            if due > now {
                break;
            }
            self.timers.pop();
            match self.deadlines.get(&(a, b)) {
                Some(&d) if d <= now => self.unlink(a, b),
                Some(&d) if d != u64::MAX => self.timers.push(Reverse((d, a, b))),
                _ => {}
            }
        }
    }
}
