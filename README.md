<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/logo-dark.svg">
    <img src="docs/assets/logo.svg" alt="celeiro" width="112">
  </picture>
</p>

# celeiro

Self-hosted Cloudflare Workers: a Rust platform around the real
[workerd](https://github.com/cloudflare/workerd) runtime, with all state in an
external S3-compatible store (RustFS, MinIO, R2, AWS, ...), Google Cloud Storage
or Azure Blob Storage.

> **Experimental.** Celeiro relies on workerd's cluster mode, which workerd
> itself marks experimental, and pins one workerd release for that reason.
> Not yet for production.

## How it works

<p align="center"><img src="docs/img/overview.svg" alt="Clients reach any node through a load balancer; nodes forward a request to the node that owns the object over TCP 7400/7401; all state is in the bucket" width="560"></p>

**Every node is the same, and any node answers any request.** A node is
celeiro's router (`:8080`, picks the Worker by `Host`) in front of workerd.
Put as many as you like behind any load balancer or DNS round-robin. There is
no coordinator.

**The bucket holds all the state, and is also how nodes coordinate.** Nodes
register in it, claim Durable Objects in it with conditional writes, and keep
their leases in it. Deploys are read from it. Nothing else is shared.

### Almost everything with state is a Durable Object

<p align="center"><img src="docs/img/durable-objects.svg" alt="KV namespaces, D1 databases, queue shards, workflow instances, cron schedules and your own classes are Durable Objects; all of them commit to the bucket" width="620"></p>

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

### Nodes talk to each other directly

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

### The local disk is a working copy

A Durable Object's SQLite file lives on the local disk of the node that leads
it. Each commit is written there, then uploaded to the bucket, and only then
acknowledged. Every workerd process gets its own directory, deleted when the
process ends, and an object that wakes up elsewhere is restored from the
bucket. Losing the disk loses no data. A slow disk slows every commit, so use
fast local storage (NVMe, a Kubernetes `emptyDir`), not network storage.

### Deploys swap workerd, and objects move

Every node polls the bucket for deploys. On a change it starts a new workerd
process next to the old one (on the other cluster port), switches the router
to it, and the old one hands its Durable Objects over before it exits. Calls
to Durable Objects (KV, D1 and queues included) can fail with a `retryable`
error while they move: retry them. Under load, this can last a minute or two.

### The store must be fast

Leases go through the same bucket as the data, with no priority. If the store
answers too slowly (multi-second listings, 503s under load), lease renewals
time out and nodes leave the cluster all at once; celeiro restarts them, and
peers take over a dead node's objects after its 20 s lease. Use a store with
low latency close to the nodes.

## Quick start

```sh
./scripts/fetch-workerd.sh            # pinned workerd into ./bin
git submodule update --init --depth 1 # optional: its source, in third_party/workerd
cp .env.example .env                  # point at your bucket (it must exist)
set -a; . ./.env; set +a

cargo run -- bucket-check             # verify the bucket (incl. conditional writes)
CELEIRO_WORKERD_BIN=./bin/workerd cargo run -- serve

cargo run -- deploy -c examples/hello --host hello.localhost
curl -H 'Host: hello.localhost' localhost:8080
```

Or with Docker: `docker compose up --build` (reads `.env`).

## Running nodes

On servers with systemd:

```sh
# binaries built for Debian trixie glibc, taken from the Docker image
docker build -t celeiro:dev . && cid=$(docker create celeiro:dev)
mkdir -p dist && docker cp $cid:/usr/local/bin/celeiro dist/ && docker cp $cid:/usr/local/bin/workerd dist/ && docker rm $cid

deploy/install-node.sh debian@node1 my.env   # repeat per node; all identical
```

`my.env` holds `CELEIRO_BUCKET` and the bucket's credentials (`.env.example`
lists every variable). The unit (`deploy/celeiro.service`) runs as user `celeiro`,
listens on `:8080` and `:8081`, and is restarted by systemd (workerd dies
with it).

Each node also has an ops port, `:8081`, for load balancers and Prometheus:

- `GET /readyz`: 200 while this node should get requests, 503 while it
  starts, while no workerd answers (crashed, lost its lease) and while it
  stops. On a stop signal it answers 503 for `CELEIRO_DRAIN_SECONDS` (5)
  before stopping, so the load balancer moves away first. For load
  balancers and Kubernetes readiness probes.
- `GET /livez`: 200 while the process answers. For liveness probes, never
  `/readyz`: a node that drains, or whose workerd restarts for a second,
  would be killed for it.
