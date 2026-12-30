//! Simulations of three workloads against Archipelago and other databases.
//! `run.sh` starts the databases and calls this.
mod labels;
mod social;
mod stores;
mod world;

use std::time::{Duration, Instant};
use stores::*;
use world::{Call, World, FOREVER};

/// Ends a slow system's run early. What it did finish is still compared.
const BUDGET: Duration = Duration::from_secs(20);

struct Times(Vec<u64>);
impl Times {
    fn us(&mut self, q: f64) -> f64 {
        self.0.sort_unstable();
        self.0.get(((self.0.len().max(1) - 1) as f64 * q) as usize).map_or(0.0, |&n| n as f64 / 1e3)
    }
    fn mean(&self) -> f64 {
        self.0.iter().sum::<u64>() as f64 / self.0.len().max(1) as f64 / 1e3
    }
}

fn run(store: &mut dyn Store, w: &World, answers: &mut Vec<(i64, i64)>) {
    store.load(w);
    let (mut checks, mut writes) = (Times(vec![]), Times(vec![]));
    let begin = Instant::now();
    let mut done = 0;
    for call in &w.calls {
        let t = Instant::now();
        let mut answer = None;
        match *call {
            Call::Link(a, b, until) => store.link(a, b, until),
            Call::Unlink(a, b) => store.unlink(a, b),
            Call::Clock(now) => store.clock(now),
            Call::Check(v) => answer = Some(store.check(v)),
        }
        let ns = t.elapsed().as_nanos() as u64;
        done += 1;
        match answer {
            None => writes.0.push(ns),
            Some(got) => {
                let n = checks.0.len();
                checks.0.push(ns);
                match answers.get(n) {
                    Some(want) => assert_eq!(got, *want, "{} is wrong at check {n}", store.name()),
                    None => answers.push(got),
                }
            }
        }
        if begin.elapsed() > BUDGET {
            break;
        }
    }
    let secs = begin.elapsed().as_secs_f64();
    println!(
        "| {} | {:.0} | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} | {:.1}% |",
        store.name(),
        done as f64 / secs,
        checks.us(0.5),
        checks.us(0.99),
        checks.mean(),
        writes.mean(),
        writes.us(0.999),
        writes.us(1.0),
        100.0 * done as f64 / w.calls.len() as f64
    );
}

fn table(w: &World, stores: Vec<Box<dyn Store>>) {
    let mut answers = Vec::new();
    println!("\n### {}\n", w.name);
    println!(
        "{} things, {} links at the start, {} calls.\n",
        w.things,
        w.start.len(),
        w.calls.len()
    );
    println!("| System | calls/s | check p50 us | check p99 us | check mean us | write mean us | write p99.9 us | write max us | finished |");
    println!("|---|---|---|---|---|---|---|---|---|");
    for mut s in stores {
        run(&mut *s, w, &mut answers);
    }
    let mut sizes: Vec<i64> = answers.iter().map(|a| a.0).collect();
    sizes.sort_unstable();
    println!(
        "\nIsland size over {} checks: median {}, mean {:.0}, largest {}.",
        sizes.len(),
        sizes[sizes.len() / 2],
        sizes.iter().sum::<i64>() as f64 / sizes.len() as f64,
        sizes.last().unwrap()
    );
}

/// One main link between two halves fails and returns, at growing sizes.
fn scaling() {
    println!("\n### A main link fails and returns\n");
    println!("Two halves joined by one link. Mean time to remove it and add it back, in us.\n");
    println!("| Things | Archipelago | Labels |");
    println!("|---|---|---|");
    for power in [10, 12, 14, 16, 18, 20] {
        let n = 1usize << power;
        let (w, half) = halves(n);
        let mut row = Vec::new();
        let stores: [Box<dyn Store>; 2] =
            [Box::new(InProcess::new("")), Box::new(LabelStore::new(true))];
        for mut s in stores {
            s.load(&w);
            let (t, mut flaps) = (Instant::now(), 0);
            while t.elapsed() < Duration::from_secs(1) {
                s.unlink(0, half);
                assert_eq!(s.check(0), (half as i64, 1));
                s.link(0, half, FOREVER);
                assert_eq!(s.check(half), (n as i64, 1));
                flaps += 1;
            }
            row.push(t.elapsed().as_secs_f64() * 1e6 / flaps as f64);
        }
        println!("| {n} | {:.1} | {:.1} |", row[0], row[1]);
    }
}

