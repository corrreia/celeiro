# celeiro

Self-hosted Cloudflare Workers: a Rust platform around the real
[workerd](https://github.com/cloudflare/workerd) runtime, with all state in an
external S3-compatible store (RustFS, MinIO, R2, AWS, ...).

> **Experimental.** Celeiro relies on workerd's cluster mode, which workerd
> itself marks experimental (`--experimental`), and pins one workerd release
> for that reason. Traffic between nodes on the cluster ports is
> unencrypted and authenticated only by the shared cluster key: keep those
> ports on a private network. Not yet for production.

- **Every node is identical.** Run one, or many behind any load balancer (or
  DNS round-robin). There is no coordinator.
- **S3 is the source of truth.** A node's local disk is a disposable cache,
  rebuilt from S3 on start.
- **workerd does the storage.** R2, KV, Durable Objects, D1, Queues and Cron
  are workerd's own (its cluster mode and bundled Workers), on the same bucket.
  celeiro adds deploys, hot reload, routing, its SYS API and stats.

See [docs/architecture.md](docs/architecture.md) for what workerd does and what celeiro adds.

## Quick start

```sh
./scripts/fetch-workerd.sh            # pinned workerd into ./bin
cp .env.example .env                  # point at your S3 (bucket must exist)
set -a; . ./.env; set +a

cargo run -- s3-check                 # verify the backend (incl. conditional writes)
CELEIRO_WORKERD_BIN=./bin/workerd cargo run -- serve

cargo run -- deploy examples/hello/worker.js --name hello --host hello.localhost
curl -H 'Host: hello.localhost' localhost:8080
```

Or with Docker: `docker compose up --build` (reads `.env`).

## Running on servers (systemd)

```sh
# binaries built for Debian trixie glibc, taken from the Docker image
docker build -t celeiro:dev . && cid=$(docker create celeiro:dev)
mkdir -p dist && docker cp $cid:/usr/local/bin/celeiro dist/ && docker cp $cid:/usr/local/bin/workerd dist/ && docker rm $cid

deploy/install-node.sh debian@node1 my-s3.env   # repeat per node; all identical
```

`my-s3.env` holds the `CELEIRO_S3_*` variables. The unit (`deploy/celeiro.service`)
runs as user `celeiro`, listens on `:8080`, and is restarted by systemd (workerd
dies with it).

Nodes also talk to each other on TCP **7400 and 7401** (workerd's cluster
port; generations alternate between the two), to forward Durable Object
requests to the node running the object. That traffic is authenticated but not
encrypted: keep it on a private network. Optional settings:

| variable | default | |
|---|---|---|
| `CELEIRO_CLUSTER_ADVERTISE` | the address this node reaches S3 from | address peers use for this node |
| `CELEIRO_CLUSTER_PORT` | `7400` | first of the two cluster ports |
| `CELEIRO_CLUSTER_KEY` | generated into the bucket at `cluster/key` | shared secret, ≥32 bytes |
| `CELEIRO_CLUSTER_STOP_TIMEOUT` | `8` | seconds a stopping node gets to hand off its objects |

## SYS: celeiro's own API, for system Workers

The dashboard and metrics are ordinary Workers. What makes them special is a
`sys` grant, which only the CLI (S3 credentials) can give:

```sh
celeiro deploy system/dash/worker.js    --name dash    --host dash.celeiro.example.com    --sys admin
celeiro deploy system/metrics/worker.js --name metrics --host metrics.celeiro.example.com --sys read
```

A granted Worker gets `env.SYS`, a native workerd wrapped binding:

```js
await env.SYS.workers.list()                 // live manifests
await env.SYS.workers.versions("demo")       // [{ id, created_ms, main_module, live }]
await env.SYS.workers.code("demo", version)
await env.SYS.nodes.list()                   // heartbeats + counters of every node
// admin only:
await env.SYS.workers.deploy("demo", { code, hosts: ["demo.example.com"] })
await env.SYS.workers.rollback("demo", version)
await env.SYS.workers.delete("demo")

// raw HTTP, like a service binding (no JSON parsing, no throwing):
const res = await env.SYS.fetch("/workers/demo/versions")
```

Under the hood `env.SYS` is a workerd `wrapped` binding around a `service`
binding to celeiro's unix socket; every method is one plain HTTP/JSON request
(`GET /workers`, `PUT /workers/<name>`, `POST /workers/<name>/rollback`,
`GET /nodes`, … — see `crates/celeiro-sys/src/api.rs`).

- Workers without a grant have no `env.SYS`. A `read` grant is wired to a
  socket that refuses writes.
- Deploys made through SYS keep the target Worker's existing grant and can
  never add one, so an admin Worker can't mint new admin Workers.
- Each node writes `nodes/<node>.json` (health + per-Worker request counts
  and latency histogram) every 10 s. That's what `nodes.list()`, the metrics
  Worker and the dashboard read: no node talks to another.
- The dashboard has no login yet. Keep it on a trusted network.

Metrics: point Prometheus/VictoriaMetrics at the `metrics` Worker
(`deploy/victoriametrics-scrape.yml`). Series: `celeiro_node_up`,
`celeiro_requests_total{node,worker,code}`, `celeiro_request_duration_seconds`
(histogram), `celeiro_workerd_restarts_total`, `celeiro_worker_info`, …

## Azure Blob Storage

workerd's cluster speaks S3 and Google Cloud Storage, not Azure. Set
`CELEIRO_AZURE_ACCOUNT`, `CELEIRO_AZURE_CONTAINER` and `CELEIRO_AZURE_KEY` (or
`CELEIRO_AZURE_SAS`) instead of the `CELEIRO_S3_*` variables, and each celeiro
process runs a small S3 endpoint on loopback (`celeiro-azure`) that answers
with Azure's native calls; workerd and celeiro both use it. Nothing about the
nodes changes: they stay identical and keep nothing.

- Conditional writes, which leases and Durable Object leadership rest on, are
  Azure's own atomic `If-Match` / `If-None-Match: *` on Put Blob.
- ETags are the content's MD5, as on S3 and R2; an `If-Match` on one is
  checked against the blob and then pinned to its Azure ETag, so it stays
  atomic. Multipart objects keep Azure's ETag.
- Multipart uploads are block blobs (Put Block, Put Block List). The upload id
  and block ids carry what the upload needs, so any node can add a part or
  finish it.
- Metadata names are hex-encoded, since Azure only takes C# identifiers.
- Limits: a plain PUT or a finished upload to a key discards other unfinished
  uploads to that key (Azure keeps one block list per blob); aborted uploads'
  blocks are collected by Azure within a week.

Test locally with Azurite (`CELEIRO_AZURE_ENDPOINT=http://127.0.0.1:10000/devstoreaccount1`,
its well-known account `devstoreaccount1`); `celeiro s3-check` verifies the
conditional writes end to end.

## Commands

| | |
|---|---|
| `celeiro serve` | run a node: router on `:8080` + workerd, polls S3 for deploys |
| `celeiro deploy <script> --name N --host H... [bindings]` | upload a single ES module worker |
| `celeiro list [--label k=v]` / `celeiro delete <name>` | manage workers |
| `celeiro s3-check` | conformance check of the S3 backend |

## Names, hosts and labels

Celeiro has one flat namespace, like a single Cloudflare account: worker
names, hostnames, and the names of KV namespaces, D1 databases, R2 buckets
and queues are global. Two workers binding KV `main` share its data. A
platform serving several users on top of celeiro owns the naming: it deploys
each user's worker and resources under generated names (`w-7f3k9q2m`,
`kv-9d1x…`, as Cloudflare does with ids), refuses `Class@worker` bindings to
other users' workers, and never hands out `SYS`. Celeiro gives it three
guarantees:

