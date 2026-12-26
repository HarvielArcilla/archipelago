//! Followers: servers that copy another server's log.
//!
//! A follower connects to its leader like any client and sends `REPLICATE` with
//! how far it has come. The leader answers with one line and then either the
//! rest of its log or its last snapshot followed by the log. From then on:
//!
//! - leader to follower: `written u64 | n u32 | n bytes of log`, at least once a
//!   second, where `written` is how far the leader's log goes;
//! - follower to leader: `position u64`, up to which it has saved everything.
//!
//! All numbers are little-endian. The log is sent byte for byte, so a follower
//! has the same islands, identifiers and change numbers as its leader.

use crate::lineage::{Offer, Place};
use crate::server::{Shared, State, Sync};
use crate::Archipelago;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::time::Duration;

/// Changes when servers of different versions can no longer talk, or would make
/// something else of the same log.
const VERSION: &str = "3";
const HEARTBEAT: Duration = Duration::from_secs(1);
/// A leader that is silent for this long is gone.
const SILENCE: Duration = Duration::from_secs(5);
/// A follower can be busy for a while with a copy that has just arrived.
const PATIENCE: Duration = Duration::from_secs(60);
const RETRY: Duration = Duration::from_millis(300);
/// The most log sent, and about the most applied, at a time.
const CHUNK: usize = 1 << 18;

fn failed(why: impl Into<String>) -> io::Error {
    io::Error::other(why.into())
}

// ------------------------------------------------------------------- leading

/// Everything needed to serve one follower, taken at one moment.
struct Start {
    offer: Offer,
    snapshot: File,
    log: File,
    /// Where `log` starts.
    base: u64,
    turn: u64,
}

/// Also returns the position to start sending the log from.
fn start(shared: &Shared, args: &[&str]) -> Result<(Start, u64), String> {
    let [VERSION, places @ ..] = args else {
        return Err("the two servers run different versions".into());
    };
    let n: Vec<u64> = places.iter().filter_map(|p| p.parse().ok()).collect();
    let &[root, term, branch, at] = &n[..] else { return Err("wrong arguments".into()) };
    let state = shared.read();
    if let Some(leader) = &state.leader {
        return Err(format!("this server is itself a follower, of {leader}"));
    }
    let (offer, log) = state.db.offer(Place { root, term, branch, at })?;
    let at = if let Offer::Copy { .. } = offer { log.base() } else { at };
    let files = log.read_snapshot().and_then(|s| Ok((s, log.read_from(at)?)));
    let (snapshot, log) = files.map_err(|e| e.to_string())?;
    let (log, base) = log.ok_or("the log has moved on")?;
    Ok((Start { offer, snapshot, log, base, turn: shared.turn() }, at))
}

/// Sends the log to a follower until either side is gone.
pub(crate) fn ship(mut stream: TcpStream, shared: &Shared, args: &[&str]) -> io::Result<()> {
    let (mut s, at) = match start(shared, args) {
        Ok(found) => found,
        Err(why) => return stream.write_all(format!("-ERR {why}\r\n").as_bytes()),
    };
    stream.set_write_timeout(Some(PATIENCE))?;
    stream.set_read_timeout(Some(PATIENCE))?;
    if let Offer::Copy { extra } = s.offer {
        let size = s.snapshot.metadata()?.len();
        stream.write_all(format!("+COPY {size} {}\r\n", extra as u8).as_bytes())?;
        io::copy(&mut s.snapshot, &mut stream)?;
    } else {
        stream.write_all(b"+REST\r\n")?;
    }
    let id = {
        let mut progress = shared.progress();
        if shared.turn() != s.turn {
            return Ok(());
        }
        progress.join()
    };
    let mut acks = stream.try_clone()?;
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let mut position = [0; 8];
            while acks.read_exact(&mut position).is_ok() {
                // It is gone from the list once this server stops leading.
                if let Some(saved) = shared.progress().followers.get_mut(&id) {
                    *saved = Some(u64::from_le_bytes(position));
                }
                shared.moved.notify_all();
            }
            shared.progress().followers.remove(&id);
            shared.moved.notify_all();
            let _ = acks.shutdown(Shutdown::Both);
        });
        let end = send_log(&mut stream, shared, &mut s, at);
        let _ = stream.shutdown(Shutdown::Both);
        end
    })
}

