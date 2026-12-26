//! Snapshots and the operation log.
//!
//! A database directory holds `snapshot-N`, the state when generation `N`
//! began, and `log-N`, every operation since. While a new snapshot is being
//! made there are later logs as well, each going on where the one before ends.
//! Opening loads the newest snapshot and replays its log and all later ones.
//! Each frame in either file is
//! `length u32 | crc32 u32 | payload`, little-endian, and one call to the
//! database is one frame, so recovery never sees half of a call.
//!
//! A follower's log holds the same bytes as its leader's.

use crate::engine::Image;
use crate::graph::{IslandId, COUNTERS};
use crate::keys::{Keys, MAX_KEY};
use crate::lineage::Branch;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

const MAGIC: &[u8; 8] = b"ARCHIP05";

/// One change to the engine, in terms of vertex numbers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Op<'a> {
    /// The next vertex number belongs to this key.
    Key(&'a str),
    Link(u32, u32, u64),
    Unlink(u32, u32),
    Add(u32, u8, i64),
    Advance(u64),
    /// A server starts to lead here.
    Lead(Branch),
}

fn crc32(bytes: &[u8]) -> u32 {
    // Eight tables take eight bytes per step.
    static TABLES: [[u32; 256]; 8] = {
        let mut t = [[0; 256]; 8];
        let mut i = 0;
        while i < 256 {
            let (mut c, mut k) = (i as u32, 0);
            while k < 8 {
                c = if c & 1 == 1 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
                k += 1;
            }
            t[0][i] = c;
            i += 1;
        }
        while i < 8 * 256 {
            let before = t[i / 256 - 1][i % 256];
            t[i / 256][i % 256] = t[0][(before & 255) as usize] ^ (before >> 8);
            i += 1;
        }
        t
    };
    let (chunks, tail) = bytes.as_chunks::<8>();
    let mut c = !0u32;
    for b in chunks {
        let x = u64::from_le_bytes(*b) ^ c as u64;
        c = (0..8).fold(0, |sum, i| sum ^ TABLES[7 - i][(x >> (8 * i)) as usize & 255]);
    }
    !tail.iter().fold(c, |c, &b| TABLES[0][((c ^ b as u32) & 255) as usize] ^ (c >> 8))
}

/// Reads fields in order. `None` means the bytes do not make sense.
pub(crate) struct Cursor<'a>(pub &'a [u8]);
impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, tail) = self.0.split_at_checked(n)?;
        self.0 = tail;
        Some(head)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    fn str(&mut self) -> Option<&'a str> {
        let n = self.u32()? as usize;
        std::str::from_utf8(self.take(n)?).ok()
    }
    fn list<T>(&mut self, mut f: impl FnMut(&mut Self) -> Option<T>) -> Option<Vec<T>> {
        let n = self.u64()?;
        (0..n).map(|_| f(self)).collect()
    }
}

/// In a snapshot, stands for a number that has no key.
const FREE: u32 = u32::MAX;

fn put_str(out: &mut Vec<u8>, s: &str) {
    out.extend((s.len() as u32).to_le_bytes());
    out.extend(s.as_bytes());
}

fn put_op(out: &mut Vec<u8>, op: &Op) {
    match op {
        Op::Key(k) => {
            out.push(0);
            put_str(out, k);
        }
        Op::Link(u, v, deadline) => {
            out.push(1);
            out.extend(u.to_le_bytes());
            out.extend(v.to_le_bytes());
            out.extend(deadline.to_le_bytes());
        }
        Op::Unlink(u, v) => {
            out.push(2);
            out.extend(u.to_le_bytes());
            out.extend(v.to_le_bytes());
        }
        Op::Add(v, counter, delta) => {
            out.push(3);
            out.extend(v.to_le_bytes());
            out.push(*counter);
            out.extend(delta.to_le_bytes());
        }
        Op::Advance(now) => {
            out.push(4);
            out.extend(now.to_le_bytes());
        }
        Op::Lead(b) => {
            out.push(5);
            [b.term, b.id, b.at].iter().for_each(|x| out.extend(x.to_le_bytes()));
        }
    }
}

