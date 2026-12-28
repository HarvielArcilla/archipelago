//! Compares the database with a model that recomputes everything by search,
//! including after simulated crashes.
use archipelago::{Archipelago, Change, Condition, Error, IslandId, Options, Transaction};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::PathBuf;
use std::time::Duration;

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) % n as u64) as usize
    }
}

#[derive(Clone, Copy, Debug)]
enum Call {
    Link(usize, usize, Option<u64>),
    Unlink(usize, usize),
    Add(usize, usize, i64),
    Advance(u64),
}

const COUNTERS: [&str; 2] = ["flagged", "spend"];

fn options(hub_limit: Option<u32>, glance: usize) -> Options {
    Options { counters: COUNTERS.map(String::from).to_vec(), hub_limit, glance }
}

fn name(v: usize) -> String {
    format!("k{v}")
}

fn make(db: &mut Archipelago, call: Call) -> Vec<Change> {
    let ms = Duration::from_millis;
    match call {
        Call::Link(a, b, None) => db.link(&name(a), &name(b)).unwrap(),
        Call::Link(a, b, Some(t)) => db.link_for(&name(a), &name(b), ms(t)).unwrap(),
        Call::Unlink(a, b) => db.unlink(&name(a), &name(b)),
        Call::Add(v, c, x) => {
            db.add(&name(v), COUNTERS[c], x).unwrap();
            vec![]
        }
        Call::Advance(t) => db.advance(ms(t)),
    }
}

/// The obvious implementation.
#[derive(Clone, Default)]
struct Model {
    clock: u64,
    hub_limit: Option<u32>,
    known: BTreeSet<usize>,
    links: BTreeMap<(usize, usize), u64>,
    hubs: BTreeSet<usize>,
    counts: BTreeMap<usize, [i64; 2]>,
}

impl Model {
    fn degree(&self, v: usize) -> usize {
        self.links.keys().filter(|k| k.0 == v || k.1 == v).count()
    }

    fn unlink(&mut self, k: (usize, usize)) {
        if self.links.remove(&k).is_some() {
            for v in [k.0, k.1] {
                if self.hub_limit.is_some_and(|l| self.degree(v) <= l as usize / 2) {
                    self.hubs.remove(&v);
                }
            }
        }
    }

    fn make(&mut self, call: Call) {
        self.apply(call);
        self.settle();
    }

    fn apply(&mut self, call: Call) {
        match call {
            Call::Link(a, b, life) => {
                self.known.extend([a, b]);
                let k = (a.min(b), a.max(b));
                let until = life.map_or(u64::MAX, |t| self.clock + t);
                let d = self.links.entry(k).or_default();
                *d = until.max(*d);
                for v in [a, b] {
                    if self.hub_limit.is_some_and(|l| self.degree(v) > l as usize) {
                        self.hubs.insert(v);
                    }
                }
            }
            Call::Unlink(a, b) => self.unlink((a.min(b), a.max(b))),
            Call::Add(v, c, x) => {
                self.known.insert(v);
                self.counts.entry(v).or_default()[c] += x;
            }
            Call::Advance(t) => {
                self.clock = t.max(self.clock);
                // Hubs may flip on the way, but only the end state counts: they
                // can only stop being hubs here, whatever the order.
                let dead: Vec<_> =
                    self.links.iter().filter(|l| *l.1 <= self.clock).map(|l| *l.0).collect();
                dead.into_iter().for_each(|k| self.unlink(k));
            }
        }
    }

    /// Without links and counts, a thing is forgotten.
    fn settle(&mut self) {
        self.counts.retain(|_, c| *c != [0; 2]);
        self.known.clear();
        self.known.extend(self.links.keys().flat_map(|k| [k.0, k.1]));
        self.known.extend(self.counts.keys());
    }

    /// How many links away everything within `steps` of `a` is, by the plainest
    /// search there is.
    fn reached(&self, a: usize, steps: usize) -> BTreeMap<usize, usize> {
        let mut reached = BTreeMap::from([(a, 0)]);
        for step in 1..=steps {
            let links =
                self.links.keys().filter(|k| [k.0, k.1].iter().all(|v| !self.hubs.contains(v)));
            let next: Vec<usize> = links
                .flat_map(|&(x, y)| [(x, y), (y, x)])
                .filter(|(x, y)| reached.contains_key(x) && !reached.contains_key(y))
                .map(|(_, y)| y)
                .collect();
            if next.is_empty() {
                break;
            }
            next.into_iter().for_each(|y| _ = reached.insert(y, step));
        }
        reached
    }

    /// As `islands`, for larger graphs.
    fn fast_islands(&self) -> Vec<Vec<usize>> {
        let mut near: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for &(a, b) in self.links.keys() {
            if !self.hubs.contains(&a) && !self.hubs.contains(&b) {
                near.entry(a).or_default().push(b);
                near.entry(b).or_default().push(a);
            }
        }
        let mut seen = HashSet::new();
        let mut islands = Vec::new();
        for &v in &self.known {
            if !seen.insert(v) {
                continue;
            }
            let mut island = vec![v];
            let mut i = 0;
            while i < island.len() {
                let next = near.get(&island[i]).into_iter().flatten().copied();
                island.extend(next.filter(|&w| seen.insert(w)));
                i += 1;
            }
            islands.push(island);
        }
        islands
    }