/// The same, between servers, at one size.
fn main_link(mut stores: Vec<Box<dyn Store>>) {
    let n = 100_000;
    println!("\n### A main link fails and returns, over the network\n");
    println!("{n} things in two halves. Mean time for one removal or return, in ms.\n");
    println!("| System | ms | times measured |\n|---|---|---|");
    let (w, half) = halves(n);
    for s in &mut stores {
        s.load(&w);
        let (t, mut flaps) = (Instant::now(), 0);
        while t.elapsed() < Duration::from_secs(5) {
            s.unlink(0, half);
            assert_eq!(s.check(0), (half as i64, 1));
            s.link(0, half, FOREVER);
            assert_eq!(s.check(half), (n as i64, 1));
            flaps += 1;
        }
        let ms = t.elapsed().as_secs_f64() * 1e3 / (2 * flaps) as f64;
        println!("| {} | {ms:.3} | {} |", s.name(), 2 * flaps);
    }
}

/// A quarter of a mesh stops renewing, and its links all expire at once.
fn dark(mut stores: Vec<Box<dyn Store>>) {
    let side = 200;
    let mut rng = world::Rng(3);
    let mut start = Vec::new();
    let inside = |v: usize| v / side < side / 2 && v % side < side / 2;
    for v in 0..side * side {
        let (x, y) = (v / side, v % side);
        for (ok, w) in [
            (y + 1 < side, v + 1),
            (x + 1 < side, v + side),
            (x + 1 < side && y + 1 < side, v + side + 1),
            (x + 1 < side && y > 0, v + side - 1),
        ] {
            if ok {
                let until = if inside(v) || inside(w) { 1_000 } else { 1_000_000 };
                start.push((v as u32, w as u32, until));
            }
        }
    }
    (1..start.len()).rev().for_each(|i| start.swap(i, rng.below(i + 1)));
    let lost = start.iter().filter(|l| l.2 == 1_000).count();
    println!("\n### A site goes dark\n");
    println!(
        "{} devices in a mesh. {lost} of {} links expire at once.\n",
        side * side,
        start.len()
    );
    println!(
        "| System | first right answer after, ms | each answer after that, ms |\n|---|---|---|"
    );
    let things = side * side;
    let last = things as u32 - 1;
    let w = World { name: "", things, marked: vec![last], start, start_clock: 1, calls: vec![] };
    let want = ((things - side * side / 4) as i64, 1);
    for s in &mut stores {
        s.load(&w);
        assert_eq!(s.check(last), (things as i64, 1));
        let t = Instant::now();
        s.clock(1_000);
        assert_eq!(s.check(last), want, "{}", s.name());
        let first = t.elapsed().as_secs_f64() * 1e3;
        let t = Instant::now();
        (0..20).for_each(|_| assert_eq!(s.check(last), want));
        println!("| {} | {first:.1} | {:.3} |", s.name(), t.elapsed().as_secs_f64() * 1e3 / 20.0);
    }
}

fn halves(n: usize) -> (World, u32) {
    let mut rng = world::Rng(n as u64);
    let half = n / 2;
    let mut start = Vec::new();
    for h in [0, half] {
        for i in 1..half {
            start.push(((h + rng.below(i)) as u32, (h + i) as u32, FOREVER));
        }
    }
    start.push((0, half as u32, FOREVER));
    let w = World { name: "", things: n, marked: vec![0], start, start_clock: 1, calls: vec![] };
    (w, half as u32)
}

