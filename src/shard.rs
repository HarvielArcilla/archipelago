//! Shards: servers that divide the links between them.
//!
//! A shard is an ordinary database of its own links, with their deadlines. It
//! tells a coordinator which of them hold its islands together, that is, its
//! spanning forest. The coordinator joins the forests of all shards, and has the
//! islands of the whole. Lean: merge_forests.
//!
//! Renewing a link never changes a forest, and neither does adding or losing a
//! link that others make up for. So most of the work stays in the shards.
//! Lean: renew_keeps_islands, mending_stays_local.
//!
//! A shard connects like any client and sends `SHARD number`. After the answer
//! it sends messages, each of which the coordinator applies as one change:
//!
//! `kind u8 | number u64 | items u32 | bytes u32 | items`
//!
//! An item is `added u8 | length u16 | key | length u16 | key`. The coordinator
//! replies to each message with its number once the change is saved. The first
//! messages after connecting carry the whole forest.

use crate::server::{Shared, State, Sync};
use crate::{replica, Archipelago, Error};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::{self, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

/// A link of the forest that came or went.
pub(crate) type Item = (bool, String, String);

/// Part of the whole forest. The first one has `BEGIN` too.
const WHOLE: u8 = 1;
const BEGIN: u8 = 2;
/// The whole forest has been sent.
const END: u8 = 4;

const HEARTBEAT: Duration = Duration::from_secs(1);
/// The most items in one message.
const ITEMS: usize = 4096;
const MAX_SHARDS: u32 = 64;

// ------------------------------------------------------------- in the shard

/// Changes of the forest on their way to the coordinator.
#[derive(Default)]
pub(crate) struct Outbox {
    waiting: VecDeque<Item>,
    /// How many changes have been put in, ever, and how many have arrived.
    added: u64,
    pub arrived: u64,
    connected: bool,
}

impl Outbox {
    /// Returns the number that `arrived` reaches once these are there.
    pub fn add(&mut self, items: Vec<Item>) -> u64 {
        self.added += items.len() as u64;
        // Without a connection, the next one starts with everything anyway.
        if self.connected {
            self.waiting.extend(items);
        }
        self.added
    }

    pub fn report(&self, mut put: impl FnMut(&str, u64)) {
        put("coordinator_connected", self.connected as u64);
        put("coordinator_behind", self.added - self.arrived);
    }
}

fn put_key(out: &mut Vec<u8>, key: &str) {
    out.extend((key.len() as u16).to_le_bytes());
    out.extend(key.as_bytes());
}

fn message(kind: u8, number: u64, items: &[(bool, &str, &str)]) -> Vec<u8> {
    let mut out = vec![0; 17];
    for (added, a, b) in items {
        out.push(*added as u8);
        put_key(&mut out, a);
        put_key(&mut out, b);
    }
    let bytes = out.len() as u32 - 17;
    out[0] = kind;
    out[1..9].copy_from_slice(&number.to_le_bytes());
    out[9..13].copy_from_slice(&(items.len() as u32).to_le_bytes());
    out[13..17].copy_from_slice(&bytes.to_le_bytes());
    out
}

/// Keeps the coordinator informed for as long as this server leads.
pub(crate) fn report_forever(shared: &Shared) {
    let mut last = String::new();
    loop {
        let (coordinator, leads) = {
            let state = shared.read();
            (state.coordinator.clone(), state.leader.is_none())
        };
        if let (Some(address), true) = (coordinator, leads) {
            let end = report(shared, &address);
            shared.outbox().connected = false;
            if let Err(e) = end {
                let why = format!("no connection to the coordinator at {address}: {e}");
                if why != last {
                    eprintln!("{why}");
                    last = why;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn report(shared: &Shared, address: &str) -> io::Result<()> {
    let mut stream = replica::connect(address)?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let number = shared.config.shard;
    write!(stream, "SHARD {number}\r\n")?;
    replica::line(&mut reader)?;
    let mut send = |message: Vec<u8>, number: u64| -> io::Result<()> {
        stream.write_all(&message)?;
        let mut answer = [0; 8];
        reader.read_exact(&mut answer)?;
        if u64::from_le_bytes(answer) != number {
            return Err(io::Error::other("an unexpected answer"));
        }
        Ok(())
    };

    // Changes that come after this moment go through the outbox.
    let (turn, forest, mut sent) = {
        let state = shared.read();
        let mut outbox = shared.outbox();
        outbox.connected = true;
        outbox.waiting.clear();
        (shared.turn(), state.db.forest(), outbox.added)
    };
    let mut kind = WHOLE | BEGIN;
    for part in forest.chunks(ITEMS) {
        let items: Vec<_> = part.iter().map(|(a, b)| (true, &**a, &**b)).collect();
        send(message(kind, 0, &items), 0)?;
        kind = WHOLE;
    }
    send(message(kind | END, sent, &[]), sent)?;
    drop(forest);
    eprintln!("the coordinator at {address} has everything");
    loop {
        let items: Vec<Item> = {
            let mut outbox = shared.outbox();
            outbox.arrived = sent;
            shared.delivered.notify_all();
            let empty = |o: &mut Outbox| o.waiting.is_empty();
            let (mut outbox, _) = shared
                .queued
                .wait_timeout_while(outbox, HEARTBEAT, empty)
                .expect("a thread panicked");
            sent = outbox.added;
            outbox.waiting.drain(..).collect()
        };
        let state = shared.read();
        if shared.turn() != turn || state.coordinator.as_deref() != Some(address) {
            return Ok(());
        }
        drop(state);
        // Only the outcome counts for each link. New links go first, so that a
        // mended island never looks broken. Lean: swap_is_invisible.
        let mut net: BTreeMap<(&str, &str), bool> = BTreeMap::new();
        for (added, a, b) in &items {
            net.insert((a, b), *added);
        }
        let mut items: Vec<_> = net.into_iter().map(|((a, b), added)| (added, a, b)).collect();
        items.sort_by_key(|i| !i.0);
        let mut parts = items.chunks(ITEMS).peekable();
        while let Some(part) = parts.next() {
            // Only the last part completes the changes up to `sent`.
            let number = if parts.peek().is_none() { sent } else { 0 };
            send(message(0, number, part), number)?;
        }
        if items.is_empty() {
            send(message(0, sent, &[]), sent)?;
        }
    }
}

// ------------------------------------------------------- in the coordinator

/// Which shards hold each link. Lean: kept_while_claimed.
#[derive(Default)]
pub(crate) struct Claims {
    /// One bit per shard. The link is given by its ends, which keep their
    /// numbers for as long as it is there.
    links: HashMap<[u32; 2], u64>,
    /// The shards that have sent everything since this server began to lead.
    complete: u64,
}

impl Claims {
    pub fn complete(&self) -> u32 {
        self.complete.count_ones()
    }
}

fn read_items(bytes: &[u8], n: usize) -> Option<Vec<(bool, &str, &str)>> {
    let mut rest = bytes;
    let mut take = |n: usize| {
        let (head, tail) = rest.split_at_checked(n)?;
        rest = tail;
        Some(head)
    };
    let mut items = Vec::with_capacity(n.min(ITEMS));
    for _ in 0..n {
        let added = take(1)?[0] == 1;
        let mut key = || {
            let len = u16::from_le_bytes(take(2)?.try_into().ok()?);
            std::str::from_utf8(take(len as usize)?).ok()
        };
        items.push((added, key()?, key()?));
    }
    Some(items)
}

/// Receives the forest of one shard and keeps up with it.
pub(crate) fn coordinate(mut stream: TcpStream, shared: &Shared, args: &[&str]) -> io::Result<()> {
    let number = args.first().and_then(|n| n.parse::<u32>().ok());
    let known = |n: &u32| *n < shared.config.shards.min(MAX_SHARDS);
    let (refusal, turn) = {
        let state = shared.read();
        let why = match (&state.leader, number.filter(known)) {
            (Some(leader), _) => Some(format!("this server follows {leader}")),
            (None, None) => Some(format!("this server expects {} shards", shared.config.shards)),
            _ => None,
        };
        (why, shared.turn())
    };
    if let Some(why) = refusal {
        return stream.write_all(format!("-ERR {why}\r\n").as_bytes());
    }
    let bit = 1u64 << number.unwrap_or(0);
    stream.write_all(b"+OK\r\n")?;
    stream.set_read_timeout(Some(10 * HEARTBEAT))?;
    let mut reader = BufReader::with_capacity(1 << 16, stream.try_clone()?);
    let mut whole = HashSet::new();
    let mut bytes = Vec::new();
    loop {
        let mut head = [0; 17];
        reader.read_exact(&mut head)?;
        let int =
            |r: std::ops::Range<usize>| head[r].iter().rev().fold(0u64, |x, &b| x << 8 | b as u64);
        let (kind, message, n, len) = (head[0], int(1..9), int(9..13), int(13..17));
        if n > ITEMS as u64 || len > n * 5000 {
            return Err(io::Error::other("a message is too long"));
        }
        bytes.resize(len as usize, 0);
        reader.read_exact(&mut bytes)?;
        let items = read_items(&bytes, n as usize)
            .ok_or_else(|| io::Error::other("a message makes no sense"))?;
        if kind & BEGIN != 0 {
            whole.clear();
        }
        let fresh = (kind & WHOLE != 0).then_some(&mut whole);
        let mut position = {
            let mut state = shared.write();
            if shared.turn() != turn {
                return Ok(());
            }
            apply(&mut state, bit, &items, fresh).map_err(|e| io::Error::other(e.to_string()))?;
            state.db.position()
        };
        if kind & END != 0 {
            position = tidy(shared, bit, turn, &whole);
            whole = HashSet::new();
        }
        let always = shared.config.sync == Sync::Always;
        if always || shared.config.confirm > 0 {
            shared.save(position, always);
        }
        if !shared.is_confirmed(position, turn) {
            return Ok(());
        }
        stream.write_all(&message.to_le_bytes())?;
    }
}

fn apply(
    state: &mut State,
    bit: u64,
    items: &[(bool, &str, &str)],
    mut whole: Option<&mut HashSet<[u32; 2]>>,
) -> Result<(), Error> {
    let State { db, history, claims, .. } = state;
    let mut gone = Vec::new();
    for &(added, a, b) in items {
        if added {
            history.record(db.link(a, b)?);
            let ends = db.ends(a, b).expect("they have just been linked");
            *claims.links.entry(ends).or_insert(0) |= bit;
            if let Some(whole) = &mut whole {
                whole.insert(ends);
            }
        } else if let Some(ends) = db.ends(a, b) {
            if disclaim(claims, ends, bit) {
                gone.push(ends);
            }
        }
    }
    history.record(db.drop_all(&gone));
    Ok(())
}

/// Takes back a shard's claim. True if that was the last one.
fn disclaim(claims: &mut Claims, ends: [u32; 2], bit: u64) -> bool {
    let Some(mask) = claims.links.get_mut(&ends) else { return false };
    *mask &= !bit;
    let last = *mask == 0;
    if last {
        claims.links.remove(&ends);
    }
    last
}

/// After a shard has sent its whole forest, drops what it no longer claims. Once
/// all shards have, also drops what nobody claims. By then the new links are
/// there, so no island changes that should not. Lean: swap_is_invisible.
fn tidy(shared: &Shared, bit: u64, turn: u64, whole: &HashSet<[u32; 2]>) -> u64 {
    let mut old: Vec<[u32; 2]> = {
        let mut state = shared.write();
        state.claims.complete |= bit;
        let mine = state
            .claims
            .links
            .iter()
            .filter(|(ends, mask)| **mask & bit != 0 && !whole.contains(*ends));
        let mut old: Vec<_> = mine.map(|(ends, _)| *ends).collect();
        if state.claims.complete() == shared.config.shards {
            let unclaimed = state.db.all_ends().filter(|e| !state.claims.links.contains_key(e));
            old.extend(unclaimed);
        }
        old
    };
    loop {
        let mut state = shared.write();
        if shared.turn() != turn || old.is_empty() {
            return state.db.position();
        }
        let State { db, history, claims, .. } = &mut *state;
        let part = old.split_off(old.len().saturating_sub(ITEMS));
        let gone: Vec<_> = part
            .into_iter()
            .filter(|e| !claims.links.contains_key(e) || disclaim(claims, *e, bit))
            .collect();
        history.record(db.drop_all(&gone));
    }
}

/// Why a shard or a coordinator does not take a command, if so.
pub(crate) fn refusal(shared: &Shared, state: &State, name: &str) -> Option<String> {
    if name == "MULTI" && (state.coordinator.is_some() || shared.config.shards > 0) {
        return Some("ERR a transaction needs a database without shards".into());
    }
    if name == "NEAR" && (state.coordinator.is_some() || shared.config.shards > 0) {
        // The coordinator has only as many links as it takes to connect islands.
        return Some("ERR no server here has all links, so NEAR would miss some".into());
    }
    if let Some(coordinator) = &state.coordinator {
        let whole =
            ["ISLAND", "CONNECTED", "MEMBERS", "PATH", "HUB", "CHANGES", "ADD", "SET", "CHECK"];
        return whole
            .contains(&name)
            .then(|| format!("ERR a shard knows only its own links, so ask {coordinator}"));
    }
    let links = matches!(name, "LINK" | "UNLINK") && shared.config.shards > 0;
    links.then(|| "ERR links go to the shards".to_owned())
}

/// A shard cannot tell how many links a thing has elsewhere, and counts belong to
/// whole islands.
pub(crate) fn check_shard(db: &Archipelago) -> Result<(), Error> {
    if db.hub_limit().is_some() || db.has_counters() {
        let why = "a shard has no counters or hub limit; counters belong to the coordinator";
        return Err(Error::Options(why.into()));
    }
    Ok(())
}
