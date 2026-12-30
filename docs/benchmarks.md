# Benchmarks

This document describes how the figures in the README were obtained. The unedited output is in
[`bench/RESULTS.txt`](../bench/RESULTS.txt). Unless stated otherwise, all figures are for
version 0.11.0.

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
| Archipelago | 0.11.0, `--sync everysec` |
| Redis | 7.0.15, append-only file, `appendfsync everysec` |
| FalkorDB | Module of the `falkordblite` 0.14.0 package, no persistence |
| PostgreSQL | 16.16, `shared_buffers=1GB`, `work_mem=64MB`, `synchronous_commit=off`, `jit=off` |
| Allocator | `GLIBC_TUNABLES=glibc.malloc.hugetlb=1:glibc.malloc.mmap_threshold=1048576` for all systems |

Each configuration was run once. Repeated runs on this machine differ by up to about 35%, so
smaller differences are not significant. Runs for different
versions were made at different times and must not be compared, because the speed of the machine varies. In 6
alternating runs, the median in-process throughput of 0.11 was between 5% lower and 26% higher than that of
0.10, depending on the workload, which is within the variation between runs.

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
| Fraud | Archipelago | 31,537 | 32 | 58 | 32 | 1,535 |
| | PostgreSQL, labels | 14,328 | 57 | 93 | 74 | 3,153 |
| | Redis | 5,404 | 606 | 2,358 | 49 | 2,793 |
| | PostgreSQL, recursive | 4,316 | 684 | 2,604 | 86 | 2,765 |
| | FalkorDB | 372 | 10,955 | 45,495 | 17 | 22,180 |
| Fleet | Archipelago | 30,493 | 33 | 60 | 33 | 2,397 |
| | PostgreSQL, labels | 14,000 | 57 | 97 | 72 | 2,965 |
| | FalkorDB | 993 | 21,758 | 37,071 | 0.6 | 71 |
| | Redis | 125 | 177,487 | 207,204 | 55 | 517 |
| | PostgreSQL, recursive | 86 | 259,640 | 326,057 | 88 | 764 |
| Outage | Archipelago | 28,857 | 34 | 62 | 40 | 460 |
| | PostgreSQL, labels | 6,116 | 90 | 338 | 1,637 | 51,976 |
| | FalkorDB | 37 | 28,177 | 51,238 | 2,558 | 20,800 |
| | Redis | 35 | 29,575 | 48,030 | 164 | 314 |
| | PostgreSQL, recursive | 22 | 46,700 | 70,686 | 537 | 879 |
| Alerts | Archipelago | 26,111 | 35 | 76 | 39 | 5,029 |
| | PostgreSQL, labels | 4,151 | 68 | 148 | 318 | 130,532 |
| | Redis | 135 | 24,314 | 68,821 | 94 | 1,996 |
| | PostgreSQL, recursive | 122 | 27,201 | 64,654 | 123 | 626 |
| | FalkorDB | 97 | 32,620 | 92,676 | 1,183 | 63,454 |

Most of the latency of Archipelago is the loopback round trip. In the fraud workload, half of
all queries concern islands of at most 9 nodes; the median query times are 33 us for
Archipelago, 79 us for Redis and 129 us for the recursive query.

## Expiry of a region

A 200 × 200 grid with diagonals, 158,802 links. The 39,999 links that touch one quadrant expire
at the same time.

| System | First correct answer, ms | Subsequent queries, ms |
|---|---|---|
| Archipelago | 17.0 | 0.016 |
| Redis | 114 | 107 |
| PostgreSQL, recursive | 180 | 178 |
| PostgreSQL, labels | 14,582 | 0.062 |
| FalkorDB | 84,275 | 27 |

For the last two systems, the time is dominated by individual deletions sent by the client.

## Failure of a bridge

Two halves joined by a single link, which is deleted and inserted repeatedly. This is the most
favorable case for Archipelago: no replacement exists and the same link is used each time.

| Nodes | Archipelago, in process, us | Labels, in process, us |
|---|---|---|
| 1,024 | 2.7 | 76 |
| 65,536 | 3.9 | 10,127 |
| 1,048,576 | 4.1 | 467,658 |

Over the network with 100,000 nodes, one operation takes 0.076 ms, against 3,024 ms for
PostgreSQL with labels.

The halves above contain few redundant links. With dense halves, it is harder to find out whether a
replacement exists. In process, 400 failures, with one to five links between the halves. Both versions were
measured directly after one another with `archipelago-bench repeat`:

| Nodes | Links | Links between | 0.10: all, ms | 0.10: slowest, ms | 0.11: all, ms | 0.11: slowest, ms |
|---|---|---|---|---|---|---|
| 96,800 | 766,499 | 1 | 78 | 43 | 1 | < 0.05 |
| 96,800 | 766,500 | 2 | 109 | 32 | 1 | < 0.05 |
| 96,800 | 766,501 | 3 | 112 | 33 | 146 | 40 |
| 96,800 | 766,503 | 5 | 118 | 39 | 132 | 41 |
| 7,200 | 230,851 | 1 | 17 | 9.6 | 1 | < 0.05 |
| 7,200 | 230,852 | 2 | 28 | 12 | 1 | < 0.05 |
| 7,200 | 230,853 | 3 | 30 | 12 | 31 | 11 |
| 7,200 | 230,855 | 5 | 29 | 11 | 28 | 11 |

