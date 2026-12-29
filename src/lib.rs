//! **Archipelago**: always know what's connected.
//!
//! A database for connections that change. Say what is linked and for how long;
//! links that are not renewed expire. Archipelago keeps the resulting groups,
//! called islands, exactly up to date, with running totals for each.
//!
//! ```
//! use archipelago::{Archipelago, Options};
//! use std::time::Duration;
//!
//! let mut db = Archipelago::in_memory(Options { counters: vec!["flagged".into()], ..Options::default() })?;
//! let day = Duration::from_secs(86_400);
//! db.link_for("acct:41", "device:9", 90 * day)?;
//! db.link_for("acct:77", "device:9", 30 * day)?;
//! db.add("acct:77", "flagged", 1)?;
//!
//! // On every payment: is this account near a flagged one?
//! let island = db.island("acct:41").unwrap();
//! assert_eq!((island.size, island.total("flagged")), (3, Some(1)));
//!
//! // A month on, the second link has not been renewed.
//! db.advance(31 * day);
//! assert!(!db.connected("acct:41", "acct:77"));
//! # Ok::<(), archipelago::Error>(())
//! ```
//!
//! Links have no direction. Time is whatever [`Archipelago::advance`] says it
//! is, which keeps the database deterministic; the server advances it.

mod engine;
mod graph;
mod index;
mod keys;
mod lineage;
mod log;
mod replica;
pub mod server;
mod shard;
mod timers;
mod tour;

use engine::Engine;
pub use graph::{Change, IslandId};
use graph::{FOREVER, LAST};
use keys::Keys;
use lineage::{Branch, Offer, Place};
pub use log::Unsaved;
use log::{Batch, Log, Op, Past, Snapshot};
use std::path::Path;
use std::time::Duration;

/// The most counters a database can have.
pub const MAX_COUNTERS: usize = graph::COUNTERS;

/// The longest key, in bytes.
pub const MAX_KEY: usize = keys::MAX_KEY;

/// Settings fixed when a database is created.
#[derive(Clone, Debug)]
pub struct Options {
    /// Names of the counters every thing has. Islands report their totals.
    pub counters: Vec<String>,
    /// A thing with more links than this is a hub: its links are remembered but
    /// connect nothing, until it falls to half as many. This stops a public
    /// Wi-Fi address from joining strangers. `None` means no limit.
    pub hub_limit: Option<u32>,
    /// How many spare links a removal looks at before its full search. Does not
    /// affect answers and can change between runs.
    #[doc(hidden)]
    pub glance: usize,
}

impl Default for Options {
    fn default() -> Self {
        Options { counters: Vec::new(), hub_limit: None, glance: 512 }
    }
}

/// Why a call was refused. A refused call changes nothing.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// A link needs two different ends.
    SelfLink(String),
    /// A lifetime must be at least one millisecond.
    ZeroLifetime,
    /// A transaction has more changes than fit.
    TooLong,
    /// No counter has this name.
    NoSuchCounter(String),
    /// Totals of this size might not fit in 64 bits.
    TooLarge,
    /// There are as many things or links as one database can hold: about a
    /// billion things or half a billion links.
    Full,
    /// An answer takes looking at more links than the limit.
    TooFar,
    /// The key is longer than [`MAX_KEY`].
    KeyTooLong,
    /// The options do not fit the stored database or each other.
    Options(String),
    /// Reading or writing the database directory failed.
    Io(std::io::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::SelfLink(k) => write!(f, "cannot link {k:?} to itself"),
            Error::ZeroLifetime => write!(f, "a lifetime must be at least one millisecond"),
            Error::TooLong => write!(f, "too many changes for one transaction"),
            Error::NoSuchCounter(c) => write!(f, "no counter is named {c:?}"),
            Error::TooLarge => write!(f, "the total would be too large"),
            Error::TooFar => write!(f, "that takes looking at more links than the limit"),
            Error::Full => write!(f, "the database is full"),
            Error::KeyTooLong => write!(f, "a key can have at most {MAX_KEY} bytes"),
            Error::Options(why) => write!(f, "{why}"),
            Error::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

/// Stands for a thing while the database is open, and finds it faster than its
/// key. Once the thing has been forgotten, its handle finds nothing, even if a
/// thing with the same key comes back.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Handle {
    id: u32,
    freed: u32,
}

/// How a [`Condition`] compares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compare {
    /// `<=`
    AtMost,
    /// `>=`
    AtLeast,
    /// `=`
    Equal,
}

/// Something an island has to satisfy, such as `size <= 500`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Condition<'a> {
    /// `"size"`, or the name of a counter.
    pub what: &'a str,
    /// How it compares with `value`.
    pub compare: Compare,
    /// What to compare with.
    pub value: i64,
}

impl<'a> Condition<'a> {
    /// `what <= value`
    pub fn at_most(what: &'a str, value: i64) -> Self {
        Condition { what, compare: Compare::AtMost, value }
    }
    /// `what >= value`
    pub fn at_least(what: &'a str, value: i64) -> Self {
        Condition { what, compare: Compare::AtLeast, value }
    }
    /// `what = value`
    pub fn equal(what: &'a str, value: i64) -> Self {
        Condition { what, compare: Compare::Equal, value }
    }
}

/// The size and the totals of an island.
#[derive(Clone, Copy, Default)]
struct Measure(i64, graph::Counts);

impl Measure {
    /// Those of two islands joined. Lean: guard_is_exact.
    fn plus(self, other: Self) -> Self {
        // No total can overflow, see `Engine::can_add`.
        Measure(self.0 + other.0, std::array::from_fn(|i| self.1[i] + other.1[i]))
    }
}

/// What is known about an island without listing it.
#[derive(Clone, Debug, PartialEq)]
pub struct Island<'a> {
    /// Its identifier.
    pub id: IslandId,
    /// How many things are on it.
    pub size: usize,
    names: &'a [String],
    totals: graph::Counts,
}

impl Island<'_> {
    /// The sum of a counter over the island, or `None` for an unknown counter.
    pub fn total(&self, counter: &str) -> Option<i64> {
        Some(self.totals[self.names.iter().position(|n| n == counter)?])
    }

    /// Every counter's name and total.
    pub fn totals(&self) -> impl Iterator<Item = (&str, i64)> {
        self.names.iter().map(String::as_str).zip(self.totals)
    }
}

