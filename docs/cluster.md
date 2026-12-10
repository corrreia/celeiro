# How the cluster works

How nodes, storage, deploys and leases work. Start with the [README](../README.md) for the overview.

## Nodes

**Every node is the same, and any node answers any request.** A node is
celeiro's router (`:8080`, picks the Worker by `Host`) in front of workerd.
Put as many as you like behind any load balancer or DNS round-robin. There is
no coordinator.

**The bucket holds all the state, and is also how nodes coordinate.** Nodes
register in it, claim Durable Objects in it with conditional writes, and keep
their leases in it. Deploys are read from it. Nothing else is shared.

## Almost everything with state is a Durable Object

The storage is workerd's own: its cluster mode and the Workers it bundles for
each binding. All but R2 are built on Durable Objects, because a Durable
Object is the one thing in workerd with a single writer and strong
consistency.

| Binding | What it is underneath |
|---|---|
| D1 database | 1 Durable Object |
| KV namespace | 1 Durable Object (its index); large values are blobs in the bucket |
| Queue | several Durable Objects (shards) |
| Workflow | 1 Durable Object per running instance |
| Cron schedule | 1 Durable Object |
| R2 bucket | no Durable Object: each R2 object is one object in the bucket, at `<bucket>/<key>` |
| Your Durable Object classes | 1 per `idFromName()` / `newUniqueId()` |

So one D1 database or one KV namespace lives on one node at a time, and its
throughput is one object's. More nodes add capacity for more objects, not for
a single hot one.

## Nodes talk to each other directly

Each Durable Object runs on one node, its leader. A request that reaches
another node is forwarded to the leader over TCP **7400/7401**. Any node may
need to reach any other, so the nodes form a flat mesh:

- **One address per node**, advertised in the bucket (`nodes/<id>.json`).
  Every node must reach every other at that address, without NAT. Across
  networks or regions, use a VPN or overlay and advertise its address.
- **No membership protocol:** no gossip, no consensus, no internal DNS. Nodes
  find each other, and learn who leads each object, by reading the bucket.
- **Unencrypted:** that traffic is only authenticated, by a MAC with the
  cluster key. Keep ports 7400/7401 open to the other nodes only.

## The local disk is a working copy

A Durable Object's SQLite file lives on the local disk of the node that leads
it. Each commit is written there, then uploaded to the bucket, and only then
acknowledged. Every workerd process gets its own directory, deleted when the
process ends, and an object that wakes up elsewhere is restored from the
bucket. Losing the disk loses no data. A slow disk slows every commit, so use
fast local storage (NVMe, a Kubernetes `emptyDir`), not network storage.

## Deploys swap workerd, and objects move

Every node polls the bucket for deploys. On a change it starts a new workerd
process next to the old one (on the other cluster port), switches the router
to it, and the old one hands its Durable Objects over before it exits. Calls
to Durable Objects (KV, D1 and queues included) can fail with a `retryable`
error while they move: retry them. Under load, this can last a minute or two.

## The store must be fast

Leases go through the same bucket as the data, with no priority. If the store
answers too slowly (multi-second listings, 503s under load), lease renewals
time out and nodes leave the cluster all at once; celeiro restarts them, and
peers take over a dead node's objects after its 20 s lease. Use a store with
low latency close to the nodes.