fn get_op<'a>(c: &mut Cursor<'a>) -> Option<Op<'a>> {
    Some(match c.u8()? {
        0 => Op::Key(c.str()?),
        1 => Op::Link(c.u32()?, c.u32()?, c.u64()?),
        2 => Op::Unlink(c.u32()?, c.u32()?),
        3 => Op::Add(c.u32()?, c.u8()?, c.u64()? as i64),
        4 => Op::Advance(c.u64()?),
        5 => Op::Lead(Branch { term: c.u64()?, id: c.u64()?, at: c.u64()? }),
        _ => return None,
    })
}

/// The settings and contents stored in a snapshot.
pub(crate) struct Snapshot {
    pub hub_limit: Option<u32>,
    pub counters: Vec<String>,
    pub keys: Keys,
    pub image: Image,
    pub past: Past,
}

/// What came before a snapshot.
#[derive(Clone, Default)]
pub(crate) struct Past {
    /// The position the snapshot was taken at.
    pub position: u64,
    pub lineage: Vec<Branch>,
    /// How many merges and splits there have been.
    pub changes: u64,
}

/// Turns a database into the payload of a snapshot.
pub(crate) fn encode(
    hub_limit: Option<u32>,
    counters: &[String],
    keys: &Keys,
    image: &Image,
    past: &Past,
) -> Vec<u8> {
    let mut out = Vec::new();
    let count = |out: &mut Vec<u8>, n: usize| out.extend((n as u64).to_le_bytes());
    out.extend(hub_limit.map_or(u64::MAX, u64::from).to_le_bytes());
    count(&mut out, counters.len());
    counters.iter().for_each(|c| put_str(&mut out, c));
    out.extend(image.clock.to_le_bytes());
    count(&mut out, keys.capacity());
    for (id, counts) in (0..).zip(&image.counts) {
        if !keys.holds(id) {
            out.extend(FREE.to_le_bytes());
            continue;
        }
        put_str(&mut out, keys.name(id));
        counts.iter().for_each(|c| out.extend(c.to_le_bytes()));
    }
    count(&mut out, image.hubs.len());
    image.hubs.iter().for_each(|h| out.extend(h.to_le_bytes()));
    count(&mut out, image.links.len());
    for ([u, v], deadline) in &image.links {
        put_op(&mut out, &Op::Link(*u, *v, *deadline));
    }
    count(&mut out, image.names.len());
    for (v, id) in &image.names {
        out.extend(v.to_le_bytes());
        out.extend(id.0.to_le_bytes());
    }
    out.extend(image.next_name.to_le_bytes());
    out.extend(past.position.to_le_bytes());
    out.extend(past.changes.to_le_bytes());
    count(&mut out, past.lineage.len());
    past.lineage.iter().for_each(|b| put_op(&mut out, &Op::Lead(*b)));
    out
}

impl Snapshot {
    fn decode(bytes: &[u8]) -> Option<Self> {
        let c = &mut Cursor(bytes);
        let limit = c.u64()?;
        let counters = c.list(|c| Some(c.str()?.to_string()))?;
        let clock = c.u64()?;
        let n = c.u64()? as usize;
        let mut keys = Keys::new();
        // Every key takes at least this many bytes, so this is not absurd.
        keys.reserve(n.min(bytes.len() / (4 + 8 * COUNTERS)));
        let mut counts = Vec::new();
        for _ in 0..n {
            if c.0.starts_with(&FREE.to_le_bytes()) {
                c.u32();
                keys.restore(None);
                counts.push([0; COUNTERS]);
                continue;
            }
            keys.restore(Some(c.str().filter(|k| k.len() <= MAX_KEY)?));
            let mut own = [0; COUNTERS];
            for x in &mut own {
                *x = c.u64()? as i64;
            }
            counts.push(own);
        }
        let hubs = c.list(|c| c.u32())?;
        let links = c.list(|c| match get_op(c)? {
            Op::Link(u, v, deadline) => Some(([u, v], deadline)),
            _ => None,
        })?;
        let names = c.list(|c| Some((c.u32()?, IslandId(c.u64()?))))?;
        let next_name = c.u64()?;
        let (position, changes) = (c.u64()?, c.u64()?);
        let lineage = c.list(|c| match get_op(c)? {
            Op::Lead(branch) => Some(branch),
            _ => None,
        })?;
        c.0.is_empty().then_some(Snapshot {
            hub_limit: (limit != u64::MAX).then_some(limit as u32),
            counters,
            keys,
            image: Image { clock, counts, hubs, links, names, next_name },
            past: Past { position, lineage, changes },
        })
    }