/// A database of things and the links between them.
pub struct Archipelago {
    engine: Engine,
    keys: Keys,
    counters: Vec<String>,
    hub_limit: Option<u32>,
    lineage: Vec<Branch>,
    /// How many merges and splits there have been.
    changes: u64,
    /// The time, if the clock is behind because links that are due are still
    /// being dropped. See [`expire_some`](Self::expire_some).
    ahead: u64,
    /// Links that came to hold islands together or no longer do. Kept only in a
    /// shard.
    news: Vec<shard::Item>,
    log: Option<Log>,
    /// The changes of a transaction that is not over.
    batch: Option<Batch>,
    discarded: u64,
}

/// Several calls that take effect together or not at all. See
/// [`Archipelago::transact`].
pub struct Transaction<'a> {
    pub(crate) db: &'a mut Archipelago,
    start: Option<Start>,
}

/// What a database was like before some changes.
struct Start {
    mark: engine::Mark,
    changes: u64,
    batch: usize,
    outermost: bool,
}

impl Archipelago {
    /// Creates an empty database that is not saved to disk.
    pub fn in_memory(options: Options) -> Result<Self, Error> {
        let mut names = options.counters.clone();
        names.sort();
        names.dedup();
        if names.len() != options.counters.len() || names.len() > MAX_COUNTERS {
            let why = format!("counters need different names, and at most {MAX_COUNTERS} fit");
            return Err(Error::Options(why));
        }
        if names.iter().any(|n| n == "size" || n == "id") {
            return Err(Error::Options("a counter cannot be named \"size\" or \"id\"".into()));
        }
        if options.hub_limit == Some(0) {
            return Err(Error::Options("a hub limit must be at least 1".into()));
        }
        Ok(Archipelago {
            engine: Engine::new(options.hub_limit, options.glance),
            keys: Keys::new(),
            counters: options.counters,
            hub_limit: options.hub_limit,
            lineage: Vec::new(),
            changes: 0,
            ahead: 0,
            news: Vec::new(),
            log: None,
            batch: None,
            discarded: 0,
        })
    }

    /// Opens the database in `dir`, creating it if needed.
    ///
    /// Changes are durable only after [`sync`](Self::sync). After a crash the
    /// database holds every synced change and perhaps some later ones, always a
    /// prefix of the calls that were made. The clock resumes where it stopped,
    /// so links do not expire because the database was down.
    pub fn open(dir: impl AsRef<Path>, options: Options) -> Result<Self, Error> {
        let mut db = Self::open_as_is(dir, Some(options))?;
        db.lead(false)?;
        Ok(db)
    }

    /// Opens a database that changes only as another server's does, until
    /// [`lead`](Self::lead). Its options are the stored ones.
    #[doc(hidden)]
    pub fn open_follower(dir: impl AsRef<Path>) -> Result<Self, Error> {
        Self::open_as_is(dir, None)
    }

    fn open_as_is(dir: impl AsRef<Path>, options: Option<Options>) -> Result<Self, Error> {
        let mut db = Self::in_memory(options.clone().unwrap_or_default())?;
        let (log, found) = Log::open(dir.as_ref(), |out| db.encode(out, 0))?;
        if let Some(found) = found {
            let snapshot = found.snapshot;
            let stored = (snapshot.hub_limit, &snapshot.counters);
            if options.as_ref().is_some_and(|o| stored != (o.hub_limit, &o.counters)) {
                return Err(Error::Options(format!(
                    "this database was created with counters {:?} and hub limit {:?}",
                    snapshot.counters, snapshot.hub_limit
                )));
            }
            db = Self::from_snapshot(snapshot, options.unwrap_or_default().glance);
            db.discarded = found.discarded;
            db.replay(&found.log);
        }
        db.log = Some(log);
        Ok(db)
    }

    fn from_snapshot(s: Snapshot, glance: usize) -> Self {
        Archipelago {
            engine: Engine::from_image(&s.image, s.keys.len(), s.hub_limit, glance),
            keys: s.keys,
            counters: s.counters,
            hub_limit: s.hub_limit,
            lineage: s.past.lineage,
            changes: s.past.changes,
            ahead: 0,
            news: Vec::new(),
            log: None,
            batch: None,
            discarded: 0,
        }
    }

    /// Applies whole frames of a log. Lean: catch_up.
    fn replay(&mut self, frames: &[u8]) -> Vec<Change> {
        let mut out = Vec::new();
        log::each_op(frames, |op| match op {
            Some(op) => self.apply(op, &mut out),
            None => self.settle(),
        });
        self.changes += out.len() as u64;
        out
    }

    /// Marks that from here on, changes come from this server. Durable when it
    /// returns. With `promoted`, replaces the leader it used to follow.
    pub(crate) fn lead(&mut self, promoted: bool) -> Result<(), Error> {
        if let Some(log) = &self.log {
            let term = self.lineage.last().map_or(1, |b| b.term + promoted as u64);
            self.run(&[Op::Lead(Branch::new(term, log.end()))]);
        }
        self.sync()
    }

    /// How far this copy has come. `None` if it is only in memory.
    pub(crate) fn place(&self) -> Option<Place> {
        Some(Place::of(&self.lineage, self.log.as_ref()?.end()))
    }

    /// From now on, collects changes of the spanning forest.
    pub(crate) fn watch_forest(&mut self) {
        self.engine.graph_mut().news = Some(Vec::new());
    }

    pub(crate) fn take_news(&mut self) -> Vec<shard::Item> {
        std::mem::take(&mut self.news)
    }

    /// The links that hold the islands together.
    pub(crate) fn forest(&self) -> Vec<(String, String)> {
        let name = |v| self.keys.name(v).to_owned();
        self.engine.graph().forest().map(|[u, v]| (name(u), name(v))).collect()
    }

    /// The numbers of two linked things, in order.
    pub(crate) fn ends(&self, a: &str, b: &str) -> Option<[u32; 2]> {
        let (u, v) = self.pair(a, b)?;
        self.engine.deadline(u, v).map(|_| [u.min(v), u.max(v)])
    }

