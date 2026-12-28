//! The systems under test, each behind the same small interface.
use crate::labels::Labels;
use crate::world::{World, FOREVER};
use archipelago::{Archipelago, Handle, Options};
use postgres::{Client, NoTls, Statement};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

pub trait Store {
    fn name(&self) -> String;
    fn load(&mut self, w: &World);
    fn link(&mut self, a: u32, b: u32, until: u64);
    fn unlink(&mut self, a: u32, b: u32);
    fn clock(&mut self, now: u64);
    /// Things on the island of `v`, and how many are marked.
    fn check(&mut self, v: u32) -> (i64, i64);
}

// ---------------------------------------------------------------- in process

pub struct InProcess {
    db: Archipelago,
    now: u64,
    name: String,
    keys: Vec<String>,
    /// Where each thing was last found, if this uses handles.
    handles: Option<Vec<Option<Handle>>>,
}

impl InProcess {
    pub fn with_handles() -> Self {
        let new = Self::new("Archipelago, by handle", 512);
        InProcess { handles: Some(Vec::new()), ..new }
    }
    fn learn(&mut self, v: u32) {
        if let Some(handles) = &mut self.handles {
            handles[v as usize] = self.db.handle(&self.keys[v as usize]);
        }
    }
    pub fn new(name: &str, glance: usize) -> Self {
        let options = Options { counters: vec!["marked".into()], hub_limit: None, glance };
        let db = Archipelago::in_memory(options).unwrap();
        InProcess { db, now: 0, name: name.into(), keys: Vec::new(), handles: None }
    }
}

impl Store for InProcess {
    fn name(&self) -> String {
        self.name.clone()
    }
    fn load(&mut self, w: &World) {
        self.keys = (0..w.things).map(|v| format!("thing:{v}")).collect();
        if let Some(handles) = &mut self.handles {
            handles.resize(w.things, None);
        }
        w.marked.iter().for_each(|&m| self.db.add(&self.keys[m as usize], "marked", 1).unwrap());
        self.clock(w.start_clock);
        w.start.iter().for_each(|&(a, b, until)| self.link(a, b, until));
    }
    fn link(&mut self, a: u32, b: u32, until: u64) {
        let life = Duration::from_millis(until - self.now);
        if let Some(handles) = &self.handles {
            if let (Some(a), Some(b)) = (handles[a as usize], handles[b as usize]) {
                if self.db.renew_by(a, b, life).unwrap() {
                    return;
                }
            }
        }
        let (u, v) = (a, b);
        let (a, b) = (&self.keys[a as usize], &self.keys[b as usize]);
        let r = if until == FOREVER { self.db.link(a, b) } else { self.db.link_for(a, b, life) };
        r.unwrap();
        self.learn(u);
        self.learn(v);
    }
    fn unlink(&mut self, a: u32, b: u32) {
        self.db.unlink(&self.keys[a as usize], &self.keys[b as usize]);
    }
    fn clock(&mut self, now: u64) {
        self.now = now;
        self.db.advance(Duration::from_millis(now));
    }
    fn check(&mut self, v: u32) -> (i64, i64) {
        // It does not remember things without links and counts.
        let handle = self.handles.as_ref().and_then(|h| h[v as usize]);
        let island = match handle.and_then(|h| self.db.island_of(h)) {
            None => self.db.island(&self.keys[v as usize]),
            found => found,
        };
        island.map_or((1, 0), |i| (i.size as i64, i.total("marked").unwrap()))
    }
}

/// With `names`, things are looked up by name first, as Archipelago does.
/// Without, the caller already knows their numbers.
pub struct LabelStore {
    labels: Option<Labels>,
    names: Option<HashMap<String, u32>>,
    keys: Vec<String>,
}
impl LabelStore {
    pub fn new(names: bool) -> Self {
        LabelStore { labels: None, names: names.then(HashMap::new), keys: Vec::new() }
    }
    fn number(&self, v: u32) -> u32 {
        self.names.as_ref().map_or(v, |n| n[&self.keys[v as usize]])
    }
}
impl Store for LabelStore {
    fn name(&self) -> String {
        if self.names.is_some() { "Labels, by name" } else { "Labels, by number" }.into()
    }
    fn load(&mut self, w: &World) {
        self.keys = (0..w.things).map(|v| format!("thing:{v}")).collect();
        if let Some(names) = &mut self.names {
            *names = self.keys.iter().cloned().zip(0..).collect();
        }
        let mut l = Labels::new(w.things, &w.marked);
        l.clock(w.start_clock);
        w.start.iter().for_each(|&(a, b, until)| l.link(a, b, until));
        self.labels = Some(l);
    }
    fn link(&mut self, a: u32, b: u32, until: u64) {
        let (a, b) = (self.number(a), self.number(b));
        self.labels.as_mut().unwrap().link(a, b, until);
    }
    fn unlink(&mut self, a: u32, b: u32) {
        let (a, b) = (self.number(a), self.number(b));
        self.labels.as_mut().unwrap().unlink(a, b);
    }
    fn clock(&mut self, now: u64) {
        self.labels.as_mut().unwrap().clock(now);
    }
    fn check(&mut self, v: u32) -> (i64, i64) {
        let v = self.number(v);
        self.labels.as_ref().unwrap().check(v)
    }
}

