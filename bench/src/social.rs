//! The wrong job for Archipelago, on purpose: a social network, where people ask
//! about friends and not about groups. Links do not expire here.
use crate::stores::{Reply, Resp};
use crate::world::Rng;
use postgres::{Client, NoTls};
use std::collections::BTreeSet;
use std::io::Write;
use std::time::Instant;

const PEOPLE: usize = 50_000;
const FRIENDS: usize = 20;

/// One way to store the network. `None` if it cannot answer.
trait Network {
    fn name(&self) -> &str;
    fn load(&mut self, links: &[(u32, u32)]);
    /// Memory in use, or space on disk, in MB, and which of the two.
    fn space(&mut self) -> (f64, &'static str);
    fn are_friends(&mut self, a: u32, b: u32) -> bool;
    fn friends(&mut self, a: u32) -> usize;
    /// Friends of friends, without the friends and the person.
    fn second(&mut self, a: u32) -> Option<usize>;
    /// How many steps from one to the other.
    fn steps(&mut self, a: u32, b: u32) -> Option<usize>;
    /// Adds a friendship and waits until it is on disk.
    fn befriend(&mut self, a: u32, b: u32) -> Option<()>;
}

fn redis_mb(net: &mut Resp) -> f64 {
    let Reply::Text(info) = net.ask(&["INFO", "memory"]) else { panic!() };
    let used = info.lines().find_map(|l| l.strip_prefix("used_memory:")).unwrap();
    used.parse::<f64>().unwrap() / 1e6
}

struct Archipelago(Resp, Resp, u32);
impl Network for Archipelago {
    fn name(&self) -> &str {
        "Archipelago"
    }
    fn load(&mut self, links: &[(u32, u32)]) {
        for (a, b) in links {
            self.0.queue(&["LINK", &format!("p{a}"), &format!("p{b}")]);
        }
        self.0.flush();
    }
    fn space(&mut self) -> (f64, &'static str) {
        let status = std::fs::read_to_string(format!("/proc/{}/status", self.2)).unwrap();
        let rss = status.lines().find_map(|l| l.strip_prefix("VmRSS:")).unwrap();
        (rss.trim().trim_end_matches(" kB").parse::<f64>().unwrap() / 1e3, "memory")
    }
    fn are_friends(&mut self, a: u32, b: u32) -> bool {
        matches!(self.0.ask(&["LINKED", &format!("p{a}"), &format!("p{b}")]), Reply::Int(1))
    }
    fn friends(&mut self, a: u32) -> usize {
        self.0.ask(&["LINKS", &format!("p{a}"), "100000"]).array().len() / 2
    }
    fn second(&mut self, a: u32) -> Option<usize> {
        // There is no such command, so it takes a call per friend.
        let me = format!("p{a}");
        let mut list = |key: &str| -> Vec<String> {
            let r = self.0.ask(&["LINKS", key, "100000"]);
            let names = r.array().iter().step_by(2);
            names.map(|n| if let Reply::Text(n) = n { n.clone() } else { panic!() }).collect()
        };
        let first = list(&me);
        let mut all: BTreeSet<String> = first.iter().flat_map(|f| list(f)).collect();
        all.retain(|p| !first.contains(p));
        all.remove(&me);
        Some(all.len())
    }
    fn steps(&mut self, a: u32, b: u32) -> Option<usize> {
        let r = self.0.ask(&["PATH", &format!("p{a}"), &format!("p{b}"), "100000000"]);
        Some(r.array().len() - 1)
    }
    fn befriend(&mut self, a: u32, b: u32) -> Option<()> {
        self.1.ask(&["LINK", &format!("p{a}"), &format!("p{b}")]);
        Some(())
    }
}

struct Redis(Resp, String);
impl Network for Redis {
    fn name(&self) -> &str {
        "Redis"
    }
    fn load(&mut self, links: &[(u32, u32)]) {
        for (a, b) in links {
            self.0.queue(&["SADD", &format!("f:{a}"), &b.to_string()]);
            self.0.queue(&["SADD", &format!("f:{b}"), &a.to_string()]);
        }
        self.0.flush();
        let script = "local own = redis.call('SMEMBERS', 'f:' .. ARGV[1]) \
            local seen, n = {[ARGV[1]] = true}, 0 \
            for _, f in ipairs(own) do seen[f] = true end \
            for _, f in ipairs(own) do for _, g in ipairs(redis.call('SMEMBERS', 'f:' .. f)) do \
              if not seen[g] then seen[g] = true; n = n + 1 end end end return n";
        let Reply::Text(id) = self.0.ask(&["SCRIPT", "LOAD", script]) else { panic!() };
        self.1 = id;
    }
    fn space(&mut self) -> (f64, &'static str) {
        (redis_mb(&mut self.0), "memory")
    }
    fn are_friends(&mut self, a: u32, b: u32) -> bool {
        matches!(self.0.ask(&["SISMEMBER", &format!("f:{a}"), &b.to_string()]), Reply::Int(1))
    }
    fn friends(&mut self, a: u32) -> usize {
        self.0.ask(&["SMEMBERS", &format!("f:{a}")]).array().len()
    }
    fn second(&mut self, a: u32) -> Option<usize> {
        let id = self.1.clone();
        let Reply::Int(n) = self.0.ask(&["EVALSHA", &id, "0", &a.to_string()]) else { panic!() };
        Some(n as usize)
    }
    fn steps(&mut self, _: u32, _: u32) -> Option<usize> {
        None
    }
    fn befriend(&mut self, a: u32, b: u32) -> Option<()> {
        // Both sides in one transaction. The caller has turned on saving always.
        for command in [
            &["MULTI"][..],
            &["SADD", &format!("f:{a}"), &b.to_string()],
            &["SADD", &format!("f:{b}"), &a.to_string()],
            &["EXEC"],
        ] {
            self.0.queue(command);
        }
        self.0.flush();
        Some(())
    }
}

struct Falkor(Resp);
impl Falkor {
    fn number(&mut self, q: &str) -> i64 {
        let r = self.0.ask(&["GRAPH.QUERY", "social", q]);
        let Reply::Int(n) = r.array()[1].array()[0].array()[0] else { panic!("{r:?}") };
        n
    }
}
impl Network for Falkor {
    fn name(&self) -> &str {
        "FalkorDB"
    }
    fn load(&mut self, links: &[(u32, u32)]) {
        let mut run = |q: &str| drop(self.0.ask(&["GRAPH.QUERY", "social", q]));
        run("CREATE INDEX FOR (p:P) ON (p.id)");
        run(&format!("UNWIND range(0, {}) AS i CREATE (:P {{id: i}})", PEOPLE - 1));
        for chunk in links.chunks(5000) {
            let rows: Vec<String> = chunk.iter().map(|(a, b)| format!("[{a},{b}]")).collect();
            run(&format!(
                "UNWIND [{}] AS r MATCH (a:P {{id: r[0]}}), (b:P {{id: r[1]}}) CREATE (a)-[:F]->(b)",
                rows.join(",")
            ));
        }
    }
    fn space(&mut self) -> (f64, &'static str) {
        // Its matrices are not all in what Redis counts, so take the process.
        let Reply::Text(info) = self.0.ask(&["INFO", "memory"]) else { panic!() };
        let used = info.lines().find_map(|l| l.strip_prefix("used_memory_rss:")).unwrap();
        (used.parse::<f64>().unwrap() / 1e6, "memory")
    }
    fn are_friends(&mut self, a: u32, b: u32) -> bool {
        self.number(&format!("MATCH (:P {{id: {a}}})-[f:F]-(:P {{id: {b}}}) RETURN count(f)")) > 0
    }
    fn friends(&mut self, a: u32) -> usize {
        let q = format!("MATCH (:P {{id: {a}}})-[:F]-(p) RETURN p.id");
        self.0.ask(&["GRAPH.QUERY", "social", &q]).array()[1].array().len()
    }
    fn second(&mut self, a: u32) -> Option<usize> {
        Some(self.number(&format!(
            "MATCH (a:P {{id: {a}}})-[:F]-(b) WITH a, collect(b) AS own \
             MATCH (a)-[:F]-()-[:F]-(c) WHERE c <> a AND NOT c IN own RETURN count(DISTINCT c)"
        )) as usize)
    }
    fn steps(&mut self, a: u32, b: u32) -> Option<usize> {
        Some(self.number(&format!(
            "MATCH (a:P {{id: {a}}}), (b:P {{id: {b}}}) \
             CALL algo.SPpaths({{sourceNode: a, targetNode: b, relTypes: ['F'], \
                                relDirection: 'both', pathCount: 1}}) \
             YIELD path RETURN length(path)"
        )) as usize)
    }
    fn befriend(&mut self, _: u32, _: u32) -> Option<()> {
        None // This server does not save to disk.
    }
}

struct Postgres(Client);
impl Network for Postgres {
    fn name(&self) -> &str {
        "PostgreSQL"
    }
    fn load(&mut self, links: &[(u32, u32)]) {
        let sql = "DROP TABLE IF EXISTS friends; CREATE TABLE friends (a int, b int)";
        self.0.batch_execute(sql).unwrap();
        let mut copy = self.0.copy_in("COPY friends FROM STDIN").unwrap();
        links.iter().for_each(|(a, b)| write!(copy, "{a}\t{b}\n{b}\t{a}\n").unwrap());
        copy.finish().unwrap();
        let sql = "ALTER TABLE friends ADD PRIMARY KEY (a, b); VACUUM ANALYZE friends";
        sql.split("; ").for_each(|s| self.0.batch_execute(s).unwrap());
    }
    fn space(&mut self) -> (f64, &'static str) {
        let row = self.0.query_one("SELECT pg_total_relation_size('friends')", &[]).unwrap();
        (row.get::<_, i64>(0) as f64 / 1e6, "disk")
    }
    fn are_friends(&mut self, a: u32, b: u32) -> bool {
        let s = self.0.prepare_typed_cached("SELECT 1 FROM friends WHERE a = $1 AND b = $2");
        !self.0.query(&s, &[&(a as i32), &(b as i32)]).unwrap().is_empty()
    }
    fn friends(&mut self, a: u32) -> usize {
        let s = self.0.prepare_typed_cached("SELECT b FROM friends WHERE a = $1");
        self.0.query(&s, &[&(a as i32)]).unwrap().len()
    }
    fn second(&mut self, a: u32) -> Option<usize> {
        let s = self.0.prepare_typed_cached(
            "SELECT count(*) FROM (SELECT g.b FROM friends f JOIN friends g ON g.a = f.b WHERE f.a = $1
             EXCEPT SELECT b FROM friends WHERE a = $1) x WHERE b <> $1",
        );
        Some(self.0.query_one(&s, &[&(a as i32)]).unwrap().get::<_, i64>(0) as usize)
    }
    fn steps(&mut self, _: u32, _: u32) -> Option<usize> {
        None
    }
    fn befriend(&mut self, a: u32, b: u32) -> Option<()> {
        let s = self.0.prepare_typed_cached(
            "INSERT INTO friends VALUES ($1, $2), ($2, $1) ON CONFLICT DO NOTHING",
        );
        self.0.execute(&s, &[&(a as i32), &(b as i32)]).unwrap();
        Some(())
    }
}

