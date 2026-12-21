# How the cluster works

Nodes, storage, deploys and leases. The [README](../README.md) has the overview.

## Nodes

Every node is the same and answers any request: celeiro's router (`:8080`,
picks the Worker by `Host`) in front of workerd. Put any number behind a load
balancer or DNS round-robin. There is no coordinator.

The bucket holds all state and is how nodes coordinate: nodes register in it,
claim Durable Objects in it with conditional writes, keep their leases in it
and read deploys from it. Nothing else is shared.

## Almost everything with state is a Durable Object

Storage is workerd's: its cluster mode and the Workers it bundles for each
binding. All but R2 are built on Durable Objects, the one thing in workerd
with a single writer and strong consistency.

| Binding | What it is underneath |
|---|---|
| D1 database | 1 Durable Object |
| KV namespace | 1 Durable Object (its index); large values are blobs in the bucket |
| Queue | several Durable Objects (shards) |
| Workflow | 1 Durable Object per running instance |
| Cron schedule | 1 Durable Object |
| R2 bucket | no Durable Object: each R2 object is one object in the bucket, at `<bucket>/<key>` |
| Your Durable Object classes | 1 per `idFromName()` / `newUniqueId()` |

A D1 database or KV namespace lives on one node at a time, with one object's
throughput. More nodes add capacity for more objects, not for one hot object.

## Nodes talk to each other directly

Each Durable Object runs on one node, its leader. A request that reaches
another node is forwarded to the leader over TCP 7400/7401, so every node must
reach every other:

- Each node advertises one address in the bucket (`workerd/v1/nodes/<id>.json`).
  The others must reach it there without NAT. Across networks, use a VPN or
  overlay and advertise its address.
- There is no membership protocol (gossip, consensus, internal DNS). Nodes
  find each other and each object's leader by reading the bucket.
- The traffic is authenticated with a MAC under the cluster key, not
  encrypted. Open 7400/7401 to the other nodes only.
- The cluster ports listen on the advertised address only
  (`CELEIRO_CLUSTER_BIND` to change it, e.g. behind NAT).

## Keep the cluster on IPv6, Workers' networks on IPv4

Workers' `fetch()` and `connect()` go through workerd's `internet` service,
which by default reaches public addresses only. To let Workers reach an
internal network, `CELEIRO_OUTBOUND_ALLOW` widens it; the cluster itself (the
bucket, the other nodes' 7400/7401 and `:8081`) must stay out of reach, or
any Worker could read every other Worker's data.

The simple way is to put the cluster on its own IPv6 ULA (`fd00::/8`) network
and have no global IPv6 on the nodes: the bucket, the cluster ports and
`:8081` listen there and nowhere else. An internal IPv4 range such as
`10.0.0.0/8` then never covers a cluster address, even when the nodes and the
internal network share `10.x`, and a new node needs no rule:

```sh
CELEIRO_OUTBOUND_ALLOW=public,10.0.0.0/8      # Workers: internet + internal network
CELEIRO_OPS_LISTEN=[fd63:656c:6569::11]:8081  # ops on the cluster network only
# the bucket endpoint resolves to the ULA; the advertised address follows it
```

workerd matches the resolved address, so a hostname pointing at the cluster
is refused too, and `::ffff:a.b.c.d` counts as `a.b.c.d`. Where the cluster
must stay on IPv4, carve it out with `CELEIRO_OUTBOUND_DENY`: the most
specific rule wins, and a deny wins a tie.

celeiro refuses to start if the widened network covers a private address of
its own (advertised, bind, ops) or of the bucket. Public addresses are
reachable by Workers either way: a public bucket (S3, GCS, R2) is protected
by its credentials, and a node with a public cluster or ops address gets a
warning. Once the network is widened, celeiro also warns when the cluster
ports or ops listen on every address. The router (`:8080`) is the public
entry and stays reachable. The setting is the same on every node: workerd's
cluster needs identical configs. `CELEIRO_OUTBOUND_CA` adds an internal CA to
the browser ones.

## The local disk is a working copy

A Durable Object's SQLite file lives on the local disk of the node that leads
it. Each commit is written there, then uploaded to the bucket, and only then
acknowledged. Every workerd process gets its own directory, deleted when the
process ends, and an object that wakes up elsewhere is restored from the
bucket. Losing the disk loses no data. A slow disk slows every commit, so use
fast local storage (NVMe, a Kubernetes `emptyDir`), not network storage.

## Deploys swap workerd, and objects move

Every node polls the bucket for deploys. On a change it starts a new workerd
process beside the old one (on the other cluster port), switches the router to
it, and the old one hands its Durable Objects over before it exits. Nodes do
this in turn, by name, over `CELEIRO_SWAP_SPREAD` (10 s), so objects move off
one node at a time. Calls to an object that is moving (KV, D1 and queues
included) fail at once; retry them.
In the [failover tests](results.md#failover) a handoff failed about 20 calls at
~200 req/s.

A new workerd release swaps the same way: the generation fingerprint includes
the workerd version, so a node that takes one starts a generation on it
([running.md](running.md#workerd)).

## The store must be fast

Leases go through the same bucket as the data, with no priority. If the store
answers slowly (multi-second listings, 503s under load), lease renewals time
out and nodes leave the cluster together; celeiro restarts them, and peers take
over a dead node's objects after its 20 s lease. Use a low-latency store close
to the nodes. [What it has held](results.md#where-it-broke) has two cases.