/// Many clients at once, each sending calls in groups of 16.
fn load(address: &str, w: &World) {
    Server::new(address).load(w);
    let (clients, group) = (8, 16);
    let start = Instant::now();
    let total: usize = std::thread::scope(|s| {
        let all: Vec<_> = (0..clients)
            .map(|c| {
                s.spawn(move || {
                    let mut net = Resp::connect(address);
                    let mut n = 0;
                    let mine = w.calls.iter().enumerate().filter(|(i, _)| i / group % clients == c);
                    for (_, call) in mine {
                        let key = |v: u32| format!("thing:{v}");
                        match *call {
                            Call::Link(a, b, _) => {
                                net.queue(&["LINK", &key(a), &key(b), "EX", "7776000"])
                            }
                            Call::Unlink(a, b) => net.queue(&["UNLINK", &key(a), &key(b)]),
                            Call::Check(v) => net.queue(&["ISLAND", &key(v)]),
                            Call::Clock(_) => continue,
                        }
                        n += 1;
                        if n % group == 0 {
                            net.flush();
                        }
                    }
                    net.flush();
                    n
                })
            })
            .collect();
        all.into_iter().map(|t| t.join().unwrap()).sum()
    });
    println!("| {} | {:.0} |", w.name, total as f64 / start.elapsed().as_secs_f64());
}

/// What one public Wi-Fi address does to the fraud world, with and without a
/// hub limit.
fn hubs() {
    use archipelago::{Archipelago, Options};
    println!("\n### One public Wi-Fi address\n");
    println!("The fraud world, plus one address used by 5,000 random accounts.\n");
    println!("| Hub limit | largest island | islands |");
    println!("|---|---|---|");
    let w = world::fraud(100_000, 0);
    for hub_limit in [None, Some(200)] {
        let mut db = Archipelago::in_memory(Options { hub_limit, ..Options::default() }).unwrap();
        let key = |v: u32| format!("thing:{v}");
        w.start.iter().for_each(|&(a, b, _)| drop(db.link(&key(a), &key(b)).unwrap()));
        let mut rng = world::Rng(5);
        for _ in 0..5000 {
            db.link(&key(rng.below(100_000) as u32), "wifi:airport").unwrap();
        }
        let largest = (0..100_000).map(|v| db.island(&key(v)).unwrap().size).max().unwrap();
        let limit = hub_limit.map_or("none".into(), |l| l.to_string());
        println!("| {limit} | {largest} | {} |", db.island_count());
    }
}

