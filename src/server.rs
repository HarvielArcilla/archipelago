//! A server that speaks the Redis protocol, so any Redis client can use it.
//!
//! There is no authentication or encryption. Listen only where every client is
//! trusted.

use crate::commands::{self, is_control, is_write, Queue};
use crate::log::{empty_log, MAX_DROP};
use crate::protocol::{error, int, parse, refuse, MAX_ARGS, OK};
pub use crate::replica::failover;
use crate::shard::{self, Claims, Outbox};
use crate::{replica, Archipelago, Change, Error};
use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

/// When a change is saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sync {
    /// Before the client hears that it succeeded.
    Always,
    /// Within about a second. A crash can lose the last second.
    EverySecond,
}

/// How the server runs.
#[derive(Clone, Debug)]
pub struct Config {
    /// When a change is saved.
    pub sync: Sync,
    /// Time stands still except for the `ADVANCE` command. For simulations.
    pub manual_clock: bool,
    /// The address of the server to follow. The database should then come from
    /// [`Archipelago::open_follower`].
    pub follow: Option<String>,
    /// A change succeeds only once this many followers have saved it too.
    pub confirm: usize,
    /// Compacts the log in the background once it is larger than this many bytes
    /// and than the last snapshot. `None` leaves it to `COMPACT`.
    pub compact_after: Option<u64>,
    /// The address of the server that joins the islands of all shards, if this
    /// one is a shard.
    pub coordinator: Option<String>,
    /// Which shard this is, counted from zero.
    pub shard: u32,
    /// How many shards send their islands here. Zero if this is no coordinator.
    pub shards: u32,
}

/// How many recent changes `CHANGES` can return.
const HISTORY: usize = 100_000;
/// Links expire at most this late.
const TICK: Duration = Duration::from_millis(10);
/// About how long expiring links may keep others waiting at a time.
const SLICE: Duration = Duration::from_millis(1);
/// Commands from one client that run before others get a turn.
const BATCH: usize = 1024;
/// How long a change may take to reach enough followers.
const CONFIRM_WITHIN: Duration = Duration::from_secs(5);

/// Ends the server. Memory no longer matches the disk, so going on would promise
/// changes that are lost. What is on disk is whole.
pub(crate) fn stop(what: &str, why: impl std::fmt::Display) -> ! {
    eprintln!("cannot {what}, stopping: {why}");
    std::process::exit(1);
}

/// Recent merges and splits, numbered since the database was created, so that a
/// reader can go on where it was after a restart or on another server.
pub(crate) struct History {
    first: u64,
    recent: VecDeque<Change>,
}

impl History {
    pub fn after(db: &Archipelago) -> Self {
        History { first: db.change_count(), recent: VecDeque::new() }
    }

    pub fn record(&mut self, changes: Vec<Change>) {
        self.recent.extend(changes);
        while self.recent.len() > HISTORY {
            self.recent.pop_front();
            self.first += 1;
        }
    }

    /// Up to `count` changes from number `since` on, and the number of the first.
    pub fn since(&self, since: u64, count: usize) -> (u64, Vec<&Change>) {
        let skip = since.saturating_sub(self.first).min(self.recent.len() as u64);
        let found = self.recent.iter().skip(skip as usize).take(count).collect();
        (self.first + skip, found)
    }
}

pub(crate) struct State {
    pub db: Archipelago,
    pub history: History,
    /// Whom this server follows. `None` if it leads.
    pub leader: Option<String>,
    /// How far the leader's log goes. `None` while there is no connection.
    pub news: Option<u64>,
    /// Whom a shard reports to.
    pub coordinator: Option<String>,
    /// Which shards hold which links, in a coordinator.
    pub claims: Claims,
    /// What the database's clock showed at some instant.
    time: (Duration, Instant),
}

#[derive(Default)]
pub(crate) struct Progress {
    /// Up to where the log has been handed to the operating system.
    written: u64,
    /// Up to where each connected follower has saved, once it has said so.
    pub followers: HashMap<u64, Option<u64>>,
    joined: u64,
}

