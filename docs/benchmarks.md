# Benchmarks

This document describes how the figures in the README were obtained. The unedited output is in
[`bench/RESULTS.txt`](../bench/RESULTS.txt). Unless stated otherwise, all figures are for
version 0.9.0.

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
| Archipelago | 0.9.0, `--sync everysec` |
| Redis | 7.0.15, append-only file, `appendfsync everysec` |
| FalkorDB | Module of the `falkordblite` 0.14.0 package, no persistence |
| PostgreSQL | 16.16, `shared_buffers=1GB`, `work_mem=64MB`, `synchronous_commit=off`, `jit=off` |
| Allocator | `GLIBC_TUNABLES=glibc.malloc.hugetlb=1:glibc.malloc.mmap_threshold=1048576` for all systems |

Each configuration was run once. Repeated runs on this machine differ by up to about 35%, so
smaller differences are not significant.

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
| Fraud | Archipelago | 22,951 | 44 | 86 | 43 | 1,536 |
| | PostgreSQL, labels | 10,966 | 74 | 120 | 97 | 3,697 |
| | Redis | 4,606 | 713 | 2,480 | 57 | 1,385 |
| | PostgreSQL, recursive | 3,478 | 860 | 2,790 | 102 | 1,533 |
| | FalkorDB | 345 | 11,824 | 48,217 | 18 | 23,736 |
| Fleet | Archipelago | 23,554 | 43 | 85 | 42 | 1,646 |
| | PostgreSQL, labels | 10,943 | 71 | 116 | 92 | 2,235 |
| | FalkorDB | 1,044 | 20,665 | 36,864 | 0.4 | 43 |
| | Redis | 101 | 226,150 | 266,309 | 63 | 1,252 |
| | PostgreSQL, recursive | 86 | 259,240 | 304,074 | 99 | 1,727 |
| Outage | Archipelago | 23,644 | 42 | 82 | 47 | 1,394 |
| | PostgreSQL, labels | 5,900 | 95 | 158 | 1,650 | 54,037 |
| | FalkorDB | 41 | 25,502 | 44,431 | 1,805 | 16,891 |
| | Redis | 33 | 31,520 | 33,203 | 117 | 166 |
| | PostgreSQL, recursive | 24 | 43,293 | 45,735 | 287 | 400 |
| Alerts | Archipelago | 22,867 | 41 | 83 | 45 | 868 |
| | PostgreSQL, labels | 3,952 | 83 | 135 | 329 | 127,188 |
| | Redis | 141 | 23,223 | 48,327 | 70 | 1,460 |
| | PostgreSQL, recursive | 117 | 28,391 | 67,634 | 115 | 360 |
| | FalkorDB | 110 | 28,873 | 74,688 | 767 | 45,359 |

Most of the latency of Archipelago is the loopback round trip. In the fraud workload, half of
all queries concern islands of at most 9 nodes; the median query times are 41 us for
Archipelago, 93 us for Redis and 152 us for the recursive query.

## Expiry of a region

A 200 × 200 grid with diagonals, 158,802 links. The 39,999 links that touch one quadrant expire
at the same time.

| System | First correct answer, ms | Subsequent queries, ms |
|---|---|---|
| Archipelago | 13.9 | 0.041 |
| Redis | 132 | 128 |
| PostgreSQL, recursive | 204 | 199 |
| PostgreSQL, labels | 16,046 | 0.084 |
| FalkorDB | 85,612 | 26 |

For the last two systems, the time is dominated by individual deletions sent by the client.

## Failure of a bridge

Two halves joined by a single link, which is deleted and inserted repeatedly. This is the most
favorable case for Archipelago: no replacement exists and the same link is used each time.

| Nodes | Archipelago, in process, us | Labels, in process, us |
|---|---|---|
| 1,024 | 3.1 | 107 |
| 65,536 | 3.9 | 11,915 |
| 1,048,576 | 4.9 | 402,605 |

Over the network with 100,000 nodes, one operation takes 0.087 ms, against 3,084 ms for
PostgreSQL with labels.

The halves above contain few redundant links. With dense halves, every failure requires proof that no
replacement exists. In process, 400 failures between two halves of 48,400 nodes and 383,000 links
each:

| | 0.8 | 0.9 |
|---|---|---|
| First failure | 113 ms | 45 ms |
| Slowest failure | 113 ms | 66 ms |
| All 400 failures | 113 ms | 437 ms |

Version 0.9 repeats the inexpensive scan several times before it pays for the full search, which
lowers the maximum at the expense of the total.

