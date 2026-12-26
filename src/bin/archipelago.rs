//! The Archipelago server.
use archipelago::server::{failover, serve, Config, Sync};
use archipelago::{Archipelago, Options};
use std::net::TcpListener;

const USAGE: &str = "\
Usage: archipelago [options]
       archipelago failover ADDR [ADDR ...]

  --dir PATH         where to keep the data (default: in memory only)
  --listen ADDR      address and port (default: 127.0.0.1:7400)
  --counters A,B     counters to total for each island (at most 4)
  --hub-limit N      a thing with more links than N connects nothing
  --sync WHEN        always (default) or everysec
  --follow ADDR      be a live copy of the server at ADDR; needs --dir
  --confirm N        a change succeeds once N followers have it too; needs --dir
  --shards N         join the islands of N shards (at most 64)
  --coordinator ADDR be a shard: take links, and report to the server at ADDR
  --shard I          which shard this is, from 0
  --compact-mb N     compact the log once it passes N MB and the size of the last
                     snapshot (default: 64; 0: only on COMPACT)
  --manual-clock     time moves only with ADVANCE, for simulations

Any Redis client works: redis-cli -p 7400 LINK a b EX 60
failover makes the most complete of the listed followers the leader and has the
others follow it. List every follower that is still up.

There is no password. Listen only where every client is trusted.";

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let (mut dir, mut listen) = (None, "127.0.0.1:7400".to_owned());
    let mut options = Options::default();
    let mut config = Config {
        sync: Sync::Always,
        manual_clock: false,
        follow: None,
        confirm: 0,
        compact_after: Some(64 << 20),
        coordinator: None,
        shard: 0,
        shards: 0,
    };
    let mut args = std::env::args().skip(1).peekable();
    if args.next_if(|a| a == "failover").is_some() {
        let leader = failover(&args.collect::<Vec<_>>())?;
        println!("{leader} now leads. Send changes there.");
        return Ok(());
    }
    while let Some(flag) = args.next() {
        let mut value = || args.next().ok_or(format!("{flag} needs a value"));
        match flag.as_str() {
            "--dir" => dir = Some(value()?),
            "--listen" => listen = value()?,
            "--counters" => options.counters = value()?.split(',').map(str::to_owned).collect(),
            "--hub-limit" => options.hub_limit = Some(value()?.parse()?),
            "--sync" => {
                config.sync = match value()?.as_str() {
                    "always" => Sync::Always,
                    "everysec" => Sync::EverySecond,
                    other => return Err(format!("--sync cannot be {other}").into()),
                }
            }
            "--follow" => config.follow = Some(value()?),
            "--confirm" => config.confirm = value()?.parse()?,
            "--compact-mb" => {
                let mb: u64 = value()?.parse()?;
                config.compact_after = (mb > 0).then_some(mb.saturating_mul(1 << 20));
            }
            "--shards" => config.shards = value()?.parse()?,
            "--coordinator" => config.coordinator = Some(value()?),
            "--shard" => config.shard = value()?.parse()?,
            "--manual-clock" => config.manual_clock = true,
            "--help" | "-h" => {
                println!("{USAGE}");
                return Ok(());
            }
            other => return Err(format!("unknown option {other}\n\n{USAGE}").into()),
        }
    }
    if dir.is_none() && (config.follow.is_some() || config.confirm > 0) {
        return Err("--follow and --confirm need --dir".into());
    }
    if config.follow.is_some() && (!options.counters.is_empty() || options.hub_limit.is_some()) {
        return Err("a follower takes its counters and hub limit from its leader".into());
    }
    if config.shards > 64 || (config.shards > 0 && config.coordinator.is_some()) {
        return Err("a coordinator has at most 64 shards, and cannot be one itself".into());
    }
    let db = match &dir {
        Some(dir) if config.follow.is_some() => Archipelago::open_follower(dir)?,
        Some(dir) => Archipelago::open(dir, options)?,
        None => Archipelago::in_memory(options)?,
    };
    if db.discarded_bytes() > 0 {
        eprintln!("set aside {} bytes of an incomplete last write", db.discarded_bytes());
    }
    let listener = TcpListener::bind(&listen)?;
    let (n, at) = (db.len(), listener.local_addr()?);
    eprintln!("Archipelago is listening on {at} with {n} things");
    Ok(serve(listener, db, config)?)
}

fn main() {
    if let Err(e) = run() {
        eprintln!("archipelago: {e}");
        std::process::exit(1);
    }
}