// ------------------------------------------------------ Redis protocol client

#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    Int(i64),
    Text(String),
    Array(Vec<Reply>),
    Error(String),
    Nil,
}
impl Reply {
    pub fn int(&self) -> i64 {
        match self {
            Reply::Int(n) => *n,
            Reply::Text(s) => s.parse::<f64>().unwrap() as i64,
            other => panic!("expected a number, got {other:?}"),
        }
    }
    pub fn array(&self) -> &[Reply] {
        match self {
            Reply::Array(a) => a,
            other => panic!("expected a list, got {other:?}"),
        }
    }
}

pub struct Resp {
    input: BufReader<TcpStream>,
    output: TcpStream,
    out: Vec<u8>,
    waiting: usize,
}

impl Resp {
    pub fn connect(address: &str) -> Self {
        let output = TcpStream::connect(address).unwrap_or_else(|e| panic!("{address}: {e}"));
        output.set_nodelay(true).unwrap();
        let input = BufReader::with_capacity(1 << 16, output.try_clone().unwrap());
        Resp { input, output, out: Vec::new(), waiting: 0 }
    }
    pub fn queue(&mut self, args: &[&str]) {
        self.out.extend(format!("*{}\r\n", args.len()).bytes());
        args.iter().for_each(|a| self.out.extend(format!("${}\r\n{a}\r\n", a.len()).bytes()));
        self.waiting += 1;
        if self.waiting >= 500 {
            self.flush();
        }
    }
    pub fn flush(&mut self) {
        self.output.write_all(&self.out).unwrap();
        self.out.clear();
        for _ in 0..std::mem::take(&mut self.waiting) {
            if let Reply::Error(e) = self.reply() {
                panic!("server says: {e}");
            }
        }
    }
    pub fn ask(&mut self, args: &[&str]) -> Reply {
        match self.try_ask(args) {
            Reply::Error(e) => panic!("server says: {e}"),
            reply => reply,
        }
    }
    pub fn try_ask(&mut self, args: &[&str]) -> Reply {
        assert_eq!(self.waiting, 0);
        self.queue(args);
        self.waiting = 0;
        self.output.write_all(&self.out).unwrap();
        self.out.clear();
        self.reply()
    }
    fn reply(&mut self) -> Reply {
        let mut line = String::new();
        self.input.read_line(&mut line).unwrap();
        let line = line.trim_end();
        let (kind, rest) = line.split_at(1);
        match kind {
            ":" => Reply::Int(rest.parse().unwrap()),
            "+" => Reply::Text(rest.into()),
            "-" => Reply::Error(rest.into()),
            "$" if rest == "-1" => Reply::Nil,
            "$" => {
                let mut bytes = vec![0; rest.parse::<usize>().unwrap() + 2];
                self.input.read_exact(&mut bytes).unwrap();
                bytes.truncate(bytes.len() - 2);
                Reply::Text(String::from_utf8(bytes).unwrap())
            }
            "*" => Reply::Array((0..rest.parse::<i64>().unwrap()).map(|_| self.reply()).collect()),
            _ => panic!("strange reply {line}"),
        }
    }
}

