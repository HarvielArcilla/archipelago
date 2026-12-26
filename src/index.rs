//! Finds links by their ends.

#[derive(Clone, Copy, Default)]
struct Slot {
    hash: u32,
    /// One higher than the link, so that zero is an empty slot.
    link: u32,
}

/// An open hash table that leaves the ends to the links themselves. Slots are in
/// the order of the hashes, apart from what gets in the way, so the table can
/// grow by any factor without looking at a link.
pub(crate) struct Index {
    slots: Vec<Slot>,
    len: usize,
}

/// The ends are numbers that the database chose, so clients cannot aim for
/// collisions.
fn hash([u, v]: [u32; 2]) -> u32 {
    let x = (u as u64) << 32 | v as u64;
    let x = (x ^ x >> 32).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let x = (x ^ x >> 29).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    (x >> 32) as u32
}

impl Index {
    pub fn new() -> Self {
        Index { slots: vec![Slot::default(); 16], len: 0 }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    /// Where a link would be if nothing were in the way.
    fn home(&self, hash: u32) -> usize {
        ((hash as u64 * self.slots.len() as u64) >> 32) as usize
    }

    fn after(&self, i: usize) -> usize {
        if i + 1 == self.slots.len() {
            0
        } else {
            i + 1
        }
    }

    /// The slot of a link, or the empty one where it belongs. `ends_of` tells
    /// the ends of a link.
    fn find(&self, ends: [u32; 2], ends_of: impl Fn(u32) -> [u32; 2]) -> usize {
        let hash = hash(ends);
        let mut i = self.home(hash);
        loop {
            let s = self.slots[i];
            if s.link == 0 || s.hash == hash && ends_of(s.link - 1) == ends {
                return i;
            }
            i = self.after(i);
        }
    }

    pub fn get(&self, ends: [u32; 2], ends_of: impl Fn(u32) -> [u32; 2]) -> Option<u32> {
        self.slots[self.find(ends, ends_of)].link.checked_sub(1)
    }

    fn put(&mut self, slot: Slot) {
        let mut i = self.home(slot.hash);
        while self.slots[i].link != 0 {
            i = self.after(i);
        }
        self.slots[i] = slot;
    }

    /// Adds a link that is not there yet.
    pub fn insert(&mut self, ends: [u32; 2], link: u32) {
        // Three quarters full at most, and half after growing.
        if (self.len + 1) * 4 > self.slots.len() * 3 {
            self.resize(self.slots.len() * 3 / 2);
        }
        self.put(Slot { hash: hash(ends), link: link + 1 });
        self.len += 1;
    }

    /// Makes room for `n` links at once.
    pub fn reserve(&mut self, n: usize) {
        let size = (self.len + n) * 3 / 2 + 1;
        if size > self.slots.len() {
            self.resize(size);
        }
    }

    fn resize(&mut self, size: usize) {
        let old = std::mem::replace(&mut self.slots, vec![Slot::default(); size]);
        old.into_iter().filter(|s| s.link != 0).for_each(|s| self.put(s));
    }

    pub fn remove(&mut self, ends: [u32; 2], ends_of: impl Fn(u32) -> [u32; 2]) -> Option<u32> {
        let mut hole = self.find(ends, ends_of);
        let link = self.slots[hole].link.checked_sub(1)?;
        self.len -= 1;
        // Pull later slots back over the hole unless that would put them before
        // their home, so that no search ever stops early.
        let n = self.slots.len();
        let mut i = hole;
        loop {
            i = self.after(i);
            let slot = self.slots[i];
            if slot.link == 0 {
                break;
            }
            let back = |from: usize| if from <= i { i - from } else { i + n - from };
            if back(self.home(slot.hash)) >= back(hole) {
                self.slots[hole] = slot;
                hole = i;
            }
        }
        self.slots[hole] = Slot::default();
        Some(link)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// With this many links some share their whole hash.
    #[test]
    fn links_with_the_same_hash_stay_apart() {
        let (mut index, mut model) = (Index::new(), HashMap::new());
        let mut ends = Vec::new();
        let mut x = 1u64;
        let mut hashes = HashMap::new();
        let mut twins = Vec::new();
        for l in 0..400_000u32 {
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            let pair = [(x >> 44) as u32, 1 << 20 | (x >> 20) as u32 & 0xF_FFFF];
            ends.push(pair);
            if index.get(pair, |l| ends[l as usize]).is_none() {
                index.insert(pair, l);
                model.insert(pair, l);
                twins.extend(hashes.insert(hash(pair), pair).map(|other| [pair, other]));
            }
        }
        assert!(twins.len() > 5);
        assert_eq!(index.len(), model.len());
        for [a, b] in twins {
            assert_eq!(index.remove(b, |l| ends[l as usize]), model.remove(&b));
            assert_eq!(index.get(a, |l| ends[l as usize]), Some(model[&a]));
        }
        for (i, pair) in ends.iter().enumerate() {
            assert_eq!(index.get(*pair, |l| ends[l as usize]), model.get(pair).copied());
            if i % 2 == 0 {
                assert_eq!(index.remove(*pair, |l| ends[l as usize]), model.remove(pair));
            }
        }
        assert_eq!(index.len(), model.len());
    }
}
