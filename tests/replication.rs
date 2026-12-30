//! Runs real servers, kills them, and checks what is left.
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::Mutex;
use std::time::{Duration, Instant};

struct Server {
    process: Child,
    dir: PathBuf,
    address: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.kill();
    }
}

impl Server {
    /// Starts a server and waits until it answers.
    fn start(dir: &Path, address: &str, flags: &[&str]) -> Server {
        let mut command = Command::new(env!("CARGO_BIN_EXE_archipelago"));
        command.args(["--dir", dir.to_str().unwrap(), "--listen", address]).args(flags);
        let process = command.stderr(Stdio::null()).spawn().unwrap();
        let s = Server { process, dir: dir.into(), address: address.into() };
        wait("the server to start", || TcpStream::connect(address).is_ok());
        s
    }
    fn kill(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
    fn ask(&self, command: &str) -> String {
        Client::new(&self.address).unwrap().ask(command).unwrap()
    }
    fn info(&self, field: &str) -> String {
        let info = self.ask("INFO");
        let found = info.lines().find_map(|l| l.strip_prefix(field)?.strip_prefix(':'));
        found.unwrap_or_default().to_owned()
    }
}

struct Client(BufReader<TcpStream>);
impl Client {
    fn new(address: &str) -> std::io::Result<Self> {
        let stream = TcpStream::connect(address)?;
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(Duration::from_secs(20)))?;
        Ok(Client(BufReader::new(stream)))
    }
    fn send(&mut self, commands: &str) -> std::io::Result<()> {
        self.0.get_mut().write_all(commands.as_bytes())
    }
    fn ask(&mut self, command: &str) -> std::io::Result<String> {
        self.send(&format!("{command}\r\n"))?;
        self.answer()
    }
    /// One answer, with the parts of an array joined by spaces.
    fn answer(&mut self) -> std::io::Result<String> {
        let mut line = String::new();
        if self.0.read_line(&mut line)? == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        let line = line.trim_end();
        let n = || line[1..].parse::<usize>().unwrap();
        Ok(match line.as_bytes()[0] {
            b'$' if line == "$-1" => "nil".to_owned(),
            b'$' => {
                let mut body = vec![0; n() + 2];
                self.0.read_exact(&mut body)?;
                String::from_utf8(body).unwrap().trim_end().to_owned()
            }
            b'*' => {
                let parts: Result<Vec<_>, _> = (0..n()).map(|_| self.answer()).collect();
                parts?.join(" ")
            }
            _ => line.to_owned(),
        })
    }
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(20), "waited too long for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Directories and free addresses for `n` servers.
fn places<const N: usize>(tag: &str) -> [(PathBuf, String); N] {
    // All are taken before any is freed, so that they differ.
    let taken = [(); N].map(|()| TcpListener::bind("127.0.0.1:0").unwrap());
    let mut i = 0;
    taken.map(|l| {
        i += 1;
        let dir = format!("archipelago-{}-{tag}-{i}", std::process::id());
        let dir = std::env::temp_dir().join(dir);
        let _ = std::fs::remove_dir_all(&dir);
        (dir, l.local_addr().unwrap().to_string())
    })
}

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963);
        (self.0 >> 33) % n
    }
}

/// `count` random changes among 300 things. Time moves only by ADVANCE.
fn traffic(rng: &mut Rng, clock: &mut u64, count: usize) -> String {
    let mut out = String::new();
    for _ in 0..count {
        let (a, b) = (rng.below(300), rng.below(300));
        out += &match rng.below(20) {
            0..=11 => {
                format!("LINK k{a} k{} PX {}\r\n", (a + 1 + b % 299) % 300, 1 + rng.below(900))
            }
            12 => format!("LINK hub{} k{b}\r\n", a % 3),
            13..=15 => format!("UNLINK k{a} k{b}\r\n"),
            16 => format!("UNLINK hub{} k{b}\r\n", a % 3),
            17 => format!("ADD k{a} flagged {}\r\n", b as i64 - 150),
            _ => {
                *clock += rng.below(20);
                format!("ADVANCE {clock}\r\n")
            }
        };
    }
    out
}

/// Everything a client can see.
fn view(address: &str) -> Vec<String> {
    let mut c = Client::new(address).unwrap();
    let keys: Vec<String> =
        (0..300).map(|k| format!("k{k}")).chain((0..3).map(|k| format!("hub{k}"))).collect();
    let mut out = Vec::new();
    for (k, next) in keys.iter().zip(keys.iter().cycle().skip(1)) {
        out.push(c.ask(&format!("ISLAND {k}")).unwrap());
        out.push(c.ask(&format!("HUB {k}")).unwrap());
        out.push(c.ask(&format!("PTTL {k} {next}")).unwrap());
    }
    let info = c.ask("INFO").unwrap();
    let shared = ["things:", "links:", "islands:", "clock_ms:", "changes:", "position:", "term:"];
    out.extend(info.lines().filter(|l| shared.iter().any(|s| l.starts_with(s))).map(String::from));
    out
}

fn level(leader: &Server, follower: &Server) {
    wait("the follower to catch up", || {
        follower.info("connected") == "1" && follower.info("position") == leader.info("position")
    });
}

const LEADER: [&str; 5] = ["--counters", "flagged", "--hub-limit", "20", "--manual-clock"];

