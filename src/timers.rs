//! Timers in a hierarchical wheel, after Varghese and Lauck, "Hashed and
//! hierarchical timing wheels", SOSP 1987.
//!
//! A slot of level `k` covers `64^k` milliseconds. A timer waits in the highest
//! level at which its time differs from now, and moves down as that slot comes
//! up. Setting a timer takes constant time, and ringing it a few moves.
//! Lean: wheel_misses_nothing, wheel_opens_in_time.

const BITS: u32 = 6;
const LEVELS: usize = 11;

/// Something that rings once. When that is, the link itself knows. It may be
/// later than when the timer was set, but never earlier, so looking once the
/// slot comes up is soon enough. Lean: slot_comes_first.
#[derive(Clone, Copy)]
pub(crate) struct Timer {
    /// The link number, in halves so that a timer takes only six bytes.
    link: [u16; 2],
    pub generation: u16,
}

impl Timer {
    pub fn new(link: u32, generation: u16) -> Self {
        Timer { link: [link as u16, (link >> 16) as u16], generation }
    }

    pub fn link(self) -> u32 {
        self.link[0] as u32 | (self.link[1] as u32) << 16
    }
}

pub(crate) struct Timers {
    now: u64,
    slots: Vec<Vec<Timer>>,
    /// Which slots of each level are in use.
    used: [u64; LEVELS],
    /// What is left of the slot whose time has come.
    open: Vec<Timer>,
}

impl Timers {
    pub fn new(now: u64) -> Self {
        Timers { now, slots: vec![Vec::new(); LEVELS << BITS], used: [0; LEVELS], open: Vec::new() }
    }

    /// `due` must be after now.
    pub fn set(&mut self, timer: Timer, due: u64) {
        debug_assert!(due > self.now);
        let level = (63 - (self.now ^ due).leading_zeros()) / BITS;
        let slot = due >> (level * BITS) & 63;
        self.used[level as usize] |= 1 << slot;
        let slot = &mut self.slots[(level << BITS) as usize + slot as usize];
        if slot.len() == slot.capacity() {
            // Growing by an eighth copies each timer nine times at most, and leaves
            // little room unused.
            slot.reserve_exact((slot.len() / 8).max(4));
        }
        slot.push(timer);
    }

    /// What `set` counts from.
    pub fn now(&self) -> u64 {
        self.now
    }

    #[cfg(test)]
    pub fn waiting(&self) -> usize {
        self.open.len() + self.slots.iter().map(Vec::len).sum::<usize>()
    }

    /// Moves on to `to`, passing each timer that may be due to `ring`. That
    /// returns when it is due if that is after `to`. Stops after about `limit` timers, and
    /// returns whether it got there. If not, call it again before setting
    /// anything that is due by `to`.
    pub fn advance(
        &mut self,
        to: u64,
        mut limit: usize,
        mut ring: impl FnMut(Timer) -> Option<u64>,
    ) -> bool {
        if to < self.now {
            return true;
        }
        loop {
            while let Some(timer) = self.open.pop() {
                if let Some(due) = ring(timer) {
                    debug_assert!(due > to);
                    self.set(timer, due);
                }
                limit = limit.saturating_sub(1);
                if limit == 0 {
                    return false;
                }
            }
            // The slots of a level all start before those of the next one, and
            // only slots ahead of now are in use.
            let Some(level) = self.used.iter().position(|&u| u != 0) else { break };
            let slot = self.used[level].trailing_zeros();
            let shift = level as u32 * BITS;
            let above = self.now.checked_shr(shift + BITS).unwrap_or(0);
            let start = above.checked_shl(shift + BITS).unwrap_or(0) | (slot as u64) << shift;
            if start > to {
                break;
            }
            self.now = start;
            self.used[level] &= !(1 << slot);
            self.open = std::mem::take(&mut self.slots[(level << BITS) + slot as usize]);
        }
        self.now = to;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_timer_rings_on_time() {
        let mut x = 1u64;
        let mut random = move || {
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            x >> 20
        };
        for start in [0, 63, 64, 4095, 1 << 40, u64::MAX - (1 << 41)] {
            let mut now = start;
            let mut timers = Timers::new(now);
            let mut waiting = std::collections::BTreeMap::new();
            for round in 0..20_000u32 {
                if random() % 3 > 0 {
                    let due = now + 1 + random() % (1 << (random() % 40));
                    timers.set(Timer::new(round, 0), due);
                    waiting.insert(round, due);
                }
                let to = now + random() % (1 << (random() % 24));
                let mut ring = |t: Timer| {
                    // Now and then a link is renewed before its slot comes up.
                    let due = waiting.get_mut(&t.link()).expect("rings once");
                    *due += if random() % 8 == 0 { random() % 5000 } else { 0 };
                    if *due > to {
                        return Some(*due);
                    }
                    waiting.remove(&t.link());
                    let again = t.link().is_multiple_of(4) && random() & 1 == 0;
                    again.then(|| {
                        waiting.insert(t.link(), to + 5);
                        to + 5
                    })
                };
                let limit = if round % 2 == 0 { usize::MAX } else { 1 + round as usize % 3 };
                while !timers.advance(to, limit, &mut ring) {}
                now = to;
                assert!(waiting.values().all(|&due| due > now));
            }
            timers.advance(u64::MAX - 1, usize::MAX, |t| {
                waiting.remove(&t.link()).unwrap();
                None
            });
            assert!(waiting.is_empty());
        }
    }
}
