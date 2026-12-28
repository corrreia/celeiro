# What it has held

Scale, load and failover tests of celeiro, and what broke. Most ran on one
desktop, where every node, the bucket and the load generator share one CPU and
one disk; [the last ones](#on-virtual-machines) on virtual machines. The
numbers are a floor, not a benchmark.

| | |
|---|---|
| Most Durable Objects in one cluster | **109,396**, 0 failed requests while filling |
| Longest steady run | **25 min, 175,268 requests, 0 errors**, p95 under 300 ms |
| Acknowledged writes lost in failover tests | **0** of ~230,000 requests, through restarts, deploys and `kill -9`, on IPv4 and IPv6-only cluster networks |
| Where it broke | waking 105,000 cold objects at once: the bucket choked, the cluster was down 2 minutes and recovered alone |

## The machine

| | |
|---|---|
| CPU | Intel Core i7-12700 (12 cores, 20 threads, up to 4.9 GHz) |
| Memory | 64 GB |
| Disk | 1 TB NVMe (WD SN850X), LUKS-encrypted, btrfs |
| OS | Linux 7.3, Docker 29 |
| Nodes | 4 containers, 2 CPUs and 3 GB each (6 GB in the 100,000 run; never used more than 2.4) |
| Bucket | RustFS 1.0.7, one container, on the same disk |
| Load | generated on the same machine, straight at the nodes |

## 100,000 Durable Objects

2026-12-09, workerd 1.20261208.1. The [stress test](../stress/README.md)'s
`do.wide` action calls one of 50,000 objects per app by name, so each new name
is a new Durable Object with its own SQLite database, committed to the bucket.

| | |
|---|---|
| Durable Objects | **109,396**, in 32 namespaces (the largest ~17,700) |
| Time to fill | ~15 minutes |
| Requests | 103,557, **0 failed** |
| Throughput | 180 req/s at best, 116 req/s at the end |
| Latency at 100 req/s | p50 ~240 ms, p95 500–670 ms |
| Latency at the end | p50 ~3.2 s, p95 ~6 s, max 12 s |
| Bucket | 238,673 keys, 244 MiB |
| Per node | ~2.3 GB of memory, 10–30% CPU, ~27,000 SQLite files (~510 MB) on local disk |
| Lost leases, workerd restarts | 0, 0 (21–27 slow lease renewals per node, all recovered) |

The nodes were never the limit. Throughput fell as the bucket grew while
RustFS went from 85% to 360% CPU: the store was. workerd keeps at most 65,536
idle objects per node; what happens past that is not tested yet.

## Sustained load

2026-12-09, workerd 1.20261208.1, 100 [stress](../stress/README.md) apps using
every binding at once: KV, D1, R2, queues with retries and dead letters,
Workflows, alarms, crons, rate limits and Durable Objects.

| | |
|---|---|
| Duration | 25 minutes |
| Requests | 175,268, **0 errors** |
| Rate | 27–250 req/s, varied minute by minute |
| p95 per minute | 60–290 ms |
| Bucket, under load | 1 KB PUT p95 5–32 ms, LIST of 1,000 keys ~250 ms |
| Per node | ~1.7 GB of memory, no workerd restarts |

## Failover

2026-12-11, workerd 1.20261209.1. A Worker with a Durable Object counter
(SQLite) and a D1 counter, 8 keys each, under ~200 req/s spread over all four
nodes and every key. Every answer is logged. A write is lost if a value is
acknowledged twice or the final value is below the highest acknowledged;
after every run, each counter equalled exactly its previous value plus its
acknowledged increments, so nothing was lost and nothing was written without
being acknowledged.

| Test | Requests | Writes lost | What failed |
|---|---|---|---|
| No disruption | 9,400 | 0 | nothing; p99 ~100 ms |
| Rolling restart, one node at a time, graceful | 34,000 | 0 | a burst of calls to the objects moving, at each handoff |
| 4 deploys (every node swaps workerd) | 31,000 | 0 | 18 calls; max latency 200 ms |
| `kill -9` of the node leading D1 and 2 counters | 27,000 | 0 | only that node's objects, for ~20 s |
| Rolling restart, then 4 deploys | 59,000 | 0 | ~20 calls per handoff |

The same on an IPv6-only cluster network (2026-12-11, workerd 1.20261209.1):
nodes, bucket and cluster ports on a ULA, no IPv4 between them, Workers
allowed `public,172.16.0.0/12`. 48 Durable Object counters, 16 clients on
random nodes and keys:

| Test | Requests | Writes lost | What failed |
|---|---|---|---|
| No disruption | 9,946 | 0 | nothing |
| Rolling restart, a deploy, `kill -9` of one node for 30 s | 73,261 | 0 | 1,718 calls: 53 answered 502, the rest could not connect or lost the connection, as calls to a stopping node do |

What a client sees:

- **On a graceful handoff** (a stopping node or a deploy), calls to the
  objects moving at that instant fail at once: 502 for a Durable Object
  (workerd drops the connection), 500 for D1. Other calls go on. Retry them,
  as [cluster.md](cluster.md#deploys-swap-workerd-and-objects-move) says.
- **When a node dies**, its objects are unavailable until its 20 s lease ends,
  then peers take them over; meanwhile calls hang 5–10 s and fail (up to 14 s [when it loses
  power](#power-cuts)). Objects on other nodes are not affected.
- **The stopping node itself** refuses connections for about a second after
  its drain. A load balancer following `/readyz` has stopped sending to it
  by then.

## On virtual machines

2026-12-28, celeiro 0.6.0, on a Proxmox server busy with other work: three
nodes set up by `deploy/terraform`'s cloud-init (2 CPUs, 2.5 GB each), a
fourth VM with RustFS 1.1.0 on one disk, the cluster on an IPv6 ULA, and the
load coming from another machine. The Worker, the keys (24 Durable Object
counters, 8 in D1) and the check are those of [Failover](#failover).

| Test | Requests | Writes lost | What failed |
|---|---|---|---|
| No disruption | 4,500 | 0 | nothing; p50 63 ms, p95 668 ms |
| workerd 1.20261209.1 → 1.20261223.1, by the cluster itself, a node every ~2 min | 21,000 | 0 | 48 calls |
| celeiro 0.6.0 → a test build numbered 0.6.1, from a mirror, two of the three nodes | 19,800 | 0 | 44 calls to objects moving or a node stopping, and 295 refused by the node restarting, for ~8 s each |
| Power cut to a node, three times | 8,000 | 0 | [below](#power-cuts) |
| The store down for 10 s and for 60 s | 8,100 | 0 | [below](#the-store-goes-down) |

The third node took 0.6.1 after the load had ended, while the bucket was being
filled: 32 of 3,000 new objects and 2 of 40 uploads failed then, and none of
the 32 had been written. Waits between nodes were cut to 2 minutes for the
test (`CELEIRO_UPDATE_SOAK`; 15 by default).

### Power cuts

The VM's process is killed, so nothing closes its connections, unlike the
`kill -9` of celeiro above. Its objects came back on other nodes within 13
to 18 s, and no acknowledged write was lost. But calls that a live node had
already sent to the dead one got no answer: with Linux's defaults all 575 were
still hanging when the client gave up at 60 s. With the TCP timeouts in
[`deploy/sysctl.conf`](../deploy/sysctl.conf), the same test ended all 378 with
an error 14 s after the cut, so a client can retry. `deploy/terraform` and
`deploy/install-node.sh` now set them; a node set up before needs the file in
`/etc/sysctl.d/`.

A call that fails this way may have been written: 10 were, over the three
cuts. Make what you retry safe to repeat.

### The store goes down

RustFS killed with `kill -9` and started again later, under 60 requests a
second to all three nodes:

| Store away for | Requests | Writes lost | What failed |
|---|---|---|---|
| 10 s | 2,700 | 0 | every call to a Durable Object or D1 while it was away, and for 7 s after |
| 60 s | 5,400 | 0 | the same, and for 4 s after |

Calls fail at once, within a second. After ~9 s without the store each node's
lease lapses, its workerd leaves the cluster and exits, and **every Worker
answers 502 on every node, those that use no storage too**, until the store
returns. `/readyz` answers 503 meanwhile. The nodes come back by themselves.
Of the calls that failed, 14 had been written.

So the cluster is only as available as its bucket: one RustFS on one
machine is a single point of failure, however many nodes there are.

### Backup and restore

A bucket with versioning (RustFS takes it on a single disk), copied as it was
at one instant with rclone 1.72.1 (`version_at`), while 60 requests a second and
a deploy went on, to another store on the same VM; then every node stopped
and the copy restored into a new bucket.

| | |
|---|---|
| Bucket | 6,419 objects, 1.9 GiB: 3,000 more Durable Objects, 40 files of 50 MB |
| Copy | 294 s; meanwhile p50 went from ~80 ms to 1.2 s, with both stores on one disk |
| Restore | 210 s, and 104 s to compare; the first node ready 9 s after its start |
| Counters under load | 32 of 32 held every write acknowledged by that instant, and none from after it |
| The 3,000 objects, the files with their metadata, KV, the secret, the dashboard | all intact |

## Where it broke

**Waking every object at once.** Calling all 104,968 objects of the
100,000 run, up to 10,000 at a time: each cold object claims its lease and
restores itself with several conditional writes, ~1,000 a second. RustFS
answered `503 namespace_lock_timeout`; the nodes' lease renewals go through the
same bucket, timed out, and workerd left the cluster on all four nodes within
the same second. For ~2 minutes 96% of requests got 502, then the cluster
recovered by itself. One app's burst took down every app: admission control
in the router is [next](scope.md#next). Four objects answered as if new; it is
not yet known whether they had committed before (requests were cut when the
fill stopped) or lost state.

**A slow store.** On an object store across the network whose LISTs took
5–10 s under load, lease renewals timed out and nodes restarted in cascades.
workerd lists alarms every few seconds per namespace, so LIST latency matters
as much as PUT latency. See [The store must be fast](cluster.md#the-store-must-be-fast).

**workerd 1.20261203.1** lost replication of some objects after ~15 minutes
(`commit failed: replica: capture lost`): 73 objects, 461 failed requests in
25 minutes, on any store. Fixed upstream in 1.20261205.1; the run above on
1.20261208.1 had none.