- **Hostnames have one owner.** A deploy or rollback claims each host in
  `hosts/<host>` with an atomic create-if-absent and fails (SYS: 409) if
  another worker has it. Deleting a worker, or deploying without a host,
  frees it. Hosts are lowercase names or IPs, without a port.
- **`--new` only creates** (SYS: `"create": true`). It fails if the name is
  live *or was ever used*: a deleted worker's name keeps its versions and its
  Durable Objects, so reusing it would hand one user another's state. Of
  concurrent creates of one name, exactly one wins.
- **Labels** (`--label owner=42`; `--label owner=` removes one; SYS:
  `"labels": {"owner": "42", "tier": null}`) are kept across deploys and
  rollbacks, shown by `celeiro list` and the dashboard, and filter
  `celeiro list --label k=v` and `GET /workers?label=k=v`.

## Bindings

```sh
celeiro deploy worker.js --name app --host app.example.com \
  --r2 FILES=photos \                 # R2 bucket
  --kv CACHE=sessions \               # KV namespace
  --do ROOMS=ChatRoom \               # Durable Object class exported by this worker
  --do USERS=User@accounts \          # ...or by another worker
  --d1 DB=main \                      # D1 database
  --queue JOBS=jobs \                 # send to a queue
  --consume jobs,max_batch_size=10 \  # receive it in queue()
  --cron "*/5 * * * *"                # scheduled(), UTC, Cloudflare's dialect
```