## In-process throughput

Calls per second on one thread:

| Workload | Archipelago, by key | Archipelago, by handle | Labels, by key | Labels, by integer |
|---|---|---|---|---|
| Fraud | 1,747,099 | 3,041,009 | 1,505,561 | **3,583,799** |
| Fleet | 1,991,863 | 4,244,690 | 1,718,860 | 4,353,027 |
| Outage | 1,457,848 | **2,230,977** | 400,011 | 516,088 |
| Alerts | **550,070** | 518,146 | 144,211 | 151,316 |

## Neighborhood queries

50,000 nodes and 500,000 links without expiry, 20 per node on average, one client. Mean latency
in microseconds:

| Operation | Archipelago | Redis | FalkorDB | PostgreSQL |
|---|---|---|---|---|
| Link lookup | **41** | 44 | 210 | 67 |
| List neighbors | **49** | 50 | 179 | 73 |
| Nodes at distance 2 | **167** | 291 | 621 | 254 |
| Shortest path | **145** | not supported | 743 | not measured |
| Durable insertion | 147 | 165 | not measured | **142** |
| Bulk load, s | 0.8 | 2.1 | 8.0 | **0.7** |
| Space, MB | 43 | **16** | 233 | 59 (disk) |

For distance 2, Archipelago returns the keys of all nodes, the other systems only their number.
Redis stores plain sets here. "Durable" means synced to disk before the reply.

## Memory with expiring links

A 500 × 500 grid with diagonals: 250,000 nodes, 997,002 links, each with a random deadline.

| System | MB | Bytes per link | Load, s |
|---|---|---|---|
| Redis, `used_memory_dataset` | 29 | 30 | 6.4 |
| Redis, resident | **77** | **78** | 6.4 |
| Archipelago, resident | 110 | 110 | **2.6** |
| FalkorDB, resident, without deadlines | 206 | 207 | 21.6 |
| PostgreSQL, labels, on disk | 211 | 211 | 5.9 |

With 1,000,000 nodes and 3,994,002 links, Archipelago uses 410 MB.

## Conditions

8 clients add 5,000 links each among 20,000 nodes, 100 of which are preferred. No island may exceed
200 nodes.

| Method | Round trips per link | Links per second | Islands above the limit | Largest island |
|---|---|---|---|---|
| Query both islands, then link | 2.4 | 67,951 | 6 | 237 |
| `LINK ... IF size <= 200` | 1.0 | 122,403 | 0 | 200 |

The first method fails when another client changes an island between the query and the link.

## Tail latency during mass expiry

807,302 links, of which 202,499 expire at once, while a second client sends queries:

| | 0.7 (10 runs) | 0.8 (3 runs) | 0.9 (22 runs) |
|---|---|---|---|
| Slowest query | 4 to 13 ms in 7 runs, 52 to 88 ms in 3 | 4, 7 and 93 ms | 5 to 17 ms |

Profiling showed that each long pause of version 0.8 was a single full replacement search, which moved
50,000 to 88,000 links to the next level one at a time. In version 0.9, the preceding scan is long
enough to avoid most of these searches, and the remaining ones copy the tree as a whole.

## Concurrent clients

8 clients, pipelines of 16 requests: 967,046 (fraud), 1,012,022 (fleet) and 695,938 (outage) calls
per second.

## Replication

All servers and clients share two cores. One client inserts links with `--sync always`:

| Configuration | p50, us | p99, us | Visible on follower, p50, us |
|---|---|---|---|
| No follower | 140 | 296 | |
| 1 follower | 196 | 439 | 236 |
| 1 follower, `--confirm 1` | 232 | 519 | 274 |

Network round trips between machines are additional. A new follower of 1,048,576 nodes is ready
after 0.9 s from a snapshot.

## Sharding

Processor time per server for the 1,905,819 operations of a larger fleet run. All servers ran on
one machine, so the speedup is an estimate: the time of one server divided by that of the busiest
server.

| Configuration | One server, s | Coordinator, s | Busiest shard, s | Estimated speedup |
|---|---|---|---|---|
| No sharding | 1.91 | | | 1.0 |
| 4 shards, by location | | 0.58 | 0.78 | 2.4 |
| 8 shards, by location | | 0.63 | 0.60 | 3.0 |
| 8 shards, random | | 1.44 | 0.87 | 1.3 |

## Compaction

Version 0.8, 1,000,000 nodes and links, one client writing during compaction: 1.2 s for the compaction,
slowest write 4.8 ms, peak memory 422 MB against 165 MB in normal operation.