    pub fn read(path: &Path) -> io::Result<Self> {
        let bytes = fs::read(path)?;
        let name = path.display();
        let body = bytes
            .strip_prefix(MAGIC)
            .ok_or_else(|| bad(format!("{name} is not from this version of Archipelago")))?;
        frame(&mut Cursor(body))
            .and_then(Snapshot::decode)
            .ok_or_else(|| bad(format!("{name} is damaged")))
    }
}

/// What a directory held when it was opened.
pub(crate) struct Found {
    pub snapshot: Snapshot,
    /// Whole frames only. See [`each_op`].
    pub log: Vec<u8>,
    /// Bytes of an incomplete last write.
    pub discarded: u64,
}

/// Every operation in a log, in order.
pub(crate) fn each_op(log: &[u8], mut f: impl FnMut(Op)) {
    let mut c = Cursor(log);
    while let Some(payload) = frame(&mut c) {
        let mut c = Cursor(payload);
        while let Some(op) = get_op(&mut c) {
            f(op);
        }
    }
}

/// How many bytes at the start of `bytes` are whole frames. Fails if a frame is
/// damaged rather than incomplete.
pub(crate) fn whole_frames(bytes: &[u8]) -> io::Result<usize> {
    let mut c = Cursor(bytes);
    while let Some(len) = Cursor(c.0).u32() {
        if len as usize > 4 * MAX_KEY + 100 {
            return Err(bad("a log entry is too long"));
        }
        if c.0.len() < 8 + len as usize {
            break;
        }
        let mut ops = Cursor(frame(&mut c).ok_or_else(|| bad("a log entry is damaged"))?);
        while !ops.0.is_empty() {
            get_op(&mut ops).ok_or_else(|| bad("a log entry makes no sense"))?;
        }
    }
    Ok(bytes.len() - c.0.len())
}

/// An open database directory.
pub(crate) struct Log {
    dir: PathBuf,
    /// The generation of the newest snapshot.
    first: u64,
    /// The positions where its log and all later ones start.
    starts: Vec<u64>,
    /// The last of these logs.
    file: Arc<File>,
    tail: Mutex<Tail>,
    /// Holds the lock that keeps other processes out.
    _lock: File,
}

struct Tail {
    /// Frames not yet handed to the operating system.
    bytes: Vec<u8>,
    /// The position after the last of them.
    end: u64,
}

/// Log frames on their way to disk. See [`crate::Archipelago::take_unsaved`].
#[must_use = "the changes are not durable until `save` returns"]
pub struct Unsaved {
    file: Arc<File>,
    bytes: Vec<u8>,
    end: u64,
}

impl Unsaved {
    /// Writes the changes. With `sync`, also waits until they are on disk.
    pub fn save(self, sync: bool) -> io::Result<()> {
        self.write()?;
        if sync {
            self.sync()?;
        }
        Ok(())
    }

    pub(crate) fn write(&self) -> io::Result<()> {
        (&*self.file).write_all(&self.bytes)
    }

    /// Waits until everything written to the log is on disk.
    pub(crate) fn sync(&self) -> io::Result<()> {
        self.file.sync_data()
    }

    /// The position after the last change.
    pub(crate) fn end(&self) -> u64 {
        self.end
    }
}

/// A snapshot in the making. See [`Log::rotate`].
pub(crate) struct Job {
    dir: PathBuf,
    /// The snapshot and the logs that go into it.
    logs: Range<u64>,
    /// The position of the new snapshot.
    pub end: u64,
}

impl Job {
    pub fn snapshot(&self) -> io::Result<Snapshot> {
        Snapshot::read(&self.dir.join(format!("snapshot-{}", self.logs.start)))
    }

