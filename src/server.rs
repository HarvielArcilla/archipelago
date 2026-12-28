//! A server that speaks the Redis protocol, so any Redis client can use it.
//!
//! There is no authentication or encryption. Listen only where every client is
//! trusted.

use crate::log::{empty_log, MAX_DROP};
pub use crate::replica::failover;
use crate::shard::{self, Claims, Outbox};
use crate::{replica, Archipelago, Change, Compare, Condition, Error};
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
const MAX_ARGS: usize = 64;
const MAX_ARG: usize = 1 << 16;
/// Commands from one client that run before others get a turn.
const BATCH: usize = 1024;
/// How long a change may take to reach enough followers.
const CONFIRM_WITHIN: Duration = Duration::from_secs(5);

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
    fn confirmations(&self, position: u64) -> usize {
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
        if let Err(e) = written {
            // Memory is now ahead of the disk. Going on would promise changes
            // that are lost, so stop; what is on disk is whole.
            eprintln!("cannot save changes, stopping: {e}");
            std::process::exit(1);
        }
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
            if let Err(e) = unsaved.save(true) {
                eprintln!("cannot save changes, stopping: {e}");
                std::process::exit(1);
            }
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
    fn refusal(&self, state: &State) -> Option<String> {
        if let Some(leader) = &state.leader {
            return Some(format!("READONLY this server follows {leader}, so send changes there"));
        }
        let n = self.config.confirm;
        let too_few = n > 0 && self.progress().confirmations(0) < n;
        too_few.then(|| format!("NOREPLICAS fewer than {n} followers are connected"))
    }

    /// Starts to follow `leader`, or to lead. `state` is this server's own.
    fn turn_to(&self, state: &mut State, leader: Option<String>) {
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

/// A transaction that a client is still putting together.
#[derive(Default)]
struct Queue {
    /// Whether it is only to find out what would happen.
    dry: bool,
    /// Whether a command was refused, so that the rest must not run.
    broken: bool,
    commands: Vec<Vec<String>>,
}

/// The most commands of a transaction.
const MAX_QUEUE: usize = 1000;

/// Why a transaction has no effect.
enum Stop {
    Dry,
    /// A condition does not hold.
    Unmet,
    Failed(String),
}

impl From<Error> for Stop {
    fn from(e: Error) -> Self {
        Stop::Failed(e.to_string())
    }
}

/// Takes the next command of a transaction, except for the one that ends it.
fn enqueue(queue: &mut Queue, words: &[&str], name: &str, out: &mut Vec<u8>) {
    let fits = matches!(
        name,
        "LINK"
            | "UNLINK"
            | "ADD"
            | "SET"
            | "CHECK"
            | "ISLAND"
            | "CONNECTED"
            | "LINKED"
            | "PTTL"
            | "HUB"
            | "LINKS"
            | "MEMBERS"
            | "NEAR"
            | "PATH"
    );
    if fits && queue.commands.len() < MAX_QUEUE {
        let mut command: Vec<String> = words.iter().map(|w| w.to_string()).collect();
        command[0] = name.to_owned();
        queue.commands.push(command);
        out.extend(b"+QUEUED\r\n");
    } else {
        queue.broken = true;
        let why = if fits { "it has too many commands" } else { "it cannot contain this command" };
        error(out, format!("the transaction is void: {why}"));
    }
}

/// Runs a transaction, and returns whether it changed anything.
fn execute(shared: &Shared, state: &mut State, queue: Queue, out: &mut Vec<u8>) -> bool {
    let writes = queue.commands.iter().any(|c| is_write(&c[0]));
    if queue.broken {
        out.extend(b"-EXECABORT a command was refused, so none has run\r\n");
        return false;
    }
    // A follower can try things out, as nothing remains of it.
    if let Some(why) = shared.refusal(state).filter(|_| writes && !queue.dry) {
        out.extend(format!("-{why}\r\n").bytes());
        return false;
    }
    let start = out.len();
    array(out, queue.commands.len());
    let mut all = Vec::new();
    let result = state.db.transact(|tx| {
        for (i, command) in queue.commands.iter().enumerate() {
            let args: Vec<&str> = command[1..].iter().map(String::as_str).collect();
            let at = out.len();
            let fail = |why: &dyn std::fmt::Display| {
                Stop::Failed(format!("command {}: {why}, so none has taken effect", i + 1))
            };
            if command[0] == "CHECK" {
                let met = args.split_first().ok_or(Error::Options("CHECK needs a key".into()));
                let met = met.and_then(|(key, c)| tx.check(key, &conditions(c)?));
                if !met.map_err(|e| fail(&e))? {
                    return Err(Stop::Unmet);
                }
                int(out, 1);
            } else if is_write(&command[0]) {
                let changes = change(tx.db, &command[0], &args).map_err(|e| fail(&e))?;
                let changes = changes.ok_or(Stop::Unmet)?;
                int(out, changes.len() as u64);
                all.extend(changes);
            } else {
                look(tx.db, &command[0], &args, out);
                if out[at] == b'-' {
                    let why = String::from_utf8_lossy(&out[at + 5..]).trim_end().to_owned();
                    return Err(fail(&why));
                }
            }
        }
        if queue.dry {
            Err(Stop::Dry)
        } else {
            Ok(())
        }
    });
    match result {
        Ok(()) => {
            state.history.record(all);
            return writes;
        }
        Err(Stop::Dry) => {}
        Err(Stop::Unmet) => {
            out.truncate(start);
            out.extend(NOTHING);
        }
        Err(Stop::Failed(why)) => {
            out.truncate(start);
            error(out, why);
        }
    }
    false
}

/// The answer if a condition does not hold.
const NOTHING: &[u8] = b"$-1\r\n";

/// How much of the database a batch holds at the moment.
enum Hold<'a> {
    Nothing,
    Read(RwLockReadGuard<'a, State>),
    Write(RwLockWriteGuard<'a, State>),
}

fn client(mut stream: TcpStream, shared: &Shared) -> io::Result<()> {
    stream.set_nodelay(true)?;
    let mut input = vec![0; 1 << 16];
    let (mut start, mut end) = (0, 0);
    let mut args: Vec<Range<usize>> = Vec::new();
    let mut out = Vec::new();
    let mut queue: Option<Queue> = None;
    loop {
        // Everything the client has already sent runs as one batch. It starts
        // with shared access, which is enough to ask and to renew links, and
        // takes exclusive access at the first command that needs it.
        out.clear();
        let mut hold = Hold::Nothing;
        // The turn in which this batch first changed something.
        let mut changed = None;
        // What the coordinator of a shard has to know before the client does.
        let mut news = 0;
        let mut outcome = Ok(());
        for _ in 0..BATCH {
            let used = match parse(&input[start..end], &mut args) {
                Ok(Some(used)) => used,
                Ok(None) => break,
                Err(why) => {
                    error(&mut out, why);
                    outcome = Err(io::Error::new(io::ErrorKind::InvalidData, why));
                    break;
                }
            };
            let command = &input[start..end];
            start += used;
            let mut words = [""; MAX_ARGS];
            let mut valid = true;
            for (word, arg) in words.iter_mut().zip(&args) {
                match std::str::from_utf8(&command[arg.clone()]) {
                    Ok(s) => *word = s,
                    Err(_) => valid = false,
                }
            }
            let words = &words[..args.len()];
            let Some((name, rest)) = words.split_first().filter(|_| valid) else {
                error(&mut out, if valid { "empty command" } else { "not UTF-8" });
                continue;
            };
            let mut upper = [0; 16];
            let name = match upper.get_mut(..name.len()) {
                Some(u) => {
                    u.copy_from_slice(name.as_bytes());
                    u.make_ascii_uppercase();
                    std::str::from_utf8(u).unwrap_or("")
                }
                None => "",
            };
            match (name, &mut queue) {
                ("EXEC", Some(_)) => {}
                ("DISCARD", Some(_)) => {
                    queue = None;
                    out.extend(b"+OK\r\n");
                    continue;
                }
                (_, Some(queue)) => {
                    enqueue(queue, words, name, &mut out);
                    continue;
                }
                ("EXEC" | "DISCARD", None) => {
                    error(&mut out, format!("{name} without MULTI"));
                    continue;
                }
                _ => {}
            }
            if matches!(hold, Hold::Nothing) {
                hold = Hold::Read(shared.read());
            }
            if shared.config.shards > 0 || shared.config.coordinator.is_some() {
                let refused = match &hold {
                    Hold::Read(state) => shard::refusal(shared, state, name),
                    Hold::Write(state) => shard::refusal(shared, state, name),
                    Hold::Nothing => None,
                };
                if let Some(why) = refused {
                    out.extend(format!("-{why}\r\n").bytes());
                    continue;
                }
            }
            if name == "MULTI" {
                let dry = rest.first().is_some_and(|w| w.eq_ignore_ascii_case("DRY"));
                if rest.len() > dry as usize {
                    error(&mut out, "use MULTI or MULTI DRY");
                } else {
                    queue = Some(Queue { dry, ..Queue::default() });
                    out.extend(b"+OK\r\n");
                }
                continue;
            }
            if let Hold::Read(state) = &hold {
                if name == "LINK" && shared.refusal(state).is_none() && renew(&state.db, rest) {
                    changed.get_or_insert(shared.turn());
                    int(&mut out, 0);
                    continue;
                }
                if !is_write(name) && !is_control(name) && name != "EXEC" {
                    read(shared, state, name, rest, &mut out);
                    continue;
                }
                drop(hold);
                hold = Hold::Write(shared.write());
            }
            if is_control(name) {
                drop(hold);
                if name == "REPLICATE" {
                    stream.write_all(&out)?;
                    return replica::ship(stream, shared, rest);
                }
                if name == "SHARD" {
                    stream.write_all(&out)?;
                    return shard::coordinate(stream, shared, rest);
                }
                if name == "COMPACT" && rest.is_empty() {
                    match shared.compact() {
                        Ok(()) => int(&mut out, 0),
                        Err(e) => error(&mut out, e),
                    }
                    hold = Hold::Nothing;
                    continue;
                }
                // These may write to files, so no save may be under way.
                let _saver = shared.saver();
                let mut state = shared.write();
                control(shared, &mut state, name, rest, &mut out);
                hold = Hold::Write(state);
                continue;
            }
            let Hold::Write(state) = &mut hold else { unreachable!("taken above") };
            if let Some(queue) = queue.take() {
                let turn = shared.turn();
                if execute(shared, state, queue, &mut out) {
                    changed.get_or_insert(turn);
                }
            } else if !is_write(name) {
                read(shared, state, name, rest, &mut out);
            } else if let Some(why) = shared.refusal(state) {
                out.extend(format!("-{why}\r\n").bytes());
            } else {
                changed.get_or_insert(shared.turn());
                write(state, name, rest, &mut out);
                news = shared.publish(state).max(news);
            }
        }
        let position = match (&hold, changed) {
            (Hold::Read(state), Some(_)) => state.db.position(),
            (Hold::Write(state), Some(_)) => state.db.position(),
            _ => 0,
        };
        drop(hold);
        if let Some(turn) = changed {
            let always = shared.config.sync == Sync::Always;
            if always || shared.config.confirm > 0 {
                shared.save(position, always);
            }
            if !shared.is_confirmed(position, turn) || !shared.has_arrived(news) {
                // The changes may or may not last. As after a crash, no answer
                // is the only honest one.
                return Err(io::Error::other("not confirmed"));
            }
        }
        if !out.is_empty() {
            stream.write_all(&out)?;
        }
        outcome?;

        if parse(&input[start..end], &mut args).is_ok_and(|used| used.is_some()) {
            continue;
        }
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

/// Finds one command at the start of `input`: an array of strings, or a plain
/// line of words as typed into telnet. Returns how long it is, or `None` if it
/// is not all there yet.
fn parse(input: &[u8], args: &mut Vec<Range<usize>>) -> Result<Option<usize>, &'static str> {
    /// The line at `at`, without its end, and where the next starts.
    fn line(input: &[u8], at: usize) -> Result<Option<(Range<usize>, usize)>, &'static str> {
        let rest = &input[at.min(input.len())..];
        match rest.iter().take(MAX_ARG).position(|&b| b == b'\n') {
            Some(n) => {
                let end = if n > 0 && rest[n - 1] == b'\r' { n - 1 } else { n };
                Ok(Some((at..at + end, at + n + 1)))
            }
            None if rest.len() >= MAX_ARG => Err("line too long"),
            None => Ok(None),
        }
    }
    fn number(digits: &[u8], max: usize) -> Option<usize> {
        if digits.is_empty() || digits.len() > 8 || !digits.iter().all(u8::is_ascii_digit) {
            return None;
        }
        Some(digits.iter().fold(0, |n, d| 10 * n + (d - b'0') as usize)).filter(|&n| n <= max)
    }

    args.clear();
    let Some((head, mut at)) = line(input, 0)? else { return Ok(None) };
    if input.first() != Some(&b'*') {
        let mut from = head.start;
        for word in input[head.clone()].split(|b| b.is_ascii_whitespace()) {
            if !word.is_empty() {
                args.push(from..from + word.len());
            }
            from += word.len() + 1;
        }
        return if args.len() > MAX_ARGS { Err("too many arguments") } else { Ok(Some(at)) };
    }
    let n = number(&input[head.start + 1..head.end], MAX_ARGS).ok_or("bad array length")?;
    for _ in 0..n {
        let Some((head, next)) = line(input, at)? else { return Ok(None) };
        let digits = input[head].strip_prefix(b"$").ok_or("expected a string")?;
        let len = number(digits, MAX_ARG).ok_or("bad string length")?;
        if input.len() < next + len + 2 {
            return Ok(None);
        }
        args.push(next..next + len);
        at = next + len + 2;
    }
    Ok(Some(at))
}

fn is_write(name: &str) -> bool {
    matches!(name, "LINK" | "UNLINK" | "ADD" | "SET" | "ADVANCE")
}

/// Commands about the server rather than the data.
fn is_control(name: &str) -> bool {
    matches!(name, "COMPACT" | "PROMOTE" | "FOLLOW" | "REPLICATE" | "SHARD" | "COORDINATOR")
}

fn int(out: &mut Vec<u8>, n: impl TryInto<i128>) {
    let n = n.try_into().unwrap_or(0);
    out.push(b':');
    digits(out, n);
    out.extend(b"\r\n");
}
fn digits(out: &mut Vec<u8>, n: i128) {
    if n < 0 {
        out.push(b'-');
    }
    let mut n = n.unsigned_abs() as u64;
    let mut buffer = [0; 20];
    let mut at = buffer.len();
    loop {
        at -= 1;
        buffer[at] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    out.extend(&buffer[at..]);
}
fn text(out: &mut Vec<u8>, s: &str) {
    out.push(b'$');
    digits(out, s.len() as i128);
    out.extend(b"\r\n");
    out.extend(s.as_bytes());
    out.extend(b"\r\n");
}
/// Milliseconds, or -1 for a link that does not expire.
fn remaining(out: &mut Vec<u8>, left: Duration) {
    match left {
        Duration::MAX => int(out, -1),
        left => int(out, left.as_millis()),
    }
}
fn array(out: &mut Vec<u8>, n: usize) {
    out.push(b'*');
    digits(out, n as i128);
    out.extend(b"\r\n");
}
fn error(out: &mut Vec<u8>, why: impl std::fmt::Display) {
    let why = why.to_string().replace(['\r', '\n'], " ");
    out.extend(format!("-ERR {why}\r\n").bytes());
}

fn number(s: &str) -> Result<i64, Error> {
    s.parse().map_err(|_| Error::Options(format!("{s:?} is not a number")))
}

fn lifetime(unit: &str, n: &str) -> Result<Duration, Error> {
    let n = u64::try_from(number(n)?).map_err(|_| Error::ZeroLifetime)?;
    if unit.eq_ignore_ascii_case("EX") {
        Ok(Duration::from_secs(n))
    } else if unit.eq_ignore_ascii_case("PX") {
        Ok(Duration::from_millis(n))
    } else {
        Err(Error::Options("use EX seconds or PX milliseconds".into()))
    }
}

/// Reads conditions, each of three words, such as `size <= 500`.
fn conditions<'a>(words: &[&'a str]) -> Result<Vec<Condition<'a>>, Error> {
    let (groups, rest) = words.as_chunks::<3>();
    if groups.is_empty() || !rest.is_empty() {
        return Err(Error::Options("a condition looks like: size <= 500".into()));
    }
    let condition = |&[what, compare, value]: &[&'a str; 3]| {
        let compare = match compare {
            "<=" => Compare::AtMost,
            ">=" => Compare::AtLeast,
            "=" => Compare::Equal,
            _ => return Err(Error::Options("a condition compares with <=, >= or =".into())),
        };
        Ok(Condition { what, compare, value: number(value)? })
    };
    groups.iter().map(condition).collect()
}

/// Divides arguments at `IF`, which comes after the first `n` if at all.
fn split_if<'b, 'a>(
    args: &'b [&'a str],
    n: usize,
) -> Result<(&'b [&'a str], Vec<Condition<'a>>), Error> {
    let at = args.iter().skip(n).position(|w| w.eq_ignore_ascii_case("IF"));
    Ok(match at {
        Some(at) => (&args[..n + at], conditions(&args[n + at + 1..])?),
        None => (args, Vec::new()),
    })
}