    fn islands(&self) -> Vec<BTreeSet<usize>> {
        let mut left = self.known.clone();
        let mut islands = Vec::new();
        while let Some(start) = left.pop_first() {
            let mut island = BTreeSet::from([start]);
            let mut stack = vec![start];
            while let Some(x) = stack.pop() {
                for &(a, b) in self.links.keys() {
                    if self.hubs.contains(&a) || self.hubs.contains(&b) || (a != x && b != x) {
                        continue;
                    }
                    let y = if a == x { b } else { a };
                    if left.remove(&y) {
                        island.insert(y);
                        stack.push(y);
                    }
                }
            }
            islands.push(island);
        }
        islands
    }
}

/// Every island: its members, and its identifier as the database gives it.
type Seen = BTreeMap<IslandId, BTreeSet<usize>>;

fn compare(db: &Archipelago, model: &Model, n: usize, what: &str) -> Seen {
    let mut seen = Seen::new();
    let islands = model.islands();
    assert_eq!(db.island_count(), islands.len(), "{what}");
    assert_eq!((db.len(), db.link_count()), (model.known.len(), model.links.len()), "{what}");
    for island in islands {
        let first = name(*island.first().unwrap());
        let got = db.island(&first).unwrap();
        let members: Vec<String> = db.members(&first).map(String::from).collect();
        assert_eq!((members.len(), got.size), (island.len(), island.len()), "{what}");
        let members: BTreeSet<String> = members.into_iter().collect();
        assert_eq!(members, island.iter().map(|&v| name(v)).collect(), "{what}");
        for (c, counter) in COUNTERS.iter().enumerate() {
            let want: i64 = island.iter().filter_map(|v| model.counts.get(v)).map(|x| x[c]).sum();
            assert_eq!(got.total(counter), Some(want), "{what}");
        }
        for &v in &island {
            assert_eq!(db.island(&name(v)).unwrap().id, got.id, "{what}");
            assert_eq!(db.is_hub(&name(v)), model.hubs.contains(&v), "{what}");
        }
        assert!(seen.insert(got.id, island).is_none(), "{what}: shared identifier");
    }
    for v in 0..n {
        let (key, other) = (name(v), name((v * 7 + 3) % n));
        if !model.known.contains(&v) {
            assert!(db.island(&key).is_none());
            assert!(db.links(&key).next().is_none() && db.path(&key, &key, 9).unwrap().is_empty());
            assert!(db.near(&key, 3, 9).unwrap().is_empty());
            continue;
        }
        let ms =
            |until| if until == u64::MAX { Duration::MAX } else { Duration::from_millis(until) };
        let links: BTreeMap<String, Duration> =
            db.links(&key).map(|(k, t)| (k.into(), t.saturating_add(db.now()))).collect();
        let want = model.links.iter().filter(|(k, _)| k.0 == v || k.1 == v);
        let want = want.map(|(k, &t)| (name(k.0 + k.1 - v), ms(t))).collect();
        assert_eq!(links, want, "{what}");

        let path = db.path(&key, &other, usize::MAX).unwrap();
        let known = model.known.contains(&((v * 7 + 3) % n));
        let reached = model.reached(v, usize::MAX);
        let want = reached.get(&((v * 7 + 3) % n)).copied().filter(|_| known);
        assert_eq!(path.len().checked_sub(1), want, "{what}: {path:?}");
        if want.is_some() {
            assert_eq!((path[0], path[path.len() - 1]), (&key[..], &other[..]));
            assert!(path.windows(2).all(|w| db.linked(w[0], w[1])));
        }

        // Everything within a few steps: each thing once, nearest first, and
        // exactly those that a plain search finds.
        let steps = v as u32 % 5;
        let near = db.near(&key, steps, usize::MAX).unwrap();
        assert!(near.is_sorted_by_key(|x| x.1), "{what}");
        let mut got: Vec<_> = near.iter().map(|x| (x.0.to_owned(), x.1 as usize)).collect();
        got.sort();
        let within = reached.iter().filter(|x| (1..=steps as usize).contains(x.1));
        let mut want: Vec<_> = within.map(|(&w, &d)| (name(w), d)).collect();
        want.sort();
        assert_eq!(got, want, "{what}");
        if !near.is_empty() {
            let looked = |limit| db.near(&key, steps, limit).is_ok();
            assert!(!looked(near.len() - 1), "{what}: it cannot have seen them all");
        }
    }
    seen
}

/// Replays reported changes on the old islands and expects the new ones.
fn follow(before: &Seen, after: &Seen, changes: &[Change], ever: &mut HashSet<IslandId>) {
    let mut ids: BTreeSet<IslandId> = before.keys().copied().collect();
    for id in after.keys().filter(|id| !before.contains_key(id)) {
        let split =
            changes.iter().any(|c| matches!(c, Change::Split { created, .. } if created == id));
        if !split {
            ids.insert(*id); // a thing seen for the first time
        }
    }
    let new_things: Vec<IslandId> = changes
        .iter()
        .flat_map(|c| match c {
            Change::Merged { kept, absorbed } => vec![*kept, *absorbed],
            Change::Split { kept, .. } => vec![*kept],
        })
        .filter(|id| !ids.contains(id) && !ever.contains(id))
        .collect();
    let created: HashSet<IslandId> = changes
        .iter()
        .filter_map(|c| match c {
            Change::Split { created, .. } => Some(*created),
            _ => None,
        })
        .collect();
    ids.extend(new_things.into_iter().filter(|id| !created.contains(id)));
    for change in changes {
        match change {
            Change::Merged { kept, absorbed } => {
                assert!(ids.contains(kept) && ids.remove(absorbed), "{change:?}");
            }
            Change::Split { kept, created } => {
                assert!(ids.contains(kept) && !ever.contains(created), "{change:?}");
                assert!(ids.insert(*created));
            }
        }
    }
    // An island can also vanish without a word, but only if it was one thing.
    let vanished: Vec<_> = ids.iter().filter(|id| !after.contains_key(id)).copied().collect();
    for id in vanished {
        let touched = changes.iter().any(|c| match c {
            Change::Merged { kept, absorbed } => [kept, absorbed].contains(&&id),
            Change::Split { kept, created } => [kept, created].contains(&&id),
        });
        assert!(touched || before.get(&id).is_none_or(|i| i.len() == 1), "{id:?} is gone");
        ids.remove(&id);
    }
    assert_eq!(ids, after.keys().copied().collect(), "{changes:?}");
    ever.extend(after.keys());
    ever.extend(created);
}