fn send_log(stream: &mut TcpStream, shared: &Shared, s: &mut Start, at: u64) -> io::Result<()> {
    let mut sent = at;
    s.log.seek(SeekFrom::Start(sent - s.base))?;
    let mut message = Vec::with_capacity(12 + CHUNK);
    loop {
        // Only what is wholly written, so that a frame is never torn for good.
        let written = shared.wait_for_news(sent, s.turn, HEARTBEAT);
        if shared.turn() != s.turn {
            return Ok(());
        }
        message.clear();
        message.extend([0; 12]);
        let ready = (written.saturating_sub(sent)).min(CHUNK as u64);
        let n = (&s.log).take(ready).read_to_end(&mut message)?;
        if n == 0 && ready > 0 {
            // The end of this log. Go on in the next one, unless that is gone:
            // then the follower has to reconnect.
            let state = shared.read();
            let log = state.db.log().ok_or_else(|| failed("no log"))?;
            let next = log.read_from(sent)?.filter(|n| n.1 == sent);
            (s.log, s.base) = next.ok_or_else(|| failed("the log has moved on"))?;
            continue;
        }
        message[..8].copy_from_slice(&written.to_le_bytes());
        message[8..12].copy_from_slice(&(n as u32).to_le_bytes());
        stream.write_all(&message)?;
        sent += n as u64;
    }
}

// ----------------------------------------------------------------- following

/// Follows whichever leader the server has at the moment.
pub(crate) fn follow_forever(shared: &Shared) {
    let mut last = String::new();
    loop {
        let (leader, turn) = {
            let state = shared.read();
            (state.leader.clone(), shared.turn())
        };
        if let Some(leader) = leader {
            let end = follow(shared, &leader, turn);
            let mut state = shared.write();
            state.news = None;
            drop(state);
            if let Err(e) = end {
                let why = match e.kind() {
                    io::ErrorKind::UnexpectedEof => format!("{leader} has gone away"),
                    _ => format!("cannot follow {leader}: {e}"),
                };
                if why != last {
                    eprintln!("{why}");
                    last = why;
                }
            }
        }
        std::thread::sleep(RETRY);
    }
}

pub(crate) fn connect(address: &str) -> io::Result<TcpStream> {
    let mut end = Err(failed("the address leads nowhere"));
    for a in address.to_socket_addrs()? {
        end = TcpStream::connect_timeout(&a, SILENCE);
        if end.is_ok() {
            break;
        }
    }
    let stream = end?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(SILENCE))?;
    stream.set_write_timeout(Some(SILENCE))?;
    Ok(stream)
}

pub(crate) fn line(reader: &mut impl BufRead) -> io::Result<String> {
    let mut line = String::new();
    reader.take(1 << 12).read_line(&mut line)?;
    match line.trim_end().strip_prefix("-ERR ") {
        Some(why) => Err(failed(why)),
        None if line.ends_with('\n') => Ok(line.trim_end().into()),
        None => Err(failed("the connection closed")),
    }
}

/// Returns without an error once the server has another leader or leads itself.
fn follow(shared: &Shared, leader: &str, turn: u64) -> io::Result<()> {
    let mut stream = connect(leader)?;
    let mut reader = BufReader::with_capacity(CHUNK, stream.try_clone()?);
    let place = shared.read().db.place().ok_or_else(|| failed("this server has no --dir"))?;
    let Place { root, term, branch, at } = place;
    write!(stream, "REPLICATE {VERSION} {root} {term} {branch} {at}\r\n")?;
    let answer = line(&mut reader)?;
    match answer.split(' ').collect::<Vec<_>>()[..] {
        ["+REST"] => {}
        ["+COPY", size, extra] => {
            let size = size.parse().map_err(|_| failed("a bad size"))?;
            if !copy(shared, turn, &mut reader, size, extra == "1", leader)? {
                return Ok(());
            }
        }
        _ => return Err(failed(format!("an unexpected answer: {answer}"))),
    }
    eprintln!("following {leader}");
    let mut position = shared.read().db.position();
    let mut waiting = Vec::new();
    loop {
        stream.write_all(&position.to_le_bytes())?;
        // Everything that has arrived so far is applied and saved at once.
        let written = loop {
            let mut head = [0; 12];
            reader.read_exact(&mut head)?;
            let (written, n) = head.split_at(8);
            let n = u32::from_le_bytes(n.try_into().expect("4 bytes")) as usize;
            if n > CHUNK {
                return Err(failed("a message is too long"));
            }
            let from = waiting.len();
            waiting.resize(from + n, 0);
            reader.read_exact(&mut waiting[from..])?;
            if reader.buffer().is_empty() || waiting.len() >= CHUNK {
                break u64::from_le_bytes(written.try_into().expect("8 bytes"));
            }
        };
        let whole = crate::log::whole_frames(&waiting)?;
        // A piece at a time, so that questions get their turn.
        for piece in crate::log::pieces(&waiting[..whole]) {
            let mut state = shared.write();
            if shared.turn() != turn {
                return Ok(());
            }
            let State { db, history, news, .. } = &mut *state;
            history.record(db.follow(piece));
            db.take_news();
            *news = Some(written);
            position = db.position();
        }
        if whole == 0 {
            shared.write().news = Some(written);
        }
        waiting.drain(..whole);
        shared.save(position, shared.config.sync == Sync::Always);
    }
}

