# Benchmarks

This document describes how the figures in the README were obtained. The unedited output is in
[`bench/RESULTS.txt`](../bench/RESULTS.txt). Unless stated otherwise, all figures are for
version 0.10.0.

## Reproduction

```console
$ FALKOR_REDIS=/path/to/redis-server FALKOR_MODULE=/path/to/falkordb.so bench/run.sh
```

The run takes more than 10 minutes. Redis, PostgreSQL and FalkorDB are each optional. The
harness sends an identical sequence of operations to every system and aborts if two systems
return different answers.

## Environment

| | |
|---|---|
| Machine | Virtual machine, 2 cores, Intel Xeon 2.1 GHz, 8 GB memory |
| Network | Loopback; clients and servers share the two cores |
| Archipelago | 0.10.0, `--sync everysec` |
| Redis | 7.0.15, append-only file, `appendfsync everysec` |
| FalkorDB | Module of the `falkordblite` 0.14.0 package, no persistence |
| PostgreSQL | 16.16, `shared_buffers=1GB`, `work_mem=64MB`, `synchronous_commit=off`, `jit=off` |
| Allocator | `GLIBC_TUNABLES=glibc.malloc.hugetlb=1:glibc.malloc.mmap_threshold=1048576` for all systems |

Each configuration was run once. Repeated runs on this machine differ by up to about 35%, so
smaller differences are not significant. All systems were faster in the run for 0.10 than in the one for
0.9, so the two must not be compared. In 8 alternating runs, the median in-process throughput of 0.10 was
between 10% lower and 4% higher than that of 0.9, depending on the workload, which is within the variation
between runs.

## Compared implementations

| Name | Method | Expiry |
|---|---|---|
| Redis | One sorted set of neighbors per node, scored by deadline. A Lua script traverses the component | Expired links are skipped during traversal |
| FalkorDB | Property graph. The faster of two queries: variable-length match or `algo.BFS` | None. The client deletes links |
| PostgreSQL, recursive | Edge table, recursive common table expression | Expired links are skipped during traversal |
| PostgreSQL, labels | Component label per node, maintained by PL/pgSQL functions. On deletion, both sides are searched and the smaller part is relabeled | None. The client deletes links |
| Labels, in process | The same method in Rust, with nodes addressed by key or by integer | Timers |

Limits of the comparison:

- None of these systems is designed for this query. Redis, FalkorDB and PostgreSQL offer many
  features that Archipelago lacks.
- The label implementations were written for this benchmark. Better ones may exist.
- Neo4j and other graph databases were not tested.
- All data is synthetic.

## Workloads

| Workload | Nodes | Initial links | Operations | Islands |
|---|---|---|---|---|
| Fraud | 400,000 | 304,203 | 164,000 | Median 9, maximum 725 nodes |
| Fleet | 50,000 | 160,556 | 1,294,445 | One main island of about 49,600 nodes |
| Outage | 200,000 | 200,980 | 209,998 | About 10,000 nodes each |
| Alerts | 947,949 | 238,962 | 151,229 | Queried islands: median 16,281, maximum 68,843 nodes |

- **Fraud.** 100,000 accounts, each linked to a device, a card and an address for 90 days from
  each payment. 10% of accounts belong to 30 groups that share devices and addresses. Each
  payment renews three links and queries one island.
- **Fleet.** Devices at random positions, with 6.5 neighbors on average. Each device renews its
  links every 10 s with a lifetime of 30 s. In each round, 1% of devices go silent for 40 to
  130 s.
- **Outage.** 20 substations feeding trees of lines with few loops. One link fails or is
  repaired per 20 queries.
- **Alerts.** 100,000 hosts with their users, 200,000 addresses and 200,000 files. One alert per host and
  day on average, linked to its host and user for 24 hours, and in part to an address for 8 hours or a
  file for 24 hours. 20 attacks with 400 alerts each share a file. A failed switch causes 15,000
  alerts within 20 minutes. Each alert is followed by a query of its island.

## Component queries over the network

One client, one request at a time. Systems were stopped after 20 s, so slower ones completed
only part of the sequence.