- `GET /metrics`: the whole cluster, the same on every node
  ([docs/metrics.md](docs/metrics.md)). Scrape one address, not every node.

To take a node out of service without stopping it (maintenance, a closer
look), run `celeiro drain` on it, and `celeiro undrain` to bring it back.
Requests in flight finish; a restart undrains it. Both go through a unix
socket in the data dir, so only the node's user and root can use them
(`docker exec <node> celeiro drain` in a container).

What a node needs:

| | |
|---|---|
| Inbound | `:8080` from the load balancer; `:8081` from the load balancer and Prometheus; TCP 7400 and 7401 from the other nodes |
| Outbound | the store; the internet for Workers' `fetch()` (workerd refuses private addresses) |
| Disk | fast and local; contents are disposable |

| variable | default | |
|---|---|---|
| `CELEIRO_CLUSTER_ADVERTISE` | the address this node reaches the store from | address the other nodes use for this node |
| `CELEIRO_CLUSTER_PORT` | `7400` | first of the two cluster ports |
| `CELEIRO_CLUSTER_KEY` | generated into the bucket at `cluster/key` | shared secret, ≥32 bytes |
| `CELEIRO_CLUSTER_STOP_TIMEOUT` | `8` | seconds a stopping node gets to hand off its objects |
| `CELEIRO_OPS_LISTEN` | `0.0.0.0:8081` | `/livez`, `/readyz` and `/metrics` |
| `CELEIRO_DRAIN_SECONDS` | `5` | seconds `/readyz` answers 503 before a stop |
| `CELEIRO_TRUSTED_PROXIES` | none | load balancers whose `x-forwarded-for` gives `cf-connecting-ip` (addresses or CIDRs, comma-separated); otherwise it is the TCP peer's address |

## Bindings, vars and secrets

A worker is described by its `wrangler.jsonc`, the same file `wrangler` and
workerd read, so one project runs on all three unchanged:

```jsonc
{
  "name": "app",
  "main": "src/index.js",
  "no_bundle": true,                    // celeiro uploads main as one module
  "compatibility_date": "2026-12-01",
  "routes": [{ "pattern": "app.example.com", "custom_domain": true }],
  "vars": { "MODE": "production", "LIMITS": { "max": 10 } },
  "r2_buckets": [{ "binding": "FILES", "bucket_name": "photos" }],
  "kv_namespaces": [{ "binding": "CACHE", "id": "sessions" }],
  "d1_databases": [{ "binding": "DB", "database_name": "main", "database_id": "main" }],
  "durable_objects": { "bindings": [
    { "name": "ROOMS", "class_name": "ChatRoom" },
    { "name": "USERS", "class_name": "User", "script_name": "accounts" }  // another worker's class
  ] },
  "queues": {
    "producers": [{ "binding": "JOBS", "queue": "jobs" }],
    "consumers": [{ "queue": "jobs", "max_batch_size": 10 }]
  },
  "triggers": { "crons": ["*/5 * * * *"] },
  "ratelimits": [{ "name": "LIMITER", "namespace_id": "api", "simple": { "limit": 100, "period": 60 } }],
  "workflows": [{ "binding": "SIGNUP", "name": "signup", "class_name": "SignupFlow" }]
}
```

```sh
celeiro deploy                          # reads ./wrangler.jsonc
celeiro deploy -c path/to/project --host app.internal --label owner=42
printf %s "$TOKEN" | celeiro secret put API_TOKEN --name app
```

Field by field, the config means what it means to workerd
(`crates/celeiro-storage/src/wrangler.rs` says where celeiro differs): a KV
namespace is its `id`, an R2 bucket its `bucket_name`, a D1 database its
`database_id`, each falling back to the binding name. Settings for deploys to
Cloudflare (`observability`, `account_id`, ...) are ignored with a warning;
unknown fields are errors. Hosts come from `--host` and from `routes` entries
that are custom domains or bare hostnames. Not supported yet: `assets`,
`secrets_store_secrets`, `exports`, environments (`env`), wrangler.toml, and
bundling: `main` is uploaded as one ES module, as with `"no_bundle": true`
(celeiro warns when a config leaves it out).

**Vars** are part of a version, as on Cloudflare: strings become text
bindings, anything else JSON. **Secrets** belong to the worker, not a version:
deploys and rollbacks keep them, `celeiro secret put` (or SYS) changes them
without a deploy, and every node restarts the worker's generation with the new
value. Their values are kept in the bucket at `secrets/<worker>/`, never in a
manifest, and reach workerd through its environment, never its config file.
Whoever can read the bucket can read them, as they can the code.

