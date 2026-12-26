//! Who wrote which part of a log.
//!
//! A position is a number of log bytes since the database was created, so it
//! means the same on every copy. Whenever a server starts to lead, it first
//! writes a [`Branch`] into the log. A crashed leader can lose the end of its
//! log and then write something else there, but never on the same branch. So two
//! logs with the same branch agree up to the end of the shorter part of it.
//! Lean: agree, continue_is_safe.

use std::hash::{BuildHasher, RandomState};

/// The start of one leader's part of the log.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Branch {
    /// Goes up by one each time a follower is promoted.
    pub term: u64,
    /// Chosen at random.
    pub id: u64,
    /// The position where it starts.
    pub at: u64,
}

impl Branch {
    pub fn new(term: u64, at: u64) -> Self {
        // The standard library has no random numbers, but its hashers are
        // seeded by the operating system.
        let now = std::time::SystemTime::now();
        Branch { term, id: RandomState::new().hash_one((now, std::process::id())), at }
    }
}

/// How far a copy has come. A new one has no branches.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Place {
    /// The first branch, which tells databases apart.
    pub root: u64,
    pub term: u64,
    pub branch: u64,
    pub at: u64,
}

impl Place {
    pub fn of(lineage: &[Branch], at: u64) -> Self {
        match (lineage.first(), lineage.last()) {
            (Some(first), Some(last)) => {
                Place { root: first.id, term: last.term, branch: last.id, at }
            }
            _ => Place { at, ..Place::default() },
        }
    }
}

/// What a leader sends a follower.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Offer {
    /// The rest of the log. What the follower has is the start of it.
    Rest,
    /// Everything. With `extra`, the follower has calls that the leader lacks.
    Copy { extra: bool },
}

/// Decides what a follower at `theirs` needs from a leader whose log ends at
/// `end`, of which it still holds the part from `base` on.
pub(crate) fn offer(
    lineage: &[Branch],
    base: u64,
    end: u64,
    theirs: Place,
) -> Result<Offer, &'static str> {
    if theirs.root == 0 {
        return Ok(Offer::Copy { extra: false });
    }
    let ours = Place::of(lineage, end);
    if theirs.root != ours.root {
        return Err("this is a different database");
    }
    if theirs.term > ours.term {
        return Err("this server has been replaced by a newer leader");
    }
    let Some(i) = lineage.iter().position(|b| b.id == theirs.branch) else {
        // A leader that was replaced has a branch of its own from before.
        // In the same term, neither side is known to be the newer one.
        return if theirs.term < ours.term {
            Ok(Offer::Copy { extra: true })
        } else {
            Err("the two went separate ways, and neither is newer")
        };
    };
    let until = lineage.get(i + 1).map_or(end, |next| next.at);
    Ok(if theirs.at > until {
        Offer::Copy { extra: true }
    } else if theirs.at < base {
        Offer::Copy { extra: false }
    } else {
        Offer::Rest // Lean: continue_is_safe
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_follower_gets_what_it_needs() {
        let b = |term, id, at| Branch { term, id, at };
        let lineage = [b(1, 10, 0), b(1, 11, 100), b(2, 12, 200)];
        let ask =
            |root, term, branch, at| offer(&lineage, 50, 300, Place { root, term, branch, at });
        let copy = |extra| Ok(Offer::Copy { extra });
        assert_eq!(ask(0, 0, 0, 0), copy(false));
        assert_eq!(ask(10, 2, 12, 300), Ok(Offer::Rest));
        assert_eq!(ask(10, 2, 12, 301), copy(true));
        assert_eq!(ask(10, 1, 10, 100), Ok(Offer::Rest));
        assert_eq!(ask(10, 1, 10, 101), copy(true));
        assert_eq!(ask(10, 1, 10, 50), Ok(Offer::Rest));
        assert_eq!(ask(10, 1, 10, 49), copy(false));
        assert_eq!(ask(10, 1, 99, 60), copy(true));
        assert!(ask(10, 2, 99, 250).is_err());
        assert!(ask(10, 3, 99, 250).is_err());
        assert!(ask(77, 1, 77, 60).is_err());
    }
}
