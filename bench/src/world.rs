//! The simulated worlds. Each gives a starting state and a stream of
//! calls, identical for every system. The data is synthetic.
use std::collections::HashSet;

pub struct Rng(pub u64);
impl Rng {
    pub fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) % n as u64) as usize
    }
    pub fn chance(&mut self, percent: f64) -> bool {
        (self.below(1_000_000) as f64) < percent * 10_000.0
    }
}

pub const FOREVER: u64 = u64::MAX;

#[derive(Clone, Copy, Debug)]
pub enum Call {
    /// Link two things, or renew the link, until this time.
    Link(u32, u32, u64),
    Unlink(u32, u32),
    /// Time moves on.
    Clock(u64),
    /// How many things are on this one's island, and how many are marked?
    Check(u32),
}

pub struct World {
    pub name: &'static str,
    pub things: usize,
    /// Marked things: flagged accounts, gateways or power sources.
    pub marked: Vec<u32>,
    pub start: Vec<(u32, u32, u64)>,
    pub start_clock: u64,
    pub calls: Vec<Call>,
}

const MINUTE: u64 = 60_000;
const DAY: u64 = 24 * 60 * MINUTE;

/// Payments. Accounts link to a device, a card and an address for 90 days from
/// each use. Most share with a small household; 30 rings share widely.
pub fn fraud(accounts: usize, payments: usize) -> World {
    let mut rng = Rng(11);
    let ring_accounts = accounts / 10;
    let ring_size = ring_accounts / 30;
    // Ids: accounts, then devices, cards and addresses, one block each.
    let [devices, cards, addresses] = [1, 2, 3].map(|k| (k * accounts) as u32);
    let uses = |rng: &mut Rng, a: usize| -> [u32; 3] {
        if a < ring_accounts {
            // Twenty accounts share a device; now and then one borrows another
            // of the ring's devices, which holds the ring together.
            let ring = a / ring_size * ring_size;
            let own = ring + (a - ring) / 20;
            let borrowed = ring + rng.below(ring_size / 20);
            let device = if rng.chance(15.0) { borrowed } else { own };
            [devices + device as u32, cards + a as u32, addresses + (ring + (a - ring) / 8) as u32]
        } else {
            let home = (a / 3 * 3) as u32;
            [devices + a as u32, cards + if a % 3 == 1 { home } else { a as u32 }, addresses + home]
        }
    };
    let life = 90 * DAY;
    let now = 100 * DAY;
    let mut start = std::collections::BTreeMap::new();
    for a in 0..accounts {
        for _ in 0..3 {
            let at = now - rng.below(life as usize) as u64;
            for x in uses(&mut rng, a) {
                let d = start.entry((a as u32, x)).or_insert(0);
                *d = (at + life).max(*d);
            }
        }
    }
    let marked = (0..ring_accounts as u32).filter(|_| rng.chance(3.0)).collect();
    // One payment per account per month.
    let gap = 30 * DAY / accounts as u64;
    let mut calls = Vec::new();
    for i in 0..payments {
        let at = now + i as u64 * gap;
        if i % 10 == 0 {
            calls.push(Call::Clock(at));
        }
        let a = if rng.chance(20.0) { rng.below(ring_accounts) } else { rng.below(accounts) };
        for x in uses(&mut rng, a) {
            calls.push(Call::Link(a as u32, x, at + life));
        }
        calls.push(Call::Check(a as u32));
    }
    World {
        name: "Fraud rings",
        things: 4 * accounts,
        marked,
        start: start.into_iter().map(|((a, x), d)| (a, x, d)).collect(),
        start_clock: now,
        calls,
    }
}

