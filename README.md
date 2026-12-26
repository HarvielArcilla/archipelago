# Archipelago

**Always know what's connected.**

A database for connections that change. Services report what is linked and for
how long. Links that nobody renews expire. Archipelago keeps the resulting
groups, called islands, up to date after every change, with a running size and
totals for each, so any service can ask about a whole group in one call.

![Links that run out break an island only when no other link holds it together](docs/idea.svg)

```console
$ archipelago --dir data --counters flagged,spend --hub-limit 500
$ redis-cli -p 7400
> LINK acct:41 device:9 EX 7776000     # linked for 90 days from now
> LINK acct:77 device:9 EX 7776000
> ADD acct:77 flagged 1
> ISLAND acct:41                       # id, size 3, flagged 1, spend 0
> SPEND acct:41 spend 2 4              # allowed if the island stays within 4
```

It speaks the Redis protocol, so existing Redis clients work. It is also a Rust
library with no dependencies: `Archipelago::open("data", options)`.

## How it compares

![Archipelago wins on groups, paths and mass expiry, and loses on memory, links of links and loading](docs/compare.svg)

**Where it is strong:** groups that are large and keep changing.

| | Archipelago | PostgreSQL, labels | Redis | FalkorDB | PostgreSQL, query |
|---|---|---|---|---|---|
| Ask about a group in the fraud simulation, up to 725 things | **0.04 ms** | 0.07 ms | 1.0 ms | 15 ms | 1.1 ms |
| Ask about one main group of 50,000 devices | **0.04 ms** | 0.08 ms | 303 ms | 31 ms | 375 ms |
| Ask about a group of 10,000 homes | **0.04 ms** | 0.10 ms | 41 ms | 36 ms | 62 ms |
| A quarter of a 40,000-device mesh goes dark: first right answer after | **34 ms** | 19 s | 159 ms | 110 s | 222 ms |
| The one link between two halves of 100,000 things fails or returns | **0.07 ms** | 4.4 s | | | |

**Where it is weak:** anything that is not about groups. This is a social network
of 50,000 people and 500,000 friendships, one call at a time:

| | Archipelago | Redis | FalkorDB | PostgreSQL |
|---|---|---|---|---|
| Friends of friends | 1.2 ms | 0.40 ms | 0.74 ms | **0.34 ms** |
| Memory | 70 MB | **16 MB** | 163 MB | 59 MB, on disk |
| Loading all links | 1.4 s | 3.5 s | 11 s | **0.8 s** |
| List 20 friends | 0.05 ms | 0.05 ms | 0.22 ms | 0.06 ms |
| Are these two friends? | **0.04 ms** | 0.04 ms | 0.23 ms | 0.06 ms |
| New friendship, safely on disk | **0.17 ms** | 0.25 ms | not saved | 0.19 ms |
| Steps between two people | **0.14 ms** | no command | 0.86 ms | no command |

It also cannot store profiles, posts or anything but links and counters, everything
has to fit in memory, and links have no direction.

