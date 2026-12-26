//! Names of things. A new one gets the lowest number that is free, so that
//! databases with the same history give out the same numbers.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::hash::{BuildHasher, Hasher, RandomState};

/// The longest key, in bytes.
pub(crate) const MAX_KEY: usize = 1024;
const LEN_BITS: u32 = 11;
/// The span of a number that is free.
const FREE: u64 = u64::MAX;

#[derive(Clone, Copy, Default)]
struct Slot {
    hash: u32,
    /// One more than the number, so that zero means empty.
    id: u32,
    span: u64,
}

/// A hash table whose keys lie end to end in one buffer: a lookup touches the
/// table once and the key once.
pub(crate) struct Keys {
    bytes: Vec<u8>,
    /// Where each key is: start and length, packed.
    spans: Vec<u64>,
    free: BinaryHeap<Reverse<u32>>,
    /// How often each number has been freed since the table was made.
    freed: Vec<u32>,
    /// Where keys used to be, by length in words. Keys take whole words, so that
    /// a new key can often take the place of an old one.
    holes: Vec<Vec<u64>>,
    table: Vec<Slot>,
    seeds: [u64; 2],
}

fn mix(a: u64, b: u64) -> u64 {
    let m = a as u128 * b as u128;
    m as u64 ^ (m >> 64) as u64
}

impl Keys {
    pub fn new() -> Self {
        // Random seeds, so that clients cannot aim for collisions.
        let seed = |n| {
            let mut h = RandomState::new().build_hasher();
            h.write_u8(n);
            h.finish() | 1
        };
        Keys {
            bytes: Vec::new(),
            spans: Vec::new(),
            free: BinaryHeap::new(),
            freed: Vec::new(),
            holes: vec![Vec::new(); MAX_KEY / 8 + 1],
            table: vec![Slot::default(); 16],
            seeds: [seed(0), seed(1)],
        }
    }

    fn hash(&self, key: &[u8]) -> u64 {
        let word = |b: &[u8]| {
            let mut w = [0; 8];
            w[..b.len()].copy_from_slice(b);
            u64::from_le_bytes(w)
        };
        let mut h = self.seeds[0] ^ key.len() as u64;
        let (chunks, tail) = key.as_chunks::<8>();
        for c in chunks {
            h = mix(h ^ u64::from_le_bytes(*c), self.seeds[1]).wrapping_add(self.seeds[0]);
        }
        h = mix(h ^ word(tail), self.seeds[1] ^ 0x9E37_79B9_7F4A_7C15);
        h ^ h >> 32
    }

    fn at(&self, span: u64) -> &[u8] {
        let start = (span >> LEN_BITS) as usize;
        &self.bytes[start..start + (span & ((1 << LEN_BITS) - 1)) as usize]
    }

    /// The slot with this key, or the empty one where it belongs.
    fn find(&self, key: &[u8], hash: u64) -> usize {
        let mask = self.table.len() - 1;
        let mut i = hash as usize & mask;
        loop {
            let s = &self.table[i];
            if s.id == 0 || (s.hash == (hash >> 32) as u32 && self.at(s.span) == key) {
                return i;
            }
            i = (i + 1) & mask;
        }
    }

    pub fn get(&self, key: &str) -> Option<u32> {
        let i = self.find(key.as_bytes(), self.hash(key.as_bytes()));
        self.table[i].id.checked_sub(1)
    }

    /// The numbers that the next two new keys will get.
    pub fn next_ids(&self) -> [u32; 2] {
        let end = self.spans.len() as u32;
        // The second lowest is one of the two below the top of the heap.
        match self.free.as_slice() {
            [] => [end, end + 1],
            [Reverse(a)] => [*a, end],
            [Reverse(a), rest @ ..] => {
                let b = rest.iter().take(2).map(|r| r.0).min();
                [*a, b.expect("there is a second")]
            }
        }
    }

    /// Adds a key that is not there yet.
    pub fn push(&mut self, key: &str) -> u32 {
        let id = self.free.pop().map_or(self.spans.len() as u32, |id| id.0);
        self.put(id, key);
        id
    }

