//! Finds links by their ends.

use crate::table::Table;

/// Leaves the ends to the links themselves. `ends_of` tells the ends of a link.
pub(crate) struct Index(Table);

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
        Index(Table::new())
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn get(&self, ends: [u32; 2], ends_of: impl Fn(u32) -> [u32; 2]) -> Option<u32> {
        self.0.get(hash(ends), |link| ends_of(link) == ends)
    }

    /// Adds a link that is not there yet.
    pub fn insert(&mut self, ends: [u32; 2], link: u32) {
        self.0.insert(hash(ends), link);
    }

    pub fn remove(&mut self, ends: [u32; 2], ends_of: impl Fn(u32) -> [u32; 2]) -> Option<u32> {
        self.0.remove(hash(ends), |link| ends_of(link) == ends)
    }

    /// Makes room for `n` links at once.
    pub fn reserve(&mut self, n: usize) {
        self.0.reserve(n);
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