The data is synthetic. These databases are not built for this question, and there
are fairer and harder rivals: read [Simulations](#simulations) before you quote
these numbers.

## Use cases

It fits when groups are large, links keep expiring or breaking, and many services
ask about the group. These three are simulated in `bench/`:

- **Fraud rings.** Link accounts to the devices, cards and addresses they use, for
  90 days at a time. On every payment, ask how large the account's group is and
  how much of it is flagged. `SPEND` puts one limit on a whole ring.
- **Device fleets.** Devices report the neighbors they hear every few seconds, and
  silence breaks the link. Ask which devices still reach a gateway.
- **Outages.** Link lines, substations and homes. When a line fails, ask who still
  has a source, and read `CHANGES` to learn which areas were cut off.

These have the same shape but have not been tried:

- **Networks and data centers:** which machines can still reach each other, from
  health checks that expire.
- **Coordinated accounts:** link accounts that post the same thing within minutes,
  and look at groups that grow quickly.
- **Shared limits:** one quota for all keys, tenants and machines that turn out to
  belong together.
- **Contamination and recalls:** batches linked by shared equipment for as long as
  the exposure counts.
- **Matching records:** customer profiles joined by evidence that can be withdrawn.

Poor fit:

- Groups that stay small, or only ever grow. A label per item is simpler.
- One-way relationships, such as permissions, follows or service dependencies.
- Groups inside a single program. Use the library, or a label per item.

## Commands

| Command | Reply |
|---|---|
| `LINK a b [EX seconds \| PX ms]` | Links or renews; merges and splits caused |
| `UNLINK a b` | Merges and splits caused |
| `ISLAND key` | Id, size and totals of its island |
| `CONNECTED a b`, `LINKED a b`, `HUB key` | 1 or 0 |
| `PTTL a b` | Milliseconds left; -1 forever, -2 no link |
| `MEMBERS key limit` | Up to `limit` members of its island |
| `LINKS key limit` | What it is linked to directly, each with the milliseconds left |
| `PATH a b limit` | A shortest chain of links from `a` to `b`, or nothing if they are not connected. Fails after looking at `limit` links |
| `ADD key counter n` | Adds to one thing's counter |
| `SPEND key counter n limit` | Adds only if the island's total stays within `limit` |
| `CHANGES since count` | Next position, then merges and splits |
| `FOLLOW address:port`, `PROMOTE` | See Followers |
| `COMPACT`, `INFO`, `PING` | |

- A renewal never shortens a link's life.
- Links that expire together are dropped in slices. `CHANGES` has every split along
  the way. A link that is due can still be renewed until its slice comes.
- A thing with no links and no counts is forgotten, without an entry in
  `CHANGES`. If it comes back, it gets a new island id.
- A thing with more links than `--hub-limit` is a hub. Its links are remembered
  but connect nothing until it has half as many.
- `--sync always` (the default) replies once a change is on disk. `everysec` can
  lose about the last second in a crash.
- Time does not pass while the server is down, so an outage of Archipelago does
  not expire every link.

## Followers

A follower is a live copy of another server. It answers questions, and it can
take over.

![A leader sends its log to followers, which are exact copies](docs/followers.svg)

```console
$ archipelago --dir a --listen 10.0.0.1:7400 --counters flagged --confirm 1
$ archipelago --dir b --listen 10.0.0.2:7400 --follow 10.0.0.1:7400 --confirm 1
$ archipelago --dir c --listen 10.0.0.3:7400 --follow 10.0.0.1:7400 --confirm 1
```

When the leader is gone, list the followers that are still up:

```console
$ archipelago failover 10.0.0.2:7400 10.0.0.3:7400
10.0.0.2:7400 now leads. Send changes there.
```

The most complete one takes over and the others follow it. Bring the old leader
back with `--follow 10.0.0.2:7400`. Use addresses that the servers can reach.

- **`--confirm N`** makes a change succeed only once N followers have saved it.
  A confirmed change then survives a failover, as long as fewer than N followers
  are left off the list. With too few followers connected, changes are refused.
  If confirmation takes over 5 seconds, the connection closes without an answer:
  the change may or may not last.
- **Without it**, a failover can lose the last moments before the crash, and an
  old leader that is still running goes on accepting changes. Stop it first.
- **Followers are exact copies**: the same island ids, and the same positions in
  `CHANGES`, so readers can carry on at another server.
- **Followers can be slightly behind.** `INFO` shows by how much. While the
  leader is gone, no time passes on them and no link expires.
- **A server that went its own way** gets a fresh copy when it follows the new
  leader. Its old files stay in its directory under names starting with
  `replaced`. A server refuses to follow another database or an older leader.
- **Nothing fails over by itself.** Something you run has to decide that the
  leader is gone. Run one failover at a time.

## Shards

One server takes hundreds of thousands of calls per second. Beyond that, divide the
links between shards. Each shard keeps its own links and their deadlines, and tells
a coordinator only which links hold its islands together.

![Shards keep renewals to themselves and tell the coordinator only what holds islands together](docs/shards.svg)

```console
$ archipelago --dir c  --listen 10.0.1.0:7400 --shards 2 --counters flagged
$ archipelago --dir s0 --listen 10.0.1.1:7400 --coordinator 10.0.1.0:7400 --shard 0
$ archipelago --dir s1 --listen 10.0.1.2:7400 --coordinator 10.0.1.0:7400 --shard 1
```

Send `LINK`, `UNLINK`, `PTTL` and `LINKS` to a shard, and everything about islands
and counters to the coordinator. Your client chooses the shard. Several shards may
hold the same link, which stays until the last of them lets go.

**Keep neighbors on the same shard.** Then a shard can mend most breaks by itself.
This is the processor time each server needed for the 1.9 million calls of the
device fleet. All ran on one machine, so what follows for several is an estimate:

| | One server | Coordinator | Busiest shard | At best |
|---|---|---|---|---|
| No shards | 2.09 s | | | 1x |
| 4 shards by place | | 0.57 s | 0.82 s | 2.5x |
| 8 shards by place | | 0.61 s | 0.61 s | 3.4x |
| 8 shards at random | | 1.44 s | 0.94 s | 1.5x |

The coordinator is the limit in the end. Shards help most when nearly all calls are
renewals, and little when islands keep breaking.

- A shard answers a renewal by itself. It answers a change of its islands once the
  coordinator has it too, or closes the connection after 5 seconds.
- When a shard or the coordinator comes back, they compare notes. New links are
  added before old ones go, so islands do not flicker.
- While a shard is down, the coordinator keeps what it last heard.
- Shards and the coordinator can have followers. After a failover of the
  coordinator, tell each shard with `COORDINATOR address:port`.
- `--hub-limit` works neither with shards nor in them, since no shard sees all
  links of a thing.
- `PATH` on the coordinator finds a chain of links, but not always the shortest.

## How it works

With `n` things, adding and removing links costs O(log^2 n) amortized, and asking
about an island O(log n) however large it is. "Amortized" matters: a rare single
removal can still take milliseconds. In the simulations the slowest took 3 ms in
process.

### Built on

| Idea | From | Here |
|---|---|---|
| Dynamic connectivity with levels | Holm, de Lichtenberg, Thorup, [J. ACM 48(4), 2001](https://doi.org/10.1145/502090.502095) | The core. Each link has a level that only goes up, which pays for searches |
| Euler tour trees | Henzinger, King, [J. ACM 46(4), 1999](https://doi.org/10.1145/320211.320215) | Each island is stored as a walk around its spanning tree |
| B-trees | Bayer, McCreight, [Acta Informatica 1, 1972](https://doi.org/10.1007/BF00288683) | The walk is kept in one, with up to 64 entries per block. A million things are at most six blocks deep |
| Sampling before a full search | Iyer, Karger, Rahul, Thorup, [ACM JEA 6, 2001](https://doi.org/10.1145/945394.945398) | Nearby spare links are tried first. Longer looks spend only credit saved by earlier updates |
| Removing links in batches | Acar, Anderson, Blelloch, Dhulipala, [SPAA 2019](https://arxiv.org/abs/1903.08794) | Links that expire together are removed together. Theirs is parallel; this one runs on one core |
| Hierarchical timing wheels | Varghese, Lauck, [SOSP 1987](https://doi.org/10.1145/37499.37504) | Expiry in constant time per timer |
| Terms and matching logs | Ongaro, Ousterhout, [USENIX ATC 2014](https://www.usenix.org/conference/atc14/technical-sessions/presentation/ongaro) (Raft) | How followers find where two logs part. There are no elections here |

On top of these:

![Links that expire together are removed in four steps](docs/expiry.svg)

- **Mass expiry.** When a site goes dark, spare links go first, all at once, so no
  island is mended with a link that is about to go. Trees that lose many links are
  taken apart by reading their walk once. Then the smallest piece looks for a way
  out, again and again; the last and largest never has to. The server does this in
  slices of about a millisecond, so that others get their turn.
- **Renewals share.** Renewing raises one number, so renewals run in parallel
  with each other and with questions.
- **Bulk loading.** Opening a database builds the trees directly instead of
  replaying every link. About a million things open in roughly a second.
- **Compacting on the side.** Once the log passes 64 MB (`--compact-mb`) and the
  size of the last snapshot, a new log starts, and the old one is turned into a
  snapshot from the files alone. Everyone else goes on working.

### Replication and proofs

The log is the only thing that is replicated, byte for byte. Each server that
starts to lead marks a new branch in it, which is how two servers find out where
their logs part.

`proofs/Archipelago.lean` proves, in Lean 4 without extra axioms beyond the
standard ones, why each shortcut gives the right answer:

| Shortcut | Theorem |
|---|---|
| Renewing a link only changes a number | `renew_keeps_islands` |
| Renewals may arrive late, twice or out of order | `renew_comm`, `renew_idem` |
| Renewals leave the timers alone | `covered_after_renewal`, `sweep_is_exact` |
| A new link is one merge, or none | `add_across`, `add_inside` |
| A removed link makes at most two islands | `split_in_two`, `remove_spare` |
| A short look near the break can replace the full search | `no_way_out` |
| A link is searched in vain at most log2 n times | `smaller_half_fits`, `few_levels` |
| Links that expire together: spares can all go first | `spares_go_first` |
| The last piece need not be searched | `last_piece_is_closed`, `closed_pieces_are_islands` |
| The smallest piece may move up a level | `smallest_piece_fits` |
| One reading of a walk makes any number of cuts | `keep_is_tour`, `shed_are_tours` |
| The timing wheel rings on time | `wheel_misses_nothing`, `wheel_opens_in_time` |
| Linking and cutting only rearranges the tour | `link_is_tour`, `cut_is_tour`, `turn_is_tour` |
| Bulk loading gives a valid tour | `build_is_tour` |
| Splitting a block keeps its entries and totals | `halve_flatten`, `total_is_of_walk`, `total_of_rest` |
| The trees stay shallow | `full_is_large`, `trees_are_shallow` |
| Longer looks never outspend the savings | `never_overdrawn` |
| Forgetting a thing without links affects no one else | `alone_connects_nothing` |
| Hubs cannot make every update slow | `hub_flips_are_paid_for` |
| A follower that catches up ends where its leader is, and so does a snapshot made from the files | `catch_up` |
| Comparing branches and lengths is enough to continue a log | `agree`, `continue_is_safe` |
| A confirmed change survives a failover | `someone_has_it`, `confirmed_survives` |
| Mass expiry may go in slices | `slices_agree`, `slices_stay_between` |
| A shard need only send its spanning forest | `merge_forests`, `mending_stays_local` |
| A shard that comes back disturbs no island | `swap_is_invisible` |
| A link stays while any shard has it | `kept_while_claimed` |
| A handle never finds the wrong thing | `handle_is_current` |

The proofs cover these ideas, not the Rust code, and not the overall running
time. `cargo test` checks the code against a model that recomputes every answer,
and cuts or corrupts the log at random places to test recovery. It also runs real
servers, kills the leader again and again, and checks that every confirmed change
is on every server. Check the proofs
with `lean proofs/Archipelago.lean` (tested with Lean 4.32).

## Simulations

`bench/run.sh` sends the same calls to every system and stops if any answer
differs. The data is synthetic. `bench/RESULTS.txt` has the full output, from a
2-core cloud machine with client and server together, one call at a time.

Average time to ask about one island, in milliseconds:

| World | Archipelago | Redis | FalkorDB | PostgreSQL |
|---|---|---|---|---|
| Fraud rings: 400,000 things, islands up to 725 | 0.04 | 1.0 | 15 | 1.1 |
| Device fleet: 50,000 devices, one main island | 0.04 | 303 | 31 | 375 |
| Storm outage: 200,000 homes, islands of 10,000 | 0.04 | 41 | 36 | 62 |

Read these with care:

- The other databases have to walk the group on every question; they are not
  built for this. Redis runs a script inside the server, PostgreSQL a recursive
  query, and FalkorDB the faster of two queries.
- For Archipelago most of that time is the network round trip.
- Half of all checks in the fraud world concern islands of 9 or fewer. There the
  medians are closer: 0.03 ms against 0.12 for Redis and 0.19 for PostgreSQL.
- Slower systems were stopped after 20 seconds, so they finished fewer calls.
- Neo4j was not tested.

**The rival to take seriously** is not another query. It is a label: give every
thing its group's number, and relabel the smaller side when a group splits. We
built it twice.

Inside PostgreSQL, calls per second, with one client:

| World | Archipelago | PostgreSQL with labels |
|---|---|---|
| Fraud rings | 25,079 | 10,883 |
| Device fleet | 28,521 | 11,045 |
| Storm outage | 26,893 | 4,897 |

Questions take 0.07 to 0.10 ms there. Writes suffer when large groups break: 2.2
ms on average and 83 ms at worst in the outage, against 0.04 and 0.8 ms. Our
version of the labels is written in PL/pgSQL, and a better one may exist.

Inside one program, calls per second:

| World | Archipelago | by handle | Labels, by name | Labels, by number |
|---|---|---|---|---|
| Fraud rings | 1,441,762 | 2,149,967 | 1,205,661 | 2,793,812 |
| Device fleet | 1,915,410 | 3,862,887 | 1,567,699 | 3,073,866 |
| Storm outage | 1,033,602 | 1,953,862 | 323,447 | 460,119 |

"By name" looks each thing up by its text key, as Archipelago does. "By number"
skips that. A handle does the same for Archipelago: `db.handle(key)` once, then
`island_of` and `renew_by`. Labels by number still win where groups are small and
rarely break, as in the fraud world.

| One link joins two halves; remove it and add it back | Archipelago | Labels |
|---|---|---|
| 1,024 things | 3.1 us | 102 us |
| 65,536 things | 4.2 us | 10,381 us |
| 1,048,576 things | 5.2 us | 497,694 us |

This is Archipelago's best case: no detours, and the same link each time.

**A site goes dark.** 39,999 of the 158,802 links of a mesh expire at the same
moment. Redis and the plain PostgreSQL query skip expired links as they walk, so
nothing has to be updated, but every later question walks the group again.
FalkorDB and the PostgreSQL labels have no expiry, so the client removes the links
one call at a time, which is much of their time.

In process, on a mesh of 202,500 devices, version 0.6 against 0.5:

| What expires at once | 0.5 | 0.6 |
|---|---|---|
| A quarter of the site | 439 to 525 ms | 109 to 118 ms |
| Links here and there, 28% of all | 441 to 464 ms | 216 to 236 ms |
| Everything | 1,770 to 2,399 ms | 388 to 449 ms |

Over the network, with 807,302 links of which 202,499 expire at once, over 10 runs:

| | 0.6 | 0.7 |
|---|---|---|
| Slowest answer to another client meanwhile | 64 and 91 ms (2 runs) | 4 to 13 ms in 7 runs, 52 to 88 ms in 3 |
| Slowest 1% of answers | 0.2 ms | 1.1 to 1.6 ms |
| Until all links are gone | 0.2 s | 0.3 to 0.5 s |

The long ones seem to come from single links whose removal needs a long search. A slice
cannot divide that.

With 8 clients sending 16 calls at a time, one server handled 861,945 (fraud),
834,577 (fleet) and 625,192 (outage) calls per second. The clients shared its
two cores.

Followers, with all servers and clients on the same 2 cores and no real network
between them:

| One client adding new links, every change on disk | Median | Slowest 1% |
|---|---|---|
| No follower | 0.14 ms | 1.4 ms |
| 1 follower | 0.22 ms | 1.9 ms |
| 1 follower, `--confirm 1` | 0.28 ms | 2.0 ms |

A change shows on the follower 0.27 ms after it was sent. Between two machines,
add their round trip. After a burst of 40,000 to 200,000 calls, followers were
level within 10 ms. A new follower of a million things is ready in a second. The
effect of followers on calls per second was mostly within the noise, from 22% less
to 13% more, although they share the two cores.

Running for a long time, with one client writing throughout:

| | Since 0.5 | Compacting under a lock, never forgetting (0.4) |
|---|---|---|
| Slowest write during a compaction of a million things | 2 to 9 ms | 257 to 349 ms |
| Memory after 5 million sessions that lived 0.2 s | 37 MB | 618 MB and growing |

On Linux, start the server like this. It uses bigger memory pages, and it gives
memory back after a compaction:

```console
$ GLIBC_TUNABLES=glibc.malloc.hugetlb=1:glibc.malloc.mmap_threshold=1048576 archipelago ...
```

The simulations set this for every system, but it mostly helps Archipelago and
the in-program labels: Redis and PostgreSQL manage most of their own memory.

## Limits

- Everything is held in memory, and one leader takes all changes of its links.
  Followers add safety and capacity for questions; shards add it for renewals.
- A follower cannot be followed.
- A question can see a change that is not confirmed yet, and may still be lost.
- Writes run one at a time. A rare one takes up to a tenth of a second in a mesh of
  200,000 devices.
- A compaction builds a second copy in memory: a million things took 230 MB
  normally and 550 MB meanwhile. It also keeps a core busy for a second or two.
- No password or encryption, also between servers. It listens on 127.0.0.1
  unless told otherwise.
- The tables that number things keep the size of the largest number there have
  been at a time, about 60 bytes each.
- Data from another minor version does not open.
- Not used in production by anyone yet.

## License

Copyright 2026 Harviel Arcilla. Licensed under the [Apache License 2.0](LICENSE).
Unless you say otherwise, anything you contribute is under the same license.