    /// The logs, one by one.
    pub fn logs(&self) -> impl Iterator<Item = io::Result<Vec<u8>>> + '_ {
        self.logs.clone().map(|n| read_log(&self.dir, n).and_then(whole_log(n)))
    }

    pub fn write(&self, payload: &[u8]) -> io::Result<()> {
        write_snapshot(&self.dir.join("snapshot.new"), payload)
    }

    /// Gives the new snapshot its name, beside the old one.
    pub fn put_in_place(&self) -> io::Result<()> {
        put_in_place(&self.dir.join("snapshot.new"), &self.dir, self.logs.end)
    }

    /// Deletes everything that the new snapshot replaces.
    pub fn clear(self) {
        clear(&self.dir, self.logs, false);
    }
}

fn read_log(dir: &Path, n: u64) -> io::Result<Vec<u8>> {
    fs::read(dir.join(format!("log-{n}")))
}

/// Accepts a log only if nothing is missing or damaged, as it should be once
/// there is a later one.
fn whole_log(n: u64) -> impl Fn(Vec<u8>) -> io::Result<Vec<u8>> {
    move |bytes| match whole_frames(&bytes) {
        Ok(good) if good == bytes.len() => Ok(bytes),
        _ => Err(bad(format!("log-{n} is damaged"))),
    }
}

fn bad(what: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.into())
}

impl Log {
    /// Opens `dir`. `fresh` is the payload of the first snapshot if the database
    /// is new, in which case nothing is found.
    pub fn open(dir: &Path, fresh: &[u8]) -> io::Result<(Self, Option<Found>)> {
        fs::create_dir_all(dir)?;
        let lock = File::create(dir.join("lock"))?;
        lock.try_lock().map_err(|_| {
            io::Error::new(io::ErrorKind::WouldBlock, "the database is open in another process")
        })?;
        let mut numbers: HashMap<&str, Vec<u64>> = HashMap::new();
        for entry in fs::read_dir(dir)? {
            let name = entry?.file_name();
            for kind in ["log", "snapshot"] {
                let n = name.to_str().and_then(|n| n.strip_prefix(kind)?.strip_prefix('-'));
                numbers.entry(kind).or_default().extend(n.and_then(|n| n.parse::<u64>().ok()));
            }
        }
        let numbers = |kind| numbers.get(kind).into_iter().flatten().copied();
        let Some(first) = numbers("snapshot").max() else {
            let tmp = dir.join("snapshot.tmp");
            write_snapshot(&tmp, fresh)?;
            put_in_place(&tmp, dir, 0)?;
            let file = new_log(dir, 0)?;
            return Ok((Log::at(dir, 0, vec![0], file, lock), None));
        };
        // What a crash kept from being deleted.
        for kind in ["log", "snapshot"] {
            for n in numbers(kind).filter(|&n| n < first) {
                let _ = fs::remove_file(dir.join(format!("{kind}-{n}")));
            }
        }
        let snapshot = Snapshot::read(&dir.join(format!("snapshot-{first}")))?;
        // A log is on disk before anything goes into the next one, so whatever
        // comes after an incomplete one is empty.
        let mut last = first;
        for n in numbers("log").filter(|&n| n > first) {
            let path = dir.join(format!("log-{n}"));
            if fs::metadata(&path)?.len() > 0 {
                last = last.max(n);
            } else {
                fs::remove_file(&path)?;
            }
        }
        let mut starts = vec![snapshot.past.position];
        let mut all = Vec::new();
        for n in first..last {
            let log = read_log(dir, n).and_then(whole_log(n))?;
            starts.push(starts[starts.len() - 1] + log.len() as u64);
            all.extend(log);
        }

        let file = new_log(dir, last)?;
        let mut bytes = Vec::new();
        (&file).read_to_end(&mut bytes)?;
        let mut cursor = Cursor(&bytes);
        let mut good = 0;
        while let Some(payload) = frame(&mut cursor) {
            let mut c = Cursor(payload);
            while !c.0.is_empty() {
                // The checksum was right, so this is not a torn write.
                get_op(&mut c).ok_or_else(|| bad(format!("log-{last} is damaged")))?;
            }
            good = bytes.len() - cursor.0.len();
        }
        // A crash can leave an incomplete tail. It was never reported as saved,
        // but it is kept aside in case the damage has another cause.
        let discarded = (bytes.len() - good) as u64;
        if discarded > 0 {
            fs::write(dir.join(format!("discarded-{last}-{good}")), &bytes[good..])?;
            file.set_len(good as u64)?;
            file.sync_all()?;
            bytes.truncate(good);
        }
        all.extend(bytes);
        let mut log = Log::at(dir, first, starts, file, lock);
        log.tail.get_mut().expect("a thread panicked").end += good as u64;
        Ok((log, Some(Found { snapshot, log: all, discarded })))
    }