/// The follower restarts, misses traffic, and sees compactions on both sides.
#[test]
fn a_follower_is_the_same_as_its_leader() {
    let [(dir_a, a), (dir_b, b)] = places("same");
    let (mut rng, mut clock) = (Rng(1), 0);
    let mut leader = Server::start(&dir_a, &a, &LEADER);
    let follow = ["--follow", &a, "--manual-clock"];
    let mut follower = None;
    let mut since = 0;
    for round in 0..40 {
        let n = 1 + rng.below(400) as usize;
        let mut c = Client::new(&a).unwrap();
        c.send(&traffic(&mut rng, &mut clock, n)).unwrap();
        // Things can happen while the traffic runs.
        match rng.below(8) {
            0 => drop(follower.take()),
            1 => drop(leader.ask("COMPACT")),
            2 => drop(follower.as_ref().map(|f: &Server| f.ask("COMPACT"))),
            3 => {
                // Too far behind for the log, so it needs a whole copy.
                drop(follower.take());
                leader.ask("COMPACT");
            }
            _ => {}
        }
        for _ in 0..n {
            assert!(!c.answer().unwrap().starts_with('-'));
        }
        if rng.below(8) == 0 {
            leader.kill();
            leader = Server::start(&dir_a, &a, &LEADER);
        }
        if follower.is_none() && rng.below(3) > 0 {
            follower = Some(Server::start(&dir_b, &b, &follow));
        }
        if let Some(f) = &follower {
            level(&leader, f);
            assert_eq!(view(&a), view(&b), "round {round}");
            // The change feed has the same numbers on both.
            let (x, y) = (leader.ask("CHANGES 0 100000"), f.ask("CHANGES 0 100000"));
            let (x, y): (Vec<_>, Vec<_>) = (x.split(' ').collect(), y.split(' ').collect());
            assert_eq!(x[0], y[0]);
            let n = x.len().min(y.len()) - 1;
            assert_eq!(x[x.len() - n..], y[y.len() - n..]);
            let now: u64 = x[0][1..].parse().unwrap();
            assert!(now >= since);
            since = now;
        }
    }
    assert!(since > 1000);
    drop((leader, follower));
    for dir in [dir_a, dir_b] {
        assert!(!std::fs::read_dir(&dir)
            .unwrap()
            .any(|f| { f.unwrap().file_name().to_str().unwrap().starts_with("replaced") }));
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// Three servers. Again and again the leader is killed under load, a follower
/// takes over, and the old leader comes back as a follower.
#[test]
fn confirmed_changes_survive_failover() {
    let places = places::<3>("failover");
    let mut servers: Vec<Server> = Vec::new();
    for (i, (dir, address)) in places.iter().enumerate() {
        let flags = if i == 0 { ["--counters", "flagged"] } else { ["--follow", &places[0].1] };
        servers.push(Server::start(dir, address, &[&flags[..], &["--confirm", "1"]].concat()));
    }
    let mut confirmed: Vec<String> = Vec::new();
    let mut lead = 0;
    for round in 0..10 {
        wait("followers", || servers[lead].info("followers") == "2");
        let told = Mutex::new(Vec::new());
        let stop = AtomicBool::new(false);
        let address = servers[lead].address.clone();
        std::thread::scope(|scope| {
            for w in 0..4 {
                let (told, stop, address) = (&told, &stop, &address);
                scope.spawn(move || {
                    let mut c = Client::new(address).unwrap();
                    for i in 0.. {
                        let pair = format!("r{round}w{w}n{i} r{round}w{w}n{}", i + 1);
                        match c.ask(&format!("LINK {pair}")) {
                            Ok(a) if a.starts_with(':') => told.lock().unwrap().push(pair),
                            _ => break,
                        }
                        if stop.load(SeqCst) {
                            break;
                        }
                    }
                });
            }
            std::thread::sleep(Duration::from_millis(150));
            if round % 3 == 2 {
                // The old leader lives on, as if only we could not reach it.
            } else {
                servers[lead].kill();
            }
            let others: Vec<_> = (0..3).filter(|&i| i != lead).collect();
            let out = Command::new(env!("CARGO_BIN_EXE_archipelago"))
                .arg("failover")
                .args(others.iter().map(|&i| &servers[i].address))
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            stop.store(true, SeqCst);
            let said = String::from_utf8(out.stdout).unwrap();
            let next = others.into_iter().find(|&i| said.starts_with(&servers[i].address)).unwrap();
            if round % 3 == 2 {
                // Nobody confirms its changes any more, so it accepts none.
                wait("the old leader to notice", || servers[lead].info("followers") == "0");
                assert!(servers[lead].ask("LINK x y").starts_with("-NOREPLICAS"));
                assert_eq!(servers[lead].ask(&format!("FOLLOW {}", servers[next].address)), "+OK");
            } else {
                let (dir, address) = &places[lead];
                let flags = ["--follow", &servers[next].address, "--confirm", "1"];
                servers[lead] = Server::start(dir, address, &flags);
            }
            lead = next;
        });
        let told = told.into_inner().unwrap();
        assert!(told.len() > 10, "round {round}: only {} changes", told.len());
        confirmed.extend(told);
        for i in 0..3 {
            if i != lead {
                level_running(&servers[lead], &servers[i]);
            }
            let mut c = Client::new(&servers[i].address).unwrap();
            for pair in &confirmed {
                assert_eq!(c.ask(&format!("LINKED {pair}")).unwrap(), ":1", "server {i}: {pair}");
            }
        }
    }
    println!("{} confirmed changes survived 10 failovers", confirmed.len());
    let names: HashSet<_> = servers.iter().map(|s| s.info("links")).collect();
    assert_eq!(names.len(), 1);
    for s in servers {
        let dir = s.dir.clone();
        drop(s);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// Like `level`, while the leader's clock keeps writing.
fn level_running(leader: &Server, follower: &Server) {
    let goal: u64 = leader.info("position").parse().unwrap();
    wait("the follower to catch up", || {
        follower.info("connected") == "1"
            && follower.info("term") == leader.info("term")
            && follower.info("position").parse::<u64>().unwrap() >= goal
    });
}

#[test]
fn a_server_knows_whom_not_to_follow() {
    let [(dir_a, a), (dir_b, b), (dir_c, c)] = places("wrong");
    let leader = Server::start(&dir_a, &a, &[&LEADER[..], &["--sync", "everysec"]].concat());
    let follower = Server::start(&dir_b, &b, &["--follow", &a, "--manual-clock"]);
    assert_eq!(leader.ask("LINK a b"), ":1");
    level(&leader, &follower);
    assert!(follower.ask("LINK a c").starts_with("-READONLY"));
    assert!(follower.ask("LINK a b EX 5").starts_with("-READONLY"));
    assert_eq!(follower.ask("CONNECTED a b"), ":1");

    // Another database, however short its log.
    let stranger = Server::start(&dir_c, &c, &LEADER);
    stranger.ask("LINK mine alone");
    stranger.ask(&format!("FOLLOW {a}"));
    std::thread::sleep(Duration::from_millis(700));
    assert_eq!(
        (stranger.info("connected"), stranger.ask("LINKED mine alone")),
        ("0".into(), ":1".into())
    );

    // After a promotion both sides go on. The newer one refuses the older one,
    // and the older one takes over what the newer one has.
    assert_eq!(follower.ask("PROMOTE"), ":2");
    assert_eq!(follower.ask("LINK new leader"), ":1");
    assert_eq!(leader.ask("LINK old leader"), ":1");
    follower.ask(&format!("FOLLOW {a}"));
    std::thread::sleep(Duration::from_millis(700));
    assert_eq!(
        (follower.info("connected"), follower.ask("LINKED new leader")),
        ("0".into(), ":1".into())
    );
    follower.ask("PROMOTE");
    leader.ask(&format!("FOLLOW {b}"));
    level(&follower, &leader);
    assert_eq!(view(&a), view(&b));
    assert_eq!(
        (leader.ask("LINKED old leader"), leader.ask("LINKED new leader")),
        (":0".into(), ":1".into())
    );
    let kept = |f: std::io::Result<std::fs::DirEntry>| {
        f.unwrap().file_name().to_str().unwrap().starts_with("replaced")
    };
    assert_eq!(std::fs::read_dir(&dir_a).unwrap().map(kept).filter(|k| *k).count(), 2);
    drop((leader, follower, stranger));
    for dir in [dir_a, dir_b, dir_c] {
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// A leader that lost the end of its log and went on differs from a follower
/// that has that end. The follower must notice, and must not win a failover.
#[test]
fn a_lost_tail_is_noticed() {
    let [(dir_a, a), (dir_b, b), (dir_c, c)] = places("tail");
    let mut leader = Server::start(&dir_a, &a, &LEADER);
    let flags = ["--follow", &a, "--manual-clock"];
    let mut long = Server::start(&dir_b, &b, &flags);
    leader.ask("LINK a b");
    for i in 0..50 {
        leader.ask(&format!("LINK lost{i} b"));
    }
    level(&leader, &long);
    leader.kill();
    long.kill();
    // As after a power failure, with a disk that had not finished.
    let log = std::fs::OpenOptions::new().write(true).open(dir_a.join("log-0")).unwrap();
    log.set_len(200).unwrap();
    let leader = Server::start(&dir_a, &a, &LEADER);
    leader.ask("LINK after b");
    let short = Server::start(&dir_c, &c, &flags);
    level(&leader, &short);
    assert_eq!(leader.ask("LINKED lost49 b"), ":0");

    // Both followers are up, but the one with the longer log has the older one.
    let long_away = Server::start(&dir_b, &b, &["--follow", "127.0.0.1:1", "--manual-clock"]);
    let number = |s: &Server| s.info("position").parse::<u64>().unwrap();
    assert!(number(&long_away) > number(&short));
    let out = Command::new(env!("CARGO_BIN_EXE_archipelago")).args(["failover", &b, &c]).output();
    assert!(String::from_utf8(out.unwrap().stdout).unwrap().starts_with(&c));
    level(&short, &long_away);
    assert_eq!(view(&b), view(&c));
    assert_eq!(long_away.ask("LINKED after b"), ":1");
    drop((leader, short, long_away, long));
    for dir in [dir_a, dir_b, dir_c] {
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn without_enough_followers_nothing_is_accepted() {
    let [(dir_a, a), (dir_b, b)] = places("few");
    let leader = Server::start(&dir_a, &a, &["--confirm", "1"]);
    assert!(leader.ask("LINK a b").starts_with("-NOREPLICAS"));
    assert_eq!(leader.ask("LINKED a b"), ":0");
    let follower = Server::start(&dir_b, &b, &["--follow", &a]);
    wait("the follower", || leader.info("followers") == "1");
    assert_eq!(leader.ask("LINK a b EX 60"), ":1");
    assert_eq!(leader.ask("LINK a b EX 90"), ":0");
    // What has been confirmed can be read there at once.
    assert_eq!(follower.ask("LINKED a b"), ":1");
    // Without its leader, a follower's clock and log stand still.
    drop(leader);
    wait("the follower to notice", || follower.info("connected") == "0");
    let before = (follower.info("clock_ms"), follower.info("position"));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(before, (follower.info("clock_ms"), follower.info("position")));
    assert_ne!(before.0, "0");
    // Once it leads, time goes on.
    follower.ask("PROMOTE");
    wait("time to go on", || follower.info("clock_ms") != before.0);
    drop(follower);
    for dir in [dir_a, dir_b] {
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// The follower hangs while the leader writes megabytes and compacts twice.
#[test]
fn a_follower_that_hangs_catches_up() {
    let [(dir_a, a), (dir_b, b)] = places("hangs");
    let leader = Server::start(&dir_a, &a, &[&LEADER[..], &["--sync", "everysec"]].concat());
    let flags = ["--follow", &a, "--manual-clock", "--sync", "everysec"];
    let follower = Server::start(&dir_b, &b, &flags);
    leader.ask("LINK k1 k2");
    level(&leader, &follower);
    let signal = |what: &str| {
        let id = follower.process.id().to_string();
        assert!(Command::new("kill").args([what, &id]).status().unwrap().success());
    };
    for compactions in [0, 1, 2] {
        signal("-STOP");
        for part in 0..3 {
            let mut c = Client::new(&a).unwrap();
            for batch in 0..200 {
                let link =
                    |i| format!("LINK c{compactions}p{part}b{batch}i{i} k{} EX 9\r\n", i % 300);
                c.send(&(0..1000).map(link).collect::<String>()).unwrap();
                (0..1000).for_each(|_| assert!(c.answer().unwrap().starts_with(':')));
            }
            if part < compactions {
                leader.ask("COMPACT");
            }
        }
        signal("-CONT");
        level(&leader, &follower);
        assert_eq!(view(&a), view(&b), "{compactions} compactions");
    }
    drop((leader, follower));
    for dir in [dir_a, dir_b] {
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// A leader that was replaced can have started many times since.
#[test]
fn the_newest_term_wins_a_failover() {
    let [(dir_a, a), (dir_b, b)] = places("term");
    let old = Server::start(&dir_a, &a, &LEADER);
    let new = Server::start(&dir_b, &b, &["--follow", &a, "--manual-clock"]);
    level(&old, &new);
    new.ask("PROMOTE");
    new.ask("LINK new leader");
    drop(old);
    for _ in 0..4 {
        let old = Server::start(&dir_a, &a, &LEADER);
        old.ask("LINK old leader");
    }
    let nowhere = ["--follow", "127.0.0.1:1", "--manual-clock"];
    let old = Server::start(&dir_a, &a, &nowhere);
    new.ask("FOLLOW 127.0.0.1:1");
    let number = |s: &Server| s.info("branches").parse::<u64>().unwrap();
    assert!(number(&old) > number(&new));
    let out = Command::new(env!("CARGO_BIN_EXE_archipelago")).args(["failover", &a, &b]).output();
    assert!(String::from_utf8(out.unwrap().stdout).unwrap().starts_with(&b));
    level(&new, &old);
    assert_eq!(
        (old.ask("LINKED new leader"), old.ask("LINKED old leader")),
        (":1".into(), ":0".into())
    );
    drop((old, new));
    for dir in [dir_a, dir_b] {
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// Kills a server at random moments while it compacts all the time.
#[test]
fn nothing_is_lost_while_compacting() {
    let [(dir, address)] = places("compacting");
    let mut told = 0;
    let mut generations = HashSet::new();
    for round in 0..12 {
        let mut server =
            Server::start(&dir, &address, &["--sync", "everysec", "--compact-mb", "0"]);
        for k in 0..told {
            assert_eq!(server.ask(&format!("LINKED r{k} s{k}")), ":1", "round {round}: {k}");
        }
        let stop = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                // Lots of short-lived links, so that each compaction takes a while.
                let Ok(mut c) = Client::new(&address) else { return };
                for i in 0.. {
                    let link = |j| format!("LINK x{i}y{j} x{i}y{} PX 300\r\n", j + 1);
                    let batch: String = (0..500).map(link).collect();
                    if stop.load(SeqCst) || c.send(&batch).is_err() {
                        break;
                    }
                    if (0..500).any(|_| c.answer().is_err()) {
                        break;
                    }
                }
            });
            scope.spawn(|| {
                let Ok(mut c) = Client::new(&address) else { return };
                while c.ask("COMPACT").is_ok_and(|a| a == ":0") {}
            });
            let mut c = Client::new(&address).unwrap();
            for _ in 0..20 {
                assert_eq!(c.ask(&format!("LINK r{told} s{told}")).unwrap(), ":1");
                // Once this returns, everything before it is on disk.
                assert_eq!(c.ask("COMPACT").unwrap(), ":0");
                told += 1;
                if told % 20 == round {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(3 * round as u64));
            server.kill();
            stop.store(true, SeqCst);
        });
        let snapshots = std::fs::read_dir(&dir).unwrap().filter_map(|f| {
            f.unwrap().file_name().to_str()?.strip_prefix("snapshot-")?.parse::<u64>().ok()
        });
        generations.extend(snapshots);
    }
    assert!(generations.into_iter().max() > Some(50));
    std::fs::remove_dir_all(dir).unwrap();
}

/// The server compacts by itself, and a follower keeps up with that.
#[test]
fn the_log_stays_small() {
    let [(dir_a, a), (dir_b, b)] = places("small");
    let quick = ["--sync", "everysec", "--compact-mb", "1", "--manual-clock"];
    let leader = Server::start(&dir_a, &a, &quick);
    let follower = Server::start(&dir_b, &b, &[&quick[..], &["--follow", &a]].concat());
    let mut c = Client::new(&a).unwrap();
    let mut sent = 0;
    while sent < 300_000 || leader.info("position").parse::<u64>().unwrap() < 9 << 20 {
        let link =
            |i| format!("LINK k{} k{} PX 9\r\n", (sent + i) % 5000, (sent + i) % 4999 + 5000);
        c.send(&(0..1000).map(link).collect::<String>()).unwrap();
        (0..1000).for_each(|_| assert!(c.answer().unwrap().starts_with(':')));
        sent += 1000;
        c.ask(&format!("ADVANCE {}", sent / 1000)).unwrap();
    }
    level(&leader, &follower);
    for s in [&leader, &follower] {
        wait("a compaction", || s.info("log_bytes").parse::<u64>().unwrap() < 2 << 20);
        assert!(s.info("position").parse::<u64>().unwrap() > 8 << 20);
    }
    assert_eq!(view(&a), view(&b));
    drop((leader, follower));
    for dir in [dir_a, dir_b] {
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn links_and_paths_can_be_listed() {
    let [(dir, address)] = places("lists");
    let server = Server::start(&dir, &address, &["--hub-limit", "3", "--manual-clock"]);
    for pair in ["a b", "b c PX 50", "c d", "a wifi", "d wifi", "x wifi", "y wifi"] {
        server.ask(&format!("LINK {pair}"));
    }
    assert_eq!(
        server.ask("LINKS b 10").split(' ').collect::<HashSet<_>>(),
        HashSet::from(["a", ":-1", "c", ":50"])
    );
    assert_eq!(server.ask("LINKS b 1").split(' ').count(), 2);
    assert_eq!(server.ask("LINKS nobody 10"), "");
    // The shorter way through the hub does not count.
    assert_eq!(
        (server.ask("HUB wifi"), server.ask("PATH a d 100")),
        (":1".into(), "a b c d".into())
    );
    assert_eq!(server.ask("PATH x a 100"), "");
    assert!(server.ask("PATH a d 1").starts_with("-ERR"));
    server.ask("ADVANCE 50");
    assert_eq!(server.ask("PATH a d 100"), "");
    server.ask("UNLINK c d");
    assert_eq!(server.ask("ISLAND c"), "", "nothing is left of it");
    drop(server);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Three shards and a coordinator, with links that several shards hold. Servers
/// are killed at random and come back. The islands must be those of all links
/// that any shard has.
#[test]
fn shards_together_have_the_islands_of_the_whole() {
    let places = places::<4>("shards");
    let address = places[3].1.clone();
    let flags = |i: usize| -> Vec<String> {
        let number = i.to_string();
        let all = if i == 3 {
            vec!["--shards", "3", "--counters", "flagged", "--manual-clock"]
        } else {
            vec!["--coordinator", &address, "--shard", &number, "--manual-clock"]
        };
        all.into_iter().map(String::from).collect()
    };
    let start = |i: usize| {
        let flags = flags(i);
        let flags: Vec<&str> = flags.iter().map(|s| &**s).collect();
        Server::start(&places[i].0, &places[i].1, &flags)
    };
    let mut servers: Vec<Server> = (0..4).map(start).collect();
    let settled = |servers: &[Server]| {
        wait("the coordinator to know everything", || {
            servers[3].info("shards_complete") == "3"
                && servers[..3].iter().all(|s| {
                    s.info("coordinator_connected") == "1" && s.info("coordinator_behind") == "0"
                })
        });
    };
    settled(&servers);
    let mut rng = Rng(5);
    let mut held: Vec<HashMap<(u64, u64), u64>> = vec![HashMap::new(); 3];
    let mut clock = 0;
    let n = 120;
    let mut last = 0;
    for round in 0..60 {
        for (i, held) in held.iter_mut().enumerate() {
            let mut commands = String::new();
            let count = 1 + rng.below(60);
            for _ in 0..count {
                let a = rng.below(n);
                let b = (a + 1 + rng.below(6)) % n;
                let pair = (a.min(b), a.max(b));
                if rng.below(4) == 0 {
                    held.remove(&pair);
                    commands += &format!("UNLINK k{a} k{b}\r\n");
                } else {
                    let life = 1 + rng.below(100);
                    let until = held.entry(pair).or_insert(0);
                    *until = (clock + life).max(*until);
                    commands += &format!("LINK k{b} k{a} PX {life}\r\n");
                }
            }
            let mut c = Client::new(&servers[i].address).unwrap();
            c.send(&commands).unwrap();
            for _ in 0..count {
                assert!(c.answer().unwrap().starts_with(':'));
            }
        }
        clock += 1 + rng.below(30);
        for (i, held) in held.iter_mut().enumerate() {
            servers[i].ask(&format!("ADVANCE {clock}"));
            held.retain(|_, until| *until > clock);
        }
        if rng.below(3) == 0 {
            let i = rng.below(4) as usize;
            servers[i].kill();
            if rng.below(2) == 0 && i < 3 {
                // Its links expire while it is away, so its forest will differ.
                clock += 40;
                for j in (0..3).filter(|&j| j != i) {
                    servers[j].ask(&format!("ADVANCE {clock}"));
                    held[j].retain(|_, until| *until > clock);
                }
            }
            if i == 3 {
                // Forests change while nobody listens. No answer comes in time.
                clock += 40;
                for s in &servers[..3] {
                    let mut c = Client::new(&s.address).unwrap();
                    c.send(&format!("ADVANCE {clock}\r\n")).unwrap();
                    wait("the clock", || s.info("clock_ms") == clock.to_string());
                }
                held.iter_mut().for_each(|h| h.retain(|_, until| *until > clock));
            }
            servers[i] = start(i);
            settled(&servers);
            if i < 3 {
                servers[i].ask(&format!("ADVANCE {clock}"));
                held[i].retain(|_, until| *until > clock);
            }
        }
        settled(&servers);

        // The islands of the union, by search.
        let mut near: HashMap<u64, Vec<u64>> = HashMap::new();
        for &(a, b) in held.iter().flat_map(HashMap::keys) {
            near.entry(a).or_default().push(b);
            near.entry(b).or_default().push(a);
        }
        let mut c = Client::new(&address).unwrap();
        let mut seen = HashSet::new();
        for v in 0..n {
            let row = c.ask(&format!("ISLAND k{v}")).unwrap();
            if !near.contains_key(&v) {
                assert_eq!(row, "", "round {round}: k{v}");
                continue;
            }
            if !seen.insert(v) {
                continue;
            }
            let mut island = vec![v];
            let mut i = 0;
            while i < island.len() {
                let next: Vec<u64> =
                    near[&island[i]].iter().copied().filter(|w| seen.insert(*w)).collect();
                island.extend(next);
                i += 1;
            }
            assert!(
                row.contains(&format!("size :{} ", island.len())),
                "round {round}: k{v}: {row}"
            );
            for w in &island {
                assert_eq!(c.ask(&format!("ISLAND k{w}")).unwrap(), row, "round {round}");
            }
        }
        last = last.max(seen.len());
        // It holds only forests, not every link.
        let all: HashSet<_> = held.iter().flat_map(HashMap::keys).collect();
        assert!(servers[3].info("links").parse::<usize>().unwrap() <= all.len());
    }
    assert!(last > 60);
    assert!(servers[0].ask("ISLAND k1").starts_with("-ERR"));
    assert!(servers[3].ask("LINK a b").starts_with("-ERR"));
    drop(servers);
    for (dir, _) in places {
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// Islands in the coordinator keep their identifiers and nobody sees a split when
/// a shard mends a break by itself, renews links or comes back.
#[test]
fn the_coordinator_hears_only_what_matters() {
    let [(dir_c, c), (dir_s, s)] = places("quiet");
    let coordinator = Server::start(&dir_c, &c, &["--shards", "1", "--manual-clock"]);
    let flags = ["--coordinator", &c, "--shard", "0", "--manual-clock"];
    let mut shard = Server::start(&dir_s, &s, &flags);
    let done = |shard: &Server| {
        wait("the shard to report", || {
            shard.info("coordinator_connected") == "1" && shard.info("coordinator_behind") == "0"
        });
    };
    done(&shard);
    for i in 0..100 {
        assert_eq!(
            shard.ask(&format!("LINK k{i} k{} EX 60", (i + 1) % 100)),
            if i < 99 { ":1" } else { ":0" }
        );
    }
    let row = coordinator.ask("ISLAND k5");
    let (position, changes) = (coordinator.info("position"), coordinator.info("changes"));
    for i in 0..100 {
        shard.ask(&format!("LINK k{i} k{} EX 90", (i + 1) % 100));
    }
    assert_eq!(coordinator.info("position"), position, "renewals stay in the shard");
    // One link of the ring goes, and the spare takes its place.
    assert_eq!(shard.ask("UNLINK k40 k41"), ":0");
    assert_eq!(coordinator.ask("PATH k40 k41 1000").split(' ').count(), 100);
    shard.kill();
    shard = Server::start(&dir_s, &s, &flags);
    done(&shard);
    assert_eq!((coordinator.ask("ISLAND k5"), coordinator.info("changes")), (row, changes));
    let (mut to, mut from) = (Client::new(&s).unwrap(), Client::new(&c).unwrap());
    for i in 0..300 {
        // What a shard has confirmed is known here.
        to.ask(&format!("LINK x{i} y{i}")).unwrap();
        assert_eq!(from.ask(&format!("CONNECTED x{i} y{i}")).unwrap(), ":1");
    }
    assert_eq!(shard.ask("UNLINK k70 k71"), ":1");
    assert_eq!(coordinator.ask("CONNECTED k40 k41"), ":0");
    drop((shard, coordinator));
    for dir in [dir_c, dir_s] {
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn links_of_a_shard_expire_in_the_coordinator() {
    let [(dir_c, c), (dir_s, s)] = places("expire");
    let coordinator = Server::start(&dir_c, &c, &["--shards", "1"]);
    let shard = Server::start(&dir_s, &s, &["--coordinator", &c, "--shard", "0"]);
    wait("the shard", || shard.info("coordinator_connected") == "1");
    assert_eq!(shard.ask("LINK a b PX 150"), ":1");
    assert_eq!(coordinator.ask("CONNECTED a b"), ":1");
    wait("the link to expire", || coordinator.ask("CONNECTED a b") == ":0");
    // Without its coordinator, a shard renews but confirms nothing new.
    assert_eq!(shard.ask("LINK a c EX 60"), ":1");
    drop(coordinator);
    assert_eq!(shard.ask("LINK a c EX 90"), ":0");
    assert!(Client::new(&s).unwrap().ask("LINK a d EX 60").is_err());
    drop(shard);
    for dir in [dir_c, dir_s] {
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// While tens of thousands of links expire at the same moment, others get their
/// answers, links can still be renewed, and a follower ends up the same.
#[test]
fn a_mass_expiry_lets_others_in() {
    let [(dir_a, a), (dir_b, b)] = places("mass");
    let leader = Server::start(&dir_a, &a, &["--counters", "flagged", "--sync", "everysec"]);
    let follower = Server::start(&dir_b, &b, &["--follow", &a, "--sync", "everysec"]);
    let mut c = Client::new(&a).unwrap();
    let side = 150;
    let begin = Instant::now();
    let mut count = 0;
    let mut commands = String::new();
    for x in 0..side {
        for y in 0..side {
            for (p, q) in [(x + 1, y), (x, y + 1), (x + 1, y + 1)] {
                if p < side && q < side {
                    let left = 4000u64.saturating_sub(begin.elapsed().as_millis() as u64).max(1);
                    commands += &format!("LINK {x}:{y} {p}:{q} PX {left}\r\n");
                    count += 1;
                    if count % 500 == 0 {
                        c.send(&std::mem::take(&mut commands)).unwrap();
                        (0..500).for_each(|_| drop(c.answer().unwrap()));
                    }
                }
            }
        }
    }
    c.send(&commands).unwrap();
    (0..count % 500).for_each(|_| drop(c.answer().unwrap()));
    assert_eq!(c.ask("LINK safe sound").unwrap(), ":1");
    let mut slowest = Duration::ZERO;
    let mut answers = 0;
    while leader.info("links") != "1" {
        for _ in 0..50 {
            let t = Instant::now();
            assert_eq!(c.ask("CONNECTED safe sound").unwrap(), ":1");
            slowest = slowest.max(t.elapsed());
            answers += 1;
        }
        assert!(begin.elapsed() < Duration::from_secs(20));
    }
    println!("{count} links went; {answers} answers meanwhile, the slowest took {slowest:?}");
    level_running(&leader, &follower);
    wait("the follower", || follower.info("links") == "1");
    assert_eq!((follower.info("things"), follower.info("islands")), ("2".into(), "1".into()));
    assert_eq!(follower.info("changes"), leader.info("changes"));
    drop((leader, follower));
    for dir in [dir_a, dir_b] {
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// A shard and a coordinator are both replaced by their followers.
#[test]
fn shards_and_coordinators_fail_over() {
    let [(dir_c, c), (dir_d, d), (dir_s, s), (dir_t, t)] = places("both");
    let coordinator = Server::start(&dir_c, &c, &["--shards", "1", "--counters", "flagged"]);
    let spare = Server::start(&dir_d, &d, &["--shards", "1", "--follow", &c]);
    let flags = ["--coordinator", &c, "--shard", "0"];
    let shard = Server::start(&dir_s, &s, &flags);
    let twin = Server::start(&dir_t, &t, &[&flags[..], &["--follow", &s]].concat());
    wait("the shard", || shard.info("coordinator_connected") == "1");
    for i in 0..50 {
        assert_eq!(shard.ask(&format!("LINK k{i} k{} EX 90", i + 1)), ":1");
    }
    coordinator.ask("ADD k7 flagged 3");
    let row = coordinator.ask("ISLAND k0");
    assert!(row.contains("size :51 flagged :3"), "{row}");
    level_running(&coordinator, &spare);
    level_running(&shard, &twin);

    drop(shard);
    assert_eq!(twin.ask("PROMOTE"), ":2");
    wait("the new shard", || twin.info("coordinator_connected") == "1");
    assert_eq!(twin.ask("UNLINK k30 k31"), ":1");
    assert_eq!(coordinator.ask("CONNECTED k0 k50"), ":0");
    assert_eq!(coordinator.info("links"), "49");
    level_running(&coordinator, &spare);

    drop(coordinator);
    assert_eq!(spare.ask("PROMOTE"), ":2");
    assert_eq!(twin.ask(&format!("COORDINATOR {d}")), "+OK");
    wait("the new coordinator", || spare.info("shards_complete") == "1");
    assert_eq!(twin.ask("LINK k30 k31"), ":1");
    // Neither has every link, so neither may answer this.
    assert!(twin.ask("NEAR k30 1 100").starts_with("-ERR no server"));
    assert!(spare.ask("NEAR k30 1 100").starts_with("-ERR no server"));
    assert_eq!(spare.ask("ISLAND k50"), spare.ask("ISLAND k0"));
    assert!(spare.ask("ISLAND k0").contains("size :51 flagged :3"));
    drop((spare, twin));
    for dir in [dir_c, dir_d, dir_s, dir_t] {
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// Sends commands on one connection and returns the answers.
fn talk(address: &str, commands: &[&str]) -> Vec<String> {
    let mut client = Client::new(address).unwrap();
    commands.iter().map(|c| client.ask(c).unwrap()).collect()
}

#[test]
fn conditions_and_transactions_over_the_network() {
    let [(d1, a1), (d2, a2)] = places("transactions");
    let flags = ["--counters", "exposed,secret", "--manual-clock"];
    let mut leader = Server::start(&d1, &a1, &flags);
    let follower = Server::start(&d2, &a2, &["--follow", &a1, "--manual-clock"]);

    // A rule about what may never be connected.
    leader.ask("SET web exposed 1");
    leader.ask("SET payroll secret 1");
    let rule = "IF exposed = 0";
    assert_eq!(leader.ask(&format!("LINK payroll db EX 9 {rule}")), ":1");
    assert_eq!(leader.ask(&format!("LINK db web EX 9 {rule}")), "nil");
    assert_eq!(leader.ask("CONNECTED payroll web"), ":0");
    assert_eq!(leader.ask("LINKED db web"), ":0");
    assert_eq!(leader.ask("CHECK db exposed = 0 size <= 2"), ":1");
    assert_eq!(leader.ask("CHECK db size >= 3"), ":0");
    assert_eq!(leader.ask("CHECK nothing size = 0"), ":1");
    // Renewals have to follow it, too.
    assert_eq!(leader.ask("LINK db payroll EX 20 IF size <= 2"), ":0");
    assert_eq!(leader.ask("PTTL db payroll"), ":20000");
    assert_eq!(leader.ask("LINK db payroll EX 30 IF size <= 1"), "nil");
    assert_eq!(leader.ask("PTTL db payroll"), ":20000");
    for wrong in ["IF", "IF size <= x", "IF size < 3", "IF size <=", "IF nothing = 1", "FOR 3"] {
        assert!(leader.ask(&format!("LINK db web EX 9 {wrong}")).starts_with("-ERR"), "{wrong}");
    }

    // Doing it twice is the same as doing it once.
    assert_eq!(talk(&a1, &["SET web exposed 5", "SET web exposed 5"]), [":0", ":0"]);
    assert!(leader.ask("ISLAND web").contains("exposed :5"));
    assert_eq!(leader.ask("SET web exposed 7 IF exposed <= 6"), "nil");
    assert_eq!(leader.ask("ADD web exposed -4 IF exposed >= 1"), ":0");

    // A transaction, with questions in between.
    let got = talk(
        &a1,
        &["MULTI", "LINK a b", "LINK b c", "CONNECTED a c", "UNLINK a b", "CONNECTED a c", "EXEC"],
    );
    assert_eq!(got[..2], ["+OK", "+QUEUED"]);
    assert_eq!(got[6], ":1 :1 :1 :1 :0");
    assert_eq!(leader.ask("CONNECTED b c"), ":1");
    assert!(leader.ask("ISLAND a").is_empty(), "nothing holds it");

    // One that fails leaves nothing behind, whatever the reason.
    level(&leader, &follower);
    let before = (view(&a1), leader.info("position"), leader.ask("CHANGES 0 1000"));
    let nothing = talk(&a1, &["MULTI", "LINK a b", "SET a secret 3", "CHECK a size <= 1", "EXEC"]);
    assert_eq!(nothing[4], "nil");
    let nothing = talk(&a1, &["MULTI", "LINK a b", "LINK a web IF size <= 2", "EXEC"]);
    assert_eq!(nothing[3], "nil");
    let nothing = talk(&a1, &["MULTI", "UNLINK b c", "LINK x x", "EXEC"]);
    assert!(nothing[3].starts_with("-ERR command 2: cannot link"), "{nothing:?}");
    let nothing = talk(&a1, &["MULTI", "UNLINK b c", "MEMBERS b x", "EXEC"]);
    assert!(nothing[3].starts_with("-ERR command 2: \"x\" is not"), "{nothing:?}");
    let nothing = talk(&a1, &["MULTI", "UNLINK b c", "COMPACT", "EXEC"]);
    assert!(nothing[2].starts_with("-ERR") && nothing[3].starts_with("-EXECABORT"));
    assert_eq!(talk(&a1, &["MULTI", "UNLINK b c", "DISCARD", "EXEC"])[2], "+OK");
    talk(&a1, &["MULTI", "UNLINK b c"]); // It hangs up.
    let dry = ["MULTI DRY", "UNLINK b c", "CONNECTED b c", "ISLAND payroll", "EXEC"];
    let tried = talk(&a1, &dry);
    assert!(tried[4].starts_with(":1 :0 id"), "{tried:?}");
    assert_eq!(before, (view(&a1), leader.info("position"), leader.ask("CHANGES 0 1000")));

    // A follower can try things out, and stays the same as its leader.
    assert_eq!(talk(&a2, &dry)[4], tried[4]);
    assert!(talk(&a2, &["MULTI", "UNLINK b c", "EXEC"])[2].starts_with("-READONLY"));
    let mut rng = Rng(5);
    let mut clock = 0;
    for _ in 0..20 {
        let calls = traffic(&mut rng, &mut clock, 100);
        let calls = calls.lines().filter(|c| !c.starts_with("ADVANCE") && !c.starts_with("ADD"));
        let mut trial = vec!["MULTI DRY"];
        trial.extend(calls.clone());
        trial.push("EXEC");
        let tried = talk(&a2, &trial).pop().unwrap();
        trial[0] = "MULTI";
        assert_eq!(talk(&a1, &trial).pop().unwrap(), tried, "it said so");
        leader.ask(&format!("ADVANCE {clock}"));
        level(&leader, &follower);
    }

    // It survives a crash whole.
    let before = view(&a1);
    leader.kill();
    let leader = Server::start(&d1, &a1, &flags);
    // Only the log has grown, since a server notes that it leads.
    let data = |mut v: Vec<String>| {
        v.retain(|l| !l.starts_with("position:"));
        v
    };
    assert_eq!(data(view(&a1)), data(before));
    drop(leader);
}

/// A change is confirmed before its client hears of it, whatever the client has
/// sent along with it.
#[test]
fn nothing_is_answered_before_it_is_confirmed() {
    let [(d1, a1), (d2, a2)] = places("before-confirmed");
    let leader = Server::start(&d1, &a1, &["--manual-clock", "--confirm", "1"]);
    let follower = Server::start(&d2, &a2, &["--follow", &a1, "--manual-clock"]);
    level(&leader, &follower);
    leader.ask("LINK a b");
    let id = follower.process.id().to_string();
    let signal =
        |what: &str| assert!(Command::new("kill").args([what, &id]).status().unwrap().success());
    signal("-STOP");
    for (i, along) in ["PING", "COMPACT", "COORDINATOR x"].into_iter().enumerate() {
        let mut client = Client::new(&a1).unwrap();
        client.send(&format!("LINK c d{i}\r\n{along}\r\n")).unwrap();
        assert!(client.answer().is_err(), "{along}: the follower cannot have it");
    }
    signal("-CONT");
    drop((leader, follower));
    for dir in [d1, d2] {
        std::fs::remove_dir_all(dir).unwrap();
    }
}