/// Renews a link with shared access. False if that is not all there is to do.
fn renew(db: &Archipelago, args: &[&str]) -> bool {
    let [a, b, unit, n, rest @ ..] = args else { return false };
    let done = lifetime(unit, n).and_then(|life| match rest {
        [] => db.renew(a, b, life),
        [_, words @ ..] if rest[0].eq_ignore_ascii_case("IF") => {
            db.renew_if(a, b, life, &conditions(words)?)
        }
        _ => Ok(false),
    });
    done.unwrap_or(false)
}

/// Answers a question about the data alone.
fn look(db: &Archipelago, name: &str, args: &[&str], out: &mut Vec<u8>) {
    match (name, args) {
        ("CHECK", [key, words @ ..]) => match conditions(words).and_then(|c| db.check(key, &c)) {
            Ok(met) => int(out, met as u8),
            Err(e) => error(out, e),
        },
        ("CONNECTED", [a, b]) => int(out, db.connected(a, b) as u8),
        ("LINKED", [a, b]) => int(out, db.linked(a, b) as u8),
        // As in Redis: -1 is forever, -2 is no such link.
        ("PTTL", [a, b]) => match db.time_left(a, b) {
            None => int(out, -2),
            Some(left) => remaining(out, left),
        },
        ("HUB", [a]) => int(out, db.is_hub(a) as u8),
        ("ISLAND", [key]) => match db.island(key) {
            None => out.extend(b"*0\r\n"),
            Some(island) => {
                array(out, 4 + 2 * island.totals().count());
                text(out, "id");
                int(out, island.id.0);
                text(out, "size");
                int(out, island.size as u64);
                for (counter, total) in island.totals() {
                    text(out, counter);
                    int(out, total);
                }
            }
        },
        ("MEMBERS", [key, limit]) => match limit.parse() {
            Err(_) => error(out, "the limit must be a number"),
            Ok(limit) => {
                let members: Vec<_> = db.members(key).take(limit).collect();
                array(out, members.len());
                members.iter().for_each(|m| text(out, m));
            }
        },
        ("LINKS", [key, limit]) => match limit.parse() {
            Err(_) => error(out, "the limit must be a number"),
            Ok(limit) => {
                let links: Vec<_> = db.links(key).take(limit).collect();
                array(out, 2 * links.len());
                for (other, left) in links {
                    text(out, other);
                    remaining(out, left);
                }
            }
        },
        ("PATH", [a, b, limit]) => match limit.parse() {
            Err(_) => error(out, "the limit must be a number"),
            Ok(limit) => match db.path(a, b, limit) {
                Err(e) => error(out, e),
                Ok(path) => {
                    array(out, path.len());
                    path.iter().for_each(|k| text(out, k));
                }
            },
        },
        ("NEAR", [key, steps, limit]) => match (steps.parse(), limit.parse()) {
            (Ok(steps), Ok(limit)) => match db.near(key, steps, limit) {
                Err(e) => error(out, e),
                Ok(near) => {
                    array(out, 2 * near.len());
                    for (other, steps) in near {
                        text(out, other);
                        int(out, steps as u64);
                    }
                }
            },
            _ => error(out, "the steps and the limit must be numbers"),
        },
        _ => error(out, format!("unknown command or wrong arguments: {name}")),
    }
}