struct Shape {
    n: usize,
    links: usize,
    hub_limit: Option<u32>,
    glance: usize,
}

fn random_call(rng: &mut Rng, model: &Model, s: &Shape) -> Call {
    let a = rng.below(s.n);
    let b = (a + 1 + rng.below(s.n - 1)) % s.n;
    // With a hub limit, favor a few vertices so that they cross it.
    let a = if s.hub_limit.is_some() && rng.below(3) == 0 && b > 2 { rng.below(3) } else { a };
    let some = |rng: &mut Rng| *model.links.keys().nth(rng.below(model.links.len())).unwrap();
    match rng.below(20) {
        0 => Call::Add(a, rng.below(2), rng.below(2000) as i64 - 1000),
        1..4 => Call::Advance(model.clock + rng.below(60) as u64),
        4..7 if !model.links.is_empty() => {
            let (a, b) = some(rng);
            Call::Link(b, a, Some(1 + rng.below(400) as u64))
        }
        7 => Call::Unlink(a, b),
        _ if rng.below(2 * s.links) < model.links.len() => {
            let (a, b) = some(rng);
            Call::Unlink(a, b)
        }
        _ => {
            let life = (rng.below(3) > 0).then(|| 1 + rng.below(400) as u64);
            Call::Link(a, b, life)
        }
    }
}

const SHAPES: [Shape; 8] = [
    Shape { n: 2, links: 1, hub_limit: None, glance: 64 },
    Shape { n: 8, links: 8, hub_limit: Some(1), glance: 64 },
    Shape { n: 16, links: 14, hub_limit: None, glance: 0 },
    Shape { n: 40, links: 48, hub_limit: None, glance: 2 },
    Shape { n: 40, links: 60, hub_limit: Some(6), glance: 1 },
    Shape { n: 24, links: 150, hub_limit: None, glance: 0 },
    Shape { n: 24, links: 100, hub_limit: Some(9), glance: 5 },
    Shape { n: 60, links: 75, hub_limit: None, glance: 64 },
];

#[test]
fn matches_model() {
    let (mut merges, mut splits, mut hubs) = (0, 0, 0);
    for seed in 0..40 {
        for (i, s) in SHAPES.iter().enumerate() {
            let mut rng = Rng(seed * 100 + i as u64);
            let mut db = Archipelago::in_memory(options(s.hub_limit, s.glance)).unwrap();
            let mut model = Model { hub_limit: s.hub_limit, ..Model::default() };
            let (mut seen, mut ever) = (Seen::new(), HashSet::new());
            for step in 0..300 {
                let call = random_call(&mut rng, &model, s);
                let changes = make(&mut db, call);
                model.make(call);
                let what = format!("seed {seed} shape {i} step {step} {call:?}");
                let now = compare(&db, &model, s.n, &what);
                follow(&seen, &now, &changes, &mut ever);
                // With a single change, the sizes on both sides are known.
                if let (&[change], Call::Link(..) | Call::Unlink(..)) = (&changes[..], call) {
                    match change {
                        Change::Split { kept, created } => {
                            let size = |id| now.get(&id).map_or(1, |i| i.len());
                            assert!(size(kept) >= size(created), "{what}");
                        }
                        Change::Merged { kept, absorbed } => {
                            let size = |id| seen.get(&id).map_or(1, |i| i.len());
                            assert!(size(kept) >= size(absorbed), "{what}");
                        }
                    }
                }
                seen = now;
                db.check_all();
                hubs += !model.hubs.is_empty() as usize;
                for c in changes {
                    match c {
                        Change::Merged { .. } => merges += 1,
                        Change::Split { .. } => splits += 1,
                    }
                }
            }
        }
    }
    println!("{merges} merges, {splits} splits, {hubs} steps with a hub");
    assert!(merges > 5_000 && splits > 5_000 && hubs > 5_000);
}

/// Directories of tests that failed are kept for a look.
fn fresh_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("archipelago-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn newest(dir: &PathBuf, prefix: &str) -> PathBuf {
    let files = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path());
    let number = |p: &PathBuf| -> Option<u64> {
        p.file_name()?.to_str()?.strip_prefix(prefix)?.parse().ok()
    };
    files.filter(|p| number(p).is_some()).max_by_key(number).unwrap()
}