/// Devices that relay for each other. Each reports the neighbors it hears every
/// 10 seconds; a link dies after 30 seconds of silence.
pub fn fleet(devices: usize, reports: usize) -> World {
    let mut rng = Rng(22);
    let side = (devices as f64).sqrt();
    let radius = (6.5 / std::f64::consts::PI).sqrt(); // 6.5 neighbors on average
    let at: Vec<(f64, f64)> = (0..devices)
        .map(|_| {
            let mut f = || rng.below(1 << 30) as f64 / (1u64 << 30) as f64 * side;
            (f(), f())
        })
        .collect();
    let mut cells = std::collections::HashMap::<(i64, i64), Vec<u32>>::new();
    let cell = |p: (f64, f64)| ((p.0 / radius) as i64, (p.1 / radius) as i64);
    at.iter().enumerate().for_each(|(i, &p)| cells.entry(cell(p)).or_default().push(i as u32));
    let hears: Vec<Vec<u32>> = at
        .iter()
        .enumerate()
        .map(|(i, &p)| {
            let (cx, cy) = cell(p);
            let near = (-1..=1).flat_map(|dx| (-1..=1).map(move |dy| (cx + dx, cy + dy)));
            let near = near.filter_map(|c| cells.get(&c)).flatten().copied();
            near.filter(|&j| {
                let q = at[j as usize];
                j as usize != i && (p.0 - q.0).powi(2) + (p.1 - q.1).powi(2) < radius * radius
            })
            .collect()
        })
        .collect();
    let (life, round): (u64, u64) = (30_000, 10_000);
    let now = 1_000_000;
    let mut start = Vec::new();
    for (i, near) in hears.iter().enumerate() {
        let near = near.iter().filter(|&&j| i < j as usize);
        start.extend(near.map(|&j| (i as u32, j, now + life - rng.below(round as usize) as u64)));
    }
    let mut down = vec![0u32; devices];
    let mut calls = Vec::new();
    let mut order: Vec<usize> = (0..devices).collect();
    (1..devices).rev().for_each(|i| order.swap(i, rng.below(i + 1)));
    for r in 0..reports {
        let i = order[r % devices];
        let t = now + r as u64 * round / devices as u64;
        if r % 20 == 0 {
            calls.push(Call::Clock(t));
        }
        if down[i] > 0 {
            down[i] -= 1;
            continue;
        }
        if rng.chance(1.0) {
            down[i] = 4 + rng.below(10) as u32; // silent for 40 to 130 seconds
            continue;
        }
        for &j in &hears[i] {
            if down[j as usize] == 0 {
                calls.push(Call::Link(i as u32, j, t + life));
            }
        }
        if rng.chance(30.0) {
            calls.push(Call::Check(rng.below(devices) as u32));
        }
    }
    let marked = (0..devices / 1000).map(|_| rng.below(devices) as u32).collect::<HashSet<_>>();
    let mut marked: Vec<u32> = marked.into_iter().collect();
    marked.sort_unstable();
    World { name: "Device fleet", things: devices, marked, start, start_clock: now, calls }
}

/// A power network in a storm: substations on a ring, each feeding a tree of
/// lines and homes. Lines fail and are repaired while customers ask whether
/// they still reach a substation.
pub fn outage(homes: usize, checks: usize) -> World {
    let mut rng = Rng(33);
    let stations = 20;
    let mut start: Vec<(u32, u32, u64)> = Vec::new();
    let mut feeder = vec![0usize; homes];
    for (h, own) in feeder.iter_mut().enumerate().take(homes).skip(stations) {
        // Mostly extends a recent line, which gives long feeders with branches.
        let f = h % stations;
        let n = h / stations;
        let back = 1 + if rng.chance(70.0) { 0 } else { rng.below(n.min(40)) };
        let up = (n - back.min(n)) * stations + f;
        *own = f;
        start.push((up as u32, h as u32, FOREVER));
    }
    // A few loops within feeders.
    for _ in 0..homes / 200 {
        let f = rng.below(stations);
        let a = rng.below(homes / stations - 1) * stations + f;
        let b = rng.below(homes / stations - 1) * stations + f;
        if a != b {
            start.push((a.min(b) as u32, a.max(b) as u32, FOREVER));
        }
    }
    start.sort_unstable();
    start.dedup();
    let mut calls = Vec::new();
    let mut broken: Vec<(u32, u32)> = Vec::new();
    let mut out: HashSet<(u32, u32)> = HashSet::new();
    for i in 0..checks {
        if i % 20 == 0 {
            if broken.len() > 60 || (!broken.is_empty() && rng.chance(40.0)) {
                let (a, b) = broken.swap_remove(rng.below(broken.len()));
                out.remove(&(a, b));
                calls.push(Call::Link(a, b, FOREVER));
            } else {
                let (a, b, _) = start[rng.below(start.len())];
                if out.insert((a, b)) {
                    broken.push((a, b));
                    calls.push(Call::Unlink(a, b));
                }
            }
        }
        calls.push(Call::Check(rng.below(homes) as u32));
    }
    World {
        name: "Storm outage",
        things: homes,
        marked: (0..stations as u32).collect(),
        start,
        start_clock: 1,
        calls,
    }
}