fn read(shared: &Shared, state: &State, name: &str, args: &[&str], out: &mut Vec<u8>) {
    match (name, args) {
        ("PING", []) => out.extend(b"+PONG\r\n"),
        ("CHANGES", [since, count]) => match (since.parse::<u64>(), count.parse::<usize>()) {
            (Ok(since), Ok(count)) => {
                let h = &state.history;
                let skip = since.saturating_sub(h.first).min(h.recent.len() as u64) as usize;
                let found: Vec<_> = h.recent.iter().skip(skip).take(count).collect();
                // First the position to ask from next, then the changes.
                array(out, 1 + found.len());
                int(out, h.first + (skip + found.len()) as u64);
                for change in found {
                    let (what, a, b) = match change {
                        Change::Merged { kept, absorbed } => ("merged", kept, absorbed),
                        Change::Split { kept, created } => ("split", kept, created),
                    };
                    array(out, 3);
                    text(out, what);
                    int(out, a.0);
                    int(out, b.0);
                }
            }
            _ => error(out, "use CHANGES since count"),
        },
        ("INFO", _) => {
            let s = info(shared, state);
            text(out, &s);
        }
        // Clients ask these on connecting and accept an empty answer.
        ("COMMAND" | "CLIENT" | "CONFIG", _) => out.extend(b"*0\r\n"),
        _ => look(&state.db, name, args, out),
    }
}