    fn at(dir: &Path, first: u64, starts: Vec<u64>, file: File, lock: File) -> Self {
        let end = starts[starts.len() - 1];
        let tail = Mutex::new(Tail { bytes: Vec::new(), end });
        Log { dir: dir.into(), first, starts, file: Arc::new(file), tail, _lock: lock }
    }

    fn last(&self) -> u64 {
        self.first + self.starts.len() as u64 - 1
    }

    /// Adds one call. Calls that run at the same time may land in any order, so
    /// they must be ones whose order does not matter. Lean: renew_comm.
    pub fn append(&self, ops: &[Op]) {
        let tail = &mut *self.tail();
        let buffer = &mut tail.bytes;
        let start = buffer.len();
        buffer.extend([0; 8]);
        ops.iter().for_each(|op| put_op(buffer, op));
        let payload = &buffer[start + 8..];
        let (len, crc) = (payload.len() as u32, crc32(payload));
        buffer[start..start + 4].copy_from_slice(&len.to_le_bytes());
        buffer[start + 4..start + 8].copy_from_slice(&crc.to_le_bytes());
        tail.end += (buffer.len() - start) as u64;
    }

    /// Adds frames made by another server.
    pub fn append_frames(&self, frames: &[u8]) {
        let mut tail = self.tail();
        tail.bytes.extend(frames);
        tail.end += frames.len() as u64;
    }

    fn tail(&self) -> MutexGuard<'_, Tail> {
        self.tail.lock().expect("a thread panicked")
    }

    /// The position after the last change.
    pub fn end(&self) -> u64 {
        self.tail().end
    }

    /// The position from which on the log is still here, which is also that of
    /// the snapshot.
    pub fn base(&self) -> u64 {
        self.starts[0]
    }

    pub fn take(&self) -> Unsaved {
        let mut tail = self.tail();
        Unsaved { file: self.file.clone(), bytes: std::mem::take(&mut tail.bytes), end: tail.end }
    }

    /// Opens the snapshot for reading. Like a log, it stays readable after it
    /// has been replaced.
    pub fn read_snapshot(&self) -> io::Result<File> {
        File::open(self.dir.join(format!("snapshot-{}", self.first)))
    }

    /// Opens the log that goes on at `position`, and says where it starts.
    /// `None` if that part is gone.
    pub fn read_from(&self, position: u64) -> io::Result<Option<(File, u64)>> {
        let Some(i) = self.starts.iter().rposition(|&s| s <= position) else { return Ok(None) };
        let file = File::open(self.dir.join(format!("log-{}", self.first + i as u64)))?;
        Ok(Some((file, self.starts[i])))
    }

    /// How much log there is, and how large the snapshot before it is.
    pub fn sizes(&self) -> io::Result<(u64, u64)> {
        Ok((self.end() - self.base(), self.read_snapshot()?.metadata()?.len()))
    }

    /// Where the log for [`rotate`](Self::rotate) goes.
    pub fn next_log(&self) -> (PathBuf, u64) {
        (self.dir.clone(), self.last() + 1)
    }

    /// Goes on in a new log, so that everything before it can become a snapshot
    /// while the database is in use. The changes returned have to be on disk
    /// before any later ones are written.
    pub fn rotate(&mut self, next: File) -> (Unsaved, Job) {
        let unsaved = self.take();
        let end = unsaved.end;
        self.file = Arc::new(next);
        self.starts.push(end);
        (unsaved, Job { dir: self.dir.clone(), logs: self.first..self.last(), end })
    }

    /// Whether the files that a job started from are still in use.
    pub fn is_current(&self, job: &Job) -> bool {
        self.first == job.logs.start
    }

    /// Switches to the snapshot from a job, which must be in place. The job can
    /// then delete what it replaces.
    pub fn finish(&mut self, job: &Job) {
        self.starts.drain(..(job.logs.end - self.first) as usize);
        self.first = job.logs.end;
    }

    /// Where to put a snapshot while it arrives.
    pub fn incoming(&self) -> PathBuf {
        self.dir.join("snapshot.incoming")
    }

    /// Starts a new generation from a snapshot's payload and deletes the old one.
    pub fn compact(&mut self, snapshot: &[u8]) -> io::Result<()> {
        // Should the snapshot fail, the old generation must still be whole.
        self.take().save(true)?;
        let tmp = self.dir.join("snapshot.tmp");
        write_snapshot(&tmp, snapshot)?;
        let end = self.end();
        self.switch(&tmp, end, false)
    }

    /// Starts a new generation from a leader's snapshot, taken at `base`. With
    /// `keep`, the old files are kept under other names.
    pub fn install(&mut self, base: u64, keep: bool) -> io::Result<()> {
        self.take().save(true)?;
        self.switch(&self.incoming(), base, keep)
    }

    fn switch(&mut self, snapshot: &Path, base: u64, keep: bool) -> io::Result<()> {
        let old = self.first..self.last() + 1;
        let file = empty_log(&self.dir, old.end)?;
        put_in_place(snapshot, &self.dir, old.end)?;
        self.file = Arc::new(file);
        (self.first, self.starts) = (old.end, vec![base]);
        *self.tail() = Tail { bytes: Vec::new(), end: base };
        clear(&self.dir, old, keep);
        Ok(())
    }
}