/// Cuts or corrupts the log at a random place, reopens, and expects exactly the
/// state after some prefix of the calls, never less than what was synced. Then
/// both copies go on and must agree on everything, identifiers included.
#[test]
fn recovers_a_prefix_after_a_crash() {
    let (mut shortened, mut compactions) = (0, 0);
    for seed in 0..250 {
        let s = &SHAPES[seed as usize % SHAPES.len()];
        let mut rng = Rng(9_000 + seed);
        let dir = fresh_dir(&format!("crash-{seed}"));
        let mut history: Vec<Call> = Vec::new();
        let mut model = Model { hub_limit: s.hub_limit, ..Model::default() };
        for round in 0..3 {
            let mut db = Archipelago::open(&dir, options(s.hub_limit, s.glance)).unwrap();
            let mut synced = history.len();
            let mut safe_bytes = std::fs::metadata(newest(&dir, "log-")).unwrap().len();
            for _ in 0..rng.below(120) {
                let call = random_call(&mut rng, &model, s);
                make(&mut db, call);
                model.make(call);
                history.push(call);
                match rng.below(25) {
                    0 | 1 => {
                        db.sync().unwrap();
                        synced = history.len();
                        safe_bytes = std::fs::metadata(newest(&dir, "log-")).unwrap().len();
                    }
                    2 => {
                        db.compact().unwrap();
                        (synced, safe_bytes) = (history.len(), 0);
                        compactions += 1;
                    }
                    _ => {}
                }
            }
            // Written but not synced, so any part of it may be missing.
            db.take_unsaved().unwrap().save(false).unwrap();
            drop(db);
            let path = newest(&dir, "log-");
            let mut log = std::fs::read(&path).unwrap();
            let risky = log.len() - safe_bytes as usize;
            if risky > 0 {
                let at = safe_bytes as usize + rng.below(risky);
                match rng.below(3) {
                    0 => log.truncate(at),
                    1 => log[at] ^= 1 << rng.below(8),
                    _ => log[at..].fill(0),
                }
                std::fs::write(&path, &log).unwrap();
            }

            let mut db = Archipelago::open(&dir, options(s.hub_limit, s.glance)).unwrap();
            db.check_all();
            let what = format!("seed {seed} round {round}");
            // Lost calls that cancel out leave several candidates; going on
            // tells them apart.
            let mut found = Vec::new();
            for k in (synced..=history.len()).rev() {
                let mut m = Model { hub_limit: s.hub_limit, ..Model::default() };
                history[..k].iter().for_each(|&c| m.make(c));
                let now = db.now().as_millis() as u64;
                let same = m.clock == now && m.known.len() == db.len() && {
                    let live = |v: &usize, w: &usize| db.linked(&name(*v), &name(*w));
                    m.links.len() == db.link_count() && m.links.keys().all(|(a, b)| live(a, b))
                };
                if same {
                    let mut twin = Archipelago::in_memory(options(s.hub_limit, s.glance)).unwrap();
                    history[..k].iter().for_each(|&c| drop(make(&mut twin, c)));
                    if state(&db, s.n) == state(&twin, s.n) {
                        found.push((k, m, twin));
                    }
                }
            }
            assert!(!found.is_empty(), "{what}: not a prefix");
            let mut next = Vec::new();
            for step in 0..60 {
                let call = random_call(&mut rng, &found[0].1, s);
                let changes = make(&mut db, call);
                next.push(call);
                let now = state(&db, s.n);
                found.retain_mut(|(_, m, twin)| {
                    m.make(call);
                    make(twin, call) == changes && state(twin, s.n) == now
                });
                assert!(!found.is_empty(), "{what} step {step}: went another way");
            }
            let (k, m, _) = found.swap_remove(0);
            shortened += (k < history.len()) as usize;
            history.truncate(k);
            history.extend(next);
            model = m;
            compare(&db, &model, s.n, &what);
            db.sync().unwrap();
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
    println!("{shortened} crashes lost unsynced calls, {compactions} compactions");
    assert!(shortened > 100 && compactions > 100);
}

type Row = (IslandId, usize, Vec<i64>, bool);
type State = (Vec<Option<Row>>, Vec<Option<Duration>>);
fn state(db: &Archipelago, n: usize) -> State {
    let row = |v| {
        let i = db.island(&name(v))?;
        Some((i.id, i.size, i.totals().map(|t| t.1).collect(), db.is_hub(&name(v))))
    };
    let pairs = (0..n).flat_map(|a| (0..a).map(move |b| (a, b)));
    let left = pairs.map(|(a, b)| db.time_left(&name(a), &name(b))).collect();
    ((0..n).map(row).collect(), left)
}

#[test]
fn refuses_what_it_should() {
    let mut db = Archipelago::in_memory(options(None, 64)).unwrap();
    let ms = Duration::from_millis;
    assert!(db.link("a", "a").is_err());
    assert!(db.link_for("a", "b", ms(0)).is_err());
    assert!(db.add("a", "nope", 1).is_err());
    assert!(db.link("a", &"x".repeat(5000)).is_err());
    assert!(db.is_empty(), "a refused call must change nothing");
    db.add("a", "spend", i64::MAX - 1).unwrap();
    assert!(db.add("b", "spend", 2).is_err(), "could overflow if they met");
    db.add("b", "spend", 1).unwrap();
    db.link("a", "b").unwrap();
    assert_eq!(db.island("a").unwrap().total("spend"), Some(i64::MAX));
    assert!(Archipelago::in_memory(Options { hub_limit: Some(0), ..Options::default() }).is_err());
    let twice = Options { counters: vec!["x".into(), "x".into()], ..Options::default() };
    assert!(Archipelago::in_memory(twice).is_err());
}

#[test]
fn one_limit_covers_a_whole_island() {
    let mut db = Archipelago::in_memory(options(None, 64)).unwrap();
    let ms = Duration::from_millis;
    assert!(db.add_if("a", "spend", 3, &[Condition::at_most("spend", 4)]).unwrap());
    assert!(db.add_if("b", "spend", 1, &[Condition::at_most("spend", 4)]).unwrap());
    db.link_for("a", "card", ms(10)).unwrap();
    db.link_for("b", "card", ms(10)).unwrap();
    assert!(
        !db.add_if("b", "spend", 1, &[Condition::at_most("spend", 4)]).unwrap(),
        "together they have used 4"
    );
    db.advance(ms(10));
    assert!(db.add_if("b", "spend", 1, &[Condition::at_most("spend", 4)]).unwrap(), "apart again");
}

#[test]
fn what_has_no_links_and_no_counts_is_forgotten() {
    let mut db = Archipelago::in_memory(options(None, 64)).unwrap();
    db.add("a", "spend", 5).unwrap();
    db.add("a", "flagged", 1).unwrap();
    db.link("a", "b").unwrap();
    db.unlink("a", "b");
    assert_eq!((db.len(), db.island("b")), (1, None));
    db.add("a", "spend", -5).unwrap();
    assert!(db.island("a").is_some());
    db.add("a", "flagged", -1).unwrap();
    db.add("never", "spend", 0).unwrap();
    assert!(db.is_empty() && db.island("a").is_none());
    db.check_all();
}

#[test]
fn a_renewed_link_outlives_its_first_deadline() {
    let mut db = Archipelago::in_memory(options(None, 64)).unwrap();
    let ms = Duration::from_millis;
    db.link_for("a", "b", ms(100)).unwrap();
    db.advance(ms(60));
    db.link_for("b", "a", ms(100)).unwrap();
    db.link_for("a", "b", ms(1)).unwrap(); // never shortens
    db.advance(ms(159));
    assert!(db.connected("a", "b"));
    db.advance(ms(160));
    assert!(!db.connected("a", "b"));
}

#[test]
fn one_process_at_a_time_and_fixed_options() {
    let dir = fresh_dir("lock");
    let db = Archipelago::open(&dir, options(None, 64)).unwrap();
    assert!(Archipelago::open(&dir, options(None, 64)).is_err());
    drop(db);
    assert!(Archipelago::open(&dir, options(Some(5), 64)).is_err());
    assert!(Archipelago::open(&dir, options(None, 0)).is_ok());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Larger graphs, so that islands span many blocks. Compares sizes, totals and
/// identifiers with a search after every few steps.
#[test]
fn large_islands_match_a_search() {
    for (seed, n, links) in [(1, 600, 640), (2, 2500, 2600), (3, 900, 2500), (4, 3000, 2900)] {
        let mut rng = Rng(seed);
        let mut db = Archipelago::in_memory(options(None, (seed as usize - 1) * 40)).unwrap();
        let names: Vec<String> = (0..n).map(name).collect();
        names.iter().enumerate().for_each(|(v, k)| db.add(k, "spend", v as i64 % 7).unwrap());
        // Mostly near neighbors, which makes long, thin islands.
        let mut present: Vec<(usize, usize)> = Vec::new();
        let mut set = HashSet::new();
        for step in 0..6 * links {
            if present.len() >= links && rng.below(100) < 60 || rng.below(100) < 25 {
                if present.is_empty() {
                    continue;
                }
                let (a, b) = present.swap_remove(rng.below(present.len()));
                set.remove(&(a, b));
                db.unlink(&names[a], &names[b]);
            } else {
                let a = rng.below(n - 1);
                let far = if rng.below(20) == 0 { n } else { 6 };
                let b = (a + 1 + rng.below(far)).min(n - 1);
                if a != b && set.insert((a, b)) {
                    present.push((a, b));
                    db.link(&names[a], &names[b]).unwrap();
                }
            }
            if step % (links / 4) != 0 {
                continue;
            }
            db.check_all();
            let mut near = vec![Vec::new(); n];
            present.iter().for_each(|&(a, b)| {
                near[a].push(b);
                near[b].push(a);
            });
            let mut seen = vec![false; n];
            let mut islands = 0;
            for v in 0..n {
                if seen[v] {
                    continue;
                }
                seen[v] = true;
                let mut island = vec![v];
                let mut i = 0;
                while i < island.len() {
                    for &w in &near[island[i]] {
                        if !std::mem::replace(&mut seen[w], true) {
                            island.push(w);
                        }
                    }
                    i += 1;
                }
                let Some(got) = db.island(&names[v]) else {
                    assert!(island.len() == 1 && v % 7 == 0, "{v} is gone");
                    continue;
                };
                islands += 1;
                assert_eq!(got.size, island.len());
                let total: i64 = island.iter().map(|&w| w as i64 % 7).sum();
                assert_eq!(got.total("spend"), Some(total));
                let listed: BTreeSet<&str> = db.members(&names[v]).collect();
                assert_eq!(listed, island.iter().map(|&w| &*names[w]).collect());
            }
            assert_eq!(db.island_count(), islands);
        }
    }
}

/// Links that expire together, in meshes with very different parts dying. A
/// second database is reopened before every step, so that its trees look quite
/// different. Both must do exactly the same, and agree with a search.
#[test]
fn many_links_can_expire_at_once() {
    let mut splits = 0;
    for seed in 0..135 {
        let mut rng = Rng(500 + seed);
        let side = [6, 16, 30][seed as usize % 3];
        let hub_limit = [None, Some(9), Some(30)][seed as usize / 3 % 3];
        let glance = [0, 3, 512][seed as usize / 9 % 3];
        let dir = fresh_dir(&format!("expire-{seed}"));
        let mut db = Archipelago::in_memory(options(hub_limit, glance)).unwrap();
        let mut twin = Archipelago::open(&dir, options(hub_limit, glance)).unwrap();
        let mut model = Model { hub_limit, ..Model::default() };
        let mut clock = 0;
        for round in 0..6 {
            let what = format!("seed {seed} round {round}");
            // What goes dark at the end of the round: a corner, stripes, some
            // devices, all, or nothing but a few links.
            let (kind, cut) = (rng.below(5), 1 + rng.below(side));
            let mut unlucky: Vec<bool> = (0..side * side).map(|_| rng.below(8) == 0).collect();
            unlucky[0] |= kind == 2;
            let dies = |v: usize| match kind {
                0 => v / side < cut && v % side < cut,
                1 => v / side % 5 == 2,
                2 => unlucky[v],
                3 => true,
                _ => false,
            };
            for v in 0..side * side {
                let near =
                    [(v % side + 1 < side, v + 1), (true, v + side), (v % side > 0, v + side - 1)];
                for (ok, w) in near {
                    if !ok || w >= side * side || rng.below(10) == 0 {
                        continue;
                    }
                    let soon = dies(v) || dies(w) || rng.below(40) == 0;
                    let call = Call::Link(
                        v,
                        w,
                        Some(if soon { 10 } else { 10 + 20 * rng.below(3) as u64 }),
                    );
                    make(&mut db, call);
                    make(&mut twin, call);
                    model.apply(call);
                }
                if rng.below(side) < 3 {
                    // Many of these make a hub, and it stops being one again
                    // while some of its links are still there.
                    let life = if rng.below(4) == 0 { 30 } else { 10 };
                    let call = Call::Link(rng.below(3) + side * side, v, Some(life));
                    make(&mut db, call);
                    make(&mut twin, call);
                    model.apply(call);
                }
            }
            twin.compact().unwrap();
            drop(twin);
            twin = Archipelago::open(&dir, options(hub_limit, glance)).unwrap();
            clock += 10;
            let call = Call::Advance(clock);
            let changes = make(&mut db, call);
            assert_eq!(changes, make(&mut twin, call), "{what}: they went separate ways");
            model.make(call);
            db.check_all();
            twin.check_all();
            let n = side * side + 3;
            for v in 0..n {
                let row = |db: &Archipelago| db.island(&name(v)).map(|i| (i.id, i.size));
                assert_eq!(row(&db), row(&twin), "{what}");
            }
            let mut found = 0;
            for island in model.fast_islands() {
                found += 1;
                let got = db.island(&name(island[0])).unwrap();
                assert_eq!(got.size, island.len(), "{what}");
                assert!(
                    island.iter().all(|&v| db.island(&name(v)).unwrap().id == got.id),
                    "{what}"
                );
            }
            assert_eq!((db.island_count(), db.len()), (found, model.known.len()), "{what}");
            splits += changes.len();
        }
        drop(twin);
        std::fs::remove_dir_all(&dir).unwrap();
    }
    assert!(splits > 10_000);
}

/// A reopened database, built all at once, must behave as the original does.
#[test]
fn a_large_database_reopens_as_it_was() {
    let dir = fresh_dir("reopen");
    let mut rng = Rng(77);
    let n = 5000;
    let mut db = Archipelago::open(&dir, options(Some(12), 64)).unwrap();
    for _ in 0..12_000 {
        let (a, b) = (rng.below(n), rng.below(n));
        if a != b && rng.below(3) > 0 {
            db.link(&name(a), &name(b.min(a + 3).max(a.saturating_sub(3)).max(1))).ok();
            db.add(&name(b), "flagged", 1).unwrap();
        } else {
            db.unlink(&name(a), &name(a + 1));
        }
    }
    db.compact().unwrap();
    drop(db);
    let mut db = Archipelago::open(&dir, options(Some(12), 64)).unwrap();
    db.check_all();
    // Replaying the log must give the same as the snapshot plus these calls.
    let calls: Vec<(usize, usize)> = (0..3000).map(|_| (rng.below(n), 1 + rng.below(3))).collect();
    let mut before = Vec::new();
    for &(a, d) in &calls {
        before.extend(db.unlink(&name(a), &name(a + d)));
        before.extend(db.link(&name(a + d), &name(a)).unwrap());
    }
    db.sync().unwrap();
    db.check_all();
    let was: Vec<_> = (0..n).map(|v| db.island(&name(v)).map(|i| (i.id, i.size))).collect();
    drop(db);
    let db = Archipelago::open(&dir, options(Some(12), 64)).unwrap();
    db.check_all();
    assert!(!before.is_empty());
    assert_eq!(
        was,
        (0..n).map(|v| db.island(&name(v)).map(|i| (i.id, i.size))).collect::<Vec<_>>()
    );
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Renewals from many threads at once, next to each other and out of order.
#[test]
fn renewals_can_run_at_the_same_time() {
    let mut db = Archipelago::in_memory(options(None, 64)).unwrap();
    let ms = Duration::from_millis;
    (0..100).for_each(|v| drop(db.link_for(&name(v), &name(v + 1), ms(10)).unwrap()));
    // What thread `t` does in step `i`.
    let step = |t: usize, i: usize| ((i * 7 + t) % 100, ms(100 + (i * 31 + t * 13) as u64 % 997));
    std::thread::scope(|s| {
        for t in 0..4 {
            let db = &db;
            s.spawn(move || {
                for i in 0..20_000 {
                    let (v, life) = step(t, i);
                    assert!(db.renew(&name(v + 1), &name(v), life).unwrap());
                }
            });
        }
    });
    let mut longest = [ms(10); 100];
    for (v, life) in (0..4).flat_map(|t| (0..20_000).map(move |i| step(t, i))) {
        longest[v] = longest[v].max(life);
    }
    assert!(!db.renew("k0", "k2", ms(5)).unwrap(), "not linked");
    assert!((0..100).all(|v| db.time_left(&name(v), &name(v + 1)) == Some(longest[v])));
    assert_eq!(db.island("k0").unwrap().size, 101);
}

#[test]
fn a_handle_finds_only_its_own_thing() {
    let mut db = Archipelago::in_memory(options(None, 64)).unwrap();
    let ms = Duration::from_millis;
    db.link_for("a", "b", ms(10)).unwrap();
    let (a, b) = (db.handle("a").unwrap(), db.handle("b").unwrap());
    assert_eq!(db.island_of(a), db.island("a"));
    assert!(db.renew_by(a, b, ms(20)).unwrap());
    db.advance(ms(10));
    assert!(db.linked("a", "b"));
    db.advance(ms(20));
    assert!(db.island_of(a).is_none());
    // Both numbers are used again, once by a thing with the same key.
    db.link("a", "c").unwrap();
    assert!(db.island_of(a).is_none() && db.island_of(b).is_none());
    assert!(!db.renew_by(a, b, ms(9)).unwrap());
    assert_eq!(db.island_of(db.handle("a").unwrap()).unwrap().size, 2);
    assert!(db.handle("b").is_none());
}

fn make_in(tx: &mut Transaction, call: Call) -> Vec<Change> {
    let ms = Duration::from_millis;
    match call {
        Call::Link(a, b, None) => tx.link(&name(a), &name(b)).unwrap(),
        Call::Link(a, b, Some(t)) => tx.link_for(&name(a), &name(b), ms(t)).unwrap(),
        Call::Unlink(a, b) => tx.unlink(&name(a), &name(b)),
        Call::Add(v, c, x) => {
            tx.add(&name(v), COUNTERS[c], x).unwrap();
            vec![]
        }
        Call::Advance(_) => unreachable!("time stands still"),
    }
}

/// Every answer about every thing, identifiers included.
type Answers = Vec<(Option<(IslandId, usize, Vec<i64>)>, bool, Vec<(String, Duration)>)>;

fn answers(db: &Archipelago, n: usize) -> (Answers, [u64; 4]) {
    let all = (0..n).map(name).map(|k| {
        let island = db.island(&k).map(|i| (i.id, i.size, i.totals().map(|t| t.1).collect()));
        let mut links: Vec<_> = db.links(&k).map(|(k, t)| (k.to_owned(), t)).collect();
        links.sort();
        (island, db.is_hub(&k), links)
    });
    let sizes = [db.len(), db.link_count(), db.island_count()].map(|x| x as u64);
    (all.collect(), [sizes[0], sizes[1], sizes[2], db.change_count()])
}

/// What was tried and taken back leaves no trace, now or later, and what was tried
/// is what then happens. One copy does all of it, the other only what counts.
#[test]
fn what_is_taken_back_leaves_no_trace() {
    let (mut tried, mut hubs, mut splits, mut unmet) = (0, 0, 0, [0; 2]);
    for seed in 0..25 {
        for (i, s) in SHAPES.iter().enumerate() {
            let mut rng = Rng(9000 + seed * 100 + i as u64);
            let dir = fresh_dir("no-trace");
            let options = options(s.hub_limit, s.glance);
            let mut db = Archipelago::open(&dir, options.clone()).unwrap();
            let mut twin = Archipelago::in_memory(options.clone()).unwrap();
            let mut model = Model { hub_limit: s.hub_limit, ..Model::default() };
            for step in 0..120 {
                let what = format!("seed {seed} shape {i} step {step}");
                // Some calls that belong together.
                let mut after = model.clone();
                let mut calls = Vec::new();
                for _ in 0..1 + rng.below(6) {
                    let call = random_call(&mut rng, &after, s);
                    if !matches!(call, Call::Advance(_)) {
                        after.apply(call);
                        calls.push(call);
                    }
                }
                let before = answers(&twin, s.n);
                let look = |tx: &Transaction| -> Vec<_> {
                    let island = |k: String| tx.island(&k).map(|i| (i.id, i.size));
                    (0..s.n).map(name).map(island).collect()
                };
                let trial = db.dry_run(|tx| {
                    let changes: Vec<_> = calls.iter().map(|c| make_in(tx, *c)).collect();
                    (changes, look(tx))
                });
                db.check_all();
                assert_eq!(answers(&db, s.n), before, "{what}: {calls:?}");
                tried += 1;
                hubs += (after.hubs != model.hubs) as usize;
                let split = |c: &&Change| matches!(c, Change::Split { .. });
                splits += trial.0.iter().flatten().filter(split).count();

                // A condition on a link, against the plain way: do it and look.
                let (a, b) = (rng.below(s.n), rng.below(s.n));
                if a != b {
                    let mut then = model.clone();
                    then.make(Call::Link(a, b, Some(50)));
                    let size = then.islands().iter().map(|i| i.len()).max().unwrap() as i64;
                    let bound = 1 + rng.below(size as usize) as i64;
                    let total = rng.below(1000) as i64 - 500;
                    let conditions =
                        [Condition::at_most("size", bound), Condition::at_least("flagged", total)];
                    let good = |v: usize| {
                        let islands = then.islands();
                        let island = islands.iter().find(|i| i.contains(&v)).unwrap();
                        let count = |v| then.counts.get(v).map_or(0, |c| c[0]);
                        island.len() as i64 <= bound
                            && island.iter().map(count).sum::<i64>() >= total
                    };
                    let life = Some(Duration::from_millis(50));
                    let did = db.link_if(&name(a), &name(b), life, &conditions).unwrap();
                    assert_eq!(did.is_some(), good(a) && good(b), "{what}: {a} {b} {conditions:?}");
                    unmet[did.is_some() as usize] += 1;
                    db.check_all();
                    if let Some(changes) = did {
                        assert_eq!(make(&mut twin, Call::Link(a, b, Some(50))), changes, "{what}");
                        model = then;
                    }
                    assert_eq!(answers(&db, s.n), answers(&twin, s.n), "{what}");
                }

                // The same calls for real, or a failure at the end.
                if rng.below(3) > 0 {
                    let fail = rng.below(4) == 0;
                    let mut guarded = Vec::new();
                    for _ in 0..rng.below(4) {
                        let a = rng.below(s.n);
                        let b = (a + 1 + rng.below(s.n - 1)) % s.n;
                        guarded.push((a, b, 1 + rng.below(s.n) as i64));
                    }
                    let mut kept = Vec::new();
                    let life = Some(Duration::from_millis(50));
                    let done = db.transact(|tx| {
                        let changes: Vec<_> = calls.iter().map(|c| make_in(tx, *c)).collect();
                        let seen = look(tx);
                        // Refusals in between do not end it, and leave no trace either.
                        for (a, b, limit) in &guarded {
                            let limit = [Condition::at_most("size", *limit)];
                            if tx.link_if(&name(*a), &name(*b), life, &limit)?.is_some() {
                                kept.push((*a, *b));
                            }
                        }
                        tx.unlink(&name(0), &name(1));
                        if fail {
                            Err(Error::TooFar)
                        } else {
                            Ok((changes, seen))
                        }
                    });
                    assert_eq!(done.is_err(), fail);
                    if let Ok(done) = done {
                        if before == answers(&twin, s.n) {
                            assert_eq!(done, trial, "{what}: it said something else");
                        }
                        twin.transact(|tx| {
                            calls.iter().for_each(|c| drop(make_in(tx, *c)));
                            kept.iter().for_each(|&(a, b)| {
                                drop(tx.link_for(&name(a), &name(b), Duration::from_millis(50)))
                            });
                            tx.unlink(&name(0), &name(1));
                            Ok::<_, Error>(())
                        })
                        .unwrap();
                        calls.iter().for_each(|c| model.apply(*c));
                        kept.iter().for_each(|&(a, b)| model.apply(Call::Link(a, b, Some(50))));
                        model.apply(Call::Unlink(0, 1));
                        model.settle();
                    }
                }
                let call = Call::Advance(model.clock + rng.below(40) as u64);
                assert_eq!(make(&mut db, call), make(&mut twin, call), "{what}");
                model.make(call);
                assert_eq!(answers(&db, s.n), answers(&twin, s.n), "{what}");
                compare(&db, &model, s.n, &what);
                db.check_all();
                if step % 40 == 39 {
                    db.sync().unwrap();
                    drop(db);
                    db = Archipelago::open(&dir, options.clone()).unwrap();
                    assert_eq!(answers(&db, s.n), answers(&twin, s.n), "{what}: reopened");
                }
            }
            drop(db);
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }
    println!("{tried} tried, {hubs} with hubs, {splits} splits, {unmet:?} conditions");
    assert!(hubs > 1000 && splits > 5000 && unmet.iter().all(|&n| n > 2000));
}

#[test]
fn a_transaction_that_is_too_long_has_no_effect() {
    let mut db = Archipelago::in_memory(Options::default()).unwrap();
    let long = "x".repeat(1000);
    let result = db
        .transact(|tx| (0..2000).try_for_each(|i| tx.link("hub", &format!("{long}{i}")).map(drop)));
    assert!(matches!(result, Err(Error::TooLong)));
    assert!(db.is_empty() && db.link_count() == 0);
    assert!(Archipelago::in_memory(Options {
        counters: vec!["size".into()],
        ..Options::default()
    })
    .is_err());
}

/// One link between two dense halves comes and goes. Every time, all links of a half
/// have to be ruled out, or a detour found that is far away, until a full search puts
/// them out of the way.
#[test]
fn the_same_long_look_is_not_needed_forever() {
    let side = 40;
    let key = |h: usize, x: usize, y: usize| format!("{h}:{x}:{y}");
    for detour in [false, true] {
        let mut db = Archipelago::in_memory(Options::default()).unwrap();
        for h in 0..2 {
            for (x, y) in (0..side * side).map(|i| (i / side, i % side)) {
                for (dx, dy) in [(0, 1), (1, 0), (1, 1), (0, 2), (2, 0), (2, 1), (1, 2)] {
                    if x + dx < side && y + dy < side {
                        db.link(&key(h, x, y), &key(h, x + dx, y + dy)).unwrap();
                    }
                }
            }
        }
        let (a, b) = (key(0, 0, 0), key(1, 0, 0));
        let far = [key(0, side - 1, side - 1), key(1, side - 1, side - 1)];
        let mut rng = Rng(3);
        for round in 0..90 {
            db.link(&a, &b).unwrap();
            if detour {
                db.link(&far[0], &far[1]).unwrap();
            }
            // New links in between start at the lowest level again.
            for _ in 0..40 {
                let mut any = || key(round % 2, rng.below(side), rng.below(side));
                let (c, d) = (any(), any());
                if c != d {
                    db.link(&c, &d).unwrap();
                }
            }
            let changes = db.unlink(&a, &b);
            assert_eq!((changes.len(), db.connected(&a, &b)), (!detour as usize, detour));
            assert_eq!(db.island(&a).unwrap().size, side * side * (1 + detour as usize));
            db.check_all();
            if detour {
                // The detour goes, so that the next round starts afresh.
                db.link(&a, &b).unwrap();
                assert!(db.unlink(&far[0], &far[1]).is_empty());
                db.check_all();
            }
        }
        // All of it still comes apart as it should.
        for x in 0..side {
            db.unlink(&key(0, x, 0), &key(0, x, 1));
            db.unlink(&key(0, x, 0), &key(0, x, 2));
        }
        db.check_all();
    }
}