Version 0.11 combines the words of all non-tree links in each block, which shows without a scan whether no
replacement or exactly one exists. If several exist, it scans like version 0.10.

## In-process throughput

Calls per second on one thread:

| Workload | Archipelago, by key | Archipelago, by handle | Labels, by key | Labels, by integer |
|---|---|---|---|---|
| Fraud | 1,405,536 | 2,419,040 | 1,268,214 | **3,241,496** |
| Fleet | 1,815,400 | 3,680,443 | 2,434,398 | **5,104,382** |
| Outage | 1,084,846 | **1,981,906** | 415,012 | 559,578 |
| Alerts | **500,393** | 494,992 | 164,816 | 180,272 |

## Neighborhood queries

50,000 nodes and 500,000 links without expiry, 20 per node on average, one client. Mean latency
in microseconds:

| Operation | Archipelago | Redis | FalkorDB | PostgreSQL |
|---|---|---|---|---|
| Link lookup | **34** | 39 | 188 | 54 |
| List neighbors | 47 | **44** | 153 | 61 |
| Nodes at distance 2 | **218** | 284 | 664 | 276 |
| Shortest path | **154** | not supported | 815 | not measured |
| Durable insertion | **160** | 172 | not measured | 181 |
| Bulk load, s | 1.1 | 2.7 | 7.1 | **0.6** |
| Space, MB | 36 | **16** | 168 | 59 (disk) |

For distance 2, Archipelago returns the keys of all nodes, the other systems only their number.
Redis stores plain sets here. "Durable" means synced to disk before the reply.

## Memory with expiring links

A 500 × 500 grid with diagonals: 250,000 nodes, 997,002 links, each with a random deadline.

| System | MB | Bytes per link | Load, s |
|---|---|---|---|
| Redis, `used_memory_dataset` | 29 | 30 | 6.0 |
| Redis, resident | **78** | **78** | 6.0 |
| Archipelago, resident | 96 | 96 | **3.2** |
| FalkorDB, resident, without deadlines | 206 | 207 | 19.3 |
| PostgreSQL, labels, on disk | 211 | 211 | 5.4 |

With 1,000,000 nodes and 3,994,002 links, Archipelago uses 371 MB. Version 0.10 used 95 and 386 MB. The
words take 8 bytes per node, which smaller hash tables make up for.

## Conditions

8 clients add 5,000 links each among 20,000 nodes, 100 of which are preferred. No island may exceed
200 nodes.

| Method | Round trips per link | Links per second | Islands above the limit | Largest island |
|---|---|---|---|---|
| Query both islands, then link | 2.4 | 65,506 | 1 | 201 |
| `LINK ... IF size <= 200` | 1.0 | 170,197 | 0 | 200 |

The first method fails when another client changes an island between the query and the link.

## Tail latency during mass expiry

807,302 links, of which 202,499 expire at once, while a second client sends queries:

| | 0.7 (10 runs) | 0.8 (3 runs) | 0.9 (22 runs) | 0.10 (8 runs) | 0.11 (6 runs) |
|---|---|---|---|---|---|
| Slowest query | 4 to 13 ms in 7 runs, 52 to 88 ms in 3 | 4, 7 and 93 ms | 5 to 17 ms | 4 to 9 ms | 4 to 11 ms |

Profiling showed that each long pause of version 0.8 was a single full replacement search, which moved
50,000 to 88,000 links to the next level one at a time. In version 0.9, the preceding scan is long
enough to avoid most of these searches, and the remaining ones copy the tree as a whole.

## Concurrent clients

8 clients, pipelines of 16 requests: 931,443 (fraud), 1,051,196 (fleet) and 722,155 (outage) calls
per second.

## Replication

All servers and clients share two cores. One client inserts links with `--sync always`:

| Configuration | p50, us | p99, us | Visible on follower, p50, us |
|---|---|---|---|
| No follower | 119 | 446 | |
| 1 follower | 145 | 432 | 182 |
| 1 follower, `--confirm 1` | 170 | 607 | 206 |

Network round trips between machines are additional. A new follower of 1,048,576 nodes is ready
after 0.8 s from a snapshot.

## Sharding

Processor time per server for the 1,905,819 operations of a larger fleet run. All servers ran on
one machine, so the speedup is an estimate: the time of one server divided by that of the busiest
server.

| Configuration | One server, s | Coordinator, s | Busiest shard, s | Estimated speedup |
|---|---|---|---|---|
| No sharding | 1.64 | | | 1.0 |
| 4 shards, by location | | 0.50 | 0.66 | 2.5 |
| 8 shards, by location | | 0.53 | 0.52 | 3.1 |
| 8 shards, random | | 1.25 | 0.75 | 1.3 |

## Compaction

Version 0.8, 1,000,000 nodes and links, one client writing during compaction: 1.2 s for the compaction,
slowest write 4.8 ms, peak memory 422 MB against 165 MB in normal operation.