/// Deletes the files of old generations, or with `keep` renames them.
fn clear(dir: &Path, old: Range<u64>, keep: bool) {
    for n in old {
        for kind in ["log", "snapshot"] {
            // A leftover file is harmless: the newest snapshot wins.
            let path = dir.join(format!("{kind}-{n}"));
            let _ = if keep {
                fs::rename(path, dir.join(format!("replaced-{n}-{kind}")))
            } else {
                fs::remove_file(path)
            };
        }
    }
}

/// Creates a log that goes on after the last one.
pub(crate) fn empty_log(dir: &Path, n: u64) -> io::Result<File> {
    let file = new_log(dir, n)?;
    file.set_len(0)?;
    Ok(file)
}

/// Opens a log, creating it if needed.
fn new_log(dir: &Path, n: u64) -> io::Result<File> {
    let path = dir.join(format!("log-{n}"));
    let file = OpenOptions::new().read(true).append(true).create(true).open(path)?;
    File::open(dir)?.sync_all()?;
    Ok(file)
}

fn frame<'a>(c: &mut Cursor<'a>) -> Option<&'a [u8]> {
    let (len, crc) = (c.u32()?, c.u32()?);
    let len = if len == u32::MAX { c.u64()? as usize } else { len as usize };
    c.take(len).filter(|p| crc32(p) == crc)
}

fn write_snapshot(path: &Path, payload: &[u8]) -> io::Result<()> {
    let mut file = File::create(path)?;
    file.write_all(MAGIC)?;
    // A snapshot can pass 4 GiB, so it always uses the long length.
    file.write_all(&u32::MAX.to_le_bytes())?;
    file.write_all(&crc32(payload).to_le_bytes())?;
    file.write_all(&(payload.len() as u64).to_le_bytes())?;
    file.write_all(payload)?;
    file.sync_all()
}

fn put_in_place(snapshot: &Path, dir: &Path, generation: u64) -> io::Result<()> {
    fs::rename(snapshot, dir.join(format!("snapshot-{generation}")))?;
    File::open(dir)?.sync_all()
}

#[cfg(test)]
mod tests {
    #[test]
    fn crc_matches_the_standard_check_value() {
        assert_eq!(super::crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(super::crc32(b"The quick brown fox jumps over the lazy dog"), 0x414F_A339);
    }
}