| Workload | System | Calls/s | Query mean, us | Query p99, us | Write mean, us | Write max, us |
|---|---|---|---|---|---|---|
| Fraud | Archipelago | 33,762 | 30 | 57 | 30 | 1,319 |
| | PostgreSQL, labels | 16,823 | 51 | 84 | 62 | 2,939 |
| | Redis | 6,540 | 501 | 1,772 | 41 | 1,770 |
| | PostgreSQL, recursive | 5,312 | 566 | 1,955 | 66 | 5,756 |
| | FalkorDB | 364 | 11,204 | 46,793 | 15 | 18,304 |
| Fleet | Archipelago | 33,578 | 30 | 60 | 30 | 2,034 |
| | PostgreSQL, labels | 16,716 | 50 | 81 | 60 | 2,206 |
| | FalkorDB | 1,332 | 16,114 | 32,271 | 0.5 | 156 |
| | Redis | 162 | 140,314 | 183,211 | 44 | 366 |
| | PostgreSQL, recursive | 95 | 244,767 | 283,874 | 73 | 439 |
| Outage | Archipelago | 31,858 | 31 | 60 | 36 | 394 |
| | PostgreSQL, labels | 8,084 | 66 | 121 | 1,284 | 43,027 |
| | FalkorDB | 49 | 21,293 | 44,874 | 1,529 | 14,979 |
| | Redis | 44 | 23,971 | 26,578 | 100 | 191 |
| | PostgreSQL, recursive | 28 | 37,357 | 41,171 | 291 | 421 |
| Alerts | Archipelago | 29,236 | 32 | 64 | 35 | 1,769 |
| | PostgreSQL, labels | 4,884 | 55 | 105 | 270 | 129,838 |
| | Redis | 152 | 21,395 | 46,051 | 65 | 361 |
| | PostgreSQL, recursive | 120 | 27,697 | 99,251 | 106 | 1,572 |
| | FalkorDB | 105 | 30,352 | 79,331 | 766 | 47,165 |

Most of the latency of Archipelago is the loopback round trip. In the fraud workload, half of
all queries concern islands of at most 9 nodes; the median query times are 29 us for
Archipelago, 69 us for Redis and 103 us for the recursive query.

## Expiry of a region

A 200 × 200 grid with diagonals, 158,802 links. The 39,999 links that touch one quadrant expire
at the same time.

| System | First correct answer, ms | Subsequent queries, ms |
|---|---|---|
| Archipelago | 12.3 | 0.026 |
| Redis | 96 | 91 |
| PostgreSQL, recursive | 150 | 149 |
| PostgreSQL, labels | 10,658 | 0.054 |
| FalkorDB | 65,631 | 24 |

For the last two systems, the time is dominated by individual deletions sent by the client.

## Failure of a bridge

Two halves joined by a single link, which is deleted and inserted repeatedly. This is the most
favorable case for Archipelago: no replacement exists and the same link is used each time.

| Nodes | Archipelago, in process, us | Labels, in process, us |
|---|---|---|
| 1,024 | 2.2 | 74 |
| 65,536 | 2.8 | 7,442 |
| 1,048,576 | 3.7 | 382,631 |

Over the network with 100,000 nodes, one operation takes 0.065 ms, against 2,823 ms for
PostgreSQL with labels.

The halves above contain few redundant links. With dense halves, every failure requires proof that no
replacement exists, or a scan that finds one. In process, 400 failures, with one or two links between the
halves. Both versions were measured directly after one another with `archipelago-bench repeat`:

| Nodes | Links | Links between | 0.9: all, ms | 0.9: median, ms | 0.9: slowest, ms | 0.10: all, ms | 0.10: median, ms | 0.10: slowest, ms |
|---|---|---|---|---|---|---|---|---|
| 96,800 | 766,499 | 1 | 234 | 0.0015 | 37 | 62 | 0.0014 | 33 |
| 96,800 | 766,500 | 2 | 1,640 | 6.8 | 21 | 143 | 0.0029 | 41 |
| 7,200 | 230,851 | 1 | 52 | 0.0014 | 8.3 | 39 | 0.0020 | 27 |
| 7,200 | 230,852 | 2 | 438 | 1.8 | 3.1 | 37 | 0.0023 | 12 |

The full run in `RESULTS.txt` gave 66, 106, 13 and 22 ms for all failures of version 0.10.

Two changes account for the difference. First, the price at which a full search replaces repeated scans is
now the measured one (1 or 5 scan steps per link, previously 8). Second, if a scan finds a replacement,
the full search now moves the links that this scan examined. Version 0.9 examined them in a different
order, so it moved other links, and the next scan had to examine the same ones again. With two links
between the halves, the slowest single failure takes longer than before, because it now includes this work.

## In-process throughput

Calls per second on one thread:

