# Benchmarks

This document describes how the figures in the README were obtained. The unedited output is in
[`bench/RESULTS.txt`](../bench/RESULTS.txt). Unless stated otherwise, all figures are for
version 0.8.0.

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
| Archipelago | 0.8.0, `--sync everysec` |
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

- **Fraud.** 100,000 accounts, each linked to a device, a card and an address for 90 days from
  each payment. 10% of accounts belong to 30 groups that share devices and addresses. Each
  payment renews three links and queries one island.
- **Fleet.** Devices at random positions, with 6.5 neighbors on average. Each device renews its
  links every 10 s with a lifetime of 30 s. In each round, 1% of devices go silent for 40 to
  130 s.
- **Outage.** 20 substations feeding trees of lines with few loops. One link fails or is
  repaired per 20 queries.

## Component queries over the network

One client, one request at a time. Systems were stopped after 20 s, so slower ones completed
only part of the sequence.

| Workload | System | Calls/s | Query mean, us | Query p99, us | Write mean, us | Write max, us |
|---|---|---|---|---|---|---|
| Fraud | Archipelago | 27,497 | 36 | 76 | 36 | 2,646 |
| | PostgreSQL, labels | 12,086 | 67 | 156 | 88 | 4,427 |
| | Redis | 4,257 | 777 | 3,542 | 60 | 3,773 |
| | PostgreSQL, recursive | 3,754 | 785 | 3,586 | 99 | 3,475 |
| | FalkorDB | 304 | 13,407 | 57,367 | 24 | 22,749 |
| Fleet | Archipelago | 27,705 | 37 | 76 | 36 | 3,511 |
| | PostgreSQL, labels | 12,848 | 64 | 140 | 78 | 5,174 |
| | FalkorDB | 891 | 24,441 | 42,033 | 0.7 | 34 |
| | Redis | 107 | 209,374 | 308,215 | 59 | 934 |
| | PostgreSQL, recursive | 71 | 342,722 | 423,973 | 96 | 640 |
| Outage | Archipelago | 26,958 | 37 | 74 | 45 | 4,013 |
| | PostgreSQL, labels | 6,381 | 80 | 210 | 1,682 | 54,531 |
| | FalkorDB | 36 | 28,915 | 52,524 | 2,534 | 21,219 |
| | Redis | 31 | 33,589 | 65,995 | 181 | 390 |
| | PostgreSQL, recursive | 29 | 35,849 | 42,822 | 393 | 578 |

Most of the latency of Archipelago is the loopback round trip. In the fraud workload, half of
all queries concern islands of at most 9 nodes; the median query times are 35 us for
Archipelago, 100 us for Redis and 148 us for the recursive query.

## Expiry of a region

A 200 × 200 grid with diagonals, 158,802 links. The 39,999 links that touch one quadrant expire
at the same time.

| System | First correct answer, ms | Subsequent queries, ms |
|---|---|---|
| Archipelago | 20.4 | 0.046 |
| Redis | 121 | 108 |
| PostgreSQL, recursive | 207 | 171 |
| PostgreSQL, labels | 14,990 | 0.068 |
| FalkorDB | 84,374 | 28 |

For the last two systems, the time is dominated by individual deletions sent by the client.

## Failure of a bridge

Two halves joined by a single link, which is deleted and inserted repeatedly. This is the most
favorable case for Archipelago: no replacement exists and the same link is used each time.

| Nodes | Archipelago, in process, us | Labels, in process, us |
|---|---|---|
| 1,024 | 3.0 | 100 |
| 65,536 | 4.7 | 15,910 |
| 1,048,576 | 6.4 | 659,829 |

Over the network with 100,000 nodes, one operation takes 0.079 ms, against 3,433 ms for
PostgreSQL with labels.

## In-process throughput

Calls per second on one thread:

| Workload | Archipelago, by key | Archipelago, by handle | Labels, by key | Labels, by integer |
|---|---|---|---|---|
| Fraud | 1,037,942 | 1,864,525 | 1,115,154 | **2,937,311** |
| Fleet | 1,556,915 | 2,898,207 | 1,385,773 | **3,888,898** |
| Outage | 1,104,476 | **1,979,691** | 380,832 | 541,443 |