impl Progress {
    /// Adds a follower and returns its number.
    pub fn join(&mut self) -> u64 {
        self.joined += 1;
        self.followers.insert(self.joined, None);
        self.joined
    }

    /// How many followers have saved everything up to `position`.
    pub fn confirmations(&self, position: u64) -> usize {
        self.followers.values().filter(|p| p.is_some_and(|p| p >= position)).count()
    }
}

pub(crate) struct Shared {
    state: RwLock<State>,
    /// Held while saving. Clients that wait for it usually find that the one
    /// before them saved their changes too.
    saver: Mutex<()>,
    /// Held while compacting.
    compactor: Mutex<()>,
    /// Up to where the log is on disk.
    saved: AtomicU64,
    /// Goes up whenever the server starts to follow or to lead. Changes only
    /// with exclusive access to the state.
    turn: AtomicU64,
    progress: Mutex<Progress>,
    /// Signals any change of `progress` or `turn`.
    pub moved: Condvar,
    /// What a shard still has to tell the coordinator. Take it after the state.
    outbox: Mutex<Outbox>,
    /// Signals that something was put in, and that something arrived.
    pub queued: Condvar,
    pub delivered: Condvar,
    pub config: Config,
}

impl Shared {
    pub fn read(&self) -> RwLockReadGuard<'_, State> {
        self.state.read().expect("a thread panicked")
    }

    pub fn write(&self) -> RwLockWriteGuard<'_, State> {
        self.state.write().expect("a thread panicked")
    }

    /// Take it before the state, never after.
    pub fn saver(&self) -> MutexGuard<'_, ()> {
        self.saver.lock().expect("a thread panicked")
    }

    pub fn progress(&self) -> MutexGuard<'_, Progress> {
        self.progress.lock().expect("a thread panicked")
    }

    pub fn outbox(&self) -> MutexGuard<'_, Outbox> {
        self.outbox.lock().expect("a thread panicked")
    }

    /// In a shard, passes on how the forest has changed. Returns what
    /// [`has_arrived`](Self::has_arrived) should wait for.
    pub fn publish(&self, state: &mut State) -> u64 {
        if state.coordinator.is_none() {
            return 0;
        }
        let news = state.db.take_news();
        if news.is_empty() || state.leader.is_some() {
            return 0;
        }
        let number = self.outbox().add(news);
        self.queued.notify_one();
        number
    }

    /// Waits until the coordinator has saved everything up to `number`. False if
    /// that takes too long.
    fn has_arrived(&self, number: u64) -> bool {
        if number == 0 {
            return true;
        }
        let missing = |o: &mut Outbox| o.arrived < number;
        let end = self.delivered.wait_timeout_while(self.outbox(), CONFIRM_WITHIN, missing);
        !end.expect("a thread panicked").1.timed_out()
    }

    pub fn turn(&self) -> u64 {
        self.turn.load(SeqCst)
    }

    /// Whether everything up to `position` is written, or with `sync`, on disk.
    fn is_saved(&self, position: u64, sync: bool) -> bool {
        self.saved.load(SeqCst) >= position || !sync && self.progress().written >= position
    }

    /// Returns once everything up to `position` is written, and with `sync` also
    /// on disk.
    pub fn save(&self, position: u64, sync: bool) {
        if self.is_saved(position, sync) {
            return;
        }
        let _saver = self.saver();
        if self.is_saved(position, sync) {
            return;
        }
        let Some(unsaved) = self.read().db.take_unsaved() else { return };
        // Followers get it while it is on its way to the disk here.
        let written = unsaved.write().and_then(|()| {
            self.progress().written = unsaved.end();
            self.moved.notify_all();
            if sync && self.saved.load(SeqCst) < unsaved.end() {
                unsaved.sync()?;
                self.saved.store(unsaved.end(), SeqCst);
            }
            Ok(())
        });
        written.unwrap_or_else(|e| stop("save changes", e));
    }

    /// Moves the clock on and drops links that are due, a slice at a time so that
    /// others get their turn. `slice` is how many links to drop at once, and
    /// adapts to how long that takes.
    fn tick(&self, slice: &mut usize) {
        loop {
            let mut guard = self.write();
            let state = &mut *guard;
            // A follower's time comes from its leader.
            if state.leader.is_some() {
                return;
            }
            let begin = Instant::now();
            let (shown, at) = state.time;
            let (changes, more) = state.db.expire_some(shown + at.elapsed(), *slice);
            state.history.record(changes);
            self.publish(state);
            let took = begin.elapsed();
            if !more {
                return;
            }
            if took > SLICE {
                *slice = (*slice / 2).max(16);
            } else if took < SLICE / 2 {
                *slice = (*slice * 2).min(MAX_DROP);
            }
            // The lock is not fair, so step aside for a moment.
            drop(guard);
            std::thread::sleep(took / 2);
        }
    }

    /// Turns the log so far into a snapshot. Others go on working meanwhile.
    fn compact(&self) -> Result<(), Error> {
        let _compactor = self.compactor.lock().expect("a thread panicked");
        // Most of what is not on disk yet is dealt with here.
        self.save(u64::MAX, true);
        let job = {
            let _saver = self.saver();
            let Some((dir, n)) = self.read().db.log().map(|log| log.next_log()) else {
                return Ok(());
            };
            // Slow file work happens without holding the database, but while no
            // one else can switch files.
            let next = empty_log(&dir, n)?;
            let Some((unsaved, job)) = self.write().db.rotate(next) else { return Ok(()) };
            // Nobody writes to the new log while we have the saver.
            unsaved.save(true).unwrap_or_else(|e| stop("save changes", e));
            self.settle(job.end);
            job
        };
        Archipelago::make_snapshot(&job)?;
        let saver = self.saver();
        if !self.read().db.log().is_some_and(|log| log.is_current(&job)) {
            return Err(Error::Options("the data was replaced meanwhile".into()));
        }
        job.put_in_place()?;
        self.write().db.finish(&job);
        drop(saver);
        job.clear();
        Ok(())
    }

    /// Records that the log is on disk up to its end, `position`. For callers
    /// that hold the saver lock.
    pub fn settle(&self, position: u64) {
        self.saved.store(position, SeqCst);
        self.progress().written = position;
        self.moved.notify_all();
    }

    /// Waits until more than `seen` is written, and returns how much is. Stops
    /// waiting when the turn or the patience ends.
    pub fn wait_for_news(&self, seen: u64, turn: u64, patience: Duration) -> u64 {
        let old = |p: &mut Progress| p.written <= seen && self.turn() == turn;
        let progress = self.progress();
        let (progress, _) =
            self.moved.wait_timeout_while(progress, patience, old).expect("a thread panicked");
        progress.written
    }

    /// Waits until enough followers have everything up to `position`. False if
    /// that takes too long or this server no longer leads.
    pub fn is_confirmed(&self, position: u64, turn: u64) -> bool {
        let n = self.config.confirm;
        if n > 0 {
            let missing = |p: &mut Progress| p.confirmations(position) < n && self.turn() == turn;
            let progress = self.progress();
            let end = self.moved.wait_timeout_while(progress, CONFIRM_WITHIN, missing);
            if end.expect("a thread panicked").1.timed_out() {
                return false;
            }
        }
        self.turn() == turn
    }

    /// Why this server takes no changes right now, if so.
    pub fn refusal(&self, state: &State) -> Option<String> {
        if let Some(leader) = &state.leader {
            return Some(format!("READONLY this server follows {leader}, so send changes there"));
        }
        let n = self.config.confirm;
        let too_few = n > 0 && self.progress().confirmations(0) < n;
        too_few.then(|| format!("NOREPLICAS fewer than {n} followers are connected"))
    }

    /// Starts to follow `leader`, or to lead. `state` is this server's own.
    pub fn turn_to(&self, state: &mut State, leader: Option<String>) {
        state.leader = leader;
        state.news = None;
        state.claims = Claims::default();
        state.time = (state.db.now(), Instant::now());
        self.turn.fetch_add(1, SeqCst);
        // What followers saved belongs to the past. Taking the lock also makes
        // sure that nobody is about to miss the signal.
        self.progress().followers.clear();
        self.moved.notify_all();
    }
}