    pub(crate) fn all_ends(&self) -> impl Iterator<Item = [u32; 2]> + '_ {
        self.engine.all_links().map(|l| l.0)
    }

    /// Drops links given by the numbers of their ends, as one change.
    pub(crate) fn drop_all(&mut self, links: &[[u32; 2]]) -> Vec<Change> {
        let mut changes = Vec::new();
        for part in links.chunks(log::MAX_DROP) {
            let ends: Vec<u8> = part.iter().flatten().flat_map(|v| v.to_le_bytes()).collect();
            changes.extend(self.run(&[Op::Drop(&ends)]));
        }
        changes
    }

    pub(crate) fn hub_limit(&self) -> Option<u32> {
        self.hub_limit
    }

    pub(crate) fn has_counters(&self) -> bool {
        !self.counters.is_empty()
    }

    /// How often a server has started to lead, up to here.
    pub(crate) fn branches(&self) -> usize {
        self.lineage.len()
    }

    pub(crate) fn log(&self) -> Option<&Log> {
        self.log.as_ref()
    }

    /// The position after the last change.
    pub(crate) fn position(&self) -> u64 {
        self.log.as_ref().map_or(0, Log::end)
    }

    /// What a follower at `theirs` needs from this server.
    pub(crate) fn offer(&self, theirs: Place) -> Result<(Offer, &Log), &'static str> {
        let log = self.log.as_ref().ok_or("this server has no --dir")?;
        Ok((lineage::offer(&self.lineage, log.base(), log.end(), theirs)?, log))
    }

    /// Takes over changes made by the leader. `frames` must be whole.
    pub(crate) fn follow(&mut self, frames: &[u8]) -> Vec<Change> {
        if let Some(log) = &self.log {
            log.append_frames(frames);
        }
        self.replay(frames)
    }

    /// Reads the snapshot that has arrived. This takes a while, so it does not
    /// change the database yet. See [`install`](Self::install).
    pub(crate) fn read_copy(path: &Path) -> Result<(Self, u64), Error> {
        let snapshot = Snapshot::read(path)?;
        let position = snapshot.past.position;
        Ok((Self::from_snapshot(snapshot, Options::default().glance), position))
    }

    /// Replaces everything with a copy that has been read. With `keep`, the old
    /// files stay in the directory under other names.
    pub(crate) fn install(&mut self, copy: (Self, u64), keep: bool) -> Result<(), Error> {
        let (copy, position) = copy;
        let mut log = self.log.take();
        if let Some(log) = &mut log {
            log.install(position, keep)?;
        }
        let watched = self.engine.graph().news.is_some();
        *self = Archipelago { log, ..copy };
        if watched {
            self.watch_forest();
        }
        Ok(())
    }

    fn apply(&mut self, op: Op, out: &mut Vec<Change>) {
        match op {
            Op::Key(key) => {
                let v = self.keys.push(key);
                self.engine.add_vertex(v);
            }
            Op::Link(u, v, deadline) => self.engine.link(u, v, deadline, out),
            Op::Unlink(u, v) => {
                self.engine.unlink(u, v, out);
            }
            Op::Add(v, counter, delta) => self.engine.add(v, counter as usize, delta),
            Op::Advance(now) => self.engine.advance(now, out),
            Op::Lead(branch) => self.lineage.push(branch),
            Op::Drop(ends) => {
                let end = |b: &[u8]| u32::from_le_bytes(b.try_into().expect("four bytes"));
                let pairs = ends.as_chunks::<8>().0.iter().map(|b| [end(&b[..4]), end(&b[4..])]);
                self.engine.drop_all(pairs, out);
            }
        }
        // While the keys are still there.
        if let Some(news) = &mut self.engine.graph_mut().news {
            for (added, [u, v]) in std::mem::take(news) {
                let name = |v| self.keys.name(v).to_owned();
                self.news.push((added, name(u), name(v)));
            }
        }
    }

    /// Ends a call. Whatever it left without links and counts is forgotten.
    fn settle(&mut self) {
        self.engine.settle();
        self.drop_keys();
    }

    fn drop_keys(&mut self) {
        while let Some(v) = self.engine.take_forgotten() {
            self.keys.remove(v);
        }
    }

    /// Logs and applies one call's operations, or a part of a transaction's.
    fn run(&mut self, ops: &[Op]) -> Vec<Change> {
        if let Some(batch) = &mut self.batch {
            batch.put(ops);
        } else if let Some(log) = &self.log {
            log.append(ops);
        }
        let mut out = Vec::new();
        ops.iter().for_each(|op| self.apply(*op, &mut out));
        self.changes += out.len() as u64;
        if self.batch.is_none() {
            self.settle();
        }
        out
    }

    /// From here on, changes are only tried out. What follows must not move the
    /// clock. Starts can be nested.
    fn begin(&mut self) -> Start {
        let mark = self.engine.begin();
        let outermost = self.batch.is_none();
        let batch = self.batch.get_or_insert_default().len();
        Start { mark, changes: self.changes, batch, outermost }
    }

    /// Keeps all changes since `start`, as one call.
    fn keep(&mut self, start: Start) {
        self.engine.keep(start.mark);
        if !start.outermost {
            return; // It is part of a larger one.
        }
        let batch = self.batch.take().expect("there was a start");
        if let Some(log) = self.log.as_ref().filter(|_| batch.len() > 0) {
            log.append_batch(&batch);
        }
        self.settle();
    }

    /// Takes back all changes since `start`.
    fn undo(&mut self, start: Start) {
        self.engine.undo(start.mark);
        self.changes = start.changes;
        self.drop_keys();
        match &mut self.batch {
            Some(batch) if !start.outermost => batch.truncate(start.batch),
            batch => *batch = None,
        }
    }

    /// Runs `f`, whose changes all take effect if it returns `Ok`, and none if it
    /// returns `Err`. After a crash, too, there are either all or none.
    ///
    /// Within a transaction, a thing without links and counts lasts until the
    /// end. The clock stands still.
    ///
    /// ```
    /// # use archipelago::{Archipelago, Condition, Options};
    /// # let mut db = Archipelago::in_memory(Options::default())?;
    /// db.link("app", "rack:1")?;
    /// // Move the app, but only if the island ends up with at most 500 things.
    /// let moved = db.transact(|tx| {
    ///     tx.unlink("app", "rack:1");
    ///     tx.link("app", "rack:2")?;
    ///     Ok::<_, archipelago::Error>(tx.check("app", &[Condition::at_most("size", 500)])?)
    /// })?;
    /// assert!(moved && db.linked("app", "rack:2"));
    /// # Ok::<(), archipelago::Error>(())
    /// ```
    pub fn transact<T, E: From<Error>>(
        &mut self,
        f: impl FnOnce(&mut Transaction) -> Result<T, E>,
    ) -> Result<T, E> {
        let start = Some(self.begin());
        let mut tx = Transaction { db: self, start };
        let done = f(&mut tx)?;
        if tx.db.batch.as_ref().is_some_and(|b| b.len() > log::MAX_BATCH) {
            return Err(Error::TooLong.into());
        }
        if let Some(start) = tx.start.take() {
            tx.db.keep(start);
        }
        Ok(done)
    }

    /// Runs `f` and takes back all its changes, to find out what would happen.
    ///
    /// ```
    /// # use archipelago::{Archipelago, Options};
    /// # let mut db = Archipelago::in_memory(Options::default())?;
    /// db.link("home", "line:1")?;
    /// db.link("line:1", "plant")?;
    /// // Would the home still have power without line 1?
    /// let powered = db.dry_run(|tx| {
    ///     tx.unlink("line:1", "plant");
    ///     tx.connected("home", "plant")
    /// });
    /// assert!(!powered && db.connected("home", "plant"));
    /// # Ok::<(), archipelago::Error>(())
    /// ```
    pub fn dry_run<T>(&mut self, f: impl FnOnce(&mut Transaction) -> T) -> T {
        let start = Some(self.begin());
        f(&mut Transaction { db: self, start })
    }

    /// The number for each key, which a new one is about to get.
    fn number<const N: usize>(&self, keys: [&str; N]) -> Result<[u32; N], Error> {
        let mut next = self.keys.next_ids().into_iter();
        let mut ids = [0; N];
        for (id, key) in ids.iter_mut().zip(keys) {
            *id = match self.keys.get(key) {
                Some(id) => id,
                None if key.len() > MAX_KEY => return Err(Error::KeyTooLong),
                None => next.next().filter(|&id| id < tour::MAX_ID).ok_or(Error::Full)?,
            };
        }
        Ok(ids)
    }

    fn link_until(&mut self, a: &str, b: &str, deadline: u64) -> Result<Vec<Change>, Error> {
        if a == b {
            return Err(Error::SelfLink(a.to_owned()));
        }
        let ids = self.number([a, b])?;
        // A transaction has to know about it.
        if self.batch.is_none() && self.renew_until(ids, deadline) {
            return Ok(Vec::new());
        }
        if self.engine.link_count() >= tour::MAX_ID as usize / 2 {
            return Err(Error::Full);
        }
        let link = Op::Link(ids[0], ids[1], deadline);
        Ok(match (self.keys.get(a).is_some(), self.keys.get(b).is_some()) {
            (true, true) => self.run(&[link]),
            (true, false) => self.run(&[Op::Key(b), link]),
            (false, true) => self.run(&[Op::Key(a), link]),
            (false, false) => self.run(&[Op::Key(a), Op::Key(b), link]),
        })
    }

    /// Extends a link if it exists, and returns whether it does.
    fn renew_until(&self, [u, v]: [u32; 2], deadline: u64) -> bool {
        let renewed = self.engine.renew(u, v, deadline);
        if let (Some(true), Some(log)) = (renewed, &self.log) {
            log.append(&[Op::Link(u, v, deadline)]);
        }
        renewed.is_some()
    }

    fn deadline(&self, lifetime: Duration) -> Result<u64, Error> {
        match u64::try_from(lifetime.as_millis()).unwrap_or(FOREVER) {
            0 => Err(Error::ZeroLifetime),
            ms => {
                Ok(Some(self.time().saturating_add(ms)).filter(|&t| t <= LAST).unwrap_or(FOREVER))
            }
        }
    }

    /// Links `a` and `b` until [`unlink`](Self::unlink), adding either if new.
    pub fn link(&mut self, a: &str, b: &str) -> Result<Vec<Change>, Error> {
        self.link_until(a, b, FOREVER)
    }

    /// Links `a` and `b` for `lifetime` from now. If they are linked already,
    /// this renews the link. Renewing never shortens a link's life, and costs
    /// O(1) because it cannot change any island.
    pub fn link_for(&mut self, a: &str, b: &str, lifetime: Duration) -> Result<Vec<Change>, Error> {
        let deadline = self.deadline(lifetime)?;
        self.link_until(a, b, deadline)
    }

    /// Links `a` and `b`, or renews the link, only if the island that results
    /// satisfies all conditions. If a hub keeps them apart, both islands have to.
    /// Returns `None` if nothing has changed because one does not. Without a
    /// lifetime, the link does not expire.
    pub fn link_if(
        &mut self,
        a: &str,
        b: &str,
        lifetime: Option<Duration>,
        conditions: &[Condition],
    ) -> Result<Option<Vec<Change>>, Error> {
        let deadline = lifetime.map_or(Ok(FOREVER), |life| self.deadline(life))?;
        if a == b {
            return Err(Error::SelfLink(a.to_owned()));
        }
        let ends = [self.keys.get(a), self.keys.get(b)];
        let linked = matches!(ends, [Some(u), Some(v)] if self.engine.deadline(u, v).is_some());
        if !linked && self.engine.meets_hub(ends) {
            // Many links may come or go, so try.
            let start = self.begin();
            let result = self.link_until(a, b, deadline).and_then(|changes| {
                let good = self.check(a, conditions)? && self.check(b, conditions)?;
                Ok(good.then_some(changes))
            });
            if let Ok(Some(_)) = result {
                self.keep(start);
            } else {
                self.undo(start);
            }
            return result;
        }
        let good = if linked {
            self.check(a, conditions)? && self.check(b, conditions)?
        } else {
            let island =
                |end: Option<u32>| end.map_or(Measure(1, [0; MAX_COUNTERS]), |v| self.measure(v));
            let [u, v] = ends;
            let same = matches!(ends, [Some(u), Some(v)] if self.same_island(u, v));
            let whole = if same { island(u) } else { island(u).plus(island(v)) };
            self.satisfies(whole, conditions)?
        };
        if !good {
            return Ok(None);
        }
        self.link_until(a, b, deadline).map(Some)
    }

    fn same_island(&self, u: u32, v: u32) -> bool {
        u == v || self.engine.graph().root(u) == self.engine.graph().root(v)
    }

    fn measure(&self, v: u32) -> Measure {
        let graph = self.engine.graph();
        let root = graph.root(v);
        Measure(graph.size(root) as i64, graph.totals(root))
    }

    fn satisfies(&self, island: Measure, conditions: &[Condition]) -> Result<bool, Error> {
        let mut good = true;
        for c in conditions {
            let is = match c.what {
                "size" => island.0,
                counter => island.1[self.counter(counter)?],
            };
            good &= match c.compare {
                Compare::AtMost => is <= c.value,
                Compare::AtLeast => is >= c.value,
                Compare::Equal => is == c.value,
            };
        }
        Ok(good)
    }

    /// Whether the island of `key` satisfies all conditions. An unknown key counts
    /// as an island of size 0.
    pub fn check(&self, key: &str, conditions: &[Condition]) -> Result<bool, Error> {
        let island = self.keys.get(key).map_or(Measure::default(), |v| self.measure(v));
        self.satisfies(island, conditions)
    }

    /// Renews the link between `a` and `b` if there is one and its islands satisfy
    /// all conditions. Returns whether it did.
    pub(crate) fn renew_if(
        &self,
        a: &str,
        b: &str,
        lifetime: Duration,
        conditions: &[Condition],
    ) -> Result<bool, Error> {
        let good = self.linked(a, b) && self.check(a, conditions)? && self.check(b, conditions)?;
        Ok(good && self.renew(a, b, lifetime)?)
    }

    /// Renews the link between `a` and `b` if there is one, and returns whether
    /// there is. Needs no exclusive access, so many threads can renew at once.
    pub fn renew(&self, a: &str, b: &str, lifetime: Duration) -> Result<bool, Error> {
        let deadline = self.deadline(lifetime)?;
        Ok(self.pair(a, b).is_some_and(|(u, v)| self.renew_until([u, v], deadline)))
    }

    /// Removes the link between `a` and `b`, if there is one.
    pub fn unlink(&mut self, a: &str, b: &str) -> Vec<Change> {
        match self.pair(a, b) {
            Some((u, v)) if self.engine.deadline(u, v).is_some() => self.run(&[Op::Unlink(u, v)]),
            _ => Vec::new(),
        }
    }

    /// Moves time forward to `now`, counted from the database's creation, and
    /// drops the links that have expired. Moving backward does nothing.
    pub fn advance(&mut self, now: Duration) -> Vec<Change> {
        let now = u64::try_from(now.as_millis()).unwrap_or(LAST).min(LAST);
        if now <= self.engine.clock() {
            return Vec::new();
        }
        self.run(&[Op::Advance(now)])
    }

    /// Moves time forward to `now` like [`advance`](Self::advance), but drops at
    /// most `limit` links. Returns whether there is more to do. Until then, the
    /// links that are left can still be renewed.
    pub(crate) fn expire_some(&mut self, now: Duration, limit: usize) -> (Vec<Change>, bool) {
        let ms = u64::try_from(now.as_millis()).unwrap_or(LAST).min(LAST);
        self.ahead = ms.max(self.ahead);
        let Some(due) = self.engine.overdue(ms, limit.min(log::MAX_DROP)) else {
            return (self.advance(now), false);
        };
        (self.drop_all(&due), true)
    }

    fn time(&self) -> u64 {
        self.engine.clock().max(self.ahead)
    }

    /// The current time, counted from the database's creation.
    pub fn now(&self) -> Duration {
        Duration::from_millis(self.time())
    }

    fn counter(&self, name: &str) -> Result<usize, Error> {
        let found = self.counters.iter().position(|c| c == name);
        found.ok_or_else(|| Error::NoSuchCounter(name.to_owned()))
    }

    /// Adds `delta` to a counter of `key`, adding `key` if it is new. A key with
    /// neither links nor counts is forgotten.
    pub fn add(&mut self, key: &str, counter: &str, delta: i64) -> Result<(), Error> {
        let c = self.counter(counter)?;
        let [v] = self.number([key])?;
        if !self.engine.can_add(v, c, delta) {
            return Err(Error::TooLarge);
        }
        let add = Op::Add(v, c as u8, delta);
        if self.keys.get(key).is_some() {
            self.run(&[add]);
        } else if delta == 0 {
            // It would be forgotten at once.
        } else {
            self.run(&[Op::Key(key), add]);
        }
        Ok(())
    }

    /// Adds `delta` like [`add`](Self::add), but only if the island then satisfies
    /// all conditions. Returns whether it did. One limit can thus cover a whole
    /// island, however many accounts it hides behind.
    pub fn add_if(
        &mut self,
        key: &str,
        counter: &str,
        delta: i64,
        conditions: &[Condition],
    ) -> Result<bool, Error> {
        let c = self.counter(counter)?;
        let mut island =
            self.keys.get(key).map_or(Measure(1, [0; MAX_COUNTERS]), |v| self.measure(v));
        // Too large for 64 bits is an error, as it is without conditions.
        island.1[c] = island.1[c].checked_add(delta).ok_or(Error::TooLarge)?;
        if !self.satisfies(island, conditions)? {
            return Ok(false);
        }
        self.add(key, counter, delta).map(|()| true)
    }

    /// Sets a counter of `key`. Unlike [`add`](Self::add), doing it twice is the
    /// same as doing it once.
    pub fn set(&mut self, key: &str, counter: &str, value: i64) -> Result<(), Error> {
        let delta = self.delta_to(key, counter, value)?;
        self.add(key, counter, delta)
    }

    /// What to add to a counter of `key` to make it `value`.
    pub(crate) fn delta_to(&self, key: &str, counter: &str, value: i64) -> Result<i64, Error> {
        let c = self.counter(counter)?;
        let old = self.keys.get(key).map_or(0, |v| self.engine.graph().counts(v)[c]);
        value.checked_sub(old).ok_or(Error::TooLarge)
    }

    /// The value of a counter of `key` alone, or `None` if either is unknown.
    pub fn count(&self, key: &str, counter: &str) -> Option<i64> {
        let c = self.counter(counter).ok()?;
        Some(self.engine.graph().counts(self.keys.get(key)?)[c])
    }

    fn pair(&self, a: &str, b: &str) -> Option<(u32, u32)> {
        Some((self.keys.get(a)?, self.keys.get(b)?))
    }

    /// Whether `a` and `b` are on the same island. False if either is unknown.
    pub fn connected(&self, a: &str, b: &str) -> bool {
        self.pair(a, b).is_some_and(|(u, v)| self.same_island(u, v))
    }

    /// Whether `a` and `b` are linked directly.
    pub fn linked(&self, a: &str, b: &str) -> bool {
        self.pair(a, b).is_some_and(|(u, v)| self.engine.deadline(u, v).is_some())
    }

    /// How long the link between `a` and `b` has left. [`Duration::MAX`] means
    /// it does not expire, and `None` that there is no such link.
    pub fn time_left(&self, a: &str, b: &str) -> Option<Duration> {
        let (u, v) = self.pair(a, b)?;
        Some(self.left(self.engine.deadline(u, v)?))
    }

    /// Everything that `key` is linked to directly, in no particular order, and
    /// how long each link has left. [`Duration::MAX`] means it does not expire.
    pub fn links<'a>(&'a self, key: &str) -> impl Iterator<Item = (&'a str, Duration)> + 'a {
        let v = self.keys.get(key);
        let links = v.into_iter().flat_map(|v| self.engine.neighbors(v));
        links.map(|(w, until)| (self.keys.name(w), self.left(until)))
    }

    fn left(&self, deadline: u64) -> Duration {
        match deadline {
            FOREVER => Duration::MAX,
            _ => Duration::from_millis(deadline.saturating_sub(self.time())),
        }
    }

    /// Why `a` and `b` are on the same island: a shortest chain of links from one
    /// to the other, both included. Empty if they are not connected. Fails if it
    /// takes looking at more than `limit` links to find.
    pub fn path(&self, a: &str, b: &str, limit: usize) -> Result<Vec<&str>, Error> {
        let Some((u, v)) = self.pair(a, b) else { return Ok(Vec::new()) };
        match self.engine.path(u, v, limit) {
            engine::Path::Found(path) => Ok(path.into_iter().map(|v| self.keys.name(v)).collect()),
            engine::Path::Unconnected => Ok(Vec::new()),
            engine::Path::GaveUp => Err(Error::TooFar),
        }
    }

    /// Everything within `steps` links of `key`, nearest first, with the number of
    /// steps. Links of a hub do not count. Fails if it takes looking at more than
    /// `limit` links.
    pub fn near(&self, key: &str, steps: u32, limit: usize) -> Result<Vec<(&str, u32)>, Error> {
        let Some(v) = self.keys.get(key) else { return Ok(Vec::new()) };
        let near = self.engine.near(v, steps, limit).ok_or(Error::TooFar)?;
        Ok(near.into_iter().map(|(w, steps)| (self.keys.name(w), steps)).collect())
    }

    /// Whether `key` has too many links to connect anything.
    pub fn is_hub(&self, key: &str) -> bool {
        self.keys.get(key).is_some_and(|v| self.engine.is_hub(v))
    }

    /// The island of `key`, with its size and totals. O(log n) however large.
    pub fn island(&self, key: &str) -> Option<Island<'_>> {
        Some(self.island_at(self.keys.get(key)?))
    }

    fn island_at(&self, v: u32) -> Island<'_> {
        let graph = self.engine.graph();
        let root = graph.root(v);
        Island {
            id: graph.name(root),
            size: graph.size(root),
            names: &self.counters,
            totals: graph.totals(root),
        }
    }

    /// A handle for `key`, if it is known. See [`Handle`].
    pub fn handle(&self, key: &str) -> Option<Handle> {
        let id = self.keys.get(key)?;
        Some(Handle { id, freed: self.keys.times_freed(id) })
    }

    /// The number behind a handle that is still good. Lean: handle_is_current.
    fn number_of(&self, h: Handle) -> Option<u32> {
        let good = (h.id as usize) < self.keys.capacity()
            && self.keys.times_freed(h.id) == h.freed
            && self.keys.holds(h.id);
        good.then_some(h.id)
    }

    /// Like [`island`](Self::island), without looking up a key.
    pub fn island_of(&self, thing: Handle) -> Option<Island<'_>> {
        Some(self.island_at(self.number_of(thing)?))
    }

    /// Like [`renew`](Self::renew), without looking up keys.
    pub fn renew_by(&self, a: Handle, b: Handle, lifetime: Duration) -> Result<bool, Error> {
        let deadline = self.deadline(lifetime)?;
        let ends = self.number_of(a).zip(self.number_of(b));
        Ok(ends.is_some_and(|(u, v)| self.renew_until([u, v], deadline)))
    }

    /// Everything on the island of `key`, in no particular order. Empty if
    /// `key` is unknown.
    pub fn members<'a>(&'a self, key: &str) -> impl Iterator<Item = &'a str> + 'a {
        let v = self.keys.get(key);
        let ids = v.into_iter().flat_map(|v| self.engine.graph().members(v));
        ids.map(|m| self.keys.name(m))
    }

    /// Number of known things.
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    /// Whether nothing has been added yet.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Number of live links.
    pub fn link_count(&self) -> usize {
        self.engine.link_count()
    }

    /// Number of islands.
    pub fn island_count(&self) -> usize {
        self.engine.graph().island_count()
    }

    /// How many merges and splits there have been since the database was created.
    pub fn change_count(&self) -> u64 {
        self.changes
    }

    /// Makes every change so far durable.
    pub fn sync(&mut self) -> Result<(), Error> {
        Ok(self.take_unsaved().map_or(Ok(()), |u| u.save(true))?)
    }

    /// Takes the changes that still have to be written, so that a server can
    /// write them without holding the database. Save batches in the order they
    /// were taken, and treat a failure as fatal: the log then has a gap.
    /// `None` for an in-memory database.
    pub fn take_unsaved(&self) -> Option<Unsaved> {
        self.log.as_ref().map(Log::take)
    }

    /// Writes the payload of a snapshot taken at `position`.
    fn encode(&self, out: &mut log::Sink, position: u64) -> std::io::Result<()> {
        let past = Past { position, lineage: self.lineage.clone(), changes: self.changes };
        log::encode(out, self.hub_limit, &self.counters, &self.keys, &self.engine, &past)
    }

    /// Replaces the log with a snapshot, which makes the next open faster. All
    /// changes are durable when it returns.
    pub fn compact(&mut self) -> Result<(), Error> {
        if let Some(mut log) = self.log.take() {
            let end = log.end();
            let done = log.compact(|out| self.encode(out, end));
            self.log = Some(log);
            done?;
        }
        Ok(())
    }

    /// Goes on in a new log. See [`Log::rotate`].
    pub(crate) fn rotate(&mut self, next: std::fs::File) -> Option<(Unsaved, log::Job)> {
        Some(self.log.as_mut()?.rotate(next))
    }

    /// Makes the snapshot for a job out of files alone. The database can be in
    /// use meanwhile. Lean: catch_up.
    pub(crate) fn make_snapshot(job: &log::Job) -> Result<(), Error> {
        let mut db = Self::from_snapshot(job.snapshot()?, Options::default().glance);
        for log in job.logs() {
            db.replay(&log?);
        }
        Ok(job.write(|out| db.encode(out, job.end))?)
    }

    /// Switches to the snapshot from a job. See [`Log::finish`].
    pub(crate) fn finish(&mut self, job: &log::Job) {
        if let Some(log) = &mut self.log {
            log.finish(job);
        }
    }

    /// Bytes of an incomplete last write that opening set aside.
    pub fn discarded_bytes(&self) -> u64 {
        self.discarded
    }

    /// Checks every internal invariant and panics if one is broken. For tests:
    /// it reads the whole database.
    #[doc(hidden)]
    pub fn check_all(&self) {
        self.engine.check();
    }
}

impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        if let Some(start) = self.start.take() {
            self.db.undo(start);
        }
    }
}

/// The calls that a transaction can make. Each is like that of [`Archipelago`],
/// and sees what the ones before it have done.
impl Transaction<'_> {
    /// See [`Archipelago::link`].
    pub fn link(&mut self, a: &str, b: &str) -> Result<Vec<Change>, Error> {
        self.db.link(a, b)
    }
    /// See [`Archipelago::link_for`].
    pub fn link_for(&mut self, a: &str, b: &str, life: Duration) -> Result<Vec<Change>, Error> {
        self.db.link_for(a, b, life)
    }
    /// See [`Archipelago::link_if`].
    pub fn link_if(
        &mut self,
        a: &str,
        b: &str,
        lifetime: Option<Duration>,
        conditions: &[Condition],
    ) -> Result<Option<Vec<Change>>, Error> {
        self.db.link_if(a, b, lifetime, conditions)
    }
    /// See [`Archipelago::unlink`].
    pub fn unlink(&mut self, a: &str, b: &str) -> Vec<Change> {
        self.db.unlink(a, b)
    }
    /// See [`Archipelago::add`].
    pub fn add(&mut self, key: &str, counter: &str, delta: i64) -> Result<(), Error> {
        self.db.add(key, counter, delta)
    }
    /// See [`Archipelago::add_if`].
    pub fn add_if(
        &mut self,
        key: &str,
        counter: &str,
        delta: i64,
        conditions: &[Condition],
    ) -> Result<bool, Error> {
        self.db.add_if(key, counter, delta, conditions)
    }
    /// See [`Archipelago::set`].
    pub fn set(&mut self, key: &str, counter: &str, value: i64) -> Result<(), Error> {
        self.db.set(key, counter, value)
    }
    /// See [`Archipelago::check`].
    pub fn check(&self, key: &str, conditions: &[Condition]) -> Result<bool, Error> {
        self.db.check(key, conditions)
    }
    /// See [`Archipelago::island`].
    pub fn island(&self, key: &str) -> Option<Island<'_>> {
        self.db.island(key)
    }
    /// See [`Archipelago::connected`].
    pub fn connected(&self, a: &str, b: &str) -> bool {
        self.db.connected(a, b)
    }
    /// See [`Archipelago::linked`].
    pub fn linked(&self, a: &str, b: &str) -> bool {
        self.db.linked(a, b)
    }
    /// See [`Archipelago::count`].
    pub fn count(&self, key: &str, counter: &str) -> Option<i64> {
        self.db.count(key, counter)
    }
    /// See [`Archipelago::links`].
    pub fn links<'a>(&'a self, key: &str) -> impl Iterator<Item = (&'a str, Duration)> + 'a {
        self.db.links(key)
    }
    /// See [`Archipelago::members`].
    pub fn members<'a>(&'a self, key: &str) -> impl Iterator<Item = &'a str> + 'a {
        self.db.members(key)
    }
    /// See [`Archipelago::near`].
    pub fn near(&self, key: &str, steps: u32, limit: usize) -> Result<Vec<(&str, u32)>, Error> {
        self.db.near(key, steps, limit)
    }
    /// See [`Archipelago::path`].
    pub fn path(&self, a: &str, b: &str, limit: usize) -> Result<Vec<&str>, Error> {
        self.db.path(a, b, limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("archipelago-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn copy(from: &Path, tag: &str) -> PathBuf {
        let to = dir(tag);
        std::fs::create_dir(&to).unwrap();
        for f in std::fs::read_dir(from).unwrap() {
            let f = f.unwrap();
            std::fs::copy(f.path(), to.join(f.file_name())).unwrap();
        }
        to
    }

    /// Changes that depend on everything before them.
    fn work(db: &mut Archipelago, from: u64) {
        for i in from..from + 200 {
            let key = |x: u64| format!("k{}", x * 7919 % 50);
            let _ = db.link_for(&key(i), &key(i * i + 1), Duration::from_millis(1 + i % 40));
            db.advance(Duration::from_millis(i));
        }
    }

    /// Everything a snapshot holds, apart from which server leads.
    fn all(db: &Archipelago) -> String {
        let ids = (0..db.keys.capacity() as u32).filter(|&v| db.keys.holds(v));
        let things: Vec<_> =
            ids.map(|v| (v, db.keys.name(v), db.engine.graph().counts(v))).collect();
        let mut links: Vec<_> = db.engine.all_links().collect();
        links.sort_unstable();
        let names: Vec<_> = db.engine.graph().names().collect();
        let rest = (db.now(), db.changes, db.engine.graph().next_name());
        format!("{things:?} {links:?} {names:?} {rest:?}")
    }

    fn opened(dir: &Path) -> String {
        all(&Archipelago::open(dir, Options::default()).unwrap())
    }

    /// A crash at any point of a compaction leaves files that open to the same
    /// database, and so does a second compaction on top of a failed one.
    #[test]
    fn a_compaction_can_stop_anywhere() {
        let home = dir("stages");
        let mut db = Archipelago::open(&home, Options::default()).unwrap();
        work(&mut db, 1);
        db.sync().unwrap();
        let before = all(&db);
        let (at, n) = db.log().unwrap().next_log();
        let next = log::empty_log(&at, n).unwrap();
        assert_eq!(opened(&copy(&home, "a")), before);

        work(&mut db, 201);
        let (unsaved, job) = db.rotate(next).unwrap();
        // The old log is only partly written, and the new one is empty.
        assert_eq!(opened(&copy(&home, "b")), before);
        unsaved.save(true).unwrap();
        assert_eq!(opened(&copy(&home, "c")), all(&db));
        work(&mut db, 401);
        db.sync().unwrap();
        assert_eq!(opened(&copy(&home, "d")), all(&db));
        // A follower is sent on from the right one of the two logs.
        let (log, end) = (db.log().unwrap(), db.log().unwrap().end());
        let start = |at| log.read_from(at).unwrap().map(|f| f.1);
        assert_eq!(start(0), Some(0));
        assert_eq!(start(job.end - 1), Some(0));
        assert_eq!((start(job.end), start(end)), (Some(job.end), Some(job.end)));

        // This one is given up, and the next one covers both logs.
        drop(job);
        let (at, n) = db.log().unwrap().next_log();
        let next = log::empty_log(&at, n).unwrap();
        let (unsaved, job) = db.rotate(next).unwrap();
        unsaved.save(true).unwrap();
        work(&mut db, 601);
        db.sync().unwrap();
        Archipelago::make_snapshot(&job).unwrap();
        assert_eq!(opened(&copy(&home, "e")), all(&db));
        assert!(db.log().unwrap().is_current(&job));
        job.put_in_place().unwrap();
        assert_eq!(opened(&copy(&home, "g")), all(&db));
        db.finish(&job);
        assert_eq!(opened(&copy(&home, "f")), all(&db));
        assert!(!db.log().unwrap().is_current(&job));
        let (base, end) = (db.log().unwrap().base(), db.log().unwrap().end());
        assert!(job.end == base && base < end);
        job.clear();
        let mut files: Vec<_> =
            std::fs::read_dir(&home).unwrap().map(|f| f.unwrap().file_name()).collect();
        files.sort();
        assert_eq!(files, ["lock", "log-2", "snapshot-2"]);

        // All files are replaced while a job runs, so its snapshot is of no use.
        let (at, n) = db.log().unwrap().next_log();
        let (unsaved, job) = db.rotate(log::empty_log(&at, n).unwrap()).unwrap();
        unsaved.save(true).unwrap();
        work(&mut db, 801);
        db.compact().unwrap();
        assert!(!db.log().unwrap().is_current(&job));
        let last = all(&db);
        drop(db);
        assert_eq!(opened(&home), last);
        for tag in ["a", "b", "c", "d", "e", "f", "g"] {
            let _ = std::fs::remove_dir_all(dir(tag));
        }
        std::fs::remove_dir_all(home).unwrap();
    }

    /// Dropping links a slice at a time, with other calls in between, ends the
    /// same as doing it at once, and a copy of the log agrees at every step.
    #[test]
    fn slices_end_the_same() {
        let mut sizes = 0;
        for seed in 1..60u64 {
            let mut x = seed;
            let mut random = move |n: u64| {
                x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963);
                (x >> 33) % n
            };
            let home = dir(&format!("slices-{seed}"));
            let mut db = Archipelago::open(&home, Options::default()).unwrap();
            let mut once = Archipelago::in_memory(Options::default()).unwrap();
            let ms = Duration::from_millis;
            let mut now = 0;
            for _ in 0..8 {
                for _ in 0..300 {
                    let (a, step, life) = (random(200), 1 + random(9), 1 + random(6) * 20);
                    let (a, b) = (format!("k{a}"), format!("k{}", (a + step) % 200));
                    let left = db.link_for(&a, &b, ms(life)).unwrap();
                    assert_eq!(left.len(), once.link_for(&a, &b, ms(life)).unwrap().len());
                }
                now += 20 + random(30);
                // Renewed while the slices run, so it must survive.
                let (mut slices, saved) = (0, (format!("k{}", random(200)), "keeper".to_owned()));
                once.link_for(&saved.0, &saved.1, ms(1)).unwrap();
                db.link_for(&saved.0, &saved.1, ms(1)).unwrap();
                while db.expire_some(ms(now), 1 + random(40) as usize).1 {
                    slices += 1;
                    if db.linked(&saved.0, &saved.1) {
                        db.link_for(&saved.0, &saved.1, ms(500)).unwrap();
                    }
                    db.check_all();
                }
                sizes += slices;
                if db.linked(&saved.0, &saved.1) {
                    let life = ms(now) + ms(500) - once.now();
                    once.link_for(&saved.0, &saved.1, life).unwrap();
                }
                once.advance(ms(now));
                assert_eq!((db.now(), db.len()), (once.now(), once.len()));
                assert_eq!(db.island_count(), once.island_count());
                let links = |db: &Archipelago| {
                    let mut all: Vec<_> = db
                        .all_ends()
                        .map(|e| {
                            let mut names = e.map(|v| db.keys.name(v).to_owned());
                            names.sort();
                            (names.clone(), db.time_left(&names[0], &names[1]))
                        })
                        .collect();
                    all.sort();
                    all
                };
                assert_eq!(links(&db), links(&once));
                for v in 0..200 {
                    let size = |db: &Archipelago| db.island(&format!("k{v}")).map(|i| i.size);
                    assert_eq!(size(&db), size(&once));
                }
                db.sync().unwrap();
                assert_eq!(opened(&copy(&home, &format!("slices-{seed}-copy"))), all(&db));
            }
            // Every link that was renewed in between still has its timer.
            while db.expire_some(ms(now + 10_000), 50).1 {}
            assert_eq!((db.len(), db.link_count()), (0, 0));
            std::fs::remove_dir_all(home).unwrap();
            std::fs::remove_dir_all(dir(&format!("slices-{seed}-copy"))).unwrap_or(());
        }
        assert!(sizes > 1000);
    }

    /// A leader that is still dropping links can be told to follow another, whose
    /// clock is behind, and to lead again.
    #[test]
    fn the_clock_may_be_behind_the_timers() {
        let ms = Duration::from_millis;
        for limit in [1, 100] {
            let mut db = Archipelago::in_memory(Options::default()).unwrap();
            for life in [50, 60, 80, 100, 130] {
                db.link_for(&format!("a{life}"), "b", ms(life)).unwrap();
            }
            assert!(db.expire_some(ms(110), limit).1);
            db.ahead = 0;
            db.advance(ms(70));
            db.link_for("late", "b", ms(5)).unwrap();
            let _ = db.expire_some(ms(72), limit);
            assert!(db.linked("late", "b") && !db.linked("a60", "b"));
            db.advance(ms(75));
            assert!(!db.linked("late", "b"));
            db.advance(ms(100));
            assert_eq!(db.link_count(), 1);
            while db.expire_some(ms(130), limit).1 {}
            assert!(db.is_empty());
            db.check_all();
        }
    }

    /// Things come and go forever, but only a few at a time.
    #[test]
    fn space_is_used_again() {
        let mut db = Archipelago::in_memory(Options::default()).unwrap();
        let mut highest = 0;
        for i in 0..200_000u64 {
            let (a, b) = (format!("session:{i}"), format!("{:01$}", i, (i % 90) as usize));
            db.link_for(&a, &b, Duration::from_millis(50)).unwrap();
            db.advance(Duration::from_millis(i / 4));
            highest = highest.max(db.len());
        }
        assert!(highest < 500);
        assert!(db.keys.capacity() <= highest + 2);
        assert!(db.keys.bytes_held() < 60_000, "{}", db.keys.bytes_held());
        db.check_all();
        db.advance(Duration::from_secs(1000));
        assert_eq!((db.len(), db.link_count(), db.island_count()), (0, 0, 0));
    }
}