Each is the real Cloudflare API. R2 buckets, KV namespaces, D1 databases and
queues are shared by name across workers. Differences worth knowing:

- **Durable Objects:** a node that stops hands its objects to peers first. A
  node that *crashes* leaves them unreachable until its 20 s lease expires;
  calls fail fast with a `retryable` error meanwhile (see `examples/demo`).
- **KV** caches reads on each node for `cacheTtl` (default 60 s), like
  Cloudflare: a write is seen at once on the node that made it, elsewhere
  within the TTL.
- **R2** objects are plain objects at `workerd/services/r2/<bucket>/<key>`,
  readable with any S3 tool. On an S3 store, `complete()` needs its parts in
  ascending order.
- **D1:** one transaction per call; `BEGIN`/`SAVEPOINT`/`ATTACH` are refused,
  as on D1.
- **Queues:** at least once, with retries, delays and dead letter queues.
- **Cron** fires once per occurrence, however many nodes run.
- **Workflows** survive restarts and node failures: completed steps are not
  run again and sleeps keep their deadline. Names are unique in the cluster;
  `schedules` and another worker's Workflow (`script_name`) are not supported,
  as in workerd.
- **Rate limits** count in memory on each node, like Cloudflare's per
  location: with N nodes, a key can get up to N × `limit` calls per period.
- Rate limits and Workflows are called over JS RPC: compatibility date
  2024-04-03 or later.

Smoke tests of a cluster's R2 and KV (workerd's bindings, wired by celeiro):
`examples/r2-test` and `examples/kv-test` (see headers).

## Commands

| | |
|---|---|
| `celeiro serve` | run a node: router on `:8080`, ops on `:8081`, workerd; polls the bucket for deploys |
| `celeiro deploy [script] [-c wrangler.jsonc] [--name N] [--host H...]` | upload a worker, its bindings and vars from its wrangler config |
| `celeiro secret put\|delete\|list --name N` | a worker's secrets (value of `put` on stdin) |
| `celeiro list [--label k=v]` / `celeiro delete <name>` | manage workers |
| `celeiro drain` / `celeiro undrain` | on a node: stop or resume asking for traffic (`/readyz`) |
| `celeiro bucket-check` | conformance check of the bucket |

## More

- [Scope](docs/scope.md): what celeiro is for, what it leaves to workerd, and what comes next
- [Architecture](docs/architecture.md): what workerd does and what celeiro adds
- [SYS](docs/sys.md): celeiro's API for system Workers (the dashboard)
- [Metrics](docs/metrics.md): what `/metrics` exports, and its costs
- [Names, hosts and labels](docs/naming.md): for platforms serving several users
- `stress/`: a load test with hundreds of apps using every binding

| crate | role |
|---|---|
| `celeiro-cli` | the `celeiro` binary |
| `celeiro-router` | public HTTP ingress: Host → workerd unix socket; request stats |
| `celeiro-runtime` | renders workerd's config, runs/swaps workerd generations in its cluster |
| `celeiro-storage` | bucket access (S3, Cloud Storage or Azure Blob), worker manifests, conformance checks |
| `celeiro-sys` | the SYS API, node heartbeats, the trace collector and the bucket inventory |
| `celeiro-ops` | the ops port: `/livez`, `/readyz` and `/metrics` |

## Status

Works: deploy / redeploy / rollback / delete with hot reload,
multiple nodes, workerd crash restart, R2, KV, Durable Objects, D1, Queues,
Cron, Workflows, rate limits, SYS, a dashboard Worker, health checks and
Prometheus metrics, on
S3-compatible stores (keys, a keys file, EKS Pod Identity or an ECS task role),
Google Cloud Storage (a service account key or the metadata server, so GKE
Workload Identity) or Azure Blob Storage (an account key or AKS Workload
Identity), all reached by workerd natively, with workerd's variables.

Not yet: multi-module bundles, static assets, WebSockets
through the router, TLS, Azure VM managed identity (workerd takes only Workload
Identity), admission
control (a burst on cold Durable Objects can overload the store).

## License

MIT, see [LICENSE](LICENSE). The Docker image also contains
[workerd](https://github.com/cloudflare/workerd), which is Apache-2.0
licensed; its license is included in the image at
`/usr/share/doc/workerd/LICENSE`.