/// Serves `db` until the listener fails.
pub fn serve(listener: TcpListener, mut db: Archipelago, config: Config) -> io::Result<()> {
    if config.coordinator.is_some() {
        shard::check_shard(&db).map_err(|e| io::Error::other(e.to_string()))?;
        db.watch_forest();
    }
    let state = State {
        history: History::after(&db),
        leader: config.follow.clone(),
        news: None,
        coordinator: config.coordinator.clone(),
        claims: Claims::default(),
        time: (db.now(), Instant::now()),
        db,
    };
    // Opening a database leaves all of it on disk.
    let at = state.db.position();
    let shared = Arc::new(Shared {
        state: RwLock::new(state),
        saver: Mutex::new(()),
        compactor: Mutex::new(()),
        saved: AtomicU64::new(at),
        turn: AtomicU64::new(0),
        progress: Mutex::new(Progress { written: at, ..Progress::default() }),
        moved: Condvar::new(),
        outbox: Mutex::default(),
        queued: Condvar::new(),
        delivered: Condvar::new(),
        config,
    });
    if shared.config.coordinator.is_some() {
        let shared = shared.clone();
        std::thread::spawn(move || shard::report_forever(&shared));
    }
    if shared.read().db.log().is_some() {
        let shared = shared.clone();
        let other = shared.clone();
        std::thread::spawn(move || replica::follow_forever(&shared));
        std::thread::spawn(move || compact_forever(&other));
    }
    let ticker = shared.clone();
    std::thread::spawn(move || {
        let mut last_sync = Instant::now();
        let mut slice = 256;
        loop {
            std::thread::sleep(TICK);
            if !ticker.config.manual_clock {
                ticker.tick(&mut slice);
            }
            let sync = last_sync.elapsed() >= Duration::from_secs(1);
            if sync {
                last_sync = Instant::now();
            }
            ticker.save(u64::MAX, sync);
        }
    });
    for stream in listener.incoming() {
        let (stream, shared) = (stream?, shared.clone());
        std::thread::spawn(move || {
            // A client that goes away or talks nonsense only ends its own thread.
            let _ = client(stream, &shared);
        });
    }
    Ok(())
}