fn info(shared: &Shared, state: &State) -> String {
    let db = &state.db;
    let mut s = format!(
        "things:{}\r\nlinks:{}\r\nislands:{}\r\nclock_ms:{}\r\n",
        db.len(),
        db.link_count(),
        db.island_count(),
        db.now().as_millis()
    );
    let mut put = |name: &str, value: &dyn std::fmt::Display| {
        s += &format!("{name}:{value}\r\n");
    };
    put("changes", &db.change_count());
    put("role", if state.leader.is_some() { &"follower" } else { &"leader" });
    if let Some(place) = db.place() {
        put("term", &place.term);
        put("branches", &db.branches());
        put("position", &place.at);
        put("log_bytes", &db.log().map_or(0, |log| log.end() - log.base()));
    }
    if let Some(coordinator) = &state.coordinator {
        put("coordinator", coordinator);
        shared.outbox().report(|name, n| put(name, &n));
    }
    if shared.config.shards > 0 {
        put("shards", &shared.config.shards);
        put("shards_complete", &state.claims.complete());
    }
    if let Some(leader) = &state.leader {
        put("leader", leader);
        put("connected", &(state.news.is_some() as u8));
        if let Some(news) = state.news {
            put("behind_bytes", &news.saturating_sub(db.position()));
        }
    } else {
        let progress = shared.progress();
        put("followers", &progress.confirmations(0));
        let mut saved: Vec<_> = progress.followers.iter().collect();
        saved.sort_unstable();
        for (id, position) in saved {
            put(&format!("follower_{id}_position"), &position.unwrap_or(0));
        }
    }
    s
}

