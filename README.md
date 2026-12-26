# Archipelago

**Always know what's connected.**

A database for connections that change. Services report what is linked and for
how long. Links that nobody renews expire. Archipelago keeps the resulting
groups, called islands, up to date after every change, with a running size and
totals for each, so any service can ask about a whole group in one call.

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

## Is it for you?

Good fit: many services write links and ask about groups, groups can be large,
and links keep expiring or breaking. Examples are fraud rings, device fleets
that report their neighbors, and outages in a network.

Poor fit:

- Groups that stay small, or only ever grow. A label per item is simpler.
- One-way relationships, such as permissions or service dependencies.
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

## How it works

The islands follow Holm, de Lichtenberg and Thorup, "Poly-logarithmic
deterministic fully-dynamic algorithms for connectivity, minimum spanning tree,
2-edge, and biconnectivity", J. ACM 48(4), 2001. With `n` things, adding and
removing links costs O(log^2 n) amortized, and asking about an island O(log n)
however large it is. "Amortized" matters: a rare single removal can still take
milliseconds, though the simulations below stayed under 0.8 ms in process.

Four choices make it fast:

- **Wide trees.** Each island is an Euler tour kept in a B-tree with up to 64
  entries per block. A small island is one block, and a million things are at
  most six blocks deep.
- **A short look first.** When a link breaks, nearby spare links are tried before
  the full search. Longer looks spend only credit saved by earlier updates.
- **Renewals share.** Renewing raises one number, so renewals run in parallel
  with each other and with questions.
- **Bulk loading.** Opening a database builds the trees directly instead of
  replaying every link. About a million things open in roughly a second.
- **Compacting on the side.** Once the log passes 64 MB (`--compact-mb`) and the
  size of the last snapshot, a new log starts, and the old one is turned into a
  snapshot from the files alone. Everyone else goes on working.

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
| Shards could send only their spanning forests | `merge_forests` (not built) |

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
| Fraud rings: 400,000 things, islands up to 725 | 0.04 | 0.81 | 13 | 0.88 |
| Device fleet: 50,000 devices, one main island | 0.03 | 247 | 27 | 314 |
| Storm outage: 200,000 homes, islands of 10,000 | 0.03 | 35 | 30 | 53 |

Read these with care:

- The other databases have to walk the group on every question; they are not
  built for this. Redis runs a script inside the server, PostgreSQL a recursive
  query, and FalkorDB the faster of two queries.
- For Archipelago most of that time is the network round trip.
- Half of all checks in the fraud world concern islands of 9 or fewer. There the
  medians are closer: 0.03 ms against 0.10 for Redis and 0.14 for PostgreSQL.
- Slower systems were stopped after 20 seconds, so they finished fewer calls.
- Neo4j was not tested.

**The rival to take seriously** is not another query. It is a label: give every
thing its group's number, and relabel the smaller side when a group splits. We
built it twice.

Inside PostgreSQL, calls per second, with one client:

| World | Archipelago | PostgreSQL with labels |
|---|---|---|
| Fraud rings | 28,467 | 12,459 |
| Device fleet | 29,613 | 12,353 |
| Storm outage | 29,672 | 5,438 |

Questions take 0.06 to 0.09 ms there. Writes suffer when large groups break: 2.0
ms on average and 77 ms at worst in the outage, against 0.04 and 0.7 ms.

Inside one program, calls per second:

| World | Archipelago | Labels, by name | Labels, by number |
|---|---|---|---|
| Fraud rings | 1,465,633 | 1,173,393 | 3,213,876 |
| Device fleet | 1,792,203 | 1,422,660 | 3,824,292 |
| Storm outage | 1,139,479 | 300,842 | 445,216 |

"By name" looks each thing up by its text key, as Archipelago does. "By number"
skips that, and is over twice as fast when large groups rarely break. If your
things are already numbered and your groups stay small, use labels.

| One link joins two halves; remove it and add it back | Archipelago | Labels |
|---|---|---|
| 1,024 things | 3.4 us | 114 us |
| 65,536 things | 4.0 us | 9,859 us |
| 1,048,576 things | 5.2 us | 428,827 us |

This is Archipelago's best case: no detours, and the same link each time.

With 8 clients sending 16 calls at a time, one server handled 776,294 (fraud),
906,154 (fleet) and 531,193 (outage) calls per second. The clients shared its
two cores.

Followers, with all servers and clients on the same 2 cores and no real network
between them:

| One client adding new links, every change on disk | Median | Slowest 1% |
|---|---|---|
| No follower | 0.15 ms | 0.85 ms |
| 1 follower | 0.15 ms | 0.54 ms |
| 1 follower, `--confirm 1` | 0.18 ms | 0.87 ms |

A change shows on the follower 0.19 ms after it was sent. Between two machines,
add their round trip. After a burst of 40,000 to 200,000 calls, followers were
level within 11 ms. A new follower of a million things is ready in 0.9 s. One
follower made no clear difference to calls per second, and two cost 8 to 18%
while sharing the two cores.

Running for a long time, with one client writing throughout:

| | This version | Compacting under a lock, never forgetting (0.4) |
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

- Every server holds everything in memory, and one leader takes all changes.
  Followers add safety and capacity for questions, not for changes.
- A follower cannot be followed.
- A question can see a change that is not confirmed yet, and may still be lost.
- Writes run one at a time.
- A compaction builds a second copy in memory: a million things took 230 MB
  normally and 600 MB meanwhile. It also keeps a core busy for a second or two.
- No password or encryption, also between servers. It listens on 127.0.0.1
  unless told otherwise.
- The tables that number things keep the size of the largest number there have
  been at a time, about 60 bytes each.
- Not used in production by anyone yet.

## License

Copyright 2026 Harviel Arcilla. Licensed under the [Apache License 2.0](LICENSE).
Unless you say otherwise, anything you contribute is under the same license.