/// Compacts whenever the log has grown enough.
fn compact_forever(shared: &Shared) {
    let Some(limit) = shared.config.compact_after else { return };
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let sizes = shared.read().db.log().map(|log| log.sizes());
        let Some(Ok((log, snapshot))) = sizes else { continue };
        if log > limit.max(snapshot) {
            if let Err(e) = shared.compact() {
                // The logs are all still there, so nothing is lost.
                eprintln!("cannot compact the log, will try again in a minute: {e}");
                std::thread::sleep(Duration::from_secs(60));
            }
        }
    }
}

// ------------------------------------------------------------------ clients

/// How much of the database a batch holds at the moment.
enum Hold<'a> {
    Nothing,
    Read(RwLockReadGuard<'a, State>),
    Write(RwLockWriteGuard<'a, State>),
}

/// Commands that a client has sent together. They start with shared access, which
/// is enough to ask and to renew links, and take exclusive access at the first
/// command that needs it.
struct Batch<'a> {
    shared: &'a Shared,
    hold: Hold<'a>,
    /// The turn in which this batch first changed something.
    changed: Option<u64>,
    /// What the coordinator of a shard has to know before the client does.
    news: u64,
}

/// Another server, which from here on speaks a protocol of its own.
enum Peer {
    Follower(Vec<String>),
    Shard(Vec<String>),
}

