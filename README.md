# Archipelago

> [!WARNING]
> **Work in progress.** Archipelago is under active development and is not ready for
> production use. Version 0.11.0 has no authentication, encryption or automatic failover, and
> no known deployments. File formats and interfaces may change between minor versions. See
> [Limitations](#limitations).

Archipelago is an in-memory database that maintains the connected components of an
undirected graph whose edges expire. It supports edge insertion, deletion, renewal and
expiry, and answers component queries (identity, size, aggregate counters) in
O(log n) time, independent of component size. Writes can depend on conditions on the
resulting component, and transactions can be executed as dry runs. It implements the fully dynamic
connectivity algorithm of Holm, de Lichtenberg and Thorup [1], with write-ahead logging,
replication and sharding.

It runs as a server that speaks the Redis protocol (RESP2), or as an embedded Rust library
without dependencies.

**Contents:** [Data model](#data-model) · [Quick start](#quick-start) ·
[Commands](#commands) · [Semantics](#semantics) · [Configuration](#configuration) ·
[Replication](#replication) · [Sharding](#sharding) · [Implementation](#implementation) ·
[Verification](#verification) · [Performance](#performance) ·
[Applications](#applications) · [Limitations](#limitations) · [References](#references)

## Data model

| Term | Definition |
|---|---|
| Node | A vertex, identified by a string key of at most 1,024 bytes. Created by the first `LINK` or non-zero `ADD` that names it; deleted when it has no links and all its counters are zero |
| Link | An undirected edge between two distinct nodes, with an optional deadline. At most one link exists per pair |
| Island | A connected component of the graph formed by the live links, excluding links of hubs |
| Counter | A signed 64-bit integer per node, summed over each island. At most 4 counters, declared at creation |
| Hub | A node whose degree has exceeded the configured limit. Its links are stored but do not contribute to connectivity |

![Expiry of a link splits an island only if no other path connects its ends](docs/idea.svg)

Each island has a 64-bit identifier that is never reused:

- **Merge:** the larger island keeps its identifier. If sizes are equal, the older
  identifier is kept.
- **Split:** the largest part keeps the identifier, and every other part gets a new one.
  Ties are broken deterministically.

## Quick start

```console
$ cargo build --release
$ target/release/archipelago --dir data --counters gateways
```

```console
$ redis-cli -p 7400
> ADD gw:1 gateways 1
(integer) 0
> LINK gw:1 meter:1 EX 90
(integer) 1
> LINK meter:1 meter:2 EX 30
(integer) 1
> LINK meter:2 meter:3 EX 90
(integer) 1
> ISLAND meter:3
1) "id"
2) (integer) 1
3) "size"
4) (integer) 4
5) "gateways"
6) (integer) 1
```

After 30 seconds without a renewal of `meter:1`–`meter:2`, the island splits:

```console
> ISLAND meter:3
1) "id"
2) (integer) 5
3) "size"
4) (integer) 2
5) "gateways"
6) (integer) 0
```

The same operations are available from Rust:

```rust
use archipelago::{Archipelago, Options};
use std::time::Duration;

let options = Options { counters: vec!["gateways".into()], ..Options::default() };
let mut db = Archipelago::open("data", options)?;
db.add("gw:1", "gateways", 1)?;
db.link_for("gw:1", "meter:1", Duration::from_secs(90))?;
let island = db.island("meter:1").unwrap();
assert_eq!((island.size, island.total("gateways")), (2, Some(1)));
```

The library does not read the system clock. The caller sets the time with `advance`.

## Commands

### Writes

| Command | Reply | Description |
|---|---|---|
| `LINK a b [EX seconds \| PX milliseconds] [IF condition ...]` | Integer: number of merges and splits; nil if a condition is not met | Creates the link, or extends its deadline. Without `EX` or `PX` the link does not expire |
| `UNLINK a b` | Integer: number of merges and splits | Deletes the link. No effect if it does not exist |
| `ADD key counter delta [IF condition ...]` | `0`; nil if a condition is not met | Adds `delta` to the node's counter |
| `SET key counter value [IF condition ...]` | `0`; nil if a condition is not met | Sets the node's counter. Idempotent, and therefore safe to retry |

### Conditions

A condition consists of `size` or a counter name, one of `<=`, `>=`, `=`, and an integer. All
conditions of a command must hold.

```console
> LINK app:7 rack:3 EX 60 IF size <= 500 exposed = 0
```

Conditions are evaluated on the island that would result from the write, atomically with it. If
the write leaves its two nodes in different islands, which only a hub can cause, both islands
must satisfy them. A write whose condition is not met changes nothing.

### Transactions

| Command | Description |
|---|---|
| `MULTI` | Starts a transaction. Subsequent commands are queued |
| `MULTI DRY` | Starts a dry run: `EXEC` returns the replies, and no change is retained |
| `EXEC` | Executes the queue atomically and returns an array with one reply per command |
| `DISCARD` | Discards the queue |

A transaction can contain up to 1,000 `LINK`, `UNLINK`, `ADD`, `SET`, `CHECK` and query commands.
Each command observes the effects of the preceding ones.

- If a condition is not met, including that of a `CHECK`, `EXEC` returns nil and no command
  takes effect.
- If a command fails, `EXEC` returns an error that names it, and no command takes effect. This
  differs from Redis, which does not roll back.
- A node without links and counters is deleted at the end of the transaction, not within it.

A dry run determines the effect of a failure without causing it:

```console
> MULTI DRY
> UNLINK line:7 substation:2
> ISLAND home:1
> EXEC
```

Dry runs can be executed on a follower, which keeps their load off the leader. A transaction
holds the database lock exclusively for its whole duration.

### Queries

| Command | Reply | Cost |
|---|---|---|
| `ISLAND key` | `id`, `size` and each counter total, as field-value pairs; empty array if the node does not exist | O(log n) |
| `CONNECTED a b` | `1` if both nodes are in the same island, else `0` | O(log n) |
| `LINKED a b` | `1` if the link exists, else `0` | O(1) expected |
| `PTTL a b` | Remaining lifetime in ms; `-1` if the link does not expire, `-2` if it does not exist | O(1) expected |
| `CHECK key condition ...` | `1` if the island of the node satisfies all conditions, else `0`. A node that does not exist counts as an island of size 0 | O(log n) |
| `HUB key` | `1` if the node is a hub, else `0` | O(1) expected |
| `LINKS key limit` | Up to `limit` pairs of neighbor and remaining lifetime in ms, in unspecified order | O(log n + limit) |
| `MEMBERS key limit` | Up to `limit` keys of the island, in unspecified order | O(log n + limit) |
| `NEAR key steps limit` | All nodes within `steps` links, in order of distance, as pairs of key and distance | O(links examined) |
| `PATH a b limit` | One shortest path, both ends included; empty array if not connected | O(links examined) |
| `CHANGES since count` | See [Change feed](#change-feed) | O(count) |

`NEAR` and `PATH` return an error after examining `limit` links. `LINKS` includes links of
hubs; `NEAR` and `PATH` do not traverse them.

### Administration

| Command | Description |
|---|---|
| `INFO` | Node, link and island counts, clock, role, log position and replication state |
| `COMPACT` | Writes a snapshot and truncates the log |
| `FOLLOW host:port`, `PROMOTE` | Changes the replication role |
| `COORDINATOR host:port` | Redirects a shard to another coordinator |
| `PING` | Replies `PONG` |

A command that returns an error has no effect. Pipelining is supported; Lua scripts, `WATCH` and
Pub/Sub are not.

## Semantics

### Time and expiry

- The database clock has millisecond resolution and advances every 10 ms while the server
  runs. It is persisted, and does not advance while the server is down.
- `LINK` on an existing link sets its deadline to the maximum of the current and the
  requested one. Renewals are therefore idempotent and commutative.
- Links that expire together are removed in batches of about 1 ms of work, interleaved
  with other requests. Until its batch runs, an expired link remains visible and can be
  renewed.
- Deadlines more than 2⁴⁴ ms (557 years) after the creation of the database are treated as
  no deadline.

### Durability

| `--sync` | Acknowledged after | Loss on crash |
|---|---|---|
| `always` (default) | `fsync` of the log. Concurrent writes share one `fsync` | None |
| `everysec` | Applied in memory. The log is written about every 10 ms and synced every second | Process crash: about the last 10 ms of writes. System crash: about the last second |

Each command or transaction is one log frame, protected by a CRC-32. Recovery loads the latest snapshot,
replays the log and discards an incomplete final frame. If the log cannot be written, the
server terminates rather than continue with unlogged state.

### Isolation

Writes are serialized, and each command and transaction is atomic. Queries read a consistent state. A query
may observe a write that is not yet durable or not yet confirmed by followers.

### Change feed

`CHANGES since count` returns the next position, followed by up to `count` events:

- `merged kept absorbed`: island `absorbed` was merged into `kept`.
- `split kept created`: island `created` was separated from `kept`.

The server retains the last 100,000 events in memory. If `since` precedes them, the reply
starts at the oldest retained event; a consumer detects the gap because the position
advances by more than the number of events returned. Deletion of a node without links is
not reported.

### Hubs

With `--hub-limit N`, a node whose degree exceeds `N` becomes a hub, and its links stop
contributing to connectivity. It reverts once its degree is at most `N/2`. The hysteresis
bounds the amortized cost of these transitions.

## Configuration

| Option | Default | Description |
|---|---|---|
| `--dir PATH` | none | Data directory. Without it, nothing is persisted |
| `--listen ADDR` | `127.0.0.1:7400` | Listening address |
| `--counters A,B` | none | Counter names, at most 4. Fixed at creation |
| `--hub-limit N` | none | Maximum degree of a node that contributes to connectivity. Fixed at creation |
| `--sync always\|everysec` | `always` | Log synchronization policy |
| `--compact-mb N` | `64` | Compacts once the log exceeds both `N` MB and the size of the last snapshot. `0` disables automatic compaction |
| `--follow ADDR` | none | Replicates from the leader at `ADDR` |
| `--confirm N` | `0` | Number of followers that must persist a write before it is acknowledged |
| `--shards N` | none | Runs as coordinator of `N` shards, at most 64 |
| `--coordinator ADDR`, `--shard I` | none | Runs as shard `I` of the coordinator at `ADDR` |
| `--manual-clock` | off | The clock advances only by `ADVANCE ms`. For testing |

On Linux with glibc, the following setting enables huge pages and returns memory to the
system after compaction. All published measurements use it.

```console
$ export GLIBC_TUNABLES=glibc.malloc.hugetlb=1:glibc.malloc.mmap_threshold=1048576
```

## Replication

Replication is single-leader and ships the log byte for byte. Followers hold identical
state, including island identifiers and change-feed positions, and serve queries. A
follower cannot itself be followed.

![The leader ships its log to followers](docs/followers.svg)

```console
$ archipelago --dir a --listen 10.0.0.1:7400 --confirm 1
$ archipelago --dir b --listen 10.0.0.2:7400 --confirm 1 --follow 10.0.0.1:7400
$ archipelago --dir c --listen 10.0.0.3:7400 --confirm 1 --follow 10.0.0.1:7400
```

**Confirmation.** With `--confirm N`, a write is acknowledged once `N` followers have
persisted it. Writes are refused while fewer than `N` followers are connected. If
confirmation takes longer than 5 seconds, the server closes the connection without a reply,
and the outcome of the write is unknown to the client.

**Failover** is manual. Stop the old leader, then pass every reachable follower to:

```console
$ archipelago failover 10.0.0.2:7400 10.0.0.3:7400
```

The most advanced follower is promoted and the others follow it. A confirmed write is
preserved provided that fewer than `N` followers are omitted from the list. Without
`--confirm`, writes not yet replicated are lost. There is no leader election or fencing:
a leader that is still running continues to accept writes. Concurrent failovers must be
prevented by the operator.

**Divergence.** Each promotion writes a branch record (term, random identifier, log
position) to the log. A server whose log diverged is detected by comparing branches and
receives a full copy; its previous files are kept with the prefix `replaced`.

**Staleness.** Replication to followers is asynchronous unless confirmed. `INFO` reports
the lag in bytes. The clock of a follower advances only with its leader's log.

## Sharding

Sharding distributes links and renewals. Each shard stores a subset of the links with their
deadlines, and sends the coordinator only the changes of its spanning forest. The
coordinator maintains the global islands, counters and change feed.

![Shards send spanning-forest changes to the coordinator](docs/shards.svg)

```console
$ archipelago --dir c  --listen 10.0.1.0:7400 --shards 2 --counters gateways
$ archipelago --dir s0 --listen 10.0.1.1:7400 --coordinator 10.0.1.0:7400 --shard 0
$ archipelago --dir s1 --listen 10.0.1.2:7400 --coordinator 10.0.1.0:7400 --shard 1
```

- **Routing** is done by the client: `LINK`, `UNLINK`, `LINKED`, `PTTL` and `LINKS` go to a
  shard, all other data commands to the coordinator. A link held by several shards exists
  until the last one removes it.
- **Partitioning** determines the gain. If adjacent links are placed on the same shard, most
  removals are resolved locally. The coordinator is the scaling limit.
- **Acknowledgment.** A shard acknowledges a renewal by itself. It acknowledges a write
  that changes its spanning forest once the coordinator has persisted the change, and closes
  the connection after 5 seconds without an answer.
- **Failure.** While a shard is unreachable, the coordinator retains the last known state.
  On reconnection the shard sends its full forest; additions are applied before removals.
- **Restrictions.** `--hub-limit`, `NEAR` and transactions are not available. `PATH` on the coordinator
  returns a valid path that is not necessarily shortest.

## Implementation

### Complexity

For n nodes and m links:

| Operation | Time |
|---|---|
| Insert or delete a link | O(log² n) amortized |
| Renew a link | O(1) expected; no change to the connectivity structure |
| Island identity, size and totals | O(log n) worst case |
| Schedule or expire a timer | O(1) amortized, excluding the deletion of the link |

The update bound is amortized, not worst case. A single deletion can take considerably
longer than the average; see [Performance](#performance).

### Optimality

Theorems named here are proved in [`proofs/Archipelago.lean`](proofs/Archipelago.lean). Bounds
with a reference are cited, not proved there.

| Part | Status |
|---|---|
| Whether a deleted link has a replacement | **O(log n), without a scan,** if at most one is left (`nothing_leaves`, `only_one_leaves`). Otherwise non-tree links are scanned, and the island is known not to have split |
| When a full search replaces repeated scans | **Optimal.** Costs at most twice the cheapest choice in hindsight, plus one scan (`break_even`). No deterministic rule has a factor below two, and any other threshold has a larger one (`break_even_is_optimal`) |
| What a shard reports to the coordinator | **Optimal.** A spanning forest is the smallest set of links with the same islands (`forest_is_smallest`) |
| Height of the trees | **Optimal up to a constant.** A tree with these block sizes and height h holds at most 64 · 32ʰ entries (`no_tree_is_lower`). Blocks that are only a quarter full increase the height by a factor of at most about 5/3 (`trees_are_shallow`) |
| Island queries, O(log n) | **Not optimal in theory.** The structure of [1] permits O(log n / log log n). Archipelago keeps the simpler tree |
| Link insertion and deletion, O(log² n) | **Not optimal.** Some operation must take Ω(log n) [11], which leaves a gap of a factor of log n. The best known bound is O(log n (log log n)²), expected and amortized [12] |
| Memory | **Not optimal.** b bits distinguish at most 2ᵇ states (`bits_needed`), which for sparse graphs amounts to a few bytes per link. Archipelago uses about 96 bytes per expiring link, most of them for list and table entries that provide constant-time access |

Optimality of the search rule refers to the case that the same scan recurs. It requires that a
search removes from later scans exactly what the preceding scan examined.

### Structures

- **Connectivity.** Each link has a level from 0 to log₂ n. Level i maintains a spanning
  forest of the links of level i and above. When a tree link is deleted, the smaller part is
  searched for a replacement, and links examined without success move up one level, which
  pays for the search [1].
- **Trees.** Each spanning tree is stored as an Euler tour [2] in a B-tree [3] with up to 64
  entries per leaf and 32 children per inner block. Every block stores the node count, the
  counter totals and the word (see below) of the nodes below it.
- **Words.** Each link has a word of 64 bits, a keyed permutation of its number under a random key. A
  block stores the exclusive or of the words of all non-tree links at its nodes. Links with both ends
  below the block cancel out, so the word of a tree combines exactly the links that leave it
  (`inner_links_cancel`), as in the cut-set structure of [13]. After a cut, a zero word means that no
  replacement exists. If the word is that of a single link, this link is the replacement. Any
  other word proves that several exist. An update stops at the first block that holds both ends of the link
  (`update_stops`).
- **Replacement search.** Needed only if several replacements exist. A scan of non-tree links that modifies nothing precedes the full
  search, a variant of the sampling heuristic in [4]. Scans beyond a constant size consume
  credit accumulated by earlier updates, which preserves the amortized bound. A full search
  replaces a long scan once the accumulated cost of long scans equals the price of the search.
  The price is measured: 1 scan step per link and node if the scan has proved that no
  replacement exists, otherwise 5.
- **Full search.** The examined tree is copied to the next level as a whole, because all its
  links are at that level or above afterwards. If the preceding scan was exhaustive, the lists of
  non-tree links move as a whole too. If it found a replacement, the links it examined before
  that move individually.
- **Undo.** Transactions record the inverse of each step in a journal. Undoing them restores all
  observable state, including island identifiers; the internal shape of the trees may differ.
  Conditions on a single link are evaluated from the sizes and totals of both islands, without
  a journal.
- **Links.** One 32-byte record holds both ends, one doubly linked list entry per end, and a word
  that packs the deadline (44 bits), a reuse counter, the level and the kind. The deadline takes the
  highest bits, so that a single atomic maximum renews a link. A link belongs to exactly one list per end: the non-tree
  links of its level, or the remaining links. An open-addressing table with 8-byte slots
  (32-bit hash, link number) maps a pair of nodes to its record.
- **Timers.** Deadlines are held in a hierarchical timing wheel [5] with 11 levels of 64
  slots, at 6 bytes per timer. A renewal updates only the deadline in the link record; the timer is rescheduled
  when its slot is reached.

### Batch expiry

![Removal of links that expire together](docs/expiry.svg)

Links that expire together are removed as one batch, related to the batch-dynamic approach
of [6] but sequential:

1. Expired non-tree links are removed. This cannot change connectivity, and ensures that no
   expired link is chosen as a replacement.
2. Expired tree links are cut. A tree that loses many links is rebuilt in one linear pass.
3. Replacements are searched for the smallest part first. The last remaining part of each
   tree is not searched.

### Storage

The data directory contains `snapshot-N`, the state at the start of generation N, and
`log-N`, the subsequent operations. Frames have the form
`length u32 | crc32 u32 | payload`, little-endian. Compaction starts a new log and builds the
snapshot from the existing files in a background thread. The database lock is held only
while the log is switched. Files
written by versions before 0.7 cannot be opened. Leaders and followers must run the same version.

### Concurrency

The server uses one thread per connection and a readers-writer lock. Queries and renewals of
existing links take the lock in shared mode; all other writes take it exclusively.

## Verification

**Proofs.** [`proofs/Archipelago.lean`](proofs/Archipelago.lean) contains 87 theorems in
Lean 4, without `sorry` and without axioms beyond the standard three. They establish the
correctness of the individual algorithmic steps on a mathematical model. They do **not**
verify the Rust implementation, nor the overall O(log² n) bound.

| Subject | Theorems |
|---|---|
| Insertion merges two islands or changes nothing | `add_across`, `add_inside` |
| Deletion yields at most two islands | `split_in_two`, `remove_spare` |
| A part without outgoing links is an island | `no_way_out` |
| Levels are bounded by log₂ n | `smaller_half_fits`, `few_levels`, `smallest_piece_fits` |
| Linking, cutting and bulk loading preserve Euler tours | `link_is_tour`, `cut_is_tour`, `turn_is_tour`, `build_is_tour`, `keep_is_tour`, `shed_are_tours` |
| Block totals and tree height | `total_is_of_walk`, `total_of_rest`, `halve_flatten`, `full_is_large`, `trees_are_shallow` |
| Search credit is never exceeded | `never_overdrawn` |
| Full searches cost no more than the scans before them | `searches_are_paid_for`, `looks_come_to_an_end` |
| Words of trees | `inner_links_cancel`, `nothing_leaves`, `only_one_leaves`, `update_stops`, `chance_is_one_word`, `shift_undone`, `factors_undone` |
| Optimality and lower bounds | `break_even`, `break_even_is_optimal`, `forest_is_smallest`, `links_leave_apart`, `forest_leaves_few`, `no_tree_is_lower`, `bits_needed` |
| A renewal of a packed record changes only the deadline | `packed_order` |
| A tree can be copied to the next level as a whole | `raised_tree_is_whole` |
| Conditions, undo | `guard_is_exact`, `untouched_islands_stay`, `undo_restores` |
| Batch expiry | `spares_go_first`, `last_piece_is_closed`, `closed_pieces_are_islands`, `slices_agree`, `slices_stay_between` |
| Renewals commute, are idempotent and preserve islands | `renew_comm`, `renew_idem`, `renew_keeps_islands` |
| Timers | `covered_after_renewal`, `sweep_is_exact`, `slot_comes_first`, `wheel_misses_nothing`, `wheel_opens_in_time` |
| One list per end covers all links | `lists_cover_links` |
| `NEAR` returns exact distances | `near_is_exact`, `near_can_stop` |
| Hub transitions and node deletion | `hub_flips_are_paid_for`, `alone_connects_nothing` |
| Replication and failover | `catch_up`, `agree`, `continue_is_safe`, `someone_has_it`, `confirmed_survives` |
| Sharding | `merge_forests`, `mending_stays_local`, `swap_is_invisible`, `kept_while_claimed` |
| Node handles | `handle_is_current` |

**Tests.** `cargo test` compares randomized operation sequences with a reference model that
recomputes every answer, truncates and corrupts logs at random positions, and runs server
processes that are killed during replication and failover. Dry runs and failed transactions are
checked against a second database that never executes them. The structures are also tested with
reduced block sizes (`RUSTFLAGS="--cfg tiny_blocks"`).

```console
$ cargo test --release
$ lean proofs/Archipelago.lean      # tested with Lean 4.32
```

## Performance

Measured on a 2-core Intel Xeon at 2.1 GHz with client and server on the same machine, one
client and one request at a time, on synthetic data.
Results vary by up to about 35% between runs; smaller differences are not significant.
[`docs/benchmarks.md`](docs/benchmarks.md) describes the workloads, the configuration of
each system and all results.

![Archipelago relative to the best alternative per task](docs/compare.svg)

**Component workloads.** Mean latency over the network:

| Operation | Archipelago | PostgreSQL, labels | Redis | FalkorDB | PostgreSQL, recursive |
|---|---|---|---|---|---|
| Island query, 50,000 nodes | **0.033 ms** | 0.057 ms | 177 ms | 21.8 ms | 260 ms |
| Island query, 10,000 nodes | **0.034 ms** | 0.090 ms | 29.6 ms | 28.2 ms | 46.7 ms |
| Island query, at most 725 nodes | **0.032 ms** | 0.057 ms | 0.61 ms | 11.0 ms | 0.68 ms |
| First correct answer after 25% of 158,802 links expire | **17 ms** | 14.6 s | 114 ms | 84.3 s | 180 ms |

"PostgreSQL, labels" stores a component label per node and relabels the smaller part on a
split. It is the relevant alternative; the other three traverse the component on each query.
The label implementation and FalkorDB have no link expiry, so in the last row the client
deletes the links individually.

**Alert correlation.** Each alert is linked to the hosts, users, addresses and files it concerns,
and its island is queried immediately. Requests per second, one client:

| Archipelago | PostgreSQL, labels | Redis | PostgreSQL, recursive | FalkorDB |
|---|---|---|---|---|
| **26,111** | 4,151 | 135 | 122 | 97 |

The slower systems were stopped after 20 s and completed 1.3 to 55% of the sequence. The simulation
includes the failure of a shared switch, which joins up to 68,843 nodes into one island. Most
queries concern this island, which favors Archipelago.

**Conditions.** Eight clients add links while keeping every island at 200 nodes or fewer:

| Method | Round trips per link | Links per second | Islands above the limit |
|---|---|---|---|
| Query both islands, then link | 2.4 | 65,506 | 1 |
| `LINK ... IF size <= 200` | 1.0 | **170,197** | **0** |

**Neighborhood workloads.** 50,000 nodes and 500,000 links that do not expire:

| Operation | Archipelago | Redis | FalkorDB | PostgreSQL |
|---|---|---|---|---|
| Nodes at distance 2 | **0.218 ms** | 0.284 ms | 0.664 ms | 0.276 ms |
| Shortest path | **0.154 ms** | not supported | 0.815 ms | not measured |
| Link lookup | **0.034 ms** | 0.039 ms | 0.188 ms | 0.054 ms |
| List 20 neighbors | 0.047 ms | **0.044 ms** | 0.153 ms | 0.061 ms |
| Durable link insertion | **0.160 ms** | 0.172 ms | not measured | 0.181 ms |
| Bulk load | 1.1 s | 2.7 s | 7.1 s | **0.6 s** |
| Memory | 36 MB | **16 MB** | 168 MB | 59 MB on disk |

**Memory with expiring links.** Resident memory for 250,000 nodes and 997,002 links:

| Redis | Archipelago | FalkorDB | PostgreSQL, labels |
|---|---|---|---|
| **78 MB** | 96 MB | 206 MB | 211 MB on disk |

Redis and FalkorDB store the links without component state, and FalkorDB without deadlines.
Archipelago used 371 MB for 1,000,000 nodes and 3,994,002 links.

**In-process use.** As a library, Archipelago is slower than an array of integer labels when
islands are small (2.4 against 3.2 million calls per second in the fraud workload) or rarely change (3.7 against 5.1
million in the fleet workload), and faster when large islands split often (2.0 against 0.6 million in
the outage workload).

**Throughput** with 8 clients and pipelines of 16 requests, clients on the same two cores:
722,000 to 1,051,000 requests per second, depending on the workload.

**Repeated failure.** Two dense halves of 48,400 nodes and 383,000 links each are joined by a few links,
which fail in turn, 400 times in total:

| Links between the halves | Median | Slowest |
|---|---|---|
| 1 or 2 | 0.003 ms | below 0.05 ms |
| 3 | 0.004 ms | 42 ms |
| 5 | 0.003 ms | 43 ms |

With 3 or more, a few of the deletions have to scan the links of one half. The server does not answer other
requests during that time.

**Tail latency.** When 202,499 of 807,302 links expired at once, the slowest concurrent query took
between 4 and 11 ms in 6 runs.

## Applications

Archipelago targets workloads with large components, frequent link expiry or failure, and
frequent component queries.

**Primary: reachability in wireless mesh networks.** Devices such as smart meters maintain
lists of the neighbors they can hear [7], and some designs upload these lists to a central
host [8]. Each report maps to a `LINK` with a lifetime, and each gateway to a counter. An
island with a gateway total of 0 is disconnected. Deployments reach millions of devices [9].
This use has been simulated, not deployed, and requires access to the neighbor reports.

The benchmarks simulate three further workloads:

- **Alert correlation.** Alerts are linked to the entities they concern, and alerts that share an
  entity within a time window form an incident. A published system of this kind uses windows of
  8 to 72 hours, depending on the type of entity [10]. `--hub-limit` or a condition on `size` keeps
  common entities from joining unrelated incidents.
- **Power outages.** Lines, substations and customers as nodes, sources as a counter.
- **Fraud detection.** Accounts linked to devices, cards and addresses for 90 days after each
  use, with flagged accounts as a counter. `--hub-limit` excludes widely shared nodes.

Archipelago is not suited to directed relationships, to general graph queries, to storing
attributes of nodes, or to components that remain small or only grow; for the latter, a label
per node or a union-find structure is simpler.

## Limitations

- The complete state is held in memory.
- An island can be reported as split although a link still joins its parts, if the words of all links that
  leave a part cancel out by chance. For random words, the probability is 2⁻⁶⁴ per deletion
  (`chance_is_one_word`). The words are pseudorandom under a secret key, which is assumed, not proved, to be
  equivalent. All other answers are exact.
- One leader processes all structural changes. Sharding distributes only renewals and changes
  that are resolved within a shard.
- At most about 10⁹ nodes and 5·10⁸ links per server.
- Update time is bounded only in the amortized sense.
- Compaction temporarily holds a second copy of the state. For 1,000,000 nodes and links,
  memory rose from 165 MB to 422 MB.
- Internal tables are sized by the maximum number of concurrent nodes and do not shrink.
- There is no automatic failover.
- There is no authentication or encryption. The server must be reachable only from trusted
  networks.

## References

1. J. Holm, K. de Lichtenberg, M. Thorup. Poly-logarithmic deterministic fully-dynamic
   algorithms for connectivity, minimum spanning tree, 2-edge, and biconnectivity.
   *J. ACM* 48(4), 2001. [doi:10.1145/502090.502095](https://doi.org/10.1145/502090.502095)
2. M. R. Henzinger, V. King. Randomized fully dynamic graph algorithms with polylogarithmic
   time per operation. *J. ACM* 46(4), 1999.
   [doi:10.1145/320211.320215](https://doi.org/10.1145/320211.320215)
3. R. Bayer, E. McCreight. Organization and maintenance of large ordered indexes.
   *Acta Informatica* 1, 1972. [doi:10.1007/BF00288683](https://doi.org/10.1007/BF00288683)
4. R. Iyer, D. Karger, H. Rahul, M. Thorup. An experimental study of polylogarithmic, fully
   dynamic, connectivity algorithms. *ACM J. Experimental Algorithmics* 6, 2001.
   [doi:10.1145/945394.945398](https://doi.org/10.1145/945394.945398)
5. G. Varghese, T. Lauck. Hashed and hierarchical timing wheels. *SOSP* 1987.
   [doi:10.1145/37499.37504](https://doi.org/10.1145/37499.37504)
6. U. A. Acar, D. Anderson, G. E. Blelloch, L. Dhulipala. Parallel batch-dynamic graph
   connectivity. *SPAA* 2019. [arXiv:1903.08794](https://arxiv.org/abs/1903.08794)
7. Registering an endpoint with multiple headend systems.
   [US patent 11,553,447](https://image-ppubs.uspto.gov/dirsearch-public/print/downloadPdf/11553447)
8. Dynamic routing in a mesh network.
   [US patent 9,565,620](https://patents.justia.com/patent/9565620)
9. Landis+Gyr deploys 10 million meters, devices for TEPCO on utility IoT network.
   [Renewable Energy World](https://www.renewableenergyworld.com/energy-business/energy-finance/landis-gyr-deploys-10-million-meters-devices-for-tepco-on-utility-iot-network/)
10. S. Freitas, A. Gharib. GraphWeaver: Billion-scale cybersecurity incident correlation. 2024.
    [arXiv:2406.01842](https://arxiv.org/abs/2406.01842)
11. M. Pătraşcu, E. D. Demaine. Logarithmic lower bounds in the cell-probe model.
    *SIAM J. Computing* 35(4), 2006. [arXiv:cs/0502041](https://arxiv.org/abs/cs/0502041)
12. S.-E. Huang, D. Huang, T. Kopelowitz, S. Pettie, M. Thorup. Fully dynamic connectivity in
    O(log n (log log n)²) amortized expected time. *TheoretiCS* 2, 2023.
    [arXiv:1609.05867](https://arxiv.org/abs/1609.05867)
13. B. M. Kapron, V. King, B. Mountjoy. Dynamic graph connectivity in polylogarithmic worst case time.
    *SODA* 2013, 1131–1142.

The use of terms and log matching in replication follows D. Ongaro, J. Ousterhout. In search
of an understandable consensus algorithm. *USENIX ATC* 2014. Archipelago does not implement
Raft.

## License

Copyright 2026 Harviel Arcilla. Licensed under the [Apache License 2.0](LICENSE).
Contributions are accepted under the same license.
