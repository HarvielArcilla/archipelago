//! Finds links by their ends.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

struct Slot {
    /// Both ends, packed. Zero is empty: no link has both ends at vertex 0.
    ends: u64,
    /// The link is alive while the clock is below this. Atomic so that clients
    /// can renew links at the same time. Lean: renew_comm.
    deadline: AtomicU64,
    link: u32,
}

/// A hash table with the deadline inside, so that a renewal, by far the most
/// common call, touches memory once.
pub(crate) struct Index {
    slots: Vec<Slot>,
    len: usize,
}

fn pack([u, v]: [u32; 2]) -> u64 {
    (u as u64) << 32 | v as u64
}

fn empty(n: usize) -> Vec<Slot> {
    (0..n).map(|_| Slot { ends: 0, deadline: AtomicU64::new(0), link: 0 }).collect()
}

impl Index {
    pub fn new() -> Self {
        Index { slots: empty(16), len: 0 }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    /// Where a link would be if nothing were in the way. The ends are numbers
    /// that the database chose, so clients cannot aim for collisions.
    fn home(&self, ends: u64) -> usize {
        let x = (ends ^ ends >> 32).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let x = (x ^ x >> 29).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        (x ^ x >> 32) as usize & (self.slots.len() - 1)
    }

    /// The slot of a link, or the empty one where it belongs.
    fn find(&self, ends: u64) -> usize {
        let mut i = self.home(ends);
        while self.slots[i].ends != ends && self.slots[i].ends != 0 {
            i = (i + 1) & (self.slots.len() - 1);
        }
        i
    }

    fn slot(&self, ends: [u32; 2]) -> Option<&Slot> {
        let s = &self.slots[self.find(pack(ends))];
        (s.ends != 0).then_some(s)
    }

    pub fn deadline(&self, ends: [u32; 2]) -> Option<u64> {
        self.slot(ends).map(|s| s.deadline.load(Relaxed))
    }

    /// Moves a deadline later, never closer. `None` if there is no such link;
    /// otherwise whether it moved.
    pub fn renew(&self, ends: [u32; 2], deadline: u64) -> Option<bool> {
        self.slot(ends).map(|s| s.deadline.fetch_max(deadline, Relaxed) < deadline)
    }

    /// Adds a link that is not there yet.
    pub fn insert(&mut self, ends: [u32; 2], link: u32, deadline: u64) {
        if (self.len + 1) * 8 > self.slots.len() * 5 {
            self.resize(self.slots.len() * 2);
        }
        let i = self.find(pack(ends));
        debug_assert_eq!(self.slots[i].ends, 0);
        self.slots[i] = Slot { ends: pack(ends), deadline: AtomicU64::new(deadline), link };
        self.len += 1;
    }

    /// Makes room for `n` links at once.
    pub fn reserve(&mut self, n: usize) {
        let size = ((self.len + n) * 8 / 5 + 1).next_power_of_two();
        if size > self.slots.len() {
            self.resize(size);
        }
    }

    fn resize(&mut self, size: usize) {
        let old = std::mem::replace(&mut self.slots, empty(size));
        for s in old.into_iter().filter(|s| s.ends != 0) {
            let i = self.find(s.ends);
            self.slots[i] = s;
        }
    }

    pub fn remove(&mut self, ends: [u32; 2]) -> Option<u32> {
        let mask = self.slots.len() - 1;
        let mut hole = self.find(pack(ends));
        if self.slots[hole].ends == 0 {
            return None;
        }
        let link = self.slots[hole].link;
        self.len -= 1;
        // Pull later slots back over the hole unless that would put them before
        // their home, so that no search ever stops early.
        let mut i = hole;
        loop {
            i = (i + 1) & mask;
            if self.slots[i].ends == 0 {
                break;
            }
            let home = self.home(self.slots[i].ends);
            if (i.wrapping_sub(home) & mask) >= (i.wrapping_sub(hole) & mask) {
                self.slots.swap(i, hole);
                hole = i;
            }
        }
        self.slots[hole].ends = 0;
        Some(link)
    }
}