impl Peer {
    fn serve(self, stream: TcpStream, shared: &Shared) -> io::Result<()> {
        let (Peer::Follower(args) | Peer::Shard(args)) = &self;
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        match self {
            Peer::Follower(_) => replica::ship(stream, shared, &args),
            Peer::Shard(_) => shard::coordinate(stream, shared, &args),
        }
    }
}

impl<'a> Batch<'a> {
    fn new(shared: &'a Shared) -> Self {
        Batch { shared, hold: Hold::Nothing, changed: None, news: 0 }
    }

    /// The state, with whatever access there is.
    fn state(&mut self) -> &State {
        if let Hold::Nothing = self.hold {
            self.hold = Hold::Read(self.shared.read());
        }
        match &self.hold {
            Hold::Read(state) => state,
            Hold::Write(state) => state,
            Hold::Nothing => unreachable!("taken above"),
        }
    }

    /// The state, with exclusive access.
    fn exclusive(&mut self) -> &mut State {
        if !matches!(self.hold, Hold::Write(_)) {
            // First let go, or this waits for itself.
            self.hold = Hold::Nothing;
            self.hold = Hold::Write(self.shared.write());
        }
        let Hold::Write(state) = &mut self.hold else { unreachable!("taken above") };
        state
    }

    fn note_change(&mut self) {
        self.changed.get_or_insert(self.shared.turn());
    }

    /// Runs one command, or adds it to the transaction in `queue`.
    fn run(
        &mut self,
        words: &[&str],
        queue: &mut Option<Queue>,
        out: &mut Vec<u8>,
    ) -> Option<Peer> {
        let Some((name, args)) = words.split_first() else {
            error(out, "empty command");
            return None;
        };
        let mut upper = [0; 16];
        let name = capitals(name, &mut upper);
        match (name, &mut *queue) {
            ("EXEC", Some(_)) => {}
            ("DISCARD", Some(_)) => {
                *queue = None;
                out.extend(OK);
                return None;
            }
            (_, Some(queue)) => {
                commands::enqueue(queue, words, name, out);
                return None;
            }
            ("EXEC" | "DISCARD", None) => {
                error(out, format!("{name} without MULTI"));
                return None;
            }
            _ => {}
        }
        let shared = self.shared;
        if let Some(why) = shard::refusal(shared, self.state(), name) {
            refuse(out, &why);
        } else if let Some(queue) = queue.take() {
            if commands::execute(shared, self.exclusive(), &queue, out) {
                self.note_change();
            }
        } else if name == "MULTI" {
            let dry = args.first().is_some_and(|w| w.eq_ignore_ascii_case("DRY"));
            if args.len() > dry as usize {
                error(out, "use MULTI or MULTI DRY");
            } else {
                *queue = Some(Queue::new(dry));
                out.extend(OK);
            }
        } else if is_control(name) {
            return self.control(name, args, out);
        } else if is_write(name) {
            self.write(name, args, out);
        } else {
            commands::read(shared, self.state(), name, args, out).unwrap_or_else(|e| error(out, e));
        }
        None
    }

    fn write(&mut self, name: &str, args: &[&str], out: &mut Vec<u8>) {
        let shared = self.shared;
        if let Some(why) = shared.refusal(self.state()) {
            refuse(out, &why);
            return;
        }
        if let (Hold::Read(state), "LINK") = (&self.hold, name) {
            if commands::renew(&state.db, args) {
                self.note_change();
                int(out, 0);
                return;
            }
        }
        let state = self.exclusive();
        // The role may have changed while nothing was held.
        if let Some(why) = shared.refusal(state) {
            refuse(out, &why);
            return;
        }
        commands::write(state, name, args, out);
        let news = shared.publish(state);
        self.news = self.news.max(news);
        self.note_change();
    }