/// Remembers prepared statements by their text.
trait Cached {
    fn prepare_typed_cached(&mut self, sql: &str) -> postgres::Statement;
}
thread_local! {
    static STATEMENTS: std::cell::RefCell<std::collections::HashMap<String, postgres::Statement>> =
        Default::default();
}
impl Cached for Client {
    fn prepare_typed_cached(&mut self, sql: &str) -> postgres::Statement {
        STATEMENTS.with_borrow_mut(|all| {
            all.entry(sql.into()).or_insert_with(|| self.prepare(sql).unwrap()).clone()
        })
    }
}

pub fn run() {
    let env = |k: &str| std::env::var(k);
    let mut rng = Rng(8);
    let mut links = BTreeSet::new();
    while links.len() < PEOPLE * FRIENDS / 2 {
        let a = rng.below(PEOPLE);
        // Half of all friends live close by.
        let b = if rng.chance(50.0) { (a + 1 + rng.below(60)) % PEOPLE } else { rng.below(PEOPLE) };
        if a != b {
            links.insert((a.min(b) as u32, a.max(b) as u32));
        }
    }
    let mut links: Vec<_> = links.into_iter().collect();
    (1..links.len()).rev().for_each(|i| links.swap(i, rng.below(i + 1)));
    println!("\n### The wrong job: a social network\n");
    println!("{PEOPLE} people and {} friendships. One call at a time, in us.\n", links.len());
    println!("| System | load, s | space, MB | are these two friends? | list {FRIENDS} friends | friends of friends | steps between two people | new friendship, on disk |");
    println!("|---|---|---|---|---|---|---|---|");

    let at = env("ARCHIPELAGO").unwrap();
    let durable = env("DURABLE").unwrap();
    let pid = env("ARCHIPELAGO_PID").unwrap().parse().unwrap();
    let mut all: Vec<Box<dyn Network>> =
        vec![Box::new(Archipelago(Resp::connect(&at), Resp::connect(&durable), pid))];
    if let Ok(at) = env("REDIS") {
        all.push(Box::new(Redis(Resp::connect(&at), String::new())));
    }
    if let Ok(at) = env("FALKOR") {
        all.push(Box::new(Falkor(Resp::connect(&at))));
    }
    if let Ok(at) = env("POSTGRES") {
        let mut db = Client::connect(&at, NoTls).unwrap();
        db.batch_execute("SET synchronous_commit = on").unwrap();
        all.push(Box::new(Postgres(db)));
    }
    let mut answers: Vec<Vec<usize>> = Vec::new();
    let mut known: Option<Vec<usize>> = None;
    for s in &mut all {
        let t = Instant::now();
        s.load(&links);
        let loaded = t.elapsed().as_secs_f64();
        let (mb, kind) = s.space();
        if s.name() == "Redis" {
            // Only for the last column.
            let at = env("REDIS").unwrap();
            Resp::connect(&at).ask(&["CONFIG", "SET", "appendfsync", "always"]);
        }
        let mut rng = Rng(99);
        let mut found = Vec::new();
        let mut time = |n: usize, f: &mut dyn FnMut(u32, u32) -> Option<usize>| -> String {
            let pairs: Vec<_> = (0..n)
                .map(|_| {
                    let a = rng.below(PEOPLE);
                    (a as u32, ((a + 1 + rng.below(PEOPLE - 1)) % PEOPLE) as u32)
                })
                .collect();
            let t = Instant::now();
            for (a, b) in pairs {
                match f(a, b) {
                    Some(x) => found.push(x),
                    None => return "-".into(),
                }
            }
            format!("{:.0}", t.elapsed().as_secs_f64() * 1e6 / n as f64)
        };
        let row = [
            time(5000, &mut |a, b| Some(s.are_friends(a, b) as usize)),
            time(5000, &mut |a, _| Some(s.friends(a))),
            time(500, &mut |a, _| s.second(a)),
        ];
        // These differ in what they can answer, so they are compared below.
        let mut steps = Vec::new();
        let path = time(100, &mut |a, b| s.steps(a, b).inspect(|&n| steps.push(n)));
        let new = time(500, &mut |a, b| s.befriend(a, b).map(|()| 0));
        println!(
            "| {} | {loaded:.1} | {mb:.0} ({kind}) | {} | {path} | {new} |",
            s.name(),
            row.join(" | ")
        );
        found.truncate(10_500);
        answers.push(found);
        if let [first, .., last] = &answers[..] {
            assert_eq!(first, last, "{} disagrees", s.name());
        }
        if !steps.is_empty() {
            let want = known.get_or_insert_with(|| steps.clone());
            assert_eq!(*want, steps, "{} disagrees", s.name());
        }
    }
}