| Workload | Archipelago, by key | Archipelago, by handle | Labels, by key | Labels, by integer |
|---|---|---|---|---|
| Fraud | 1,610,260 | 2,869,211 | 1,484,324 | **3,854,708** |
| Fleet | 2,934,787 | 5,107,103 | 2,640,158 | 5,509,166 |
| Outage | 1,599,740 | **2,774,374** | 602,725 | 900,670 |
| Alerts | **580,685** | 558,904 | 189,655 | 220,348 |

## Neighborhood queries

50,000 nodes and 500,000 links without expiry, 20 per node on average, one client. Mean latency
in microseconds:

| Operation | Archipelago | Redis | FalkorDB | PostgreSQL |
|---|---|---|---|---|
| Link lookup | **30** | 34 | 160 | 48 |
| List neighbors | 43 | **39** | 130 | 55 |
| Nodes at distance 2 | **160** | 212 | 508 | 184 |
| Shortest path | **138** | not supported | 635 | not measured |
| Durable insertion | 158 | 161 | not measured | **112** |
| Bulk load, s | 0.6 | 1.7 | 6.2 | **0.5** |
| Space, MB | 39 | **16** | 224 | 59 (disk) |

For distance 2, Archipelago returns the keys of all nodes, the other systems only their number.
Redis stores plain sets here. "Durable" means synced to disk before the reply.

## Memory with expiring links

A 500 × 500 grid with diagonals: 250,000 nodes, 997,002 links, each with a random deadline.

| System | MB | Bytes per link | Load, s |
|---|---|---|---|
| Redis, `used_memory_dataset` | 29 | 30 | 4.4 |
| Redis, resident | **78** | **78** | 4.4 |
| Archipelago, resident | 95 | 96 | **2.1** |
| FalkorDB, resident, without deadlines | 203 | 204 | 16.0 |
| PostgreSQL, labels, on disk | 211 | 211 | 4.8 |

With 1,000,000 nodes and 3,994,002 links, Archipelago uses 386 MB. Version 0.9 used 110 and 410 MB. The
difference is due to link records of 32 instead of 40 bytes and timers of 6 instead of 8 bytes in tables
with less unused capacity.

## Conditions

8 clients add 5,000 links each among 20,000 nodes, 100 of which are preferred. No island may exceed
200 nodes.

| Method | Round trips per link | Links per second | Islands above the limit | Largest island |
|---|---|---|---|---|
| Query both islands, then link | 2.4 | 75,244 | 2 | 203 |
| `LINK ... IF size <= 200` | 1.0 | 260,525 | 0 | 200 |

The first method fails when another client changes an island between the query and the link.

## Tail latency during mass expiry

807,302 links, of which 202,499 expire at once, while a second client sends queries:

| | 0.7 (10 runs) | 0.8 (3 runs) | 0.9 (22 runs) | 0.10 (8 runs) |
|---|---|---|---|---|
| Slowest query | 4 to 13 ms in 7 runs, 52 to 88 ms in 3 | 4, 7 and 93 ms | 5 to 17 ms | 4 to 9 ms |

Profiling showed that each long pause of version 0.8 was a single full replacement search, which moved
50,000 to 88,000 links to the next level one at a time. In version 0.9, the preceding scan is long
enough to avoid most of these searches, and the remaining ones copy the tree as a whole.

## Concurrent clients

8 clients, pipelines of 16 requests: 1,270,287 (fraud), 1,418,184 (fleet) and 955,714 (outage) calls
per second.

## Replication

All servers and clients share two cores. One client inserts links with `--sync always`:

| Configuration | p50, us | p99, us | Visible on follower, p50, us |
|---|---|---|---|
| No follower | 117 | 233 | |
| 1 follower | 140 | 257 | 169 |
| 1 follower, `--confirm 1` | 163 | 293 | 193 |

Network round trips between machines are additional. A new follower of 1,048,576 nodes is ready
after 0.6 s from a snapshot.

## Sharding

Processor time per server for the 1,905,819 operations of a larger fleet run. All servers ran on
one machine, so the speedup is an estimate: the time of one server divided by that of the busiest
server.

| Configuration | One server, s | Coordinator, s | Busiest shard, s | Estimated speedup |
|---|---|---|---|---|
| No sharding | 1.51 | | | 1.0 |
| 4 shards, by location | | 0.42 | 0.63 | 2.4 |
| 8 shards, by location | | 0.46 | 0.46 | 3.3 |
| 8 shards, random | | 1.06 | 0.66 | 1.4 |

## Compaction

Version 0.8, 1,000,000 nodes and links, one client writing during compaction: 1.2 s for the compaction,
slowest write 4.8 ms, peak memory 422 MB against 165 MB in normal operation.