    /// Runs a command about the server itself.
    fn control(&mut self, name: &str, args: &[&str], out: &mut Vec<u8>) -> Option<Peer> {
        self.hold = Hold::Nothing;
        let owned = || args.iter().map(|a| a.to_string()).collect();
        match (name, args) {
            ("REPLICATE", _) => return Some(Peer::Follower(owned())),
            ("SHARD", _) => return Some(Peer::Shard(owned())),
            ("COMPACT", []) => match self.shared.compact() {
                Ok(()) => int(out, 0),
                Err(e) => error(out, e),
            },
            _ => {
                // These may write to files, so no save may be under way.
                let _saver = self.shared.saver();
                commands::control(self.shared, self.exclusive(), name, args, out);
            }
        }
        None
    }

    /// Returns once all changes are as safe as the settings ask for, so that the
    /// client can hear of them.
    fn finish(mut self) -> io::Result<()> {
        let Some(turn) = self.changed else { return Ok(()) };
        let position = self.state().db.position();
        self.hold = Hold::Nothing;
        let shared = self.shared;
        let always = shared.config.sync == Sync::Always;
        if always || shared.config.confirm > 0 {
            shared.save(position, always);
        }
        if !shared.is_confirmed(position, turn) || !shared.has_arrived(self.news) {
            // The changes may or may not last. As after a crash, no answer is the
            // only honest one.
            return Err(io::Error::other("not confirmed"));
        }
        Ok(())
    }
}

/// `name` in capitals, or nothing if it is too long for any command.
fn capitals<'a>(name: &str, buffer: &'a mut [u8; 16]) -> &'a str {
    let Some(upper) = buffer.get_mut(..name.len()) else { return "" };
    upper.copy_from_slice(name.as_bytes());
    upper.make_ascii_uppercase();
    std::str::from_utf8(upper).unwrap_or("")
}

fn client(mut stream: TcpStream, shared: &Shared) -> io::Result<()> {
    stream.set_nodelay(true)?;
    let mut input = vec![0; 1 << 16];
    let (mut start, mut end) = (0, 0);
    let mut args: Vec<Range<usize>> = Vec::new();
    let mut out = Vec::new();
    let mut queue = None;
    loop {
        // Everything the client has already sent runs as one batch.
        out.clear();
        let mut batch = Batch::new(shared);
        let (mut outcome, mut peer) = (Ok(()), None);
        let mut commands = 0;
        while commands < BATCH && peer.is_none() {
            let used = match parse(&input[start..end], &mut args) {
                Ok(Some(used)) => used,
                Ok(None) => break,
                Err(why) => {
                    error(&mut out, why);
                    outcome = Err(io::Error::new(io::ErrorKind::InvalidData, why));
                    break;
                }
            };
            let mut words = [""; MAX_ARGS];
            let mut valid = true;
            for (word, arg) in words.iter_mut().zip(&args) {
                match std::str::from_utf8(&input[start..end][arg.clone()]) {
                    Ok(s) => *word = s,
                    Err(_) => valid = false,
                }
            }
            if valid {
                peer = batch.run(&words[..args.len()], &mut queue, &mut out);
            } else {
                error(&mut out, "not UTF-8");
            }
            start += used;
            commands += 1;
        }
        batch.finish()?;
        if !out.is_empty() {
            stream.write_all(&out)?;
        }
        if let Some(peer) = peer {
            return peer.serve(stream, shared);
        }
        outcome?;
        if commands == BATCH {
            continue; // There may be more.
        }
        // Make room, and wait for the rest.
        if start == end {
            (start, end) = (0, 0);
        } else if end == input.len() {
            input.copy_within(start..end, 0);
            (start, end) = (0, end - start);
            if end == input.len() {
                input.resize(2 * end, 0);
            }
        }
        match stream.read(&mut input[end..])? {
            0 => return Ok(()),
            n => end += n,
        }
    }
}