/// A running server that is stopped and deleted when dropped.
struct Running {
    process: std::process::Child,
    dir: String,
    address: String,
}
impl Running {
    fn new(port: u16, flags: &[&str]) -> Self {
        let env = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("set {k}"));
        let (dir, address) = (format!("{}/f{port}", env("DIR")), format!("127.0.0.1:{port}"));
        let process = std::process::Command::new(env("SERVER"))
            .args(["--dir", &dir, "--listen", &address])
            .args(flags)
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        while std::net::TcpStream::connect(&address).is_err() {
            std::thread::sleep(Duration::from_millis(5));
        }
        Running { process, dir, address }
    }
    /// Processor seconds used so far.
    fn cpu(&self) -> f64 {
        let stat = std::fs::read_to_string(format!("/proc/{}/stat", self.process.id())).unwrap();
        let fields: Vec<&str> = stat.rsplit(')').next().unwrap().split_whitespace().collect();
        let ticks = |i: usize| fields[i].parse::<f64>().unwrap();
        (ticks(11) + ticks(12)) / 100.0
    }
    fn info(&self, field: &str) -> u64 {
        use std::io::{Read, Write};
        let mut net = std::net::TcpStream::connect(&self.address).unwrap();
        net.write_all(b"INFO\r\n").unwrap();
        net.shutdown(std::net::Shutdown::Write).unwrap();
        let mut info = String::new();
        net.read_to_string(&mut info).unwrap();
        let found = info.lines().find_map(|l| l.strip_prefix(field)?.strip_prefix(':'));
        found.and_then(|v| v.parse().ok()).unwrap_or(0)
    }
    /// Waits until this server has what `leader` had when asked.
    fn catch_up(&self, leader: &Running) {
        let goal = leader.info("position");
        while self.info("position") < goal || self.info("connected") == 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// What followers cost, and how far behind they are.
fn followers() {
    println!("\n### Followers\n\nAll servers and clients share the same 2 cores.\n");
    println!("Calls per second, 8 clients, 16 calls at a time, saving every second:\n");
    println!("| World | calls/s |\n|---|---|");
    let every = ["--counters", "marked", "--sync", "everysec"];
    for mut w in worlds() {
        let name = w.name;
        for n in 0..3 {
            let leader = Running::new(7501, &every);
            let flags = ["--follow", &leader.address, "--sync", "everysec"];
            let all: Vec<_> = (0..n).map(|i| Running::new(7502 + i, &flags)).collect();
            all.iter().for_each(|f| f.catch_up(&leader));
            w.name = Box::leak(format!("{name}, {n} followers").into_boxed_str());
            load(&leader.address, &w);
            let start = Instant::now();
            all.iter().for_each(|f| f.catch_up(&leader));
            if n > 0 {
                let ms = start.elapsed().as_secs_f64() * 1e3;
                println!("| ... until they had everything | {ms:.0} ms |");
            }
        }
    }

    println!("\nOne client that adds new links, one at a time, saving every change, in us:\n");
    println!("| Setup | p50 | p99 | visible on a follower, p50 | p99 |\n|---|---|---|---|---|");
    for (name, confirm, n) in
        [("no follower", "0", 0), ("1 follower", "0", 1), ("1 follower, --confirm 1", "1", 1)]
    {
        let leader = Running::new(7501, &["--confirm", confirm]);
        let flags = ["--follow", &leader.address];
        let all: Vec<_> = (0..n).map(|i| Running::new(7502 + i, &flags)).collect();
        all.iter().for_each(|f| f.catch_up(&leader));
        while leader.info("followers") < n as u64 {
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut net = Resp::connect(&leader.address);
        let mut other = all.first().map(|f| Resp::connect(&f.address));
        let (mut own, mut seen) = (Vec::new(), Vec::new());
        for i in 0..5000 {
            let (a, b) = (format!("a{i}"), format!("b{i}"));
            let start = Instant::now();
            net.ask(&["LINK", &a, &b]);
            own.push(start.elapsed().as_secs_f64() * 1e6);
            if let Some(other) = &mut other {
                while !matches!(other.ask(&["LINKED", &a, &b]), Reply::Int(1)) {}
                seen.push(start.elapsed().as_secs_f64() * 1e6);
            }
        }
        let at = |v: &mut Vec<f64>, q: f64| {
            v.sort_by(f64::total_cmp);
            v.get((v.len() as f64 * q) as usize).map_or("".into(), |x| format!("{x:.0}"))
        };
        let (a, b) = (at(&mut own, 0.5), at(&mut own, 0.99));
        println!("| {name} | {a} | {b} | {} | {} |", at(&mut seen, 0.5), at(&mut seen, 0.99));
    }

    let (w, _) = halves(1 << 20);
    let leader = Running::new(7501, &every);
    Server::new(&leader.address).load(&w);
    let start = Instant::now();
    let follower = Running::new(7502, &["--follow", &leader.address, "--sync", "everysec"]);
    follower.catch_up(&leader);
    let log = start.elapsed().as_secs_f64();
    drop(follower);
    Resp::connect(&leader.address).ask(&["COMPACT"]);
    let start = Instant::now();
    let follower = Running::new(7502, &["--follow", &leader.address, "--sync", "everysec"]);
    follower.catch_up(&leader);
    let copy = start.elapsed().as_secs_f64();
    println!("\nA new follower of {} things is ready after {copy:.1} s from a", w.things);
    println!("snapshot, or {log:.1} s if the leader has not compacted its log.");
}

/// What it takes to hold a mesh whose links all expire.
fn memory() {
    let env = |k: &str| std::env::var(k);
    let mut rng = world::Rng(4);
    let side: usize = env("SIDE").map_or(500, |s| s.parse().unwrap());
    let things = side * side;
    let mut start = Vec::new();
    for v in 0..things {
        let (x, y) = (v / side, v % side);
        for (ok, w) in [
            (y + 1 < side, v + 1),
            (x + 1 < side, v + side),
            (x + 1 < side && y + 1 < side, v + side + 1),
            (x + 1 < side && y > 0, v + side - 1),
        ] {
            if ok {
                start.push((v as u32, w as u32, 3_600_000 + rng.below(3_600_000) as u64));
            }
        }
    }
    (1..start.len()).rev().for_each(|i| start.swap(i, rng.below(i + 1)));
    let links = start.len();
    let w = World { name: "", things, marked: vec![], start, start_clock: 1, calls: vec![] };
    println!("\n### Memory\n");
    println!("{things} devices in a mesh with {links} links, each with its own time to expire.\n");
    println!("| System | MB | bytes per link | load, s |\n|---|---|---|---|");
    let show = |name: &str, bytes: f64, t: Instant| {
        let load = t.elapsed().as_secs_f64();
        println!("| {name} | {:.0} | {:.0} | {load:.1} |", bytes / 1e6, bytes / links as f64);
    };
    let at = env("ARCHIPELAGO").unwrap();
    let t = Instant::now();
    Server::new(&at).load(&w);
    let pid = env("ARCHIPELAGO_PID").unwrap();
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    let rss = status.lines().find_map(|l| l.strip_prefix("VmRSS:")).unwrap();
    show("Archipelago", rss.trim().trim_end_matches(" kB").parse::<f64>().unwrap() * 1024.0, t);
    if let Ok(at) = env("REDIS") {
        let t = Instant::now();
        Redis::new(&at).load(&w);
        show("Redis, the data alone", used(&at, "used_memory_dataset:"), t);
        show("Redis, the whole process", used(&at, "used_memory_rss:"), t);
    }
    if let Ok(at) = env("FALKOR") {
        let t = Instant::now();
        Falkor::new(&at).load(&w);
        show("FalkorDB, the whole process", used(&at, "used_memory_rss:"), t);
    }
    if let Ok(at) = env("POSTGRES") {
        let t = Instant::now();
        PostgresLabels::new(&at).load(&w);
        show("PostgreSQL with labels, on disk", tables_size(&at), t);
    }
}

fn used(at: &str, field: &str) -> f64 {
    let stores::Reply::Text(info) = Resp::connect(at).ask(&["INFO", "memory"]) else { panic!() };
    info.lines().find_map(|l| l.strip_prefix(field)).unwrap().trim().parse().unwrap()
}

/// How much of the work of the device fleet a coordinator is spared.
fn shards() {
    println!("\n### Shards\n");
    println!("The device fleet, with each device reporting to one shard. Processor time that");
    println!("each server used for the same calls, in seconds.\n");
    println!("| Setup | calls | one server | coordinator | busiest shard | merges and splits seen by the coordinator |");
    println!("|---|---|---|---|---|---|");
    let w = world::fleet(50_000, 300_000);
    // Devices in the order of a walk through the mesh, so that neighbors are close.
    let mut near = vec![Vec::new(); w.things];
    for &(a, b, _) in &w.start {
        near[a as usize].push(b);
        near[b as usize].push(a);
    }
    let mut place = vec![usize::MAX; w.things];
    let mut walk: Vec<u32> = Vec::new();
    for v in 0..w.things as u32 {
        let mut at = walk.len();
        if place[v as usize] == usize::MAX {
            place[v as usize] = at;
            walk.push(v);
        }
        while at < walk.len() {
            for &x in &near[walk[at] as usize] {
                if place[x as usize] == usize::MAX {
                    place[x as usize] = walk.len();
                    walk.push(x);
                }
            }
            at += 1;
        }
    }
    let run = |links: &[&Running], islands: &Running, by_place: bool| -> usize {
        let mut nets: Vec<Resp> = links.iter().map(|s| Resp::connect(&s.address)).collect();
        let mut asks = Resp::connect(&islands.address);
        let mut now = w.start_clock;
        let key = |v: u32| format!("thing:{v}");
        let n = nets.len();
        let link = |nets: &mut Vec<Resp>, a: u32, b: u32, life: u64| {
            let shard = if by_place { place[a as usize] * n / w.things } else { a as usize % n };
            nets[shard].queue(&["LINK", &key(a), &key(b), "PX", &life.to_string()]);
        };
        for net in &mut nets {
            net.ask(&["ADVANCE", &now.to_string()]);
        }
        for &(a, b, until) in &w.start {
            link(&mut nets, a, b, until - now);
        }
        nets.iter_mut().for_each(Resp::flush);
        let begin = links.iter().map(|s| s.cpu()).collect::<Vec<_>>();
        let begin_islands = islands.cpu();
        for call in &w.calls {
            match *call {
                Call::Link(a, b, until) => link(&mut nets, a, b, until - now),
                Call::Clock(t) => {
                    now = t;
                    nets.iter_mut().for_each(|n| n.queue(&["ADVANCE", &t.to_string()]));
                    nets.iter_mut().for_each(Resp::flush);
                    asks.flush();
                }
                Call::Check(v) => asks.queue(&["ISLAND", &key(v)]),
                Call::Unlink(..) => unreachable!("the fleet only lets links expire"),
            }
        }
        nets.iter_mut().for_each(Resp::flush);
        asks.flush();
        CPU.with_borrow_mut(|c| {
            c.0 = islands.cpu() - begin_islands;
            c.1 = links.iter().zip(begin).map(|(s, b)| s.cpu() - b).fold(0.0, f64::max);
        });
        w.calls.len()
    };
    thread_local!(static CPU: std::cell::RefCell<(f64, f64)> = const { std::cell::RefCell::new((0.0, 0.0)) });
    let flags = ["--manual-clock", "--sync", "everysec"];
    let one = Running::new(7501, &flags);
    let calls = run(&[&one], &one, true);
    println!("| 1 server | {calls} | {:.2} | | | |", CPU.with_borrow(|c| c.0));
    drop(one);
    for (n, by_place) in [(2u32, false), (4, false), (8, false), (2, true), (4, true), (8, true)] {
        let count = n.to_string();
        let coordinator = Running::new(7501, &[&flags[..], &["--shards", &count]].concat());
        let all: Vec<Running> = (0..n)
            .map(|i| {
                let i_text = i.to_string();
                let own = ["--coordinator", &coordinator.address, "--shard", &i_text];
                Running::new(7502 + i as u16, &[&flags[..], &own].concat())
            })
            .collect();
        while coordinator.info("shards_complete") < n as u64 {
            std::thread::sleep(Duration::from_millis(5));
        }
        let refs: Vec<&Running> = all.iter().collect();
        let calls = run(&refs, &coordinator, by_place);
        let (c, s) = CPU.with_borrow(|c| *c);
        let how = if by_place { "by place" } else { "at random" };
        let changes = coordinator.info("changes");
        println!("| {n} shards, devices {how} | {calls} | | {c:.2} | {s:.2} | {} |", changes);
    }
}

/// Several clients at once try to keep every island within a size.
fn guards() {
    const CLIENTS: usize = 8;
    const LIMIT: i64 = 200;
    let addresses = std::env::var("ARCHIPELAGO").unwrap();
    println!("\n### Keeping islands small\n");
    println!("{CLIENTS} clients add 5,000 links each among 20,000 things. No island may get larger than {LIMIT}.\n");
    println!("| Method | round trips per link | links per second | islands that are too large | largest |");
    println!("|---|---|---|---|---|");
    let ways = ["ask, then link", "link with a condition"];
    for ((way, name), address) in ways.iter().enumerate().zip(addresses.split(',')) {
        let t = Instant::now();
        let trips: usize = std::thread::scope(|s| {
            let clients: Vec<_> = (0..CLIENTS)
                .map(|c| {
                    s.spawn(move || {
                        let mut net = Resp::connect(address);
                        let mut rng = world::Rng(c as u64 * 7919);
                        let mut trips = 0;
                        for _ in 0..5_000 {
                            // Some things are more popular, as always.
                            let a = rng.below(20_000);
                            let b =
                                if rng.chance(30.0) { rng.below(100) } else { rng.below(20_000) };
                            if a == b {
                                continue;
                            }
                            let (a, b) = (a.to_string(), b.to_string());
                            if way == 1 {
                                let limit = LIMIT.to_string();
                                net.try_ask(&["LINK", &a, &b, "IF", "size", "<=", &limit]);
                                trips += 1;
                                continue;
                            }
                            let mut island = |k: &str| match net.ask(&["ISLAND", k]).array() {
                                [] => (-1, 1),
                                fields => (fields[1].int(), fields[3].int()),
                            };
                            let (x, y) = (island(&a), island(&b));
                            trips += 2;
                            if (x.0 == y.0 && x.0 >= 0) || x.1 + y.1 <= LIMIT {
                                net.ask(&["LINK", &a, &b]);
                                trips += 1;
                            }
                        }
                        trips
                    })
                })
                .collect();
            clients.into_iter().map(|c| c.join().unwrap()).sum()
        });
        let links = (CLIENTS * 5_000) as f64;
        let rate = links / t.elapsed().as_secs_f64();
        let mut net = Resp::connect(address);
        let mut sizes = std::collections::HashMap::new();
        for v in 0..20_000 {
            if let [_, id, _, size, ..] = net.ask(&["ISLAND", &v.to_string()]).array() {
                sizes.insert(id.int(), size.int());
            }
        }
        let large = sizes.values().filter(|&&s| s > LIMIT).count();
        let largest = sizes.values().max().unwrap();
        println!("| {name} | {:.1} | {rate:.0} | {large} | {largest} |", trips as f64 / links);
    }
}

fn worlds() -> [World; 3] {
    [world::fraud(100_000, 40_000), world::fleet(50_000, 200_000), world::outage(200_000, 200_000)]
}

/// A link between two dense halves is cut and put back over and over. Each time, the
/// other links of a half have to be ruled out, or the detour found among them.
fn repeat() {
    println!("\n### The same link fails 400 times\n");
    println!("Two dense halves with one to five links in between. In process. In ms.\n");
    println!("| nodes | links | links between | all cuts | median | slowest |");
    println!("|---|---|---|---|---|---|");
    for (side, reach, between) in [
        (220, 2, 1),
        (220, 2, 2),
        (220, 2, 3),
        (220, 2, 5),
        (60, 5, 1),
        (60, 5, 2),
        (60, 5, 3),
        (60, 5, 5),
    ] {
        let mut db = archipelago::Archipelago::in_memory(Default::default()).unwrap();
        let key = |h: usize, x: usize, y: usize| format!("{h}:{x}:{y}");
        let mut links = between;
        for (h, x, y) in (0..2 * side * side).map(|i| (i / side / side, i / side % side, i % side))
        {
            for (dx, dy) in
                (1..(reach + 1) * (reach + 1)).map(|i| (i / (reach + 1), i % (reach + 1)))
            {
                if x + dx < side && y + dy < side {
                    db.link(&key(h, x, y), &key(h, x + dx, y + dy)).unwrap();
                    links += 1;
                }
            }
        }
        let ends = [side / 2, side - 1, 0, side / 4, 3 * side / 4]
            .map(|at| [0, 1].map(|h| key(h, at, at)));
        for [a, b] in &ends[..between] {
            db.link(a, b).unwrap();
        }
        let mut times = Times(vec![]);
        for round in 0..400 {
            let [a, b] = &ends[round % between];
            let t = Instant::now();
            db.unlink(a, b);
            times.0.push(t.elapsed().as_nanos() as u64);
            assert_eq!(db.connected(a, b), between > 1);
            db.link(a, b).unwrap();
        }
        println!(
            "| {} | {links} | {between} | {:.0} | {:.4} | {:.1} |",
            2 * side * side,
            times.mean() * times.0.len() as f64 / 1e3,
            times.us(0.5) / 1e3,
            times.us(1.0) / 1e3,
        );
    }
}

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_default();
    let env = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("set {k}"));
    match mode.as_str() {
        "guards" => guards(),
        "databases" | "alerts" => {
            // One Archipelago server per world, because it cannot be emptied.
            let worlds =
                if mode == "alerts" { vec![world::alerts(3, 6, 15_000)] } else { worlds().into() };
            for (w, address) in worlds.iter().zip(env("ARCHIPELAGO").split(',')) {
                let mut stores: Vec<Box<dyn Store>> = vec![Box::new(Server::new(address))];
                // The others are left out if they are not installed.
                if let Ok(at) = std::env::var("REDIS") {
                    stores.push(Box::new(Redis::new(&at)));
                }
                if let Ok(at) = std::env::var("FALKOR") {
                    stores.push(Box::new(Falkor::new(&at)));
                }
                if let Ok(at) = std::env::var("POSTGRES") {
                    stores.push(Box::new(PostgresLabels::new(&at)));
                    stores.push(Box::new(Postgres::new(&at)));
                }
                table(w, stores);
            }
        }
        "main-link" => {
            let mut stores: Vec<Box<dyn Store>> = vec![Box::new(Server::new(&env("ARCHIPELAGO")))];
            if let Ok(at) = std::env::var("POSTGRES") {
                stores.push(Box::new(PostgresLabels::new(&at)));
            }
            main_link(stores);
        }
        "social" => social::run(),
        "memory" => memory(),
        "repeat" => repeat(),
        "shards" => shards(),
        "dark" => {
            let mut stores: Vec<Box<dyn Store>> = vec![Box::new(Server::new(&env("ARCHIPELAGO")))];
            if let Ok(at) = std::env::var("REDIS") {
                stores.push(Box::new(Redis::new(&at)));
            }
            if let Ok(at) = std::env::var("FALKOR") {
                stores.push(Box::new(Falkor::new(&at)));
            }
            if let Ok(at) = std::env::var("POSTGRES") {
                stores.push(Box::new(PostgresLabels::new(&at)));
                stores.push(Box::new(Postgres::new(&at)));
            }
            dark(stores);
        }
        "algorithms" => {
            for w in worlds().iter().chain([&world::alerts(3, 6, 15_000)]) {
                table(
                    w,
                    vec![
                        Box::new(InProcess::new("Archipelago, in process")),
                        Box::new(InProcess::with_handles()),
                        Box::new(LabelStore::new(true)),
                        Box::new(LabelStore::new(false)),
                    ],
                );
            }
            scaling();
            hubs();
        }
        "load" => {
            println!(
                "\n### Many clients\n\n8 clients on the same 2-core machine, 16 calls at a time.\n"
            );
            println!("| World | calls/s |\n|---|---|");
            for (w, address) in worlds().iter().zip(env("ARCHIPELAGO").split(',')) {
                load(address, w);
            }
        }
        "followers" => followers(),
        _ => {
            panic!("use: algorithms, alerts, guards, load, followers, databases, dark, main-link, memory, social or shards")
        }
    }
}