Each is the real Cloudflare API, served by workerd's bundled Workers
(`/workerd/r2.js`, `kv.js`, `d1.js`, `queues.js`, `cron.js`) in its cluster
mode, which keeps everything under `workerd/` in the bucket. R2 buckets, KV
namespaces, D1 databases and queues are shared by name across workers.

- **Durable Objects** run on one node at a time; other nodes forward to it.
  A node that stops (deploy, restart, `systemctl stop`) hands its objects to
  peers first, so nothing is lost or interrupted. A node that *crashes* leaves
  its objects unreachable until its 20 s lease expires; calls fail fast with a
  `retryable` error meanwhile. During a handoff a JS RPC call may fail once
  with `retryable` set, as on Cloudflare: retry it (see `examples/demo`).
- **KV** keeps a per-node cache of reads for `cacheTtl` (default 60 s), like
  Cloudflare: a write is seen at once on the node that made it, elsewhere
  within the TTL. Each namespace is one Durable Object, so its writes go
  through one node.
- **R2** objects are plain objects at `workerd/services/r2/<bucket>/<key>`,
  readable with any S3 tool. On an S3 store, `complete()` needs its parts in
  ascending order.
- **D1** databases are Durable Objects with SQLite: one transaction per call;
  `BEGIN`/`SAVEPOINT`/`ATTACH` are refused, as on D1.
- **Queues** are sharded Durable Objects; delivery is at least once, with
  retries, delays and dead letter queues.
- **Cron** schedules are Durable Objects whose alarms fire once per
  occurrence however many nodes run.

Conformance suites: `examples/r2-test` and `examples/kv-test` (see headers).

## Layout

| crate | role |
|---|---|
| `celeiro-cli` | the `celeiro` binary |
| `celeiro-router` | public HTTP ingress: Host → workerd unix socket; request stats |
| `celeiro-runtime` | renders workerd's config, runs/swaps workerd generations in its cluster |
| `celeiro-storage` | S3 access, worker manifests, conformance checks |
| `celeiro-sys` | the SYS API and node heartbeats |
| `celeiro-azure` | S3 endpoint on loopback backed by Azure Blob Storage |

Bucket layout: `workers/<name>/manifest.json` (pointer),
`workers/<name>/versions/<version>/` (code and manifest), `nodes/<node>.json`
(heartbeats), `cluster/key`, and `workerd/` (workerd's own state: leases,
Durable Objects, R2 objects, KV blobs). Code is written before the manifest,
so a node never sees a manifest pointing at missing code.

## Status

Works: deploy / redeploy / rollback / delete with zero-downtime reload,
multiple nodes, workerd crash restart, R2, KV, Durable Objects, D1, Queues,
Cron, SYS, metrics and dashboard Workers, on S3-compatible stores or Azure
Blob Storage.

Not yet: multi-module bundles, wrangler config, secrets and vars, WebSockets
through the router, TLS, Workflows (workerd ships `/workerd/workflows.js`), Azure Entra ID
(managed identity) auth.

## License

MIT, see [LICENSE](LICENSE). The Docker image also contains
[workerd](https://github.com/cloudflare/workerd), which is Apache-2.0
licensed; its license is included in the image at
`/usr/share/doc/workerd/LICENSE`.