pub struct Server {
    net: Resp,
    now: u64,
}
impl Server {
    pub fn new(address: &str) -> Self {
        Server { net: Resp::connect(address), now: 0 }
    }
}
fn key(v: u32) -> String {
    format!("thing:{v}")
}
impl Store for Server {
    fn name(&self) -> String {
        "Archipelago server".into()
    }
    fn load(&mut self, w: &World) {
        (0..w.things as u32).for_each(|v| self.net.queue(&["ADD", &key(v), "marked", "0"]));
        w.marked.iter().for_each(|&m| self.net.queue(&["ADD", &key(m), "marked", "1"]));
        self.net.queue(&["ADVANCE", &w.start_clock.to_string()]);
        for &(a, b, until) in &w.start {
            if until == FOREVER {
                self.net.queue(&["LINK", &key(a), &key(b)]);
            } else {
                let life = (until - w.start_clock).to_string();
                self.net.queue(&["LINK", &key(a), &key(b), "PX", &life]);
            }
        }
        self.net.flush();
        self.now = w.start_clock;
    }
    fn link(&mut self, a: u32, b: u32, until: u64) {
        if until == FOREVER {
            self.net.ask(&["LINK", &key(a), &key(b)]);
        } else {
            let life = (until - self.now).to_string();
            self.net.ask(&["LINK", &key(a), &key(b), "PX", &life]);
        }
    }
    fn unlink(&mut self, a: u32, b: u32) {
        self.net.ask(&["UNLINK", &key(a), &key(b)]);
    }
    fn clock(&mut self, now: u64) {
        self.now = now;
        self.net.ask(&["ADVANCE", &now.to_string()]);
    }
    fn check(&mut self, v: u32) -> (i64, i64) {
        let r = self.net.ask(&["ISLAND", &key(v)]);
        if r.array().is_empty() {
            (1, 0)
        } else {
            (r.array()[3].int(), r.array()[5].int())
        }
    }
}