    fn put(&mut self, id: u32, key: &str) {
        debug_assert!(key.len() <= MAX_KEY);
        if (self.len() + 1) * 8 > self.table.len() * 5 {
            self.rebuild(self.table.len() * 2);
        }
        let words = key.len().div_ceil(8);
        let start = self.holes[words].pop().unwrap_or_else(|| {
            let end = self.bytes.len();
            self.bytes.resize(end + 8 * words, 0);
            end as u64
        });
        self.bytes[start as usize..][..key.len()].copy_from_slice(key.as_bytes());
        let span = start << LEN_BITS | key.len() as u64;
        if id as usize == self.spans.len() {
            self.spans.push(span);
        } else {
            self.spans[id as usize] = span;
        }
        let hash = self.hash(key.as_bytes());
        let i = self.find(key.as_bytes(), hash);
        debug_assert_eq!(self.table[i].id, 0);
        self.table[i] = Slot { hash: (hash >> 32) as u32, id: id + 1, span };
    }

    /// Adds the next number up, with a key or free. For restoring a table.
    pub fn restore(&mut self, key: Option<&str>) {
        let id = self.spans.len() as u32;
        match key {
            Some(key) => self.put(id, key),
            None => {
                self.free.push(Reverse(id));
                self.spans.push(FREE);
            }
        }
    }

    /// Frees a number and its key.
    pub fn remove(&mut self, id: u32) {
        let span = std::mem::replace(&mut self.spans[id as usize], FREE);
        let mask = self.table.len() - 1;
        let mut hole = self.hash(self.at(span)) as usize & mask;
        while self.table[hole].id != id + 1 {
            hole = (hole + 1) & mask;
        }
        // Close the gap: move back every later key that may stand there.
        let mut i = hole;
        loop {
            i = (i + 1) & mask;
            if self.table[i].id == 0 {
                break;
            }
            let home = self.hash(self.at(self.table[i].span)) as usize & mask;
            if (i.wrapping_sub(home) & mask) >= (i.wrapping_sub(hole) & mask) {
                self.table[hole] = self.table[i];
                hole = i;
            }
        }
        self.table[hole] = Slot::default();
        let len = (span & ((1 << LEN_BITS) - 1)) as usize;
        self.holes[len.div_ceil(8)].push(span >> LEN_BITS);
        self.free.push(Reverse(id));
        if self.freed.len() <= id as usize {
            self.freed.resize(id as usize + 1, 0);
        }
        self.freed[id as usize] = self.freed[id as usize].wrapping_add(1);
    }

    pub fn times_freed(&self, id: u32) -> u32 {
        self.freed.get(id as usize).copied().unwrap_or(0)
    }

    fn rebuild(&mut self, size: usize) {
        let mut table = vec![Slot::default(); size];
        for (id, &span) in self.spans.iter().enumerate().filter(|s| *s.1 != FREE) {
            let hash = self.hash(self.at(span));
            let mut i = hash as usize & (size - 1);
            while table[i].id != 0 {
                i = (i + 1) & (size - 1);
            }
            table[i] = Slot { hash: (hash >> 32) as u32, id: id as u32 + 1, span };
        }
        self.table = table;
    }

    /// Makes room for `n` keys at once.
    pub fn reserve(&mut self, n: usize) {
        self.spans.reserve(n);
        let size = ((self.len() + n) * 8 / 5 + 1).next_power_of_two();
        if size > self.table.len() {
            self.rebuild(size);
        }
    }

    pub fn name(&self, id: u32) -> &str {
        std::str::from_utf8(self.at(self.spans[id as usize])).expect("keys come from strings")
    }

    /// Whether a number below [`capacity`](Self::capacity) has a key.
    pub fn holds(&self, id: u32) -> bool {
        self.spans[id as usize] != FREE
    }

    /// How many keys there are.
    pub fn len(&self) -> usize {
        self.spans.len() - self.free.len()
    }

    #[cfg(test)]
    pub fn bytes_held(&self) -> usize {
        self.bytes.len()
    }

    /// One more than the highest number ever given out.
    pub fn capacity(&self) -> usize {
        self.spans.len()
    }
}