Version 0.8 stores the deadline in the link record instead of the lookup table, which reduces
memory at the cost of one more memory access per renewal. In direct comparison, version 0.7 was
6 to 35% faster in the fraud and fleet workloads.

## Neighborhood queries

50,000 nodes and 500,000 links without expiry, 20 per node on average, one client. Mean latency
in microseconds:

| Operation | Archipelago | Redis | FalkorDB | PostgreSQL |
|---|---|---|---|---|
| Link lookup | 36 | **34** | 209 | 61 |
| List neighbors | 54 | **47** | 157 | 65 |
| Nodes at distance 2 | **245** | 317 | 690 | 351 |
| Shortest path | **203** | not supported | 984 | not measured |
| Durable insertion | 193 | **182** | not measured | 232 |
| Bulk load, s | 1.2 | 3.0 | 8.2 | **0.6** |
| Space, MB | 45 | **16** | 166 | 59 (disk) |

For distance 2, Archipelago returns the keys of all nodes, the other systems only their number.
Redis stores plain sets here. "Durable" means synced to disk before the reply.

## Memory with expiring links

A 500 × 500 grid with diagonals: 250,000 nodes, 997,002 links, each with a random deadline.

| System | MB | Bytes per link | Load, s |
|---|---|---|---|
| Redis, `used_memory_dataset` | 29 | 30 | 7.2 |
| Redis, resident | **77** | **77** | 7.2 |
| Archipelago, resident | 109 | 109 | **3.5** |
| FalkorDB, resident, without deadlines | 208 | 208 | 23.0 |
| PostgreSQL, labels, on disk | 211 | 211 | 7.1 |

With 1,000,000 nodes and 3,994,002 links, Archipelago uses 412 MB. Version 0.7 used 177 MB in
the first configuration.

## Tail latency during mass expiry

807,302 links, of which 202,499 expire at once, while a second client sends queries:

| | 0.7 (10 runs) | 0.8 (3 runs) |
|---|---|---|
| Slowest query | 4 to 13 ms in 7 runs, 52 to 88 ms in 3 | 4, 7 and 93 ms |
| 99th percentile | 1.1 to 1.6 ms | 1.1 to 1.2 ms |
| Time until all links are removed | 0.3 to 0.5 s | 0.2 to 0.5 s |

The long pauses appear to be caused by single deletions that require a long replacement search,
which cannot be divided into batches. This has not been confirmed by profiling.

## Concurrent clients

8 clients, pipelines of 16 requests: 788,535 (fraud), 963,259 (fleet) and 616,239 (outage) calls
per second.

## Replication

All servers and clients share two cores. One client inserts links with `--sync always`:

| Configuration | p50, us | p99, us | Visible on follower, p50, us |
|---|---|---|---|
| No follower | 153 | 768 | |
| 1 follower | 194 | 1,024 | 234 |
| 1 follower, `--confirm 1` | 245 | 1,230 | 284 |

Network round trips between machines are additional. A new follower of 1,048,576 nodes is ready
after 1.1 s from a snapshot.

## Sharding

Processor time per server for the 1,905,819 operations of a larger fleet run. All servers ran on
one machine, so the speedup is an estimate: the time of one server divided by that of the busiest
server.

| Configuration | One server, s | Coordinator, s | Busiest shard, s | Estimated speedup |
|---|---|---|---|---|
| No sharding | 1.93 | | | 1.0 |
| 4 shards, by location | | 0.54 | 0.79 | 2.4 |
| 8 shards, by location | | 0.58 | 0.57 | 3.3 |
| 8 shards, random | | 1.38 | 0.83 | 1.4 |

## Compaction

1,000,000 nodes and links, one client writing during compaction: 1.2 s for the compaction,
slowest write 4.8 ms, peak memory 422 MB against 165 MB in normal operation.