/// Alerts of a large company. Each links to what it is about, for as long as that
/// kind of evidence counts, and asks at once which incident it belongs to. Most
/// have little in common, a few attacks touch hundreds of hosts, and early on a
/// switch fails, which makes every host behind it complain. Things that are marked
/// are severe alerts.
pub fn alerts(days: usize, hours: usize, storm: usize) -> World {
    const HOSTS: usize = 100_000;
    const HOUR: u64 = 60 * MINUTE;
    let mut rng = Rng(47);
    // Ids: hosts, users, addresses, files, one switch, then alerts.
    let [users, addresses, files] = [1, 2, 4].map(|k| (k * HOSTS) as u32);
    let switch = 6 * HOSTS as u32;
    let now = days as u64 * DAY;
    let per_hour = HOSTS / 24;
    // When each alert comes, and what it is about, until when.
    let mut all: Vec<(u64, Vec<(u32, u64)>)> = Vec::new();
    for _ in 0..(24 * days + hours) * per_hour {
        let at = 1 + rng.below((now + hours as u64 * HOUR) as usize) as u64;
        let host = rng.below(HOSTS) as u32;
        let mut about = vec![(host, 24 * HOUR), (users + host, 24 * HOUR)];
        if rng.chance(40.0) {
            about.push((addresses + rng.below(2 * HOSTS) as u32, 8 * HOUR));
        }
        if rng.chance(20.0) {
            about.push((files + rng.below(2 * HOSTS) as u32, 24 * HOUR));
        }
        all.push((at, about));
    }
    for attack in 0..20u32 {
        let from = now - 6 * HOUR + rng.below(12 * HOUR as usize) as u64;
        for _ in 0..400 {
            let host = rng.below(HOSTS) as u32;
            let at = from + rng.below(4 * HOUR as usize) as u64;
            all.push((at, vec![(host, 24 * HOUR), (files + 7 * attack, 24 * HOUR)]));
        }
    }
    for _ in 0..storm {
        let at = now + 5 * MINUTE + rng.below(20 * MINUTE as usize) as u64;
        // The hosts behind the switch are the first ones.
        all.push((at, vec![(rng.below(storm) as u32, 24 * HOUR), (switch, 24 * HOUR)]));
    }
    all.sort();
    let mut start = Vec::new();
    let mut calls = Vec::new();
    let mut clock = now;
    for (alert, (at, about)) in (switch + 1..).zip(&all) {
        if *at <= now {
            let live = about.iter().filter(|x| at + x.1 > now);
            start.extend(live.map(|&(x, life)| (x, alert, at + life)));
            continue;
        }
        if *at > clock + 10_000 {
            clock = *at;
            calls.push(Call::Clock(clock));
        }
        calls.extend(about.iter().map(|&(x, life)| Call::Link(x, alert, clock + life)));
        calls.push(Call::Check(alert));
    }
    let things = switch as usize + 1 + all.len();
    let marked = (switch + 1..things as u32).filter(|_| rng.chance(5.0)).collect();
    World { name: "Alert storm", things, marked, start, start_clock: now, calls }
}