/// Links as sorted sets of neighbors scored by deadline. A script inside Redis
/// walks the group, which saves a round trip per step.
pub struct Redis {
    net: Resp,
    now: u64,
    script: String,
}
const WALK: &str = "
local now, seen, queue, head, marked = ARGV[2], {[ARGV[1]] = true}, {ARGV[1]}, 1, 0
while queue[head] do
  local x = queue[head]
  head = head + 1
  marked = marked + redis.call('SISMEMBER', 'marked', x)
  for _, y in ipairs(redis.call('ZRANGEBYSCORE', 'n:' .. x, '(' .. now, '+inf')) do
    if not seen[y] then
      seen[y] = true
      queue[#queue + 1] = y
    end
  end
end
return {#queue, marked}";
impl Redis {
    pub fn new(address: &str) -> Self {
        let mut net = Resp::connect(address);
        net.ask(&["FLUSHALL"]);
        let Reply::Text(script) = net.ask(&["SCRIPT", "LOAD", WALK]) else { panic!() };
        Redis { net, now: 0, script }
    }
    fn score(until: u64) -> String {
        if until == FOREVER {
            "+inf".into()
        } else {
            until.to_string()
        }
    }
}
impl Store for Redis {
    fn name(&self) -> String {
        "Redis".into()
    }
    fn load(&mut self, w: &World) {
        w.marked.iter().for_each(|m| self.net.queue(&["SADD", "marked", &m.to_string()]));
        for &(a, b, until) in &w.start {
            let score = Self::score(until);
            self.net.queue(&["ZADD", &format!("n:{a}"), &score, &b.to_string()]);
            self.net.queue(&["ZADD", &format!("n:{b}"), &score, &a.to_string()]);
        }
        self.net.flush();
        self.now = w.start_clock;
    }
    fn link(&mut self, a: u32, b: u32, until: u64) {
        let score = Self::score(until);
        self.net.queue(&["ZADD", &format!("n:{a}"), &score, &b.to_string()]);
        self.net.queue(&["ZADD", &format!("n:{b}"), &score, &a.to_string()]);
        self.net.flush();
    }
    fn unlink(&mut self, a: u32, b: u32) {
        self.net.queue(&["ZREM", &format!("n:{a}"), &b.to_string()]);
        self.net.queue(&["ZREM", &format!("n:{b}"), &a.to_string()]);
        self.net.flush();
    }
    fn clock(&mut self, now: u64) {
        self.now = now; // expired links are filtered out while walking
    }
    fn check(&mut self, v: u32) -> (i64, i64) {
        let script = self.script.clone();
        let r = self.net.ask(&["EVALSHA", &script, "0", &v.to_string(), &self.now.to_string()]);
        (r.array()[0].int(), r.array()[1].int())
    }
}

/// FalkorDB, a graph database. It has no expiry, so this client deletes links
/// when their time comes. Matching paths is fast in small groups but never ends
/// in large ones with loops; its breadth-first search takes about as long for
/// any group. So this tries paths for 15 ms and then searches, and stops trying
/// paths once they have failed 20 times running.
pub struct Falkor {
    failures: u32,
    net: Resp,
    deadlines: HashMap<(u32, u32), u64>,
    timers: BinaryHeap<Reverse<(u64, u32, u32)>>,
}
impl Falkor {
    pub fn new(address: &str) -> Self {
        let mut net = Resp::connect(address);
        net.ask(&["FLUSHALL"]);
        Falkor { failures: 0, net, deadlines: HashMap::new(), timers: BinaryHeap::new() }
    }
    fn query(&mut self, q: &str) -> Reply {
        self.net.ask(&["GRAPH.QUERY", "g", q])
    }
    /// Remembers a deadline. Returns whether the link is new.
    fn remember(&mut self, a: u32, b: u32, until: u64) -> bool {
        let k = (a.min(b), a.max(b));
        let new = !self.deadlines.contains_key(&k);
        let d = self.deadlines.entry(k).or_insert(0);
        *d = until.max(*d);
        if new && until != FOREVER {
            self.timers.push(Reverse((until, k.0, k.1)));
        }
        new
    }
}
impl Store for Falkor {
    fn name(&self) -> String {
        "FalkorDB (graph)".into()
    }
    fn load(&mut self, w: &World) {
        self.query("CREATE INDEX FOR (t:T) ON (t.id)");
        let marked: std::collections::HashSet<u32> = w.marked.iter().copied().collect();
        let ids: Vec<u32> = (0..w.things as u32).collect();
        for chunk in ids.chunks(5000) {
            let rows: Vec<String> =
                chunk.iter().map(|v| format!("[{v},{}]", marked.contains(v) as u8)).collect();
            self.query(&format!(
                "UNWIND [{}] AS r CREATE (:T {{id: r[0], m: r[1]}})",
                rows.join(",")
            ));
        }
        for chunk in w.start.chunks(5000) {
            let rows: Vec<String> = chunk.iter().map(|(a, b, _)| format!("[{a},{b}]")).collect();
            self.query(&format!(
                "UNWIND [{}] AS r MATCH (a:T {{id: r[0]}}), (b:T {{id: r[1]}}) \
                 CREATE (a)-[:L]->(b), (b)-[:L]->(a)",
                rows.join(",")
            ));
            for &(a, b, until) in chunk {
                self.remember(a, b, until);
            }
        }
    }
    fn link(&mut self, a: u32, b: u32, until: u64) {
        // A renewal costs this client nothing on the server, in its favor.
        if self.remember(a, b, until) {
            self.query(&format!(
                "MATCH (a:T {{id: {a}}}), (b:T {{id: {b}}}) CREATE (a)-[:L]->(b), (b)-[:L]->(a)"
            ));
        }
    }
    fn unlink(&mut self, a: u32, b: u32) {
        if self.deadlines.remove(&(a.min(b), a.max(b))).is_some() {
            self.query(&format!("MATCH (:T {{id: {a}}})-[l:L]-(:T {{id: {b}}}) DELETE l"));
        }
    }
    fn clock(&mut self, now: u64) {
        while let Some(&Reverse((due, a, b))) = self.timers.peek() {
            if due > now {
                break;
            }
            self.timers.pop();
            match self.deadlines.get(&(a, b)) {
                Some(&d) if d <= now => self.unlink(a, b),
                Some(&d) if d != FOREVER => self.timers.push(Reverse((d, a, b))),
                _ => {}
            }
        }
    }
    fn check(&mut self, v: u32) -> (i64, i64) {
        if self.failures < 20 {
            let q = format!(
                "MATCH (:T {{id: {v}}})-[:L*0..]->(b:T) WITH DISTINCT b RETURN count(b), sum(b.m)"
            );
            let r = self.net.try_ask(&["GRAPH.QUERY", "g", &q, "TIMEOUT", "15"]);
            if let Reply::Array(parts) = &r {
                if let Some(Reply::Array(rows)) = parts.get(1) {
                    if let Some(Reply::Array(row)) = rows.first() {
                        self.failures = 0;
                        return (row[0].int(), row[1].int());
                    }
                }
            }
            self.failures += 1;
        }
        let r = self.query(&format!(
            "MATCH (a:T {{id: {v}}}) OPTIONAL MATCH (a)-[:L]->() WITH a LIMIT 1 \
             CALL {{ WITH a CALL algo.BFS(a, -1, 'L') YIELD nodes RETURN nodes \
             UNION WITH a RETURN [] AS nodes }} \
             UNWIND (nodes + [a]) AS n WITH DISTINCT n RETURN count(n), sum(n.m)"
        ));
        let row = &r.array()[1].array()[0];
        (row.array()[0].int(), row.array()[1].int())
    }
}

// ----------------------------------------------------------------- Postgres

pub struct Postgres {
    db: Client,
    now: u64,
    link: Option<Statement>,
    unlink: Option<Statement>,
    check: Option<Statement>,
}
impl Postgres {
    pub fn new(url: &str) -> Self {
        let db = Client::connect(url, NoTls).unwrap();
        Postgres { db, now: 0, link: None, unlink: None, check: None }
    }
}
/// PostgreSQL with the label design: every thing stores its group, and groups
/// store their totals, so a check is one join. Functions inside the server merge
/// groups by relabeling the smaller, and on a removal search from both ends and
/// relabel the smaller part. Written for one client; several would need locks.
/// This program keeps the timers, which costs the server nothing.
pub struct PostgresLabels {
    db: Client,
    link: Option<Statement>,
    renew: Option<Statement>,
    unlink: Option<Statement>,
    check: Option<Statement>,
    deadlines: HashMap<(u32, u32), u64>,
    timers: BinaryHeap<Reverse<(u64, u32, u32)>>,
}
impl PostgresLabels {
    pub fn new(url: &str) -> Self {
        PostgresLabels {
            db: Client::connect(url, NoTls).unwrap(),
            link: None,
            renew: None,
            unlink: None,
            check: None,
            deadlines: HashMap::new(),
            timers: BinaryHeap::new(),
        }
    }
}
const LABEL_FUNCTIONS: &str = "
CREATE OR REPLACE FUNCTION add_link(a int, b int, t bigint) RETURNS void AS $$
DECLARE la int; lb int; na bigint; nb bigint; big int; small int;
BEGIN
  INSERT INTO links VALUES (a, b, t), (b, a, t);
  SELECT label INTO la FROM things WHERE id = a;
  SELECT label INTO lb FROM things WHERE id = b;
  IF la = lb THEN RETURN; END IF;
  SELECT members INTO na FROM groups WHERE label = la;
  SELECT members INTO nb FROM groups WHERE label = lb;
  IF na >= nb THEN big := la; small := lb; ELSE big := lb; small := la; END IF;
  UPDATE things SET label = big WHERE label = small;
  UPDATE groups g SET members = g.members + s.members, marked = g.marked + s.marked
    FROM groups s WHERE g.label = big AND s.label = small;
  DELETE FROM groups WHERE label = small;
END $$ LANGUAGE plpgsql;

CREATE OR REPLACE FUNCTION drop_link(a int, b int) RETURNS void AS $$
DECLARE
  seen_a int[] := ARRAY[a]; seen_b int[] := ARRAY[b];
  edge_a int[] := ARRAY[a]; edge_b int[] := ARRAY[b];
  part int[]; old int; fresh int; n bigint; m bigint;
BEGIN
  DELETE FROM links WHERE (src, dst) IN ((a, b), (b, a));
  LOOP
    SELECT coalesce(array_agg(dst), '{}') INTO edge_a FROM (
      SELECT DISTINCT l.dst FROM unnest(edge_a) e JOIN links l ON l.src = e
      EXCEPT SELECT unnest(seen_a)) x;
    IF edge_a && seen_b THEN RETURN; END IF;
    IF cardinality(edge_a) = 0 THEN part := seen_a; EXIT; END IF;
    seen_a := seen_a || edge_a;
    SELECT coalesce(array_agg(dst), '{}') INTO edge_b FROM (
      SELECT DISTINCT l.dst FROM unnest(edge_b) e JOIN links l ON l.src = e
      EXCEPT SELECT unnest(seen_b)) x;
    IF edge_b && seen_a THEN RETURN; END IF;
    IF cardinality(edge_b) = 0 THEN part := seen_b; EXIT; END IF;
    seen_b := seen_b || edge_b;
  END LOOP;
  SELECT label INTO old FROM things WHERE id = a;
  fresh := nextval('labels');
  UPDATE things SET label = fresh WHERE id = ANY(part);
  SELECT count(*), sum(marked) INTO n, m FROM things WHERE id = ANY(part);
  UPDATE groups SET members = members - n, marked = marked - m WHERE label = old;
  INSERT INTO groups VALUES (fresh, n, m);
END $$ LANGUAGE plpgsql;";

impl Store for PostgresLabels {
    fn name(&self) -> String {
        "PostgreSQL with labels".into()
    }
    fn load(&mut self, w: &World) {
        // Work out the starting labels here, and copy everything in.
        let mut up: Vec<u32> = (0..w.things as u32).collect();
        fn find(up: &mut [u32], mut x: u32) -> u32 {
            while up[x as usize] != x {
                up[x as usize] = up[up[x as usize] as usize];
                x = up[x as usize];
            }
            x
        }
        for &(a, b, until) in &w.start {
            let (x, y) = (find(&mut up, a), find(&mut up, b));
            up[x as usize] = y;
            self.deadlines.insert((a.min(b), a.max(b)), until);
            if until != FOREVER {
                self.timers.push(Reverse((until, a.min(b), a.max(b))));
            }
        }
        let marked: std::collections::HashSet<u32> = w.marked.iter().copied().collect();
        self.db
            .batch_execute(&format!(
                "DROP TABLE IF EXISTS links, things, groups; DROP SEQUENCE IF EXISTS labels;
                 CREATE SEQUENCE labels START {};
                 CREATE TABLE things (id int PRIMARY KEY, marked int NOT NULL, label int NOT NULL)
                     WITH (fillfactor = 70);
                 CREATE TABLE groups (label int PRIMARY KEY, members bigint, marked bigint)
                     WITH (fillfactor = 70);
                 CREATE TABLE links (src int, dst int, until bigint NOT NULL, PRIMARY KEY (src, dst))
                     WITH (fillfactor = 70);",
                w.things
            ))
            .unwrap();
        let mut copy = self.db.copy_in("COPY things FROM STDIN").unwrap();
        for v in 0..w.things as u32 {
            writeln!(copy, "{v}\t{}\t{}", marked.contains(&v) as u8, find(&mut up, v)).unwrap();
        }
        copy.finish().unwrap();
        let mut copy = self.db.copy_in("COPY links FROM STDIN").unwrap();
        for &(a, b, until) in &w.start {
            let u = until_sql(until);
            writeln!(copy, "{a}\t{b}\t{u}\n{b}\t{a}\t{u}").unwrap();
        }
        copy.finish().unwrap();
        for step in [
            "INSERT INTO groups SELECT label, count(*), sum(marked) FROM things GROUP BY label",
            "CREATE INDEX ON things (label)",
            "VACUUM ANALYZE things",
            "VACUUM ANALYZE groups",
            "VACUUM ANALYZE links",
            "CHECKPOINT",
            LABEL_FUNCTIONS,
        ] {
            self.db.batch_execute(step).unwrap();
        }
        let mut prepare = |q: &str| Some(self.db.prepare(q).unwrap());
        self.link = prepare("SELECT add_link($1, $2, $3)");
        self.renew = prepare(
            "UPDATE links SET until = greatest(until, $3)
             WHERE (src, dst) IN (($1::int, $2::int), ($2, $1))",
        );
        self.unlink = prepare("SELECT drop_link($1, $2)");
        self.check = prepare(
            "SELECT g.members, g.marked FROM things t JOIN groups g USING (label) WHERE t.id = $1",
        );
    }
    fn link(&mut self, a: u32, b: u32, until: u64) {
        let k = (a.min(b), a.max(b));
        let known = self.deadlines.insert(k, until.max(*self.deadlines.get(&k).unwrap_or(&0)));
        let s = if known.is_some() { &self.renew } else { &self.link }.clone().unwrap();
        self.db.execute(&s, &[&(a as i32), &(b as i32), &until_sql(until)]).unwrap();
        if known.is_none() && until != FOREVER {
            self.timers.push(Reverse((until, k.0, k.1)));
        }
    }
    fn unlink(&mut self, a: u32, b: u32) {
        if self.deadlines.remove(&(a.min(b), a.max(b))).is_some() {
            let s = self.unlink.clone().unwrap();
            self.db.execute(&s, &[&(a as i32), &(b as i32)]).unwrap();
        }
    }
    fn clock(&mut self, now: u64) {
        while let Some(&Reverse((due, a, b))) = self.timers.peek() {
            if due > now {
                break;
            }
            self.timers.pop();
            match self.deadlines.get(&(a, b)) {
                Some(&d) if d <= now => self.unlink(a, b),
                Some(&d) if d != FOREVER => self.timers.push(Reverse((d, a, b))),
                _ => {}
            }
        }
    }
    fn check(&mut self, v: u32) -> (i64, i64) {
        let s = self.check.clone().unwrap();
        let r = self.db.query_one(&s, &[&(v as i32)]).unwrap();
        (r.get(0), r.get(1))
    }
}

fn until_sql(until: u64) -> i64 {
    until.min(i64::MAX as u64) as i64
}
impl Store for Postgres {
    fn name(&self) -> String {
        "PostgreSQL".into()
    }
    fn load(&mut self, w: &World) {
        self.db
            .batch_execute(
                "DROP TABLE IF EXISTS links, things;
                 CREATE UNLOGGED TABLE things (id int PRIMARY KEY, marked int NOT NULL);
                 CREATE UNLOGGED TABLE links (src int, dst int, until bigint NOT NULL,
                                     PRIMARY KEY (src, dst) INCLUDE (until));",
            )
            .unwrap();
        let marked: std::collections::HashSet<u32> = w.marked.iter().copied().collect();
        let mut copy = self.db.copy_in("COPY things FROM STDIN").unwrap();
        for v in 0..w.things as u32 {
            writeln!(copy, "{v}\t{}", marked.contains(&v) as u8).unwrap();
        }
        copy.finish().unwrap();
        let mut copy = self.db.copy_in("COPY links FROM STDIN").unwrap();
        for &(a, b, until) in &w.start {
            let u = until_sql(until);
            writeln!(copy, "{a}\t{b}\t{u}\n{b}\t{a}\t{u}").unwrap();
        }
        copy.finish().unwrap();
        for step in [
            "ALTER TABLE things SET LOGGED",
            "ALTER TABLE links SET LOGGED",
            "VACUUM ANALYZE things",
            "VACUUM ANALYZE links",
            "CHECKPOINT",
        ] {
            self.db.batch_execute(step).unwrap();
        }
        self.link = Some(
            self.db
                .prepare(
                    "INSERT INTO links VALUES ($1, $2, $3), ($2, $1, $3)
                     ON CONFLICT (src, dst) DO UPDATE SET until = greatest(links.until, excluded.until)",
                )
                .unwrap(),
        );
        self.unlink = Some(
            self.db
                .prepare("DELETE FROM links WHERE (src, dst) IN (($1::int, $2::int), ($2, $1))")
                .unwrap(),
        );
        self.check = Some(
            self.db
                .prepare(
                    "WITH RECURSIVE island (id) AS (
                         SELECT $1::int
                         UNION
                         SELECT l.dst FROM island i JOIN links l ON l.src = i.id AND l.until > $2
                     )
                     SELECT count(*), coalesce(sum(t.marked), 0)
                     FROM island JOIN things t USING (id)",
                )
                .unwrap(),
        );
        self.now = w.start_clock;
    }
    fn link(&mut self, a: u32, b: u32, until: u64) {
        let s = self.link.clone().unwrap();
        self.db.execute(&s, &[&(a as i32), &(b as i32), &until_sql(until)]).unwrap();
    }
    fn unlink(&mut self, a: u32, b: u32) {
        let s = self.unlink.clone().unwrap();
        self.db.execute(&s, &[&(a as i32), &(b as i32)]).unwrap();
    }
    fn clock(&mut self, now: u64) {
        self.now = now; // expired links are filtered out while walking
    }
    fn check(&mut self, v: u32) -> (i64, i64) {
        let s = self.check.clone().unwrap();
        let r = self.db.query_one(&s, &[&(v as i32), &(self.now as i64)]).unwrap();
        (r.get(0), r.get(1))
    }
}

/// The size of all tables and their indexes, in bytes.
pub fn tables_size(at: &str) -> f64 {
    let sql = "SELECT sum(pg_total_relation_size(oid))::bigint FROM pg_class
               WHERE relkind = 'r' AND relnamespace = 'public'::regnamespace";
    let mut db = postgres::Client::connect(at, postgres::NoTls).unwrap();
    db.query_one(sql, &[]).unwrap().get::<_, i64>(0) as f64
}