fn control(shared: &Shared, state: &mut State, name: &str, args: &[&str], out: &mut Vec<u8>) {
    match (name, args) {
        ("PROMOTE", []) => {
            if state.leader.is_some() {
                if let Err(e) = state.db.lead(true) {
                    eprintln!("cannot save changes, stopping: {e}");
                    std::process::exit(1);
                }
                shared.settle(state.db.position());
                shared.turn_to(state, None);
                eprintln!("leading");
            }
            int(out, state.db.place().map_or(0, |p| p.term));
        }
        ("FOLLOW", [leader]) if leader.contains(':') => {
            if state.db.log().is_none() {
                return error(out, "a follower needs --dir");
            }
            shared.turn_to(state, Some(leader.to_string()));
            out.extend(b"+OK\r\n");
        }
        ("COORDINATOR", [address]) if address.contains(':') => {
            if state.coordinator.is_none() {
                return error(out, "this server is not a shard");
            }
            state.coordinator = Some(address.to_string());
            out.extend(b"+OK\r\n");
        }
        ("COORDINATOR", _) => error(out, "use COORDINATOR address:port"),
        ("FOLLOW", _) => error(out, "use FOLLOW address:port"),
        _ => error(out, format!("wrong arguments for {name}")),
    }
}

/// Makes a change. `None` if a condition does not hold.
fn change(db: &mut Archipelago, name: &str, args: &[&str]) -> Result<Option<Vec<Change>>, Error> {
    let (args, conditions) = match name {
        "LINK" => split_if(args, 2)?,
        "ADD" | "SET" => split_if(args, 3)?,
        _ => (args, Vec::new()),
    };
    Ok(match (name, args) {
        ("LINK", [a, b, time @ ..]) if matches!(time.len(), 0 | 2) => {
            let life = match time {
                [unit, n] => Some(lifetime(unit, n)?),
                _ => None,
            };
            match life {
                _ if !conditions.is_empty() => db.link_if(a, b, life, &conditions)?,
                Some(life) => Some(db.link_for(a, b, life)?),
                None => Some(db.link(a, b)?),
            }
        }
        ("UNLINK", [a, b]) => Some(db.unlink(a, b)),
        ("ADVANCE", [ms]) => Some(db.advance(Duration::from_millis(number(ms)?.max(0) as u64))),
        ("ADD" | "SET", [key, counter, n]) => {
            let mut delta = number(n)?;
            if name == "SET" {
                delta = db.delta_to(key, counter, delta)?;
            }
            db.add_if(key, counter, delta, &conditions)?.then(Vec::new)
        }
        _ => return Err(Error::Options(format!("wrong arguments for {name}"))),
    })
}

fn write(state: &mut State, name: &str, args: &[&str], out: &mut Vec<u8>) {
    match change(&mut state.db, name, args) {
        // How many merges and splits it caused.
        Ok(Some(changes)) => {
            int(out, changes.len() as u64);
            state.history.record(changes);
        }
        Ok(None) => out.extend(NOTHING),
        Err(e) => error(out, e),
    }
}
