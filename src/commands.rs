//! What each command does.

use crate::protocol::{array, error, int, refuse, remaining, text, NOTHING, OK};
use crate::server::{stop, History, Shared, State};
use crate::{Archipelago, Change, Compare, Condition, Error};
use std::time::Duration;

pub(crate) fn is_write(name: &str) -> bool {
    matches!(name, "LINK" | "UNLINK" | "ADD" | "SET" | "ADVANCE")
}

/// Commands about the server rather than the data.
pub(crate) fn is_control(name: &str) -> bool {
    matches!(name, "COMPACT" | "PROMOTE" | "FOLLOW" | "REPLICATE" | "SHARD" | "COORDINATOR")
}

/// A number that cannot be negative, such as a limit.
fn amount<T: std::str::FromStr>(s: &str) -> Result<T, Error> {
    s.parse().map_err(|_| Error::Options(format!("{s:?} is not a whole number")))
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
pub(crate) fn renew(db: &Archipelago, args: &[&str]) -> bool {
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

/// Answers a question about the data alone. If it fails, `out` is as it was.
fn look(db: &Archipelago, name: &str, args: &[&str], out: &mut Vec<u8>) -> Result<(), Error> {
    match (name, args) {
        ("CHECK", [key, words @ ..]) => int(out, db.check(key, &conditions(words)?)? as u8),
        ("CONNECTED", [a, b]) => int(out, db.connected(a, b) as u8),
        ("LINKED", [a, b]) => int(out, db.linked(a, b) as u8),
        // As in Redis: -1 is forever, -2 is no such link.
        ("PTTL", [a, b]) => match db.time_left(a, b) {
            None => int(out, -2),
            Some(left) => remaining(out, left),
        },
        ("HUB", [a]) => int(out, db.is_hub(a) as u8),
        ("ISLAND", [key]) => match db.island(key) {
            None => array(out, 0),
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
        ("MEMBERS", [key, limit]) => {
            let members: Vec<_> = db.members(key).take(amount(limit)?).collect();
            array(out, members.len());
            members.iter().for_each(|m| text(out, m));
        }
        ("LINKS", [key, limit]) => {
            let links: Vec<_> = db.links(key).take(amount(limit)?).collect();
            array(out, 2 * links.len());
            for (other, left) in links {
                text(out, other);
                remaining(out, left);
            }
        }
        ("PATH", [a, b, limit]) => {
            let path = db.path(a, b, amount(limit)?)?;
            array(out, path.len());
            path.iter().for_each(|k| text(out, k));
        }
        ("NEAR", [key, steps, limit]) => {
            let near = db.near(key, amount(steps)?, amount(limit)?)?;
            array(out, 2 * near.len());
            for (other, steps) in near {
                text(out, other);
                int(out, steps as u64);
            }
        }
        _ => return Err(Error::Options(format!("unknown command or wrong arguments: {name}"))),
    }
    Ok(())
}

/// Answers a question.
pub(crate) fn read(
    shared: &Shared,
    state: &State,
    name: &str,
    args: &[&str],
    out: &mut Vec<u8>,
) -> Result<(), Error> {
    match (name, args) {
        ("PING", []) => out.extend(b"+PONG\r\n"),
        ("CHANGES", [since, count]) => changes(&state.history, amount(since)?, amount(count)?, out),
        ("INFO", _) => text(out, &info(shared, state)),
        // Clients ask these on connecting and accept an empty answer.
        ("COMMAND" | "CLIENT" | "CONFIG", _) => array(out, 0),
        _ => look(&state.db, name, args, out)?,
    }
    Ok(())
}

/// First the position to ask from next, then the changes.
fn changes(history: &History, since: u64, count: usize, out: &mut Vec<u8>) {
    let (first, found) = history.since(since, count);
    array(out, 1 + found.len());
    int(out, first + found.len() as u64);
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

/// Changes the role of the server.
pub(crate) fn control(
    shared: &Shared,
    state: &mut State,
    name: &str,
    args: &[&str],
    out: &mut Vec<u8>,
) {
    match (name, args) {
        ("PROMOTE", []) => {
            if state.leader.is_some() {
                state.db.lead(true).unwrap_or_else(|e| stop("save changes", e));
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
            out.extend(OK);
        }
        ("COORDINATOR", [address]) if address.contains(':') => {
            if state.coordinator.is_none() {
                return error(out, "this server is not a shard");
            }
            state.coordinator = Some(address.to_string());
            out.extend(OK);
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

/// Runs a command that makes a change.
pub(crate) fn write(state: &mut State, name: &str, args: &[&str], out: &mut Vec<u8>) {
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

// ------------------------------------------------------------- transactions

/// A transaction that a client is still putting together.
pub(crate) struct Queue {
    /// Whether it is only to find out what would happen.
    dry: bool,
    /// Whether a command was refused, so that the rest must not run.
    broken: bool,
    commands: Vec<Vec<String>>,
}

impl Queue {
    pub fn new(dry: bool) -> Self {
        Queue { dry, broken: false, commands: Vec::new() }
    }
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
pub(crate) fn enqueue(queue: &mut Queue, words: &[&str], name: &str, out: &mut Vec<u8>) {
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
pub(crate) fn execute(
    shared: &Shared,
    state: &mut State,
    queue: &Queue,
    out: &mut Vec<u8>,
) -> bool {
    let writes = queue.commands.iter().any(|c| is_write(&c[0]));
    if queue.broken {
        refuse(out, "EXECABORT a command was refused, so none has run");
        return false;
    }
    // A follower can try things out, as nothing remains of it.
    if let Some(why) = shared.refusal(state).filter(|_| writes && !queue.dry) {
        refuse(out, &why);
        return false;
    }
    let start = out.len();
    array(out, queue.commands.len());
    let mut all = Vec::new();
    let result = state.db.transact(|tx| {
        for (i, command) in queue.commands.iter().enumerate() {
            let args: Vec<&str> = command[1..].iter().map(String::as_str).collect();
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
                look(tx.db, &command[0], &args, out).map_err(|e| fail(&e))?;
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