/// Receives a whole database and puts it in place of this one. False if the
/// server has stopped following.
fn copy(
    shared: &Shared,
    turn: u64,
    reader: &mut impl Read,
    size: u64,
    keep: bool,
    leader: &str,
) -> io::Result<bool> {
    let path = {
        let state = shared.read();
        state.db.log().ok_or_else(|| failed("no log"))?.incoming()
    };
    let mut file = File::create(&path)?;
    if io::copy(&mut reader.take(size), &mut file)? < size {
        return Err(failed("the connection closed"));
    }
    file.sync_all()?;
    let copy = Archipelago::read_copy(&path).map_err(|e| failed(e.to_string()))?;
    // It switches files, so no save may be under way.
    let _saver = shared.saver();
    let mut state = shared.write();
    if shared.turn() != turn {
        return Ok(false);
    }
    if keep {
        eprintln!(
            "some changes here never reached {leader}. The files that hold them are kept in the \
             data directory, with names that start with \"replaced\""
        );
    }
    if let Err(e) = state.db.install(copy, keep) {
        // What is on disk is whole, but memory no longer matches it.
        eprintln!("cannot switch to the copy, stopping: {e}");
        std::process::exit(1);
    }
    state.history = crate::server::History::after(&state.db);
    shared.settle(state.db.position());
    Ok(true)
}

// ------------------------------------------------------------------ failover

/// Sends one command and returns its answer, which must be a single value.
fn ask(address: &str, command: &str) -> io::Result<String> {
    let mut stream = connect(address)?;
    write!(stream, "{command}\r\n")?;
    let mut reader = BufReader::new(stream);
    let head = line(&mut reader)?;
    match head.strip_prefix('$') {
        None => Ok(head),
        Some(n) => {
            let mut body = vec![0; n.parse().map_err(|_| failed("an unexpected answer"))?];
            reader.read_exact(&mut body)?;
            String::from_utf8(body).map_err(|_| failed("an unexpected answer"))
        }
    }
}

/// Makes the most complete of these followers the leader, and has the others
/// follow it. Returns its address.
///
/// Everything a client was told is confirmed survives if fewer than `--confirm`
/// followers are missing from the list. Lean: confirmed_survives.
pub fn failover(followers: &[String]) -> io::Result<String> {
    let at = |a: &str, e: io::Error| failed(format!("{a}: {e}"));
    let field = |info: &str, name: &str| -> io::Result<String> {
        let found = info.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(':'));
        Ok(found.ok_or_else(|| failed("this is not an Archipelago server"))?.to_owned())
    };
    let first = followers.first().ok_or_else(|| failed("name at least one follower"))?;
    for a in followers {
        let role = ask(a, "INFO").and_then(|i| field(&i, "role")).map_err(|e| at(a, e))?;
        if role != "follower" {
            return Err(failed(format!("{a} is not a follower. Nothing was changed.")));
        }
    }
    // First they all let go of the old leader, so that it can confirm nothing
    // behind our back. The first one follows itself, which leads nowhere.
    for a in followers {
        ask(a, &format!("FOLLOW {first}")).map_err(|e| at(a, e))?;
    }
    let mut best: Option<([u64; 3], &String)> = None;
    for a in followers {
        let info = ask(a, "INFO").map_err(|e| at(a, e))?;
        let number = |name| -> io::Result<u64> {
            field(&info, name)?.parse().map_err(|_| failed("an unexpected answer"))
        };
        // A leader that crashed and came back may have lost the end of its log.
        // Then a follower it left behind can have a longer log, but an older one.
        let place = [number("term")?, number("branches")?, number("position")?];
        if best.is_none_or(|(b, _)| place > b) {
            best = Some((place, a));
        }
    }
    let winner = best.expect("there is at least one").1;
    for a in followers.iter().filter(|&a| a != winner) {
        ask(a, &format!("FOLLOW {winner}")).map_err(|e| at(a, e))?;
    }
    ask(winner, "PROMOTE").map_err(|e| at(winner, e))?;
    Ok(winner.clone())
}
